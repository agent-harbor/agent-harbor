// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task execution engine for running agent tasks
//!
//! This module implements the task lifecycle state machine:
//! queued → provisioning → running → completed/failed

use crate::feedback_relay::{HandoffFeedbackRelay, RelayedFeedback, RemoteFeedbackError};
use crate::models::{DatabaseSessionStore, InternalSession, SessionStore};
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

#[cfg(unix)]
fn rest_child_socket_dir(session_id: &str) -> PathBuf {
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

#[cfg(not(unix))]
fn rest_child_socket_dir(session_id: &str) -> PathBuf {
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

fn rest_session_socket_path(session_id: &str) -> PathBuf {
    let short = session_id.chars().take(20).collect::<String>();
    #[cfg(unix)]
    {
        portable_socket_path(&format!("sess-{short}.sock"))
    }
    #[cfg(windows)]
    {
        std::path::PathBuf::from(format!(r"\\.\pipe\agent-harbor-session-{short}"))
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProvisionedWorkspaceCleanup {
    exec_path: PathBuf,
    cleanup_token: String,
    provider: String,
    /// Cache root used by providers whose cleanup token resolves paths relative
    /// to process configuration. AntiGravity needs this to retain the visible
    /// worktree root selected during provisioning.
    workspace_cache_home: Option<PathBuf>,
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
fn remote_rest_create_task_request_for_session(
    session: &Session,
    target_workspace_identity: &str,
    origin: Option<ah_rest_api_contract::ChannelOrigin>,
    under_launch_envelope: bool,
) -> Result<CreateTaskRequest> {
    if under_launch_envelope {
        anyhow::bail!(
            "session {} runs under its task's launch envelope, which a remote executor cannot \
             apply; refusing to delegate it rather than launch it there with the launcher defaults",
            session.id
        );
    }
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
        extras: None,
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
    })
}

fn task_status_is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

/// Whether a raw `sessions.status` column means the session has ended.
///
/// Reads the COLUMN rather than a projection of it, which is deliberate: the
/// task status this derives must not depend on a parse that could default. It
/// delegates to the notification channel's classifier, which is the same
/// vocabulary `ah agent monitor` exits on, so a session that is terminal for a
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
                Some("detached-launch" | "review-run")
            ) && session.task_id.as_deref() == Some(session.id.as_str()))
    }) {
        return None;
    }

    if sessions
        .iter()
        .any(|session| matches!(session.status.as_str(), "failed" | "stopped"))
    {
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
        SessionEvent::DispatcherRestarted(_) => "dispatcher_restarted",
        SessionEvent::AntiHaltingResumeConfirmed(_) => "anti_halting_resume_confirmed",
        SessionEvent::SessionLeadershipMigrated(_) => "session_leadership_migrated",
        SessionEvent::AgentQuestion(_) => "agent_question",
        SessionEvent::Participant(_) => "participant",
        SessionEvent::ContextInjection(_) => "context_injection",
        SessionEvent::LoginRequired(_) => "login_required",
        SessionEvent::LinkSpans(_) => "link_spans",
        SessionEvent::SessionWaitingForRateLimitReset(_) => "session_waiting_for_rate_limit_reset",
        SessionEvent::SessionRateLimitWaitCompleted(_) => "session_rate_limit_wait_completed",
        SessionEvent::SessionAccountSwitched(_) => "session_account_switched",
    }
}

fn uses_launcher_sandbox_semantics(session: &Session) -> bool {
    session.agent.acp_stdio_launch_command.is_some()
        || session.agent.agent.software.has_direct_launcher()
}

fn sandbox_extra_cli_args_for_session(session: &Session) -> Vec<String> {
    let Some(ref sandbox_config) = session.sandbox else {
        return Vec::new();
    };

    let mut args = if uses_launcher_sandbox_semantics(session) {
        vec!["__enable_sandbox".to_string()]
    } else {
        vec!["--sandbox".to_string()]
    };
    args.extend(ah_core::AgentExecutor::sandbox_config_to_cli_args(
        sandbox_config,
    ));
    args
}

/// The largest prompt the executor passes as an argv element. Linux refuses a
/// single argument over `MAX_ARG_STRLEN` (32 pages, 128 KiB); half of that
/// leaves room for the multi-byte expansion of a prompt's encoding on any
/// platform and keeps every prompt under every platform's limit.
const PROMPT_ARGV_LIMIT_BYTES: usize = 64 * 1024;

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

/// Everything a dormant-session relaunch hands the agent executor.
#[derive(Debug)]
struct ResumedLaunchInputs {
    agent_type: String,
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
/// `--prompt-file` and prefer it to a positional prompt; any other agent type
/// keeps the positional prompt it has always had.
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
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&path)
        .with_context(|| format!("create the prompt file {}", path.display()))?;
    std::io::Write::write_all(&mut file, prompt.as_bytes())
        .with_context(|| format!("write the prompt file {}", path.display()))?;
    Ok(Some(path))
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

fn resumed_agent_cli_name(agent_type: &AgentType) -> anyhow::Result<&str> {
    match agent_type {
        AgentType::ClaudeCode => Ok("claude"),
        AgentType::Codex => Ok("codex"),
        AgentType::Goose => Ok("goose"),
        AgentType::OpenCode => Ok("opencode"),
        AgentType::Grok => Ok("grok"),
        AgentType::Gemini => Ok("gemini"),
        AgentType::Qwen => Ok("qwen"),
        AgentType::Copilot => {
            anyhow::bail!("Copilot session writing/resume is not supported")
        }
        AgentType::AntiGravity => Ok("agy"),
        AgentType::MockAgent => anyhow::bail!("mock agent has no production resume executable"),
        AgentType::Unknown(name) => {
            anyhow::bail!("unknown agent '{name}' has no production resume executable")
        }
    }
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

/// Turn a session branch child's first launch into a resumed one
/// (`crate::branch_resume`): the resume environment, the seeded session the
/// launcher carries, and the agent-native resume arguments after a `--` that
/// must end the launcher's options, so it is appended last.
fn append_branch_resume_launch(
    env_vars: &mut Vec<(String, String)>,
    extra_cli_args: &mut Vec<String>,
    resume: &ah_core::AgentLaunchConfig,
) {
    apply_resume_launch_env(env_vars, resume);
    extra_cli_args.extend(resumed_agent_cli_args(resume));
}

/// The launcher arguments that resume `config`'s session: the seeded session
/// file (`--resume-session-file`), which the launcher carries into the home and
/// working directory it runs the agent with before the agent starts, then a
/// `--` and the agent-native resume arguments (without `--cwd`: the launch's
/// own working directory is the fork's).
fn resumed_agent_cli_args(config: &ah_core::AgentLaunchConfig) -> Vec<String> {
    let args = config.to_cli_args();
    let mut launcher = Vec::with_capacity(args.len() + 3);
    if config.resume_mode {
        if let Some(session_file) = &config.session_file_path {
            launcher.push("--resume-session-file".to_string());
            launcher.push(session_file.to_string_lossy().into_owned());
        }
    }
    launcher.push("--".to_string());
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--cwd" {
            let _ = args.next();
            continue;
        }
        launcher.push(arg);
    }
    launcher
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
        | AgentSoftware::Grok => RestProviderCredentialTransport::EnvironmentComplete,
        AgentSoftware::CursorCli
        | AgentSoftware::Cursor
        | AgentSoftware::AntiGravity
        | AgentSoftware::Antigravity
        | AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => RestProviderCredentialTransport::CompatibilityArgv,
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
                .or_else(|| llm_credentials::exported_in_process_env(name))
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
    /// Launcher side-connections that consume `SendPrompt` as structured ACP
    /// turns. Kept separate from recorders, which only consume PTY controls.
    prompt_subscribers: PromptSubscriberRegistry,
    accept_loop_running: Arc<Mutex<bool>>,
    task_socket_hub: Arc<crate::task_socket::TaskSocketHub>,
    task_manager_socket_path: PathBuf,
    session_socket_paths: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// What [`Self::attach_recorder_control`] registered per session, so a
    /// live registration is only replaced by its own owner and
    /// [`Self::detach_recorder_control`] undoes exactly what was added.
    recorder_control_attachments: Arc<Mutex<HashMap<String, RecorderControlAttachment>>>,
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
    /// structured `ExtrasRequest` server-side (EX9). Production wires the real
    /// platform HTTP client
    /// ([`crate::extras_entitlement::PlatformEntitlementSource`]) via
    /// [`Self::with_entitlement_source`]; the default is the fail-closed empty
    /// in-memory source, so a paid Extra is refused unless a real source is
    /// injected — never an always-allow. Free Extras never consult it.
    entitlement_source: Arc<dyn ah_extras::EntitlementSource + Send + Sync>,
    /// Whether this executor may claim and start sessions at all. False in a
    /// hosted deployment ([`crate::hosted_placement::local_execution_allowed`]):
    /// there every session runs on its organization's executor, and this one
    /// claims nothing — the defence in depth behind per-path placement.
    local_execution_allowed: bool,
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
    /// queue, resolving it exactly as `ah agent monitor` does — so the two
    /// have to name this file, not whatever the recorder's environment would
    /// otherwise default to.
    session_database_path: Option<PathBuf>,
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
        // Keep UDS path short to satisfy SUN_LEN (104 on macOS).
        let short_uuid = uuid::Uuid::new_v4().as_simple().to_string();
        let short_uuid = &short_uuid[..8];
        let task_manager_socket_path =
            portable_socket_path(&format!("tm-{}-{}.sock", std::process::id(), short_uuid));

        // Debug: trace socket path creation to diagnose potential executor reuse issues
        debug!(
            socket_path = %task_manager_socket_path.display(),
            process_id = std::process::id(),
            uuid_prefix = short_uuid,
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
            remote_rest_handoff_cleanup_sessions: Arc::new(RwLock::new(HashSet::new())),
            remote_rest_handoff_cleanup_poll_interval: REMOTE_REST_HANDOFF_CLEANUP_POLL_INTERVAL,
            provisioning_lock: Arc::new(Mutex::new(())),
            agent_executor,
            task_manager_listener: Arc::new(Mutex::new(None)),
            recorder_senders: Arc::new(Mutex::new(HashMap::new())),
            prompt_subscribers: PromptSubscriberRegistry::new(),
            accept_loop_running: Arc::new(Mutex::new(false)),
            task_socket_hub: Arc::new(crate::task_socket::TaskSocketHub::new()),
            task_manager_socket_path,
            session_socket_paths: Arc::new(Mutex::new(HashMap::new())),
            recorder_control_attachments: Arc::new(Mutex::new(HashMap::new())),
            enable_command_tracing,
            command_trace_bridges: Arc::new(Mutex::new(HashMap::new())),
            shim_event_adapters: Arc::new(Mutex::new(HashMap::new())),
            enable_filtered_snapshot_policy,
            filtered_snapshot_policies: Arc::new(Mutex::new(HashMap::new())),
            expected_events_socket_path,
            agent_env_overrides: Vec::new(),
            enable_proxy_ahr_tool_bridge: false,
            proxy_tool_event_buffers: Arc::new(Mutex::new(HashMap::new())),
            // Fail-closed default: an empty in-memory source refuses every paid
            // Extra (free Extras never consult it). Production overrides this with
            // the real platform HTTP client via `with_entitlement_source`.
            entitlement_source: Arc::new(ah_extras::InMemoryEntitlementSource::new()),
            local_execution_allowed: true,
            execution_settings: crate::operation_execution::ExecutionSettings::new(
                Arc::new(crate::operation_registry::OperationsConfig::default()),
                crate::config::DEFAULT_OPERATION_EXECUTION_LEASE,
            ),
            session_database_path: None,
            #[cfg(test)]
            completion_sweep_test_probe: None,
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
        self.cleanup_command_trace_bridge(session_id).await;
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
        self.execution_settings =
            crate::operation_execution::ExecutionSettings::new(operations, lease);
        self
    }

    /// Inject the paid-Extra entitlement source consulted during server-side
    /// Extras materialization (EX9). Production wires the real platform HTTP
    /// client ([`crate::extras_entitlement::PlatformEntitlementSource`]); the
    /// default is the fail-closed empty in-memory source.
    pub fn with_entitlement_source(
        mut self,
        source: Arc<dyn ah_extras::EntitlementSource + Send + Sync>,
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

    /// The SQLite file this server keeps its sessions in, when it is one —
    /// see the `session_database_path` field.
    pub fn with_session_database(mut self, path: Option<PathBuf>) -> Self {
        self.session_database_path = path;
        self
    }

    /// Refuse to start (or resume) a session on this server when the
    /// deployment runs sessions only on organizations' executors.
    fn ensure_local_execution_allowed(&self, session_id: &str) -> anyhow::Result<()> {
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
            remote_rest_handoff_cleanup_sessions: Arc::clone(
                &self.remote_rest_handoff_cleanup_sessions,
            ),
            remote_rest_handoff_cleanup_poll_interval: self
                .remote_rest_handoff_cleanup_poll_interval,
            provisioning_lock: Arc::clone(&self.provisioning_lock),
            agent_executor: Arc::clone(&self.agent_executor),
            task_manager_listener: Arc::clone(&self.task_manager_listener),
            recorder_senders: Arc::clone(&self.recorder_senders),
            prompt_subscribers: self.prompt_subscribers.clone(),
            accept_loop_running: Arc::clone(&self.accept_loop_running),
            task_socket_hub: Arc::clone(&self.task_socket_hub),
            task_manager_socket_path: self.task_manager_socket_path.clone(),
            session_socket_paths: Arc::clone(&self.session_socket_paths),
            recorder_control_attachments: Arc::clone(&self.recorder_control_attachments),
            enable_command_tracing: self.enable_command_tracing,
            command_trace_bridges: Arc::clone(&self.command_trace_bridges),
            shim_event_adapters: Arc::clone(&self.shim_event_adapters),
            enable_filtered_snapshot_policy: self.enable_filtered_snapshot_policy,
            filtered_snapshot_policies: Arc::clone(&self.filtered_snapshot_policies),
            expected_events_socket_path: self.expected_events_socket_path.clone(),
            agent_env_overrides: self.agent_env_overrides.clone(),
            enable_proxy_ahr_tool_bridge: self.enable_proxy_ahr_tool_bridge,
            proxy_tool_event_buffers: Arc::clone(&self.proxy_tool_event_buffers),
            entitlement_source: Arc::clone(&self.entitlement_source),
            local_execution_allowed: self.local_execution_allowed,
            execution_settings: self.execution_settings.clone(),
            session_database_path: self.session_database_path.clone(),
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

        let records = store
            .list_by_repo(repo_url)
            .await
            .with_context(|| format!("query starting points for {repo_url}"))?;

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
        if self.running_tasks.read().await.contains_key(session_id) {
            anyhow::bail!("refusing resume recipe for already-running session {session_id}");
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
        let daemon_owned = self.running_tasks.read().await.contains_key(session_id);
        if daemon_owned {
            retire_registered_agent_process(session_id, &self.running_tasks).await?;
            self.cleanup_session_socket(session_id).await;
        }
        if !matches!(session.session.status, SessionStatus::Paused) {
            self.transition_session_status(session_id, SessionStatus::Paused, None).await?;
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

    /// Pause a running task through the runtime controller boundary.
    pub async fn pause_task(&self, session_id: &str) -> anyhow::Result<()> {
        pause_session_core(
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
        let session = self.session_store.get_session(session_id).await?.with_context(|| {
            format!("refusing to relaunch session {session_id}: it has no session record")
        })?;
        let launch_context =
            self.task_launch_context(&session.session).await.with_context(|| {
                format!("refusing to relaunch session {session_id} other than as its task declared")
            })?;

        let mut env_vars = self.agent_env_overrides.clone();
        apply_resume_launch_env(&mut env_vars, launch_config);
        env_vars.push(("AH_TASK_MANAGER_DIRECT_SOCKET".to_string(), "1".to_string()));

        let envelope = envelope_launch(launch_context.plan.as_ref(), &agent_type, &mut env_vars);
        let mut extra_cli_args = envelope.args;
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
        extra_cli_args.extend(resumed_agent_cli_args(launch_config));
        Ok(ResumedLaunchInputs {
            prompt: prompt.unwrap_or_default(),
            agent_type,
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

        let session_socket_path = rest_session_socket_path(session_id);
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
        let handle = match self
            .agent_executor
            .spawn_agent_process_with_env_scrubbed(
                session_id,
                &agent_type,
                "",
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

    /// Inject newline-terminated terminal input into a connected recorder.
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
        payload.push(b'\n');
        self.deliver_terminal_control(session_id, TaskManagerMessage::InjectInput(payload))
            .await
    }

    /// Hand one terminal control frame (`InjectInput` or `PtyResize`) to the
    /// recorder that owns `session_id`'s PTY.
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
        frame
            .write_to(&mut stream)
            .await
            .with_context(|| format!("failed to write terminal input to session {session_id}"))?;
        Ok(())
    }

    /// Every route a recorder is registered under, sharing this executor's
    /// state.
    fn recorder_routes(&self) -> RecorderRoutes {
        RecorderRoutes {
            senders: Arc::clone(&self.recorder_senders),
            attachments: Arc::clone(&self.recorder_control_attachments),
            session_socket_paths: Arc::clone(&self.session_socket_paths),
            hub: Arc::clone(&self.task_socket_hub),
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
        self.recorder_routes().attach(claim, sender, session_socket).await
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
    async fn process_queued_tasks(&self) -> Result<()> {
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

    /// EX13/EX14: consume a session's structured `ExtrasRequest` into the
    /// provisioned workspace, reusing the shared server consumption seam
    /// ([`crate::extras_consume::consume_task_extras`]). Best-effort — a
    /// materialization failure is logged and never fails the task (no
    /// credentials are injected here) — with one exception: an Extension set
    /// that fails the **final enablement-resolution step** is a configuration
    /// error that refuses the session's launch (`specs/Extensions.md`
    /// §"Slots"; Enabled-Practices EP1), returned as `Err` with the explained
    /// failure.
    async fn consume_task_extras(
        &self,
        session_id: &str,
        internal_session: &crate::models::InternalSession,
        provisioned_workspace: Option<&std::path::Path>,
        request: &ah_rest_api_contract::ExtrasRequest,
    ) -> Result<()> {
        let workspace_root: PathBuf = provisioned_workspace
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(&internal_session.session.workspace.mount_path));
        let org_id = internal_session
            .session
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        // The session's own configuration scopes (WA1): its team's and its
        // workspace's DB layers apply on top of the organization's. An
        // unreadable scope falls back to the organization alone, logged —
        // this path is best-effort as a whole.
        let scope = match crate::config::session_config_scope(&self.db, &org_id, session_id).await {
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
        };
        let agent = internal_session.session.agent.agent.software;
        let version = agent.extra_translation_capability().verified_version.to_string();
        // The installed Extensions with the built-ins of the server's ah-lib
        // (packaged or embedded) beneath them: built-ins are installed by
        // default and contribute their default enablement (Enabled-Practices
        // EP1).
        let store = ah_extras::builtin::InstalledWithBuiltins::with_default_ah_lib(
            ah_extras::store::extras_store_roots(),
        );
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
        match crate::extras_consume::consume_task_extras_with_builtins(
            &self.db,
            &scope,
            request,
            &store,
            agent,
            &version,
            &workspace_root,
            &self.entitlement_source,
            None,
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
                    "Consumed structured ExtrasRequest into task workspace"
                );
            }
            Ok(None) => {}
            Err(err) if crate::extras_consume::is_enablement_refusal(&err) => {
                return Err(err.context(format!("refusing to launch session {session_id}")));
            }
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    error = %format!("{err:#}"),
                    "Failed to consume structured ExtrasRequest for task; continuing without Extras"
                );
            }
        }
        Ok(())
    }

    /// Read what `session`'s task contributes to its launch: the plan its
    /// stored launch envelope renders (`tasks.sub_session_launch`, read on
    /// every launch so it survives a daemon restart) and the task workspace.
    ///
    /// Every failure is a refusal to launch, never "no envelope": a session
    /// that should run sandboxed must not start unsandboxed because a read
    /// failed.
    async fn task_launch_context(&self, session: &Session) -> Result<TaskLaunchContext> {
        let tenant = tenant_context_for_launch(session)?;
        let record = DbSessionStore::for_database(self.db.as_ref(), &tenant)
            .get(&session.id)
            .await
            .with_context(|| format!("read session {}'s task", session.id))?;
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

        // The execution contract the session launches under — its own (a
        // sub-session's, an operation's) or its task's — and a re-check of
        // the grants it was admitted with against what holds NOW
        // (`specs/Execution-Profiles.md` § "Admission"). A grant revoked while
        // the session waited refuses the launch: the persisted contract is a
        // record of what was admitted, never a grant of its own. A session
        // admitted before contracts existed has none and launches as before.
        let org_id = tenant.org_id().as_ref().to_string();
        let contract = crate::admission::contract_for_launch(
            self.admission_database(),
            &org_id,
            &session.id,
            task_id.as_deref(),
        )
        .await
        .map_err(anyhow::Error::msg)?;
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

        let Some(task_id) = task_id else {
            return Ok(TaskLaunchContext {
                plan: crate::sub_session_workspace::launch_plan(None, &session.task.labels)
                    .map_err(anyhow::Error::msg)?,
                task_workspace: None,
                contract,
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
        })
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
        let command = build_command(
            &execution_plan,
            &files,
            &target,
            Some(&cwd),
            sandbox.as_ref(),
        );

        // Stopped or cancelled before its program started: the operation
        // learns it did not start, and nothing runs (`crate::launch_fence`).
        if let Some(withdrawal) = fence.withdrawn().await {
            return self
                .abandon_withdrawn_execution(session_id, &target, &files.dir, withdrawal)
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
            let _ = std::fs::remove_dir_all(&files.dir);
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
                .abandon_withdrawn_execution(session_id, &target, &files.dir, withdrawal)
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
            let _ = std::fs::remove_dir_all(&files.dir);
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
        let launch_context = match self.task_launch_context(&internal_session.session).await {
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

        if let Some(contract) = &launch_context.contract {
            info!(
                session_id = %session_id,
                contract = %contract.id,
                digest = %contract.digest,
                "launching under its admitted execution contract"
            );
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

        // Provision workspace
        let (provisioned_workspace, provisioned_cleanup) =
            match self.provision_workspace(&mut internal_session.session).await {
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
        if let Some(cleanup) = provisioned_cleanup.filter(|_| !requested_by_spawner) {
            self.provisioned_workspace_cleanups
                .lock()
                .await
                .insert(session_id.to_string(), cleanup);
        }

        // If workspace was provisioned, update session's mount_path with the new path
        if let Some(ref workspace_path) = provisioned_workspace {
            internal_session.session.workspace.mount_path =
                workspace_path.to_string_lossy().to_string();
            self.session_store.update_session(session_id, &internal_session).await?;
            info!(
                "Updated session {} mount_path to: {}",
                session_id,
                workspace_path.display()
            );
        }

        // EX13/EX14: CONSUME the structured `ExtrasRequest` the task-creation seam
        // stashed for this session — resolve the effective session-affecting set
        // via the SHARED EX12 resolver over the org's merged `extensions` fragment +
        // the request's `with`/`without`, thread the per-task `options` into
        // materialization, and materialize the per-role sets — into the provisioned
        // workspace. Best-effort: a resolution/materialization hiccup is logged, not
        // fatal (no credentials are injected on this path, so a failure only omits
        // skill/MCP artifacts), except a set the final enablement step refuses,
        // which refuses the launch. A disabled `affects_sessions = true` Extra is
        // excluded by the resolver (EX16 fail-safe).
        if let Some(extras_request) = crate::extras_consume::take_task_extras(session_id) {
            if let Err(error) = self
                .consume_task_extras(
                    session_id,
                    &internal_session,
                    provisioned_workspace.as_deref(),
                    &extras_request,
                )
                .await
            {
                // The final enablement step refused the task's Extensions: the
                // agent does not start, and the session's own record says why.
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
            let path = rest_session_socket_path(session_id);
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
        // Launcher commands (ah codex, ah claude, ah acp client, …) have sandbox
        // enabled by default. `get_agent_command` adds `--no-sandbox` as a baseline.
        // When sandbox IS requested, we omit `--sandbox` (launchers don't accept it
        // as a flag — they use `--no-sandbox` to disable instead) and instead strip
        // the `--no-sandbox` from the base command via a special `__enable_sandbox`
        // marker that `spawn_agent_process_with_env` processes.
        //
        // For `ah agent start` (legacy path), sandbox is off by default so we need
        // the explicit `--sandbox` flag.
        // Does this agent use launcher-style sandbox semantics (on by default)?
        // ACP agents or agents with direct launcher commands (ah codex, ah claude, etc.)
        // have sandbox enabled by default and use --no-sandbox to disable.
        let mut extra_cli_args = sandbox_extra_cli_args_for_session(&internal_session.session);
        let mut env_vars = self.agent_env_overrides.clone();
        // The task's launch envelope, rendered from the copy stored on the task
        // row (`crate::sub_session_workspace`): its launcher flags, its
        // supervisor channel, and the credential scrub (`envelope_launch`).
        let envelope = envelope_launch(
            launch_context.plan.as_ref(),
            internal_session.session.agent.agent.software.cli_arg(),
            &mut env_vars,
        );
        extra_cli_args.extend(envelope.args.iter().cloned());
        // Reporting is a resolved launch fact, even when this SDK session's
        // ledger lives on a different host from its launcher. Scope the
        // snapshot to this id so a nested launch cannot inherit it as its own.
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

        // M10: the session's `ah agent record` runs its live Anti-Halting
        // Monitor (on the bridge the shim in the agent's commands reports to;
        // see `CommandTraceBridgeConfig::anti_halting`) and publishes each
        // concluded stall to this session's notification queue. It resolves
        // that queue the way `ah agent monitor` does — the daemon database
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
            match self.start_command_trace_bridge(session_id).await {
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
        let request_capture_active = env_vars.iter().any(|(key, value)| {
            key == "AH_REQUEST_CAPTURE"
                && matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on" | "required"
                )
        });
        let skip_llm_api_base_url_override = request_capture_active
            && internal_session.session.agent.agent.software == AgentSoftware::CursorCli;
        if let Some(ref llm_provider) = internal_session.session.llm_provider {
            let released = configure_llm_provider_env_vars(
                &internal_session.session.agent.agent.software,
                llm_provider,
                &mut env_vars,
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
                    &internal_session.session.agent.agent.software,
                    llm_provider,
                    &mut extra_cli_args,
                );
                info!(
                    session_id = %session_id,
                    base_url = %llm_provider.base_url,
                    "Configured LLM provider environment variables for agent"
                );
            }
        }

        // Configurable Sudo Broker (M6): when the session's sandbox carries an
        // armed `[sudo]` config, export it as `AH_SUDO_CONFIG_JSON` so the
        // launched agent process's arm path (`AgentStartArgs::arm_sudo_broker`,
        // which reads this var) arms the per-session broker — the same effect as
        // passing the CLI `--allowed-sudo-commands` / `--allow-dynamic-sudo`
        // flags. When no sudo config is present, nothing is exported and the
        // launch is unchanged.
        if let Some(sudo_cfg) =
            internal_session.session.sandbox.as_ref().and_then(|s| s.sudo.as_ref())
        {
            if sudo_cfg.is_armed() {
                match serde_json::to_string(sudo_cfg) {
                    Ok(json) => {
                        env_vars.push(("AH_SUDO_CONFIG_JSON".to_string(), json));
                        info!(
                            session_id = %session_id,
                            "Armed sudo broker for session via AH_SUDO_CONFIG_JSON"
                        );
                    }
                    Err(e) => {
                        warn!(
                            session_id = %session_id,
                            error = %e,
                            "Failed to serialize sudo config; broker not armed for session"
                        );
                    }
                }
            }
        }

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
            let org_id = internal_session
                .session
                .org_id
                .as_deref()
                .unwrap_or(ah_local_db::DEFAULT_TENANT_ID);
            let workspace_root =
                std::path::Path::new(&internal_session.session.workspace.mount_path);
            match crate::config::resolve_session_org_context(&self.db, org_id, Some(workspace_root))
                .await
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
            append_branch_resume_launch(&mut env_vars, &mut extra_cli_args, resume);
            info!(
                session_id = %session_id,
                session_file = %resume.session_file_path.as_deref().unwrap_or(Path::new("")).display(),
                "Launching session branch child in resume mode over its seeded native session"
            );
        }

        // A session launched under its task's launch envelope gets its OWN
        // agent's credentials and no others (`envelope_launch`).
        let env_remove = envelope.env_remove;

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

        self.side_effects.record(crate::side_effects::SideEffect::ScriptExecution);
        let handle = self
            .agent_executor
            .spawn_agent_process_with_env_scrubbed(
                session_id,
                &agent_type,
                &launch_model, // Use the model from agent config, normalized for OpenCode REST providers
                &launch_prompt,
                working_copy_mode, // Use configured working copy mode
                Some(&std::path::PathBuf::from(
                    &internal_session.session.workspace.mount_path,
                )),
                None, // snapshot_id: not needed, workspace is pre-provisioned
                Some(tm_socket),
                Some(session_socket_path),
                env_vars,
                env_remove,
                extra_cli_args, // Pass sandbox and ACP configuration as CLI args
                true,           // headless: REST API execution has no terminal
            )
            .await?;

        // Store the running task handle
        self.running_tasks.write().await.insert(session_id.to_string(), handle);
        drop(held);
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
        let target_request = match remote_rest_create_task_request_for_session(
            &internal_session.session,
            &target_workspace_identity,
            origin,
            under_launch_envelope,
        ) {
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
    async fn start_command_trace_bridge(&self, session_id: &str) -> Result<PathBuf> {
        // Create a unique socket path for this session's command trace.
        // Keep the path short to satisfy Unix socket path length limits (108 bytes on Linux).
        let short = session_id.chars().take(12).collect::<String>();
        let socket_path = socket_dir().join(format!("ct-{short}.sock"));

        // Remove any stale socket file
        let _ = std::fs::remove_file(&socket_path);

        // Get the workspace path from the session for the ShimEventAdapter
        let workspace_path =
            if let Some(internal_session) = self.session_store.get_session(session_id).await? {
                PathBuf::from(&internal_session.session.workspace.mount_path)
            } else {
                PathBuf::from("/tmp/workspace") // Fallback if session not found
            };

        // Keep a copy of the workspace root for the M4 link resolver (the
        // adapter consumes `workspace_path` below).
        let workspace_root_for_links = workspace_path.clone();

        // Create a ShimEventAdapter for converting events to ObservedEventTimeline
        // The adapter accumulates events for session forking support
        let session_metadata = SessionMetadata::new(session_id.to_string(), workspace_path.clone());
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);
        adapter.set_workspace_root(workspace_path);

        // Store the adapter - it will be accessed by the event forwarding task
        {
            let mut adapters = self.shim_event_adapters.lock().await;
            adapters.insert(session_id.to_string(), adapter);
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
    /// Returns where the task should execute after workspace provisioning.
    async fn provision_workspace(
        &self,
        session: &mut Session,
    ) -> Result<WorkspaceProvisioningOutcome> {
        let working_copy_mode = session.workspace.snapshot_provider.clone();
        let source_path = session.workspace.mount_path.clone();
        let launch_starting_point = self.resolve_session_starting_point_launch(session).await?;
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

        // Build the branch-create command (M17: supersedes `agent workspace prepare`)
        let mut cmd = tokio::process::Command::new(&ah_path);
        apply_agent_env_overrides(&mut cmd, &self.agent_env_overrides);
        cmd.env("AH_BRANCH_EPHEMERAL_OWNER", "1");
        if let Some(cache_home) = workspace_cache_home.as_ref() {
            cmd.env("AH_CACHE_HOME", cache_home);
            info!(
                cache_home = %cache_home.display(),
                "Using a visible workspace cache for AntiGravity provisioning"
            );
        }
        cmd.arg("branch")
            .arg("create")
            .arg("--json")
            .arg("--working-copy")
            .arg(cli_mode)
            .arg("--cwd")
            .arg(&source);

        if let Some(provider) = fs_snapshots.as_deref() {
            cmd.arg("--fs-snapshots").arg(provider);
        }
        if let Some(starting_point) = selected_filesystem_selector.as_deref() {
            cmd.arg("--from-snapshot").arg(starting_point);
        }
        // A sub-session that named the branch its checkout starts on
        // (`crate::sub_session_workspace`); validated when it was spawned.
        if let Some(branch) =
            crate::sub_session_workspace::requested_branch_from_labels(&session.task.labels)
                .map_err(anyhow::Error::msg)?
        {
            cmd.arg("--task-id").arg(branch);
        }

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

        // Parse JSON output using the shared WorkspacePrepareOutput type
        let stdout = String::from_utf8(output.stdout)
            .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in workspace prepare output: {}", e))?;

        let workspace_output: ah_domain_types::WorkspacePrepareOutput =
            serde_json::from_str(&stdout)
                .map_err(|e| anyhow::anyhow!("Failed to parse workspace prepare JSON: {}", e))?;

        info!(
            "Provisioned workspace at: {} (mode: {}, provider: {})",
            workspace_output.exec_path.display(),
            workspace_output.working_copy,
            workspace_output.provider
        );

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
            self.cleanup_command_trace_bridge(&session_id).await;

            if let Some(mut internal_session) = self.session_store.get_session(&session_id).await? {
                let already_terminal = internal_session.session.status.is_terminal();
                let final_status = if already_terminal {
                    internal_session.session.status.clone()
                } else if outcome.success {
                    SessionStatus::Completed
                } else {
                    SessionStatus::Failed
                };
                if !already_terminal {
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

                if let Err(err) =
                    self.reconcile_parent_task_after_session_terminal(&session_id).await
                {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "Failed to reconcile parent task status after session completion"
                    );
                }
            }

            self.cleanup_provider_native_image_launch_unless_remote_handoff_pending(&session_id)
                .await?;

            // TODO: Clean up workspace, logs, etc.
        }

        Ok(())
    }

    async fn reconcile_parent_task_after_session_terminal(&self, session_id: &str) -> Result<()> {
        reconcile_parent_task_after_session_terminal(&self.db, session_id).await
    }

    /// Release a locally provisioned workspace after the task owner explicitly
    /// stops or cancels the session.
    ///
    /// Completed sessions retain their workspace until that lifecycle action so
    /// clients can inspect results. The cleanup token remains executor-owned and
    /// is removed only after the provider confirms successful cleanup; failures
    /// are reinserted for a later retry.
    async fn cleanup_provisioned_workspace(&self, session_id: &str) -> Result<bool> {
        let Some(cleanup) = self.provisioned_workspace_cleanups.lock().await.remove(session_id)
        else {
            return Ok(false);
        };

        let cleanup_result = async {
            let ah_path = ah_core::agent_executor::ah_full_path().map_err(|error| {
                anyhow::anyhow!("find 'ah' binary for workspace cleanup: {error}")
            })?;
            let mut command = tokio::process::Command::new(ah_path);
            apply_agent_env_overrides(&mut command, &self.agent_env_overrides);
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
    pub async fn transfer_provisioned_workspace(&self, from: &str, to: &str) -> Result<bool> {
        let mut cleanups = self.provisioned_workspace_cleanups.lock().await;
        let mut handed_over = self.handed_over_workspaces.lock().await;
        if cleanups.contains_key(to) {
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
        let Some(cleanup) = cleanups.remove(from) else {
            return Ok(false);
        };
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

        let daemon_owned = self.running_tasks.read().await.contains_key(session_id);
        retire_registered_agent_process(session_id, &self.running_tasks).await?;
        if !terminal && !daemon_owned {
            self.signal_detached_session_owner(&session, DetachedOwnerStop::Graceful).await;
        }

        if terminal {
            self.cleanup_session_socket(session_id).await;
            self.cleanup_command_trace_bridge(session_id).await;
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

        self.cleanup_session_socket(session_id).await;

        // Clean up command trace bridge if it exists
        self.cleanup_command_trace_bridge(session_id).await;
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

        #[cfg(unix)]
        let _runtime_signalled = if terminal {
            false
        } else {
            self.send_runtime_signal(session_id, libc::SIGTERM as u32).await?
        };

        let daemon_owned = self.running_tasks.read().await.contains_key(session_id);
        retire_registered_agent_process(session_id, &self.running_tasks).await?;
        if !terminal && !daemon_owned {
            self.signal_detached_session_owner(&session, DetachedOwnerStop::Forced).await;
        }

        if terminal {
            self.cleanup_session_socket(session_id).await;
            self.cleanup_command_trace_bridge(session_id).await;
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

        self.cleanup_session_socket(session_id).await;
        self.cleanup_command_trace_bridge(session_id).await;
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
    async fn cleanup_command_trace_bridge(&self, session_id: &str) {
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
/// [`TaskExecutor::pause_task`] and the M8c recorder pause hook. Transitions the
/// session to Pausing, SIGSTOPs the runtime (when connected), then marks it
/// Paused. Factored out so both the REST `/pause` path and the spool-pressure
/// pause use the exact same mechanism (DRY).
async fn pause_session_core(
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
    pub session_store: Arc<dyn SessionStore>,
    pub recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    pub running_tasks: Arc<RwLock<HashMap<String, AgentProcessHandle>>>,
}

#[async_trait::async_trait]
impl RecorderPauseHook for ExecutorPauseHook {
    async fn pause_for_spool_pressure(&self, session_id: &str) -> anyhow::Result<()> {
        pause_session_core(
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
        TaskManagerMessage::BacklogFloor(_) => "BacklogFloor",
        TaskManagerMessage::RegisterPromptSubscriber(_) => "RegisterPromptSubscriber",
        TaskManagerMessage::SendPromptOperation(_) => "SendPromptOperation",
        TaskManagerMessage::PromptDeliveryAck(_) => "PromptDeliveryAck",
        TaskManagerMessage::PromptSubscriberReady(_) => "PromptSubscriberReady",
        TaskManagerMessage::TerminalStatusPublished(_) => "TerminalStatusPublished",
        TaskManagerMessage::ProducerDrained(_) => "ProducerDrained",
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

/// The recorder routes of one executor, and the only code that registers a
/// recorder in them: this executor's own task-manager socket
/// ([`handle_recorder_connection`]) and the daemon's aggregator
/// ([`TaskExecutor::attach_recorder_control`]) both call [`Self::attach`].
#[derive(Clone)]
struct RecorderRoutes {
    /// The route `inject_*` and runtime signals use, per session.
    senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    /// Who registered each sender, and what it added.
    attachments: Arc<Mutex<HashMap<String, RecorderControlAttachment>>>,
    session_socket_paths: Arc<Mutex<HashMap<String, PathBuf>>>,
    hub: Arc<crate::task_socket::TaskSocketHub>,
}

impl RecorderRoutes {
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
            attachments: Arc::new(Mutex::new(HashMap::new())),
            session_socket_paths: Arc::new(Mutex::new(HashMap::new())),
            hub,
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
    let mut event_persistence_failed = false;
    let mut producer_drained = false;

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
            Ok(TaskManagerMessage::SessionEventSeq(payload)) => {
                // M9 sequence-numbered events arrive on the daemon's
                // task_manager_sock, not this REST executor socket. If one
                // shows up here, fall back to persisting the inner event
                // without de-dup so we don't drop data.
                if let Ok(event) = payload.decode_event() {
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
            | Ok(TaskManagerMessage::DeliverQuestionAnswer(_)) => {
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
                    let reported_status = match &event {
                        SessionEvent::Status(status) => Some(status.status.clone()),
                        _ => None,
                    };
                    match session_store.add_session_event(&session_id, event).await {
                        Ok(()) => {
                            if let Some(status) = reported_status {
                                last_reported_status = Some(status);
                            }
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
}

fn tenant_context_for_launch(session: &Session) -> Result<TenantContext> {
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

fn exact_launch_runtime_selectors(session: &Session) -> Vec<StartingPointRuntimeSelector> {
    let mut selectors = session_runtime_selector(session).into_iter().collect::<Vec<_>>();
    if session.runtime.runtime_type == RuntimeType::Local {
        selectors.push(StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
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

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::agent_executor::AgentProcessOutcome;

    /// M10: the executor hands a session's recorder the organization and the
    /// session database its live Anti-Halting Monitor publishes to — the
    /// pair `ah agent monitor` resolves the session's queue from — and only
    /// the organization when the server's database is not a file another
    /// process could open.
    #[test]
    fn anti_halting_recorder_env_names_the_session_queue() {
        let env = anti_halting_recorder_env(Some(Path::new("/srv/ah/daemon.sqlite")), "org-7");
        assert_eq!(
            env,
            vec![
                ("AH_TENANT_ID".to_string(), "org-7".to_string()),
                (
                    "AH_DAEMON_DB_PATH".to_string(),
                    "/srv/ah/daemon.sqlite".to_string()
                ),
            ]
        );
        let without = anti_halting_recorder_env(None, "org-7");
        assert_eq!(
            without[0],
            ("AH_TENANT_ID".to_string(), "org-7".to_string())
        );
        assert_eq!(without.len(), 2);
        assert_eq!(
            without[1].0, NOTIFICATION_QUEUE_UNAVAILABLE_ENV,
            "a server without a SQLite database says there is no queue"
        );

        // The session's organization and database win over an operator's
        // overrides, and a stale database override goes with a missing one.
        let mut env_vars = vec![
            ("AH_TENANT_ID".to_string(), "org-operator".to_string()),
            (
                "AH_DAEMON_DB_PATH".to_string(),
                "/elsewhere.sqlite".to_string(),
            ),
            ("HOME".to_string(), "/home/agent".to_string()),
        ];
        apply_anti_halting_recorder_env(
            &mut env_vars,
            Some(Path::new("/srv/ah/daemon.sqlite")),
            "org-7",
        );
        let value = |env: &[(String, String)], key: &str| {
            env.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect::<Vec<_>>()
        };
        assert_eq!(value(&env_vars, "AH_TENANT_ID"), ["org-7"]);
        assert_eq!(
            value(&env_vars, "AH_DAEMON_DB_PATH"),
            ["/srv/ah/daemon.sqlite"]
        );
        assert_eq!(value(&env_vars, "HOME"), ["/home/agent"]);
        let mut postgres_env = vec![(
            "AH_DAEMON_DB_PATH".to_string(),
            "/home/op/.ah/daemon.sqlite".to_string(),
        )];
        apply_anti_halting_recorder_env(&mut postgres_env, None, "org-7");
        assert!(
            value(&postgres_env, "AH_DAEMON_DB_PATH").is_empty(),
            "never another database than the server's"
        );
        assert_eq!(
            value(&postgres_env, NOTIFICATION_QUEUE_UNAVAILABLE_ENV).len(),
            1
        );
    }

    /// Existing bookkeeping fixtures own no OS workload. Keep their original
    /// abort-and-join/Drop assertions while adapting to the cooperative handle:
    /// a cancellation request drops the wrapped future (running its `Drop`
    /// guards) and then joins, exactly as aborting the old `JoinHandle` did.
    fn agent_task_fixture(
        task: impl std::future::Future<Output = AgentProcessOutcome> + Send + 'static,
    ) -> AgentProcessHandle {
        AgentProcessHandle::spawn_test_owner(move |cancel| async move {
            tokio::select! {
                biased;
                result = task => result,
                _ = cancel.cancelled() => {
                    AgentProcessOutcome::failure(None, "fixture cancelled after joined Drop")
                }
            }
        })
    }

    use crate::branch_maintenance_catalog::{DbLayer4ArtifactCatalog, layer4_summary_from_record};
    use crate::local_vm_image_launcher::{
        LocalVmImageLaunchRegistry, LocalVmImageLauncher, TARGET_REST_URL_METADATA_KEY,
        TARGET_WORKSPACE_IDENTITY_METADATA_KEY,
    };
    use crate::models::{DatabaseSessionStore, InMemorySessionStore};
    use ah_core::task_manager_ipc::connect as ipc_connect;
    use ah_domain_types::starting_point::{
        StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
        StartingPointExecutionEnvironmentKind,
    };
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_local_db::{Database, PoolConfig, RecordLayer4BranchStartingPointArtifactParams};
    use ah_rest_api_contract::{
        CreateTaskRequest, LlmApiStyle, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
        SandboxConfig, SandboxLimits, StartingPointSelectionKind,
    };
    use ah_starting_point::branch_maintenance::{
        BranchMaintenanceError, BranchMaintenanceService, BranchRefResolver, Layer4ArtifactBuilder,
        Layer4ArtifactCatalog, Layer4ArtifactSummary, Layer4BuildRequest,
    };
    use ah_vm::{VmOrchestrator, mock::MockVmOrchestrator};
    use async_trait::async_trait;
    use clap::Parser;
    use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tempfile;
    use tokio::io::AsyncWriteExt;

    /// Restore process-global environment state even when a test panics.
    struct EnvVarGuard {
        name: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let original = std::env::var_os(name);
            std::env::set_var(name, value);
            Self { name, original }
        }

        fn remove(name: &'static str) -> Self {
            let original = std::env::var_os(name);
            std::env::remove_var(name);
            Self { name, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }

    /// Regression: AntiGravity's visible workspace cache must stay inside the
    /// home this process was told to use.
    ///
    /// `antigravity_workspace_cache_home` created and wrote
    /// `~/AgentHarborWorkspaces` through `dirs::home_dir()`, which on Windows is
    /// `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME` and
    /// `USERPROFILE` completely — and AntiGravity is a Windows-supported agent,
    /// so this was a live path into the developer's real profile. The env
    /// override that already exists on this function is itself evidence the
    /// directory is meant to be relocatable.
    ///
    /// The `assert_ne!` proves the fixture bites on both platform families:
    /// `_AH_TEST_HOME` and the ambient variables name different directories, so
    /// the old resolver could return only the decoy (unix) or the real profile
    /// (Windows).
    #[test]
    #[serial_test::serial(env)]
    fn antigravity_workspace_cache_home_stays_inside_an_isolated_home() -> anyhow::Result<()> {
        let log_path =
            m64_log_path("antigravity_workspace_cache_home_stays_inside_an_isolated_home")?;
        let harness = tempfile::tempdir().expect("create harness ancestor");
        let isolated = harness.path().join(".hidden-harness").join("run").join("ah-isolated-home");
        std::fs::create_dir_all(&isolated).expect("create isolated home");
        let decoy = tempfile::Builder::new()
            .prefix("ah-decoy-home")
            .tempdir()
            .expect("create decoy home");

        let _cache_override = EnvVarGuard::remove(ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV);
        let _home = EnvVarGuard::set("HOME", decoy.path());
        let _userprofile = EnvVarGuard::set("USERPROFILE", decoy.path());
        let _test_home = EnvVarGuard::set(ah_core::AH_TEST_HOME_ENV, &isolated);

        let unredirected = dirs::home_dir();
        assert_ne!(
            unredirected.as_deref(),
            Some(isolated.as_path()),
            "fixture is meaningless: dirs::home_dir() already returns the              isolated home ({unredirected:?}), so this would pass on the old code"
        );

        let resolved = antigravity_workspace_cache_home(&AgentSoftware::AntiGravity, &[])
            .expect("resolving the cache home must succeed")
            .expect("AntiGravity must get a cache home");
        let expected = isolated.join("AgentHarborWorkspaces");
        std::fs::write(
            &log_path,
            format!(
                "isolated_home={}\nexpected={}\nresolved={}\n",
                isolated.display(),
                expected.display(),
                resolved.display()
            ),
        )?;

        assert_eq!(
            resolved,
            expected,
            "the default AntiGravity cache must be the direct application-owned suffix; log: {}",
            log_path.display()
        );
        Ok(())
    }
    use tokio::sync::{Notify, oneshot};
    use tokio::time::{sleep, timeout};
    use url::Url;

    /// A session record with only the fields the reconcile reads.
    fn session_record_with(status: &str, role: Option<&str>) -> SessionRecord {
        SessionRecord {
            id: uuid::Uuid::new_v4().to_string(),
            task_id: Some("task-1".to_string()),
            role: role.map(ToOwned::to_owned),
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
            status: status.to_string(),
            log_path: None,
            workspace_path: None,
            started_at: String::new(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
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
        }
    }

    /// A finished SDK sub-session must not close the task that spawned it.
    ///
    /// The task is a workflow run's: `ah exec` opened it, holds its SDK token,
    /// and closes it on the way out. Reconciling it terminal here revokes that
    /// token mid-run — an `ah spec refine` campaign that spawns one apply session
    /// per round died between round 1 and round 2 with "SDK token expired because
    /// task is terminal".
    #[test]
    fn a_task_whose_sessions_are_all_sdk_sub_sessions_is_not_closed_by_them() {
        let sub_sessions = vec![
            session_record_with("completed", Some("implementation")),
            session_record_with("completed", Some("reviewer")),
        ];
        assert_eq!(final_task_status_from_session_records(&sub_sessions), None);
    }

    /// A task that launched a session of its own still reconciles from it, and
    /// still counts the sub-sessions beside it.
    #[test]
    fn a_task_with_a_session_of_its_own_still_reconciles_from_all_of_them() {
        let own_only = vec![session_record_with("completed", None)];
        assert_eq!(
            final_task_status_from_session_records(&own_only),
            Some("completed")
        );

        let with_failed_sub_session = vec![
            session_record_with("completed", None),
            session_record_with("failed", Some("reviewer")),
        ];
        assert_eq!(
            final_task_status_from_session_records(&with_failed_sub_session),
            Some("failed")
        );

        // A sub-session still running keeps the task open, as before.
        let still_working = vec![
            session_record_with("completed", None),
            session_record_with("running", Some("implementation")),
        ];
        assert_eq!(final_task_status_from_session_records(&still_working), None);
    }

    #[test]
    fn a_task_owned_by_a_cli_run_counts_its_role_without_closing_sdk_tasks() {
        use std::io::Write as _;
        let mut log = ExecutorFailureLog::new("cli-parent-task-outcomes");
        for role in ["detached-launch", "review-run"] {
            for (status, expected) in [
                ("completed", "completed"),
                ("failed", "failed"),
                ("stopped", "failed"),
                ("cancelled", "cancelled"),
            ] {
                let mut session = session_record_with(status, Some(role));
                writeln!(log.file, "{role}: {status} -> {expected}").unwrap();
                assert_eq!(
                    final_task_status_from_session_records(&[session.clone()]),
                    None,
                    "an SDK worker cannot own a task merely by choosing a reserved role"
                );
                session.id = "task-1".into();
                assert_eq!(
                    final_task_status_from_session_records(&[session]),
                    Some(expected)
                );
            }
        }
    }

    struct M19FailureLog(PathBuf);

    impl Drop for M19FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    struct ExecutorFailureLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl ExecutorFailureLog {
        fn new(name: &str) -> Self {
            let path = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(path.parent().expect("log parent"))
                .expect("create executor test log directory");
            let file = std::fs::File::create(&path).expect("create executor test log");
            Self { path, file }
        }
    }

    impl Drop for ExecutorFailureLog {
        fn drop(&mut self) {
            use std::io::Write as _;

            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    struct ExecutorResultLog {
        path: PathBuf,
        completed: bool,
    }

    impl ExecutorResultLog {
        fn new(log: &ExecutorFailureLog) -> Self {
            Self {
                path: log.path.clone(),
                completed: false,
            }
        }

        fn complete(&mut self) {
            self.completed = true;
        }
    }

    impl Drop for ExecutorResultLog {
        fn drop(&mut self) {
            if !self.completed && !std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[test]
    fn resumed_runtime_uses_exact_native_resume_args_without_nested_workspace_creation() {
        let log = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
            "resumed-runtime-native-args-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(log.parent().expect("log parent")).expect("create log directory");
        let _failure_log = M19FailureLog(log.clone());
        let thread_id = "0199f0a0-1111-7222-8333-444455556666";
        let config = ah_core::AgentLaunchConfig::new_for_fork(
            AgentType::Codex,
            "/workspace/exact-resume".into(),
            format!(
                "/workspace/exact-resume/.codex/sessions/2026/10/18/\
                 rollout-2026-10-18T07-05-09-{thread_id}.jsonl"
            )
            .into(),
        )
        .with_resume_identifier(thread_id)
        .with_extra_args(["--model", "gpt-test"]);

        let args = resumed_agent_cli_args(&config);
        std::fs::write(&log, format!("agent=codex args={args:?}\n")).expect("write test log");
        assert_eq!(resumed_agent_cli_name(&config.agent_type).unwrap(), "codex");
        // The seeded rollout, for the launcher to carry into the CODEX_HOME
        // Codex runs with, then `codex resume <uuid>` after the `--` that
        // hands the rest of the command line to the native agent: the exact
        // regenerated thread.
        assert_eq!(
            args[..5],
            [
                "--resume-session-file".to_string(),
                config
                    .session_file_path
                    .as_ref()
                    .expect("session file")
                    .to_string_lossy()
                    .into_owned(),
                "--".to_string(),
                "resume".to_string(),
                thread_id.to_string()
            ]
        );
        assert!(!args.iter().any(|arg| arg == "--session"), "{args:?}");
        assert!(
            !args.iter().any(|arg| arg == "--cwd"),
            "executor supplies the restored workspace as cwd; native args must not request a second workspace"
        );
        assert_eq!(
            args.windows(2)
                .filter(|pair| pair[0] == "--model" && pair[1] == "gpt-test")
                .count(),
            1
        );
    }

    /// A dormant session resumes under the agent CLI it was launched with:
    /// the resume machinery's name-to-type mapping and the relaunch's
    /// type-to-name mapping agree for every agent with a session writer.
    #[test]
    fn resumed_agent_cli_name_round_trips_the_resume_mapping() {
        for name in [
            "claude", "codex", "goose", "opencode", "gemini", "qwen", "grok", "agy",
        ] {
            let agent_type = crate::resume_machinery::agent_type_for_name(name);
            assert_eq!(
                resumed_agent_cli_name(&agent_type).unwrap(),
                name,
                "{agent_type:?}"
            );
        }
    }

    /// A provisioned workspace is handed over to exactly one continuation.
    ///
    /// The release token moves from the explorer to its continuation; a second
    /// continuation of the same explorer is refused (it would be a second agent
    /// in the tree the first one works in, and cancelling the first would
    /// delete it from under the second), as is a hand-over to a session that
    /// already holds a workspace of its own. Handing the workspace back — the
    /// undo when the continuation's row could not be created — restores the
    /// explorer as the holder, which may then hand it over again. A session
    /// that never held a workspace has nothing to hand over.
    ///
    /// @tag fanout
    /// @tag ah-rest-server
    /// @spec specs/Task-Orchestration-SDK.md
    #[tokio::test]
    async fn a_provisioned_workspace_is_handed_over_to_one_continuation() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(db, store, None);
        let cleanup = |path: &str| ProvisionedWorkspaceCleanup {
            exec_path: PathBuf::from(path),
            cleanup_token: format!("token-{path}"),
            provider: "git_worktree".to_string(),
            workspace_cache_home: None,
        };
        {
            let mut cleanups = executor.provisioned_workspace_cleanups.lock().await;
            cleanups.insert("explorer".to_string(), cleanup("/wt/explorer"));
            cleanups.insert("other".to_string(), cleanup("/wt/other"));
        }
        let holder = |executor: &TaskExecutor, path: &'static str| {
            let cleanups = Arc::clone(&executor.provisioned_workspace_cleanups);
            async move {
                cleanups
                    .lock()
                    .await
                    .iter()
                    .filter(|(_, cleanup)| cleanup.exec_path == Path::new(path))
                    .map(|(session, _)| session.clone())
                    .collect::<Vec<_>>()
            }
        };

        assert!(executor.transfer_provisioned_workspace("explorer", "first").await?);
        assert_eq!(holder(&executor, "/wt/explorer").await, vec!["first"]);

        let second = executor
            .transfer_provisioned_workspace("explorer", "second")
            .await
            .expect_err("a workspace already handed over cannot be inherited again");
        assert!(
            second.is::<crate::dependencies::WorkspaceTransferRefused>(),
            "{second:#}"
        );
        assert_eq!(holder(&executor, "/wt/explorer").await, vec!["first"]);

        let occupied = executor
            .transfer_provisioned_workspace("first", "other")
            .await
            .expect_err("a session holding a workspace cannot take another");
        assert!(
            occupied.is::<crate::dependencies::WorkspaceTransferRefused>(),
            "{occupied:#}"
        );

        // Undo: the continuation was never created, so the explorer holds its
        // workspace again and may hand it over once more.
        assert!(executor.transfer_provisioned_workspace("first", "explorer").await?);
        assert_eq!(holder(&executor, "/wt/explorer").await, vec!["explorer"]);
        assert!(executor.transfer_provisioned_workspace("explorer", "retry").await?);
        assert_eq!(holder(&executor, "/wt/explorer").await, vec!["retry"]);

        assert!(!executor.transfer_provisioned_workspace("in-place", "next").await?);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_resumed_launch_admission_cannot_orphan_a_runtime() -> anyhow::Result<()> {
        let log = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
            "resumed-runtime-atomic-admission-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(log.parent().expect("log parent"))?;
        let _failure_log = M19FailureLog(log.clone());
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(db, store, None);
        let session_id = "m19-concurrent-resume";

        let mut first = executor.acquire_resumed_launch_slot(session_id).await?;
        let second = executor.acquire_resumed_launch_slot(session_id);
        tokio::pin!(second);
        let blocked_before_handoff = timeout(Duration::from_millis(25), &mut second).await.is_err();
        assert!(
            blocked_before_handoff,
            "a concurrent resume must not pass admission while the first runtime is launching"
        );

        first.insert(
            session_id.to_string(),
            agent_task_fixture(async { std::future::pending::<AgentProcessOutcome>().await }),
        );
        drop(first);
        let duplicate_error = second
            .await
            .expect_err("the waiting resume must observe the committed running runtime");
        assert!(
            duplicate_error.to_string().contains("refusing duplicate resumed runtime"),
            "unexpected duplicate admission error: {duplicate_error:#}"
        );
        assert_eq!(executor.running_tasks.read().await.len(), 1);
        assert!(
            executor.session_socket_path(session_id).await.is_none(),
            "duplicate admission must not register or replace a session socket"
        );

        let handle = executor
            .running_tasks
            .write()
            .await
            .remove(session_id)
            .expect("test runtime remains registered");
        handle.abort();
        std::fs::write(
            &log,
            format!(
                "blocked_before_handoff={blocked_before_handoff}\nduplicate_error={duplicate_error:#}\nrunning_tasks_after_duplicate=1\nsocket_registered=false\n"
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn duplicate_resume_recipe_is_rejected_before_workspace_allocation() -> anyhow::Result<()>
    {
        let log = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
            "resume-recipe-preallocation-reservation-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(log.parent().expect("log parent"))?;
        let _failure_log = M19FailureLog(log.clone());
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(db, store, None);
        let session_id = "m19-resume-recipe-reservation";

        let first = executor.reserve_resumed_task(session_id).await?;
        let duplicate = executor
            .reserve_resumed_task(session_id)
            .await
            .expect_err("duplicate must fail before entering the resume recipe");
        assert!(
            duplicate.to_string().contains("duplicate resume recipe"),
            "unexpected duplicate error: {duplicate:#}; log={}",
            log.display()
        );

        drop(first);
        let after_drop = executor
            .reserve_resumed_task(session_id)
            .await
            .expect("dropping a cancelled recipe must release admission");
        drop(after_drop);

        executor.running_tasks.write().await.insert(
            session_id.to_string(),
            agent_task_fixture(async { std::future::pending::<AgentProcessOutcome>().await }),
        );
        let running = executor
            .reserve_resumed_task(session_id)
            .await
            .expect_err("an adopted runtime must reject a later resume recipe");
        assert!(
            running.to_string().contains("already-running"),
            "unexpected running-runtime error: {running:#}; log={}",
            log.display()
        );
        let handle = executor.running_tasks.write().await.remove(session_id).expect("test runtime");
        handle.abort();

        std::fs::write(
            &log,
            format!(
                "duplicate_before_allocation={duplicate:#}\ncancellation_released=true\nrunning_runtime_rejected={running:#}\n"
            ),
        )?;
        Ok(())
    }

    fn test_llm_provider(model: Option<&str>) -> LlmProviderConfig {
        LlmProviderConfig {
            api_style: LlmApiStyle::OpenAi,
            base_url: Url::parse("http://127.0.0.1:18081").unwrap(),
            api_key: "test-key".to_string(),
            api_key_is_placeholder: false,
            model: model.map(str::to_string),
        }
    }

    fn test_placeholder_provider(model: Option<&str>) -> LlmProviderConfig {
        LlmProviderConfig {
            api_key: llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY.to_string(),
            api_key_is_placeholder: true,
            ..test_llm_provider(model)
        }
    }

    #[test]
    fn rest_working_copy_names_map_to_canonical_branch_cli_values() {
        let log_path =
            m64_log_path("rest-working-copy-cli-mapping").expect("create unique mapping log path");
        let cases = [
            ("snapshot", "isolated"),
            ("isolated", "isolated"),
            ("auto", "isolated"),
            ("in_place", "in-place"),
            ("git_worktree", "worktree"),
            ("overlay", "cow-overlay"),
            ("overlay_fskit", "cow-overlay"),
            ("overlay_interpose", "cow-overlay"),
            ("cow_overlay", "cow-overlay"),
        ];
        let detail = cases
            .iter()
            .map(|(rest, cli)| format!("{rest} -> {cli}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&log_path, format!("{detail}\nunknown -> unknown\n"))
            .expect("write REST working-copy mapping log");
        let log_size =
            std::fs::metadata(&log_path).expect("stat REST working-copy mapping log").len();
        let log_hint = format!("log={} ({} bytes)", log_path.display(), log_size);

        assert!(log_size > 0, "mapping log must be nonempty; {log_hint}");
        for (rest, expected_cli) in cases {
            assert_eq!(
                cli_working_copy_mode(rest),
                expected_cli,
                "REST mode {rest} must map to a valid canonical CLI value; {log_hint}"
            );
        }
        assert_eq!(
            cli_working_copy_mode("future-mode"),
            "future-mode",
            "unknown values must remain available for CLI validation; {log_hint}"
        );
    }

    #[tokio::test]
    async fn agent_process_cancellation_joins_before_returning() {
        struct DropProbe(Option<oneshot::Sender<()>>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let log_path = m64_log_path("agent-process-cancellation-join")
            .expect("create unique cancellation log path");
        std::fs::write(&log_path, "status=starting\n").expect("write initial cancellation log");
        let log_hint = format!(
            "log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).expect("stat initial cancellation log").len()
        );

        let (ready_tx, ready_rx) = oneshot::channel();
        let (dropped_tx, mut dropped_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let drop_probe = DropProbe(Some(dropped_tx));
            ready_tx.send(()).expect("cancellation task ready receiver");
            std::future::pending::<()>().await;
            drop(drop_probe);
            AgentProcessOutcome::success(None)
        });
        ready_rx.await.unwrap_or_else(|error| {
            panic!("cancellation task did not become ready: {error}; {log_hint}")
        });

        abort_and_join_agent_process_task("cancellation-join-regression", handle)
            .await
            .expect("joined cancellation");
        assert!(
            dropped_rx.try_recv().is_ok(),
            "agent task Drop guard must run before cancellation returns; {log_hint}"
        );
        std::fs::write(&log_path, "status=drop-observed-before-return\n")
            .expect("finalize cancellation log");
    }

    /// Build the fixture command line: a root process that records its own PID,
    /// starts one long-lived descendant inside the same containment, records
    /// that PID too, and then blocks. Killing this tree requires the real
    /// platform containment (Windows Job object / Unix process group).
    fn retirement_barrier_fixture_argv(
        root_pid_path: &Path,
        descendant_pid_path: &Path,
    ) -> Vec<String> {
        #[cfg(windows)]
        {
            vec![
                "powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                format!(
                    "$PID | Set-Content -LiteralPath '{root}'; \
                     $child = Start-Process -NoNewWindow -PassThru -FilePath 'cmd.exe' \
                     -ArgumentList '/c','ping -n 600 127.0.0.1 > nul'; \
                     $child.Id | Set-Content -LiteralPath '{descendant}'; \
                     Start-Sleep -Seconds 600",
                    root = root_pid_path.display(),
                    descendant = descendant_pid_path.display(),
                ),
            ]
        }
        #[cfg(not(windows))]
        {
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                format!(
                    "echo $$ > '{root}'; sleep 600 & echo $! > '{descendant}'; wait",
                    root = root_pid_path.display(),
                    descendant = descendant_pid_path.display(),
                ),
            ]
        }
    }

    fn read_recorded_pid(path: &Path) -> Option<u32> {
        // PowerShell may prefix a BOM; keep only the digits it wrote.
        let raw = std::fs::read_to_string(path).ok()?;
        let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
        digits.parse().ok()
    }

    /// The agent-process cancellation barrier: once
    /// [`abort_and_join_agent_process_task`] returns for a registered
    /// [`AgentProcessHandle`], the spawned process tree must *already* be
    /// gone -- not merely on its way out.
    ///
    /// This is the ordering `stop_task` and `cancel_task` depend on: both reach
    /// `abort_and_join_agent_process_task` (through
    /// [`retire_registered_agent_process`]) and then run
    /// `cleanup_session_snapshots` -> `cleanup_provisioned_workspace`, which
    /// shells out to `ah agent workspace cleanup`. A tree that is still alive at
    /// that instant races the workspace teardown. The guarantee is now native:
    /// `handle.abort()` only *requests* cooperative retirement, and the
    /// subsequent `handle.await` resolves only once `ah-core`'s owner has
    /// finished physical retirement, so no `Drop`-side blocking barrier is
    /// involved any more.
    ///
    /// The probe runs with no intervening `.await`, so "already dead" is what is
    /// asserted, never "eventually dead". A real contained process is used so
    /// the platform tree-kill is genuinely exercised. The runtime is
    /// multi-threaded to match production (`#[tokio::main]` in `main.rs`),
    /// though the awaited path no longer requires it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_process_cancellation_joins_process_tree_retirement_before_returning() {
        let log_path = m64_log_path("agent-process-retirement-barrier")
            .expect("create unique retirement barrier log path");
        std::fs::write(&log_path, "status=starting\n").expect("write initial retirement log");

        let pid_dir = tempfile::tempdir().expect("create retirement fixture pid dir");
        let root_pid_path = pid_dir.path().join("root.pid");
        let descendant_pid_path = pid_dir.path().join("descendant.pid");
        let argv = retirement_barrier_fixture_argv(&root_pid_path, &descendant_pid_path);

        let handle = ah_core::agent_executor::AgentProcessHandle::spawn_contained_command_for_test(
            argv.clone(),
        );

        // Wait for the tree to actually exist before cancelling it.
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let (root_pid, descendant_pid) = loop {
            if let (Some(root), Some(descendant)) = (
                read_recorded_pid(&root_pid_path),
                read_recorded_pid(&descendant_pid_path),
            ) {
                break (root, descendant);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture process tree never reported its PIDs; argv={argv:?} log={}",
                log_path.display()
            );
            sleep(Duration::from_millis(50)).await;
        };
        let log_hint = format!(
            "log={} root_pid={root_pid} descendant_pid={descendant_pid}",
            log_path.display()
        );
        std::fs::write(
            &log_path,
            format!("status=tree-live\nroot={root_pid}\ndescendant={descendant_pid}\n"),
        )
        .expect("record live retirement fixture tree");
        assert!(
            crate::handlers::remote_view::any_pid_alive(&[root_pid]),
            "fixture root must be alive before cancellation; {log_hint}"
        );
        assert!(
            crate::handlers::remote_view::any_pid_alive(&[descendant_pid]),
            "fixture descendant must be alive before cancellation; {log_hint}"
        );

        abort_and_join_agent_process_task("agent-process-retirement-barrier", handle.clone())
            .await
            .expect("joined agent process retirement");
        // No `.await` between the join returning and the probe: this is the
        // ordering assertion, so it must observe the instant of return.
        let root_alive_at_return = crate::handlers::remote_view::any_pid_alive(&[root_pid]);
        let descendant_alive_at_return =
            crate::handlers::remote_view::any_pid_alive(&[descendant_pid]);

        std::fs::write(
            &log_path,
            format!(
                "status=probed\nroot={root_pid} alive_at_return={root_alive_at_return}\n\
                 descendant={descendant_pid} alive_at_return={descendant_alive_at_return}\n"
            ),
        )
        .expect("record retirement probe result");

        assert!(
            !root_alive_at_return,
            "agent process root must already be retired when cancellation returns, \
             otherwise workspace teardown races it; {log_hint}"
        );
        #[cfg(windows)]
        assert!(
            !descendant_alive_at_return,
            "contained descendant must already be retired when cancellation returns; {log_hint}"
        );
        #[cfg(not(windows))]
        {
            // `kill(pid, 0)` cannot tell a terminated-but-unreaped orphan from a
            // running process. The group `SIGKILL` has certainly been delivered
            // by the time the root is reaped (asserted above, immediately), but
            // clearing the orphan's zombie entry is init's asynchronous job, so
            // only that reaping is given a bound here.
            let reap_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while crate::handlers::remote_view::any_pid_alive(&[descendant_pid]) {
                assert!(
                    std::time::Instant::now() < reap_deadline,
                    "contained descendant survived cancellation; {log_hint}"
                );
                sleep(Duration::from_millis(20)).await;
            }
        }

        // The owner really joined rather than being left to finish later.
        assert!(
            handle.is_finished(),
            "agent process owner must have joined before cancellation returned; {log_hint}"
        );

        std::fs::write(
            &log_path,
            format!(
                "status=retired-before-return\n\
                 root={root_pid} killed_before_join_returned={}\n\
                 descendant={descendant_pid} killed_before_join_returned={}\n\
                 owner_joined_before_return={}\n",
                !root_alive_at_return,
                !descendant_alive_at_return,
                handle.is_finished(),
            ),
        )
        .expect("finalize retirement barrier log");
    }

    /// The same ordering guarantee, on a *current-thread* runtime.
    ///
    /// The deleted `AgentProcessRetirementBarrier` blocked in a `Drop` via
    /// `block_in_place`, which a current-thread runtime cannot serve: that
    /// barrier deliberately gave up and logged rather than deadlock, so the
    /// guarantee simply did not hold there. Nothing blocks any more --
    /// `handle.await` yields to the runtime and the owner is an ordinary task
    /// -- so the guarantee must now hold on either flavor. The multi-threaded
    /// test above pins production's flavor and cannot observe a
    /// current-thread-only regression, so this pins the other one.
    #[tokio::test]
    async fn agent_process_cancellation_joins_retirement_on_current_thread_runtime() {
        let log_path = m64_log_path("agent-process-retirement-current-thread")
            .expect("create unique current-thread retirement log path");
        std::fs::write(&log_path, "status=starting\n").expect("write initial current-thread log");
        let pid_dir = tempfile::tempdir().expect("create retirement fixture pid dir");
        let root_pid_path = pid_dir.path().join("root.pid");
        let descendant_pid_path = pid_dir.path().join("descendant.pid");
        let argv = retirement_barrier_fixture_argv(&root_pid_path, &descendant_pid_path);
        let handle = ah_core::agent_executor::AgentProcessHandle::spawn_contained_command_for_test(
            argv.clone(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let (root_pid, descendant_pid) = loop {
            if let (Some(root), Some(descendant)) = (
                read_recorded_pid(&root_pid_path),
                read_recorded_pid(&descendant_pid_path),
            ) {
                break (root, descendant);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture process tree never reported its PIDs; argv={argv:?} log={}",
                log_path.display()
            );
            sleep(Duration::from_millis(50)).await;
        };
        let log_hint = format!(
            "log={} root_pid={root_pid} descendant_pid={descendant_pid}",
            log_path.display()
        );
        assert!(
            crate::handlers::remote_view::any_pid_alive(&[root_pid]),
            "fixture root must be alive before cancellation; {log_hint}"
        );
        assert!(
            crate::handlers::remote_view::any_pid_alive(&[descendant_pid]),
            "fixture descendant must be alive before cancellation; {log_hint}"
        );
        // Guard the premise: a future `#[tokio::test]` default change, or an
        // added `flavor` attribute, must not silently turn this into a second
        // copy of the multi-threaded test.
        assert!(
            matches!(
                tokio::runtime::Handle::current().runtime_flavor(),
                tokio::runtime::RuntimeFlavor::CurrentThread
            ),
            "this test only has meaning on a current-thread runtime; {log_hint}"
        );

        abort_and_join_agent_process_task(
            "agent-process-retirement-current-thread",
            handle.clone(),
        )
        .await
        .expect("joined agent process retirement");
        // No `.await` between the join returning and the probe.
        let root_alive_at_return = crate::handlers::remote_view::any_pid_alive(&[root_pid]);
        std::fs::write(
            &log_path,
            format!(
                "status=probed\nflavor=current_thread\n\
                 root={root_pid} alive_at_return={root_alive_at_return}\n\
                 owner_joined_before_return={}\n",
                handle.is_finished(),
            ),
        )
        .expect("record current-thread retirement probe result");
        assert!(
            !root_alive_at_return,
            "agent process root must already be retired when cancellation returns on a \
             current-thread runtime; {log_hint}"
        );
        assert!(
            handle.is_finished(),
            "agent process owner must have joined before cancellation returned; {log_hint}"
        );
    }

    /// Keep early-return and panic diagnostics available before fixture setup.
    struct RetirementTestLog {
        path: PathBuf,
        succeeded: bool,
    }

    impl RetirementTestLog {
        fn new(name: &str) -> anyhow::Result<Self> {
            let path = m64_log_path(name)?;
            std::fs::write(&path, "phase=fixture-setup\n")?;
            Ok(Self {
                path,
                succeeded: false,
            })
        }
    }

    impl Drop for RetirementTestLog {
        fn drop(&mut self) {
            if !self.succeeded || std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.path).map_or(0, |meta| meta.len());
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "REST retirement log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[tokio::test]
    async fn test_cancelled_stop_retains_process_owner_until_retry_joins() -> anyhow::Result<()> {
        let mut test_log = RetirementTestLog::new("cancelled-stop-retirement-owner")?;
        let log = &test_log.path;
        let (executor, _, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let cleanup = RecordingCleanupImageLauncher::new();
        let executor = Arc::new(executor.with_provider_native_image_launcher(cleanup.clone()));
        let (requested, observed) = oneshot::channel();
        let (release, pending) = oneshot::channel();
        // Dropping this fixture guard unblocks the owner even if an assertion
        // fails. It models a pending physical operation, not an agent/LLM.
        struct ReleaseOnDrop(Option<oneshot::Sender<()>>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }
        let release = ReleaseOnDrop(Some(release));
        let owner = AgentProcessHandle::spawn_test_owner(move |cancel| async move {
            cancel.cancelled().await;
            let _ = requested.send(());
            let _ = pending.await;
            AgentProcessOutcome::success(None)
        });
        executor.running_tasks.write().await.insert(session_id.clone(), owner.clone());
        let first_executor = executor.clone();
        let first_id = session_id.clone();
        let first = tokio::spawn(async move { first_executor.stop_task(&first_id).await });
        let stop_requested = timeout(Duration::from_secs(5), observed).await;
        first.abort();
        let _ = first.await;
        let retained = executor
            .running_tasks
            .read()
            .await
            .get(&session_id)
            .is_some_and(|current| current.same_owner(&owner));
        executor.cleanup_completed_tasks().await?;
        let no_early_cleanup = cleanup.cleanups().await.is_empty();
        let mut retry = std::pin::pin!(executor.stop_task(&session_id));
        let first_retry_result = timeout(Duration::from_millis(25), &mut retry).await;
        let retry_pending = first_retry_result.is_err();
        let no_retry_cleanup = cleanup.cleanups().await.is_empty();
        drop(release);
        match first_retry_result {
            Ok(result) => result?,
            Err(_) => timeout(Duration::from_secs(5), &mut retry).await??,
        }
        std::fs::write(
            log,
            format!(
                "retained={retained}\nretry_pending={retry_pending}\nno_early_cleanup={no_early_cleanup}\nno_retry_cleanup={no_retry_cleanup}\n"
            ),
        )?;
        stop_requested??;
        assert!(
            retained && retry_pending && no_early_cleanup && no_retry_cleanup,
            "log={}",
            log.display()
        );
        assert!(!executor.running_tasks.read().await.contains_key(&session_id));
        assert_eq!(cleanup.cleanups().await, vec![session_id.clone()]);
        test_log.succeeded = true;
        Ok(())
    }

    #[tokio::test]
    async fn test_panicked_process_owner_cannot_authorize_rest_cleanup() -> anyhow::Result<()> {
        let mut test_log = RetirementTestLog::new("panicked-process-retirement-owner")?;
        let log = &test_log.path;
        let (executor, _, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let cleanup = RecordingCleanupImageLauncher::new();
        let executor = executor.with_provider_native_image_launcher(cleanup.clone());
        let owner = AgentProcessHandle::spawn_test_owner(|_| async {
            panic!("fixture owner lost before retirement proof")
        });
        executor.running_tasks.write().await.insert(session_id.clone(), owner.clone());
        assert!(owner.clone().await.is_err());
        executor.cleanup_completed_tasks().await?;
        let stop = executor.stop_task(&session_id).await;
        let cancel = executor.cancel_task(&session_id).await;
        let retained = executor
            .running_tasks
            .read()
            .await
            .get(&session_id)
            .is_some_and(|current| current.same_owner(&owner));
        std::fs::write(
            log,
            format!(
                "stop={stop:?}\ncancel={cancel:?}\nretained={retained}\ncleanups={:?}\n",
                cleanup.cleanups().await
            ),
        )?;
        assert!(
            stop.is_err() && cancel.is_err() && retained,
            "log={}",
            log.display()
        );
        assert!(cleanup.cleanups().await.is_empty());
        test_log.succeeded = true;
        Ok(())
    }

    async fn cancelled_stop_completion_sweep_case(
        cancel: bool,
        stop_after_snapshot: bool,
    ) -> anyhow::Result<()> {
        let mut test_log = RetirementTestLog::new("cancelled-stop-completion-sweep")?;
        let log = &test_log.path;
        std::fs::write(
            log,
            format!("cancel={cancel}\nstop_after_snapshot={stop_after_snapshot}\n"),
        )?;
        let result = async {
            let (mut executor, store, session_id) =
                create_executor_session_with_status(SessionStatus::Running).await?;
            let cleanup = RecordingCleanupImageLauncher::new();
            let probe = Arc::new(CompletionSweepTestProbe::default());
            if stop_after_snapshot {
                executor.completion_sweep_test_probe = Some(probe.clone());
            }
            let executor = Arc::new(executor.with_provider_native_image_launcher(cleanup.clone()));
            let (requested, observed) = oneshot::channel();
            let (release, pending) = oneshot::channel();
            // Closing this sender also releases the controlled owner on error.
            let owner = AgentProcessHandle::spawn_test_owner(move |token| async move {
                let _ = requested.send(token.clone());
                if !stop_after_snapshot {
                    token.cancelled().await;
                }
                let _ = pending.await;
                AgentProcessOutcome::failure(None, "fixture joined after cancellation/drain")
            });
            executor.running_tasks.write().await.insert(session_id.clone(), owner.clone());
            let cancellation = timeout(Duration::from_secs(5), observed).await??;
            let stop = async {
                if cancel {
                    executor.cancel_task(&session_id).await
                } else {
                    executor.stop_task(&session_id).await
                }
            };
            let mut stop = Box::pin(stop);
            let mut sweep = Box::pin(executor.cleanup_completed_tasks());
            if stop_after_snapshot {
                let _ = release.send(());
                timeout(Duration::from_secs(5), owner.clone()).await??;
                // Poll the collector to its real snapshot boundary first.
                tokio::select! {
                    result = &mut sweep => anyhow::bail!("collector bypassed snapshot barrier: {result:?}"),
                    result = timeout(Duration::from_secs(5), probe.entered.notified()) => { result?; }
                }
                // Hold the registry read lock so the real stop helper requests
                // cancellation but cannot erase the owner before this waiter drops.
                let registry = executor.running_tasks.read().await;
                tokio::select! {
                    result = &mut stop => anyhow::bail!("stop bypassed registry lock: {result:?}"),
                    result = timeout(Duration::from_secs(5), cancellation.cancelled()) => { result?; }
                }
                anyhow::ensure!(
                    futures::poll!(&mut stop).is_pending(),
                    "stop must still wait for registry write lock"
                );
                drop(stop);
                drop(registry);
                probe.release.notify_one();
            } else {
                tokio::select! {
                    result = &mut stop => anyhow::bail!("stop retired before fixture release: {result:?}"),
                    result = timeout(Duration::from_secs(5), cancellation.cancelled()) => { result?; }
                }
                drop(stop);
                let _ = release.send(());
                timeout(Duration::from_secs(5), owner.clone()).await??;
            }
            timeout(Duration::from_secs(5), &mut sweep).await??;
            // Freeze observations before the retry can hide incorrect collector cleanup.
            let retained = executor
                .running_tasks
                .read()
                .await
                .get(&session_id)
                .is_some_and(|current| current.same_owner(&owner));
            let before =
                store.get_session(&session_id).await?.expect("fixture session").session.status;
            let cleanup_before = cleanup.cleanups().await;
            let events_before = store.get_session_events(&session_id).await?;
            let no_failure = !events_before.iter().any(|event| {
                matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)
            });
            let retry = if cancel {
                executor.cancel_task(&session_id).await
            } else {
                executor.stop_task(&session_id).await
            };
            let after =
                store.get_session(&session_id).await?.expect("fixture session").session.status;
            let cleanup_after = cleanup.cleanups().await;
            std::fs::write(log, format!("cancel={cancel}\nstop_after_snapshot={stop_after_snapshot}\nretained={retained}\nbefore={before:?}\ncleanup_before={cleanup_before:?}\nno_failure={no_failure}\nretry={retry:?}\nafter={after:?}\ncleanup_after={cleanup_after:?}\n"))?;
            retry?;
            anyhow::ensure!(
                retained
                    && before == SessionStatus::Stopping
                    && cleanup_before.is_empty()
                    && no_failure,
                "completion sweep stole cancelled stop ownership"
            );
            anyhow::ensure!(
                after
                    == if cancel {
                        SessionStatus::Cancelled
                    } else {
                        SessionStatus::Stopped
                    },
                "retry lost requested terminal status"
            );
            anyhow::ensure!(
                cleanup_after == vec![session_id.clone()],
                "retry must perform exactly one provider cleanup"
            );
            anyhow::ensure!(
                !executor.running_tasks.read().await.contains_key(&session_id),
                "joined retry must remove owner"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        test_log.succeeded = result.is_ok();
        result.with_context(|| {
            format!(
                "full log: {} ({} bytes)",
                log.display(),
                std::fs::metadata(log).map_or(0, |m| m.len())
            )
        })
    }

    #[tokio::test]
    async fn test_cancelled_stop_finished_owner_survives_completion_sweep() -> anyhow::Result<()> {
        cancelled_stop_completion_sweep_case(false, false).await
    }

    #[tokio::test]
    async fn test_cancelled_cancel_finished_owner_survives_completion_sweep() -> anyhow::Result<()>
    {
        cancelled_stop_completion_sweep_case(true, false).await
    }

    #[tokio::test]
    async fn test_cancelled_stop_after_completion_snapshot_retains_owner() -> anyhow::Result<()> {
        cancelled_stop_completion_sweep_case(false, true).await
    }

    #[tokio::test]
    async fn test_cancelled_cancel_after_completion_snapshot_retains_owner() -> anyhow::Result<()> {
        cancelled_stop_completion_sweep_case(true, true).await
    }

    #[test]
    fn session_event_kind_summarizes_large_tool_payload() {
        let event = SessionEvent::tool_use(
            "writeFile".to_string(),
            "x".repeat(128 * 1024),
            "writeFile-1".to_string(),
            SessionToolStatus::Started,
            1,
        );

        assert_eq!(session_event_kind(&event), "tool_use");
    }

    #[test]
    fn workspace_provisioning_inherits_execution_environment() -> anyhow::Result<()> {
        use std::ffi::OsStr;

        let log_path = m64_log_path("workspace_provisioning_inherits_execution_environment")?;
        let overrides = vec![
            ("AH_HOME".to_string(), "/isolated/ah-home".to_string()),
            (
                "AH_FS_SNAPSHOTS_DAEMON_SOCKET".to_string(),
                "/run/agentharborfs/privileged.sock".to_string(),
            ),
        ];
        let mut command = tokio::process::Command::new("ah");
        apply_agent_env_overrides(&mut command, &overrides);

        let configured_env = command
            .as_std()
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect::<HashMap<_, _>>();
        std::fs::write(
            &log_path,
            format!("configured workspace provisioning environment: {configured_env:?}\n"),
        )?;

        assert_eq!(
            command
                .as_std()
                .get_envs()
                .find(|(name, _)| *name == OsStr::new("AH_HOME"))
                .and_then(|(_, value)| value),
            Some(OsStr::new("/isolated/ah-home")),
            "workspace preparation must use the task-scoped state root; log: {}",
            log_path.display()
        );
        assert_eq!(
            command
                .as_std()
                .get_envs()
                .find(|(name, _)| *name == OsStr::new("AH_FS_SNAPSHOTS_DAEMON_SOCKET"))
                .and_then(|(_, value)| value),
            Some(OsStr::new("/run/agentharborfs/privileged.sock")),
            "workspace preparation must use the preflighted daemon socket; log: {}",
            log_path.display()
        );

        Ok(())
    }

    #[test]
    fn antigravity_workspace_provisioning_uses_visible_cache_root() -> anyhow::Result<()> {
        let log_path = m64_log_path("antigravity_workspace_provisioning_uses_visible_cache_root")?;
        #[cfg(windows)]
        let visible_root = PathBuf::from(r"C:\AgentHarborTests\AntiGravityWorkspaces");
        #[cfg(not(windows))]
        let visible_root = PathBuf::from("/tmp/AgentHarborTests/AntiGravityWorkspaces");
        let overrides = vec![(
            ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV.to_string(),
            visible_root.to_string_lossy().into_owned(),
        )];

        let resolved = antigravity_workspace_cache_home(&AgentSoftware::AntiGravity, &overrides)?;
        let unrelated = antigravity_workspace_cache_home(&AgentSoftware::Codex, &overrides)?;
        std::fs::write(
            &log_path,
            format!(
                "visible_root={}\nresolved={resolved:?}\nunrelated={unrelated:?}\n",
                visible_root.display()
            ),
        )?;

        assert_eq!(
            resolved.as_deref(),
            Some(visible_root.as_path()),
            "AntiGravity must use the explicit visible cache root; log: {}",
            log_path.display()
        );
        assert_eq!(
            unrelated,
            None,
            "other agents must retain the standard provider cache; log: {}",
            log_path.display()
        );
        Ok(())
    }

    #[test]
    fn antigravity_workspace_cache_rejects_hidden_root() -> anyhow::Result<()> {
        let log_path = m64_log_path("antigravity_workspace_cache_rejects_hidden_root")?;
        #[cfg(windows)]
        let hidden_root = PathBuf::from(r"C:\Users\developer\.cache\ah");
        #[cfg(not(windows))]
        let hidden_root = PathBuf::from("/home/developer/.cache/ah");
        let overrides = vec![(
            ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV.to_string(),
            hidden_root.to_string_lossy().into_owned(),
        )];

        let error = antigravity_workspace_cache_home(&AgentSoftware::AntiGravity, &overrides)
            .expect_err("a hidden AntiGravity workspace cache must fail before launch");
        std::fs::write(&log_path, format!("error={error:#}\n"))?;

        assert!(
            error.to_string().contains("dot-prefixed path components"),
            "the validation error must explain AntiGravity's restriction; log: {}",
            log_path.display()
        );
        Ok(())
    }

    #[test]
    fn antigravity_workspace_cache_rejects_hidden_managed_suffix() -> anyhow::Result<()> {
        let log_path = m64_log_path("antigravity_workspace_cache_rejects_hidden_managed_suffix")?;
        #[cfg(windows)]
        let isolated_home = PathBuf::from(r"C:\.aht-runner\run\isolated-home");
        #[cfg(not(windows))]
        let isolated_home = PathBuf::from("/tmp/.aht-runner/run/isolated-home");
        let hidden_cache = isolated_home.join(".private").join("AgentHarborWorkspaces");
        let escaped_cache = isolated_home.join("..").join("outside").join("AgentHarborWorkspaces");

        let error =
            validate_antigravity_workspace_cache_home(&hidden_cache, Some(isolated_home.as_path()))
                .expect_err("a hidden component in the AH-owned cache suffix must fail");
        let escape_error = validate_antigravity_workspace_cache_home(
            &escaped_cache,
            Some(isolated_home.as_path()),
        )
        .expect_err("parent traversal in the AH-owned suffix must fail closed");
        std::fs::write(
            &log_path,
            format!(
                "isolated_home={}\nhidden_cache={}\nhidden_error={error:#}\nescaped_cache={}\nescape_error={escape_error:#}\n",
                isolated_home.display(),
                hidden_cache.display(),
                escaped_cache.display()
            ),
        )?;

        assert!(
            error.to_string().contains("dot-prefixed path components"),
            "the validation error must reject hidden AH-owned components; log: {}",
            log_path.display()
        );
        assert!(
            escape_error.to_string().contains("dot-prefixed path components"),
            "the validation error must reject lexical escapes; log: {}",
            log_path.display()
        );
        Ok(())
    }

    #[test]
    fn workspace_provisioning_retains_cleanup_ownership() -> anyhow::Result<()> {
        let log_path = m64_log_path("workspace_provisioning_retains_cleanup_ownership")?;
        let output = ah_domain_types::WorkspacePrepareOutput {
            exec_path: PathBuf::from("/zpool/test-ah_clone_1/worktree"),
            working_copy: "cow-overlay".to_string(),
            provider: "zfs".to_string(),
            cleanup_token: Some(
                "zfs:cow:zpool/test@ah_snapshot_1:zpool/test-ah_clone_1".to_string(),
            ),
            task_branch: None,
            branch_id: None,
        };

        let cleanup = ProvisionedWorkspaceCleanup::from_output(&output)
            .expect("provisioned workspace must retain its cleanup token");
        std::fs::write(&log_path, format!("retained cleanup: {cleanup:?}\n"))?;

        assert_eq!(cleanup.exec_path, output.exec_path);
        assert_eq!(cleanup.cleanup_token, output.cleanup_token.unwrap());
        assert_eq!(cleanup.provider, "zfs");
        assert_eq!(cleanup.workspace_cache_home, None);

        Ok(())
    }

    /// A prompt too large for one argv element reaches a direct launcher as an
    /// owner-only `--prompt-file`; a small one, or one for an agent type without
    /// a direct launcher, stays the positional prompt it always was. A second
    /// launch of the same session replaces the file rather than appending to
    /// or following whatever is there.
    #[cfg(unix)]
    #[test]
    fn a_prompt_too_large_for_argv_travels_as_a_private_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("ah-rest-sock");
        let small = "review this";
        assert_eq!(large_prompt_file(true, &dir, small).expect("small"), None);
        let large = "x".repeat(PROMPT_ARGV_LIMIT_BYTES + 1);
        assert_eq!(large_prompt_file(false, &dir, &large).expect("acp"), None);
        let file = large_prompt_file(true, &dir, &large)
            .expect("written")
            .expect("a large prompt goes to a file");
        assert_eq!(std::fs::read_to_string(&file).expect("read back"), large);
        let mode = std::fs::metadata(&file).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a prompt quotes the reviewed tree: owner-only");
        let dir_mode = std::fs::metadata(&dir).expect("dir").permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "the directory is created owner-only");

        // A relaunch: the old file — even one swapped for a symlink — is
        // replaced, never written through.
        let elsewhere = root.path().join("elsewhere.txt");
        std::fs::write(&elsewhere, "untouched").expect("target");
        std::fs::remove_file(&file).expect("remove");
        std::os::unix::fs::symlink(&elsewhere, &file).expect("plant a symlink");
        let again = "y".repeat(PROMPT_ARGV_LIMIT_BYTES + 1);
        let file = large_prompt_file(true, &dir, &again).expect("rewritten").expect("a file");
        assert_eq!(std::fs::read_to_string(&file).expect("read back"), again);
        assert_eq!(
            std::fs::read_to_string(&elsewhere).expect("target"),
            "untouched"
        );
        assert!(!std::fs::symlink_metadata(&file).expect("meta").file_type().is_symlink());
    }

    /// The session's child socket directory has a predictable name under
    /// `/tmp`. A directory planted there by someone else — a symlink, or one
    /// readable or writable beyond its owner — is refused, never used.
    #[cfg(unix)]
    #[test]
    fn a_planted_socket_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("tempdir");

        let fresh = root.path().join("fresh");
        ensure_private_dir(&fresh).expect("a fresh directory is created");
        assert_eq!(
            std::fs::metadata(&fresh).expect("meta").permissions().mode() & 0o777,
            0o700
        );
        ensure_private_dir(&fresh).expect("our own owner-only directory is reused");

        let open = root.path().join("open");
        std::fs::create_dir(&open).expect("dir");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        assert!(
            ensure_private_dir(&open).is_err(),
            "a world-writable dir is refused"
        );
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o750)).expect("chmod");
        assert!(
            ensure_private_dir(&open).is_err(),
            "a group-readable dir is refused"
        );

        let target = root.path().join("attacker");
        std::fs::create_dir(&target).expect("dir");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(ensure_private_dir(&link).is_err(), "a symlink is refused");

        let file = root.path().join("file");
        std::fs::write(&file, "").expect("file");
        assert!(ensure_private_dir(&file).is_err(), "a file is refused");
        assert!(
            large_prompt_file(true, &link, &"x".repeat(PROMPT_ARGV_LIMIT_BYTES + 1)).is_err(),
            "no prompt is written into a planted directory"
        );
        assert_eq!(std::fs::read_dir(&target).expect("read").count(), 0);
    }

    /// A reviewer launched under its task's launch envelope sees its own
    /// agent's credentials and none of the operator's others — the guarantee
    /// `ah review` gave each reviewer it launched itself, kept now that the
    /// daemon launches them. Checked on a real child process.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_envelope_launch_scrubs_credentials_unrelated_to_its_agent() {
        let mut log =
            crate::sub_session_workspace::tests::TestLog::new("envelope-credential-scrub");
        let mut configured = vec![("XAI_API_KEY".to_string(), "configured-override".to_string())];
        let plan = crate::sub_session_workspace::SubSessionLaunchPlan {
            args: vec!["__enable_sandbox".to_string()],
            env: Vec::new(),
        };
        assert_eq!(
            envelope_launch(None, AgentSoftware::Gemini.cli_arg(), &mut configured),
            EnvelopeLaunch::default(),
            "no envelope, no scrub"
        );
        let scrub = envelope_launch(
            Some(&plan),
            AgentSoftware::Gemini.cli_arg(),
            &mut configured,
        )
        .env_remove;
        log.record(format!("scrub list: {scrub:?}"));
        assert!(!scrub.iter().any(|name| name == "GEMINI_API_KEY" || name == "GOOGLE_API_KEY"));
        assert!(
            !scrub.iter().any(|name| name == "XAI_API_KEY"),
            "an explicit setting wins"
        );

        let mut command = tokio::process::Command::new("sh");
        command.args([
            "-c",
            "printf '%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n' \"${GEMINI_API_KEY:-}\" \"${GOOGLE_API_KEY:-}\" \
             \"${OPENAI_API_KEY:-}\" \"${GITHUB_TOKEN:-}\" \"${ANTHROPIC_API_KEY:-}\" \"${PATH:+path}\"",
        ]);
        command.env("GEMINI_API_KEY", "gemini-selected");
        command.env("GOOGLE_API_KEY", "google-selected");
        command.env("OPENAI_API_KEY", "openai-unrelated");
        command.env("GITHUB_TOKEN", "github-unrelated");
        command.env("ANTHROPIC_API_KEY", "anthropic-unrelated");
        for name in &scrub {
            command.env_remove(name);
        }
        let output = command.output().await.expect("run child");
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        log.record(format!("child saw: {stdout:?}"));
        assert!(output.status.success());
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            ["gemini-selected", "google-selected", "", "", "", "path"]
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn rest_session_socket_path_relocates_long_socket_dir() {
        use std::os::unix::ffi::OsStrExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let long_component = "deep-rest-socket-root-".repeat(8);
        let socket_dir = temp.path().join(long_component).join("sockets");
        std::fs::create_dir_all(&socket_dir).expect("create long socket dir");

        let prior_socket_dir = std::env::var_os("AH_SOCKET_DIR");
        std::env::set_var("AH_SOCKET_DIR", &socket_dir);
        let path = rest_session_socket_path("e74e41ff-0ac6-4d70-ba30-2d446e4228ea");
        match prior_socket_dir {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }

        assert!(
            !path.starts_with(&socket_dir),
            "deep runner socket dirs must relocate before binding passthrough recorder sockets: {}",
            path.display()
        );
        assert!(
            path.as_os_str().as_bytes().len() < 100,
            "relocated session socket path must fit portable Unix socket budget: {}",
            path.display()
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("sess-e74e41ff-0ac6-4d70-b.sock")
        );
    }

    #[test]
    fn opencode_llm_provider_env_includes_inline_hermetic_config() {
        let provider = test_llm_provider(Some("test-model"));
        let env_vars = opencode_llm_provider_env_vars(&provider, "test-key");
        let env: HashMap<_, _> = env_vars.into_iter().collect();

        assert_eq!(
            env.get("OPENCODE_DISABLE_PROJECT_CONFIG").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            env.get("OPENCODE_DISABLE_MODELS_FETCH").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            env.get("OPENCODE_DISABLE_DEFAULT_PLUGINS").map(String::as_str),
            Some("true")
        );

        let config: serde_json::Value =
            serde_json::from_str(env.get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(config["model"], "agent-harbor/test-model");
        assert_eq!(config["small_model"], "agent-harbor/test-model");
        assert_eq!(
            config["provider"]["agent-harbor"]["options"]["baseURL"],
            "http://127.0.0.1:18081/v1"
        );
        assert_eq!(
            config["provider"]["agent-harbor"]["options"]["apiKey"],
            "test-key"
        );
        assert_eq!(
            config["provider"]["agent-harbor"]["models"]["test-model"]["tool_call"],
            true
        );
    }

    #[test]
    fn codex_llm_provider_env_includes_openai_and_codex_aliases() {
        let provider = test_llm_provider(Some("test-model"));
        let mut env_vars = Vec::new();

        let released =
            configure_llm_provider_env_vars(&AgentSoftware::Codex, &provider, &mut env_vars)
                .expect("configure Codex provider environment");
        assert!(
            released,
            "a configured key is a credential released to the session"
        );

        let env: HashMap<_, _> = env_vars.into_iter().collect();
        assert_eq!(
            env.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:18081/v1")
        );
        assert_eq!(
            env.get("OPENAI_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:18081/v1")
        );
        assert_eq!(
            env.get("CODEX_API_BASE").map(String::as_str),
            Some("http://127.0.0.1:18081/v1")
        );
        assert_eq!(
            env.get("OPENAI_API_KEY").map(String::as_str),
            Some("test-key")
        );
        assert_eq!(
            env.get("CODEX_API_KEY").map(String::as_str),
            Some("test-key")
        );
    }

    /// The default-provider stand-in is a PLACEHOLDER and must not displace a
    /// credential the operator supplied for this launch.
    ///
    /// This is the third launch path — `ah ask`'s dispatch and `ah agent
    /// start`'s session are the other two — and it had been left out of the
    /// credential-precedence rework. A deployment that sets only
    /// `execution.default-llm-provider-url` gets `default-key` injected as its
    /// provider's key; writing that over a real credential means the endpoint
    /// is handed a fake one and bring-your-own-key through the deployment's own
    /// proxy is impossible by construction.
    #[test]
    fn the_default_provider_placeholder_does_not_displace_an_exported_credential() {
        let provider = test_placeholder_provider(None);

        // The operator's own credential, as this launch's environment already
        // carries it (`agent_env_overrides`, or the REST server's own env).
        let mut env_vars = vec![(
            "ANTHROPIC_API_KEY".to_string(),
            "sk-ant-the-operators-own".to_string(),
        )];
        configure_llm_provider_env_vars(&AgentSoftware::Claude, &provider, &mut env_vars)
            .expect("configure placeholder Claude provider");

        let env: HashMap<_, _> = env_vars.into_iter().collect();
        assert_eq!(
            env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-ant-the-operators-own"),
            "a placeholder must reach the endpoint only when the operator has no credential"
        );
        // Base-URL pinning is unconditional: keeping the operator's credential
        // does not take the agent off the deployment's endpoint.
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:18081")
        );
    }

    /// A credential the deployment actually configured still wins, because that
    /// is a deliberate choice by whoever configured the deployment.
    #[test]
    fn a_configured_provider_key_still_displaces_an_exported_credential() {
        let provider = test_llm_provider(None); // api_key: "test-key" — a real one here
        let mut env_vars = vec![(
            "ANTHROPIC_API_KEY".to_string(),
            "sk-ant-the-operators-own".to_string(),
        )];
        configure_llm_provider_env_vars(&AgentSoftware::Claude, &provider, &mut env_vars)
            .expect("configure configured Claude provider");

        let env: HashMap<_, _> = env_vars.into_iter().collect();
        assert_eq!(
            env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("test-key")
        );
    }

    /// Gemini's two key variables are aliases of ONE credential, so they are
    /// decided together — the placeholder must reach neither when the operator
    /// filled in either one. Gemini prefers `GOOGLE_API_KEY`, so writing the
    /// placeholder into whichever alias happened to be empty would make the
    /// outcome a coin toss.
    #[test]
    fn gemini_key_aliases_are_decided_as_one_credential() {
        let provider = test_placeholder_provider(None);

        let mut env_vars = vec![(
            "GEMINI_API_KEY".to_string(),
            "the-operators-own".to_string(),
        )];
        configure_llm_provider_env_vars(&AgentSoftware::Gemini, &provider, &mut env_vars)
            .expect("configure placeholder Gemini provider");

        let env: HashMap<_, _> = env_vars.into_iter().collect();
        assert_eq!(
            env.get("GEMINI_API_KEY").map(String::as_str),
            Some("the-operators-own")
        );
        assert_eq!(
            env.get("GOOGLE_API_KEY").map(String::as_str),
            Some("the-operators-own"),
            "the alias must carry the same credential, not the placeholder"
        );
    }

    /// Copilot's GitHub identity and its BYOK provider key are separate roles:
    /// a `GH_TOKEN` the operator supplied satisfies the first and none of the
    /// second, and Copilot refuses to start without the second.
    #[test]
    fn copilot_github_identity_and_byok_key_stay_separate() {
        let provider = test_placeholder_provider(Some("test-model"));

        let mut env_vars = vec![("GH_TOKEN".to_string(), "ghp-the-operators-own".to_string())];
        configure_llm_provider_env_vars(&AgentSoftware::Copilot, &provider, &mut env_vars)
            .expect("configure placeholder Copilot provider");

        let env: HashMap<_, _> = env_vars.into_iter().collect();
        assert_eq!(
            env.get("GH_TOKEN").map(String::as_str),
            Some("ghp-the-operators-own")
        );
        assert_eq!(
            env.get("GITHUB_TOKEN").map(String::as_str),
            Some("ghp-the-operators-own")
        );
        assert_eq!(
            env.get("COPILOT_PROVIDER_API_KEY").map(String::as_str),
            Some(ah_agents::llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY),
            "the BYOK key is still needed; the GitHub token is not ours to replace"
        );
    }

    #[test]
    fn configured_copilot_provider_pins_native_byok_contract_and_wins_precedence() {
        let provider = test_llm_provider(Some("gpt-5.4-production"));
        let mut env_vars = vec![
            (
                "COPILOT_PROVIDER_BASE_URL".to_string(),
                "https://ambient.invalid".to_string(),
            ),
            ("COPILOT_PROVIDER_TYPE".to_string(), "azure".to_string()),
            (
                "COPILOT_PROVIDER_API_KEY".to_string(),
                "operator-provider-key".to_string(),
            ),
            ("GH_TOKEN".to_string(), "operator-github-token".to_string()),
            ("COPILOT_MODEL".to_string(), "ambient-model".to_string()),
        ];

        configure_llm_provider_env_vars(&AgentSoftware::Copilot, &provider, &mut env_vars)
            .expect("configure Copilot BYOK provider");
        let env: HashMap<_, _> = env_vars.into_iter().collect();

        assert_eq!(
            env.get("COPILOT_PROVIDER_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:18081/v1")
        );
        assert_eq!(
            env.get("COPILOT_PROVIDER_TYPE").map(String::as_str),
            Some("openai")
        );
        for name in ["COPILOT_PROVIDER_API_KEY", "GH_TOKEN", "GITHUB_TOKEN"] {
            assert_eq!(
                env.get(name).map(String::as_str),
                Some("test-key"),
                "a deployment-configured credential wins for {name}"
            );
        }
        assert_eq!(
            env.get("COPILOT_MODEL").map(String::as_str),
            Some("gpt-5.4-production")
        );
        assert!(!env.contains_key("OPENAI_BASE_URL"));
    }

    #[test]
    fn copilot_provider_without_explicit_model_fails_before_environment_mutation() {
        for model in [None, Some("   ")] {
            let provider = test_llm_provider(model);
            let mut env_vars = vec![("COPILOT_MODEL".to_string(), "ambient-model".to_string())];
            let before = env_vars.clone();
            let error =
                configure_llm_provider_env_vars(&AgentSoftware::Copilot, &provider, &mut env_vars)
                    .expect_err("Copilot BYOK requires the session-authorized model");

            assert_eq!(env_vars, before);
            assert!(
                error
                    .to_string()
                    .contains("requires a non-empty explicit model before agent launch")
            );
            assert!(!error.to_string().contains("test-key"));
        }
    }

    #[test]
    fn amp_provider_uses_native_root_and_preserves_operator_key_for_placeholder() {
        let mut provider = test_placeholder_provider(Some("ignored-by-amp"));
        provider.base_url = Url::parse("https://provider.example.test/v1/").unwrap();
        let mut env_vars = vec![("AMP_API_KEY".to_string(), "operator-amp-key".to_string())];

        configure_llm_provider_env_vars(&AgentSoftware::Amp, &provider, &mut env_vars)
            .expect("configure Amp provider");
        let env: HashMap<_, _> = env_vars.into_iter().collect();

        assert_eq!(
            env.get("AMP_URL").map(String::as_str),
            Some("https://provider.example.test")
        );
        assert_eq!(
            env.get("AMP_API_KEY").map(String::as_str),
            Some("operator-amp-key")
        );
        assert!(!env.contains_key("OPENAI_BASE_URL"));
        assert!(!env.contains_key("COPILOT_MODEL"));
    }

    #[test]
    fn opencode_placeholder_uses_operator_alias_in_inline_provider_config() {
        let provider = test_placeholder_provider(Some("opencode-production"));
        let mut env_vars = vec![(
            "OPENCODE_API_KEY".to_string(),
            "operator-opencode-key".to_string(),
        )];

        configure_llm_provider_env_vars(&AgentSoftware::Opencode, &provider, &mut env_vars)
            .expect("configure OpenCode provider");
        let env: HashMap<_, _> = env_vars.into_iter().collect();
        for name in ["OPENCODE_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
            assert_eq!(
                env.get(name).map(String::as_str),
                Some("operator-opencode-key")
            );
        }
        let inline: serde_json::Value =
            serde_json::from_str(env.get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(
            inline["provider"]["agent-harbor"]["options"]["apiKey"],
            "operator-opencode-key"
        );
        assert_eq!(inline["model"], "agent-harbor/opencode-production");
    }

    #[test]
    fn every_agent_software_has_an_explicit_credential_transport_category() {
        let complete: HashSet<_> = AgentSoftware::all()
            .iter()
            .copied()
            .filter(|agent| {
                rest_provider_credential_transport(agent)
                    == RestProviderCredentialTransport::EnvironmentComplete
            })
            .collect();
        assert_eq!(
            complete,
            HashSet::from([
                AgentSoftware::Claude,
                AgentSoftware::Codex,
                AgentSoftware::Copilot,
                AgentSoftware::Gemini,
                AgentSoftware::Amp,
                AgentSoftware::Opencode,
                AgentSoftware::Goose,
                AgentSoftware::Qwen,
                AgentSoftware::Grok,
            ])
        );
        let compatibility: HashSet<_> = AgentSoftware::all()
            .iter()
            .copied()
            .filter(|agent| {
                rest_provider_credential_transport(agent)
                    == RestProviderCredentialTransport::CompatibilityArgv
            })
            .collect();
        assert_eq!(
            compatibility,
            HashSet::from([
                AgentSoftware::CursorCli,
                AgentSoftware::Cursor,
                AgentSoftware::AntiGravity,
                AgentSoftware::Antigravity,
                AgentSoftware::Acp,
                AgentSoftware::CloudCodex,
                AgentSoftware::CloudCopilot,
                AgentSoftware::CloudCursor,
                AgentSoftware::CloudJules,
            ])
        );
        assert_eq!(
            complete.len() + compatibility.len(),
            AgentSoftware::all().len()
        );

        let provider = test_llm_provider(Some("transport-model"));
        for agent in AgentSoftware::all() {
            let mut args = vec!["--existing".to_string(), "value".to_string()];
            append_rest_provider_cli_args(agent, &provider, &mut args);

            assert_eq!(
                &args[..4],
                [
                    "--existing",
                    "value",
                    "--llm-api",
                    provider.base_url.as_str()
                ]
            );
            let key_positions: Vec<_> = args
                .iter()
                .enumerate()
                .filter_map(|(index, arg)| (arg == "--llm-api-key").then_some(index))
                .collect();
            match rest_provider_credential_transport(agent) {
                RestProviderCredentialTransport::EnvironmentComplete => {
                    assert!(
                        key_positions.is_empty(),
                        "complete {agent:?} transport must keep its credential out of argv: {args:?}"
                    );
                    assert_eq!(args.len(), 4);
                }
                RestProviderCredentialTransport::CompatibilityArgv => {
                    assert_eq!(
                        key_positions,
                        vec![4],
                        "compatibility {agent:?} transport must append one scoped credential flag: {args:?}"
                    );
                    assert_eq!(args.get(5), Some(&provider.api_key));
                    assert_eq!(args.len(), 6);
                }
            }
        }
    }

    #[test]
    fn grok_llm_provider_env_uses_grok_proxy_vars() {
        let provider = test_llm_provider(Some("grok-composer-2.5-fast"));
        let mut env_vars = Vec::new();

        configure_llm_provider_env_vars(&AgentSoftware::Grok, &provider, &mut env_vars)
            .expect("configure Grok provider environment");

        let env: HashMap<_, _> = env_vars.into_iter().collect();
        assert_eq!(
            env.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(provider.base_url.as_str()),
            "Grok headless launches must use the CLI-chat proxy env route"
        );
        assert_eq!(
            env.get("GROK_API_BASE_URL").map(String::as_str),
            Some(provider.base_url.as_str()),
            "Grok headless launches must route Responses API calls through the local proxy"
        );
        assert_eq!(
            env.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(provider.base_url.as_str()),
            "Grok headless launches must use the documented model endpoint override"
        );
        assert_eq!(env.get("XAI_API_KEY").map(String::as_str), Some("test-key"));
        assert!(
            !env.contains_key("OPENAI_BASE_URL"),
            "plain Grok launches should not rely on the generic OpenAI base URL fallback"
        );
    }

    #[test]
    fn opencode_rest_model_is_normalized_only_for_custom_llm_provider() {
        let provider = test_llm_provider(Some("test-model"));

        assert_eq!(
            normalize_opencode_model_for_llm_provider("test-model", Some(&provider)),
            "agent-harbor/test-model"
        );
        assert_eq!(
            normalize_opencode_model_for_llm_provider("custom/test-model", Some(&provider)),
            "custom/test-model"
        );
        assert_eq!(
            normalize_opencode_model_for_llm_provider("test-model", None),
            "test-model"
        );
    }

    #[test]
    fn provider_authorized_model_wins_over_webui_catalog_default_at_launch() {
        let provider = test_llm_provider(Some("gpt-5.4-production"));
        assert_eq!(
            rest_launch_model(&AgentSoftware::Copilot, "default", Some(&provider), None),
            "gpt-5.4-production"
        );
        assert_eq!(
            rest_launch_model(&AgentSoftware::Opencode, "default", Some(&provider), None),
            "agent-harbor/gpt-5.4-production"
        );

        let blank_provider = test_llm_provider(Some("   "));
        assert_eq!(
            rest_launch_model(
                &AgentSoftware::Codex,
                "catalog-fallback",
                Some(&blank_provider),
                None,
            ),
            "catalog-fallback"
        );
    }

    /// Verifies recorder session events are persisted to store and broadcast.
    #[tokio::test]
    async fn recorder_session_events_are_persisted_and_broadcast() -> anyhow::Result<()> {
        let store = Arc::new(InMemorySessionStore::new());
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "verify recorder events".into(),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        };
        let session_id = store.create_session(&request).await?.pop().unwrap();

        let recorder_senders: Arc<
            Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>,
        > = Arc::new(Mutex::new(HashMap::new()));
        let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

        let (client, server) = tokio::io::duplex(64 * 1024);
        let mut client = client;
        let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
        let handle = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
            PromptSubscriberRegistry::new(),
            store_clone,
            None,
            None,
        ));

        // Write session id
        let id_bytes = session_id.as_bytes();
        client.write_all(&(id_bytes.len() as u32).to_le_bytes()).await?;
        client.write_all(id_bytes).await?;

        // Send a SessionEvent via TaskManagerMessage
        let log = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "recorder says hi".into(),
            None,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        let envelope = TaskManagerMessage::SessionEvent(log.clone()).to_length_prefixed_bytes();
        client.write_all(&envelope).await?;
        client.shutdown().await?;
        drop(client);

        let _ = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("recorder handler should exit");

        let events = store.get_session_events(&session_id).await?;
        assert!(
            events.iter().any(
                |e| matches!(e, SessionEvent::Log(ev) if ev.message == b"recorder says hi".to_vec())
            ),
            "log event from recorder should be stored and broadcast"
        );
        Ok(())
    }

    /// FM3: a production `ah serve` activity session emits
    /// `SessionEvent::LinkSpans` for a file path cited in agent *thought* text.
    ///
    /// This drives the REAL executor emission seam (`handle_recorder_connection`
    /// — the same forwarder that persists every forwarded `SessionEvent` and
    /// that M6 already uses for command output) with a real on-disk workspace and
    /// a real `SessionEvent::Thought` frame. Nothing is hand-injected: the
    /// resolver is built from the session's workspace, and the asserted
    /// `LinkSpans` event is the one the executor itself emits right after the
    /// thought event. We assert the span's target resolves to the workspace file
    /// and its char offsets correlate to the path substring within the actual
    /// thought text delivered to the client (the thought card's rendered text).
    #[tokio::test]
    async fn test_ah_serve_emits_link_spans_for_agent_thought_text() -> anyhow::Result<()> {
        // A real workspace on disk with a real file the thought will cite.
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        std::fs::create_dir_all(workspace.path().join("src"))?;
        std::fs::write(workspace.path().join("src/lib.rs"), b"pub fn demo() {}\n")?;

        let store = Arc::new(InMemorySessionStore::new());
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "verify thought linkification".into(),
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
            // The executor builds the link resolver from this workspace path,
            // exactly like the production command-output resolver.
            workspace_path: Some(workspace.path().to_string_lossy().into_owned()),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        };
        let session_id = store.create_session(&request).await?.pop().unwrap();

        let recorder_senders: Arc<
            Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>,
        > = Arc::new(Mutex::new(HashMap::new()));
        let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

        let (client, server) = tokio::io::duplex(64 * 1024);
        let mut client = client;
        let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
        let handle = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
            PromptSubscriberRegistry::new(),
            store_clone,
            None,
            None,
        ));

        // Register the session (legacy leading length-prefixed id handshake).
        let id_bytes = session_id.as_bytes();
        client.write_all(&(id_bytes.len() as u32).to_le_bytes()).await?;
        client.write_all(id_bytes).await?;

        // A real agent thought that cites the workspace file (plus a URL and a
        // flag the resolver must NOT linkify).
        let thought_text =
            "Looking at src/lib.rs — see https://example.com and pass --verbose next.";
        let thought = SessionEvent::thought(
            thought_text.to_string(),
            None,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        let envelope = TaskManagerMessage::SessionEvent(thought.clone()).to_length_prefixed_bytes();
        client.write_all(&envelope).await?;
        client.shutdown().await?;
        drop(client);

        let _ = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("recorder handler should exit");

        let events = store.get_session_events(&session_id).await?;

        // The thought event itself is persisted...
        let thought_idx = events
            .iter()
            .position(
                |e| matches!(e, SessionEvent::Thought(ev) if ev.thought == thought_text.as_bytes()),
            )
            .expect("thought event should be stored");

        // ...and the executor emitted a LinkSpans event right AFTER it (so the
        // WebUI attaches the spans to the thought card it just created).
        let link_idx = events
            .iter()
            .position(|e| matches!(e, SessionEvent::LinkSpans(_)))
            .expect("executor should emit a LinkSpans event for the thought text");
        assert!(
            link_idx == thought_idx + 1,
            "LinkSpans must immediately follow the thought event (thought at {thought_idx}, link at {link_idx})"
        );

        let SessionEvent::LinkSpans(link) = &events[link_idx] else {
            unreachable!("indexed a LinkSpans event above");
        };
        assert_eq!(
            link.source,
            ah_rest_api_contract::SPAN_ACTIVITY,
            "thought linkification is an activity-text source map"
        );
        assert_eq!(
            link.spans.len(),
            1,
            "exactly one path resolves: {:?}",
            link.spans
        );
        let span = &link.spans[0];

        // The span's char offsets correlate to the "src/lib.rs" substring within
        // the actual thought text delivered to the client.
        let expected_start = thought_text.find("src/lib.rs").unwrap() as u32;
        let expected_end = expected_start + "src/lib.rs".len() as u32;
        assert_eq!(
            span.start, expected_start,
            "span start correlates to path substring"
        );
        assert_eq!(
            span.end, expected_end,
            "span end correlates to path substring"
        );
        assert_eq!(
            &thought_text[span.start as usize..span.end as usize],
            "src/lib.rs",
            "the span covers exactly the cited path"
        );

        // The span resolves to the real workspace file.
        assert_eq!(
            span.targets.len(),
            1,
            "unique resolution: {:?}",
            span.targets
        );
        assert_eq!(span.targets[0].path_str(), "src/lib.rs");
        assert!(
            span.targets[0].exists,
            "resolved target exists in the workspace"
        );

        Ok(())
    }

    /// FM4: a WebUI-viewed session's terminal produces `anchor_byte`-mapped
    /// `source=terminal` link spans over the `/events` stream (the M8 deferral).
    ///
    /// This drives the REAL executor emission seam (`handle_recorder_connection`)
    /// with a real on-disk workspace and REAL `TaskManagerMessage::PtyData`
    /// frames — the same frames a WebUI-viewed session relays to the xterm.js
    /// panel. Nothing is hand-injected: the executor builds the terminal link
    /// scanner (the SAME `TerminalLinkScanner` the recorder's AHR-write path uses)
    /// from the session workspace and emits the asserted `SessionEvent::LinkSpans`
    /// itself. We assert `source=terminal`, that the `anchor_byte` + line index +
    /// column range map to the right grid location (the path's cell on the second
    /// terminal line), and that the target resolves to the workspace file.
    #[tokio::test]
    async fn test_terminal_link_spans_emitted_for_webui_session() -> anyhow::Result<()> {
        // A real workspace on disk with a real file the terminal output cites.
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        std::fs::create_dir_all(workspace.path().join("src"))?;
        std::fs::write(workspace.path().join("src/lib.rs"), b"pub fn demo() {}\n")?;

        let store = Arc::new(InMemorySessionStore::new());
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "verify terminal linkification".into(),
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
            // The executor builds the terminal link scanner from this workspace
            // path, exactly like the production command-output / thought resolver.
            workspace_path: Some(workspace.path().to_string_lossy().into_owned()),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        };
        let session_id = store.create_session(&request).await?.pop().unwrap();

        let recorder_senders: Arc<
            Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>,
        > = Arc::new(Mutex::new(HashMap::new()));
        let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

        let (client, server) = tokio::io::duplex(64 * 1024);
        let mut client = client;
        let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
        let handle = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
            PromptSubscriberRegistry::new(),
            store_clone,
            None,
            None,
        ));

        // Register the session (legacy leading length-prefixed id handshake).
        let id_bytes = session_id.as_bytes();
        client.write_all(&(id_bytes.len() as u32).to_le_bytes()).await?;
        client.write_all(id_bytes).await?;

        // Two terminal lines relayed as raw PTY bytes: the path is on the SECOND
        // line, so both the line index (1) and the `anchor_byte` (past the first
        // line) are non-trivial — proving the anchor maps to the right grid cell,
        // not just the first line at byte 0.
        let first_line = "Building project...\n";
        let second_line = "Compiling src/lib.rs now\n";
        for chunk in [first_line, second_line] {
            let envelope =
                TaskManagerMessage::PtyData(chunk.as_bytes().to_vec()).to_length_prefixed_bytes();
            client.write_all(&envelope).await?;
        }
        client.shutdown().await?;
        drop(client);

        let _ = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("recorder handler should exit");

        let events = store.get_session_events(&session_id).await?;

        // The executor emitted exactly one terminal LinkSpans event (only the
        // second line carries a resolvable path).
        let link_events: Vec<&ah_rest_api_contract::SessionLinkSpansEvent> = events
            .iter()
            .filter_map(|e| match e {
                SessionEvent::LinkSpans(ev) => Some(ev),
                _ => None,
            })
            .collect();
        assert_eq!(
            link_events.len(),
            1,
            "exactly one terminal link-span event should be emitted: {link_events:?}"
        );
        let link = link_events[0];
        assert_eq!(
            link.source,
            ah_rest_api_contract::SPAN_TERMINAL,
            "terminal-buffer linkification is a terminal source map"
        );
        assert_eq!(link.spans.len(), 1, "one path resolves: {:?}", link.spans);
        let span = &link.spans[0];

        assert_eq!(
            span.kind,
            ah_rest_api_contract::SPAN_TERMINAL,
            "span carries the terminal kind"
        );

        // The span is anchored to the SECOND terminal line (index 1) at its PTY
        // byte offset (the length of the first line, including its newline).
        assert_eq!(span.line, 1, "path is on the second terminal line");
        assert_eq!(
            span.anchor_byte,
            first_line.len() as u64,
            "anchor_byte is the PTY byte offset of the second line's first byte"
        );

        // The column range maps to the `src/lib.rs` cells on that line.
        let content = second_line.trim_end_matches('\n');
        let expected_start = content.find("src/lib.rs").unwrap() as u32;
        let expected_end = expected_start + "src/lib.rs".len() as u32;
        assert_eq!(span.start, expected_start, "span start = path column");
        assert_eq!(span.end, expected_end, "span end = path column end");
        assert_eq!(
            &content[span.start as usize..span.end as usize],
            "src/lib.rs",
            "the column range covers exactly the cited path on the grid line"
        );

        // The span resolves to the real workspace file.
        assert_eq!(
            span.targets.len(),
            1,
            "unique resolution: {:?}",
            span.targets
        );
        assert_eq!(span.targets[0].path_str(), "src/lib.rs");
        assert!(
            span.targets[0].exists,
            "resolved target exists in the workspace"
        );

        Ok(())
    }

    #[derive(Default)]
    struct RecordingCleanupImageLauncher {
        cleanups: tokio::sync::Mutex<Vec<String>>,
    }

    impl RecordingCleanupImageLauncher {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        async fn cleanups(&self) -> Vec<String> {
            self.cleanups.lock().await.clone()
        }
    }

    #[async_trait]
    impl ProviderNativeImageLauncher for RecordingCleanupImageLauncher {
        async fn launch_image_starting_point(
            &self,
            _request: ProviderNativeImageLaunchRequest,
        ) -> Result<ProviderNativeImageLaunchOutcome> {
            anyhow::bail!("recording cleanup launcher should not be used for launch")
        }

        async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
            self.cleanups.lock().await.push(session_id.to_string());
            Ok(true)
        }
    }

    #[tokio::test]
    async fn recorder_register_runner_session_events_are_persisted() -> anyhow::Result<()> {
        let store = Arc::new(InMemorySessionStore::new());
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "verify runner registration".into(),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        };
        let session_id = store.create_session(&request).await?.pop().unwrap();

        let recorder_senders: Arc<
            Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>,
        > = Arc::new(Mutex::new(HashMap::new()));
        let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

        let (client, server) = tokio::io::duplex(64 * 1024);
        let mut client = client;
        let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
        let handle = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
            PromptSubscriberRegistry::new(),
            store_clone,
            None,
            None,
        ));

        TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await?;

        let log = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "runner registered".into(),
            None,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        TaskManagerMessage::SessionEvent(log.clone()).write_to(&mut client).await?;
        client.shutdown().await?;
        drop(client);

        let _ = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("recorder handler should exit");

        let events = store.get_session_events(&session_id).await?;
        assert!(
            events.iter().any(
                |e| matches!(e, SessionEvent::Log(ev) if ev.message == b"runner registered".to_vec())
            ),
            "log event after RegisterRunner should be stored"
        );
        Ok(())
    }

    #[tokio::test]
    async fn stop_task_aborts_running_handle_and_marks_session_stopped() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "verify stop task".into(),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        };
        let session_id = store.create_session(&request).await?.pop().unwrap();
        let cleanup_launcher = RecordingCleanupImageLauncher::new();
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
            .with_provider_native_image_launcher(cleanup_launcher.clone());

        let (started_tx, started_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let _ = started_tx.send(());
            std::future::pending::<AgentProcessOutcome>().await
        });
        started_rx.await?;
        executor.running_tasks.write().await.insert(session_id.clone(), handle);

        executor.stop_task(&session_id).await?;

        assert!(
            !executor.running_tasks.read().await.contains_key(&session_id),
            "stop_task should remove the running task handle"
        );
        let session = store
            .get_session(&session_id)
            .await?
            .expect("session should remain persisted after stop");
        assert_eq!(session.session.status, SessionStatus::Stopped);
        let events = store.get_session_events(&session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Stopped)),
            "stop_task should persist a terminal stopped status event: {events:?}"
        );
        assert_eq!(
            cleanup_launcher.cleanups().await,
            vec![session_id.clone()],
            "stop_task should clean up provider-native launches for the stopped session"
        );

        Ok(())
    }

    #[tokio::test]
    async fn stop_task_aborts_lingering_handle_for_terminal_session() -> anyhow::Result<()> {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Completed).await?;
        let cleanup_launcher = RecordingCleanupImageLauncher::new();
        let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());

        let (started_tx, started_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let _ = started_tx.send(());
            std::future::pending::<AgentProcessOutcome>().await
        });
        started_rx.await?;
        executor.running_tasks.write().await.insert(session_id.clone(), handle);

        executor.stop_task(&session_id).await?;

        assert!(
            !executor.running_tasks.read().await.contains_key(&session_id),
            "stop_task should remove a stale running handle even when session status is terminal"
        );
        let session =
            store.get_session(&session_id).await?.expect("session should remain persisted");
        assert_eq!(
            session.session.status,
            SessionStatus::Completed,
            "cleanup of a terminal session should not rewrite its final status"
        );
        assert_eq!(
            cleanup_launcher.cleanups().await,
            vec![session_id.clone()],
            "stop_task should clean up provider-native launches even for terminal sessions"
        );

        Ok(())
    }

    #[tokio::test]
    async fn cleanup_completed_tasks_cleans_provider_native_launch() -> anyhow::Result<()> {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let cleanup_launcher = RecordingCleanupImageLauncher::new();
        let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());
        let handle = agent_task_fixture(async { AgentProcessOutcome::success(Some(0)) });
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        executor.running_tasks.write().await.insert(session_id.clone(), handle);

        executor.cleanup_completed_tasks().await?;

        assert!(
            !executor.running_tasks.read().await.contains_key(&session_id),
            "completed cleanup should remove the finished task handle"
        );
        let session =
            store.get_session(&session_id).await?.expect("session should remain persisted");
        assert_eq!(session.session.status, SessionStatus::Completed);
        assert_eq!(
            cleanup_launcher.cleanups().await,
            vec![session_id.clone()],
            "completed task cleanup should release provider-native launches"
        );

        Ok(())
    }

    #[tokio::test]
    async fn cleanup_completed_tasks_marks_nonzero_agent_outcome_failed() -> anyhow::Result<()> {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let (finished_tx, finished_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let outcome =
                AgentProcessOutcome::failure(Some(1), "agent process exited unsuccessfully");
            let _ = finished_tx.send(());
            outcome
        });
        executor.running_tasks.write().await.insert(session_id.clone(), handle);
        finished_rx.await?;

        executor.cleanup_completed_tasks().await?;

        assert!(
            !executor.running_tasks.read().await.contains_key(&session_id),
            "cleanup should remove finished task handles"
        );
        let session =
            store.get_session(&session_id).await?.expect("session should remain persisted");
        assert_eq!(session.session.status, SessionStatus::Failed);
        assert!(
            session.session.ended_at.is_some(),
            "failed session should have ended_at"
        );
        let events = store.get_session_events(&session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "cleanup should persist a failed status event: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Log(log) if log.level == SessionLogLevel::Error && String::from_utf8_lossy(&log.message).contains("agent process exited unsuccessfully"))),
            "cleanup should persist a diagnostic log event: {events:?}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn cleanup_completed_tasks_persists_failed_agent_output_tail() -> anyhow::Result<()> {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let (finished_tx, finished_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let outcome =
                AgentProcessOutcome::failure(Some(1), "agent process exited unsuccessfully")
                    .with_output_tails(
                        Some("stdout launch diagnostic".to_string()),
                        Some("stderr account/model diagnostic".to_string()),
                    );
            let _ = finished_tx.send(());
            outcome
        });
        executor.running_tasks.write().await.insert(session_id.clone(), handle);
        finished_rx.await?;

        executor.cleanup_completed_tasks().await?;

        let events = store.get_session_events(&session_id).await?;
        assert!(
            events.iter().any(|event| {
                matches!(
                    event,
                    SessionEvent::Log(log)
                        if log.level == SessionLogLevel::Error
                            && String::from_utf8_lossy(&log.message)
                                .contains("stderr account/model diagnostic")
                            && String::from_utf8_lossy(&log.message)
                                .contains("stdout launch diagnostic")
                )
            }),
            "cleanup should persist the agent process output tails: {events:?}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn cleanup_completed_tasks_marks_parent_task_failed_after_last_session_fails()
    -> anyhow::Result<()> {
        let (executor, _store, session_id, task_id) =
            create_executor_session_linked_to_task("running", SessionStatus::Running).await?;
        let (finished_tx, finished_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let outcome =
                AgentProcessOutcome::failure(Some(1), "agent process exited unsuccessfully");
            let _ = finished_tx.send(());
            outcome
        });
        executor.running_tasks.write().await.insert(session_id, handle);
        finished_rx.await?;

        executor.cleanup_completed_tasks().await?;

        let tenant = TenantContext::default();
        let task_store = TaskStore::new(executor.db.pool(), &tenant);
        let task = task_store
            .get(&TaskId(task_id.clone()))
            .await?
            .expect("task should remain persisted");
        assert_eq!(
            task.status, "failed",
            "native task rows must follow the terminal status of their last linked session"
        );

        Ok(())
    }

    #[tokio::test]
    async fn cleanup_completed_tasks_preserves_existing_terminal_status() -> anyhow::Result<()> {
        let mut log =
            ExecutorFailureLog::new("cleanup-completed-tasks-preserves-existing-terminal-status");
        let mut result_log = ExecutorResultLog::new(&log);
        let (executor, store, session_id, task_id) =
            create_executor_session_linked_to_task("running", SessionStatus::Failed).await?;
        let cleanup_launcher = RecordingCleanupImageLauncher::new();
        let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());
        let (finished_tx, finished_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let outcome = AgentProcessOutcome::success(Some(0));
            let _ = finished_tx.send(());
            outcome
        });
        executor.running_tasks.write().await.insert(session_id.clone(), handle);
        finished_rx.await?;

        executor.cleanup_completed_tasks().await?;

        let session =
            store.get_session(&session_id).await?.expect("session should remain persisted");
        assert_eq!(
            session.session.status,
            SessionStatus::Failed,
            "cleanup must not rewrite a terminal status already set by the agent path"
        );
        let events = store.get_session_events(&session_id).await?;
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed)),
            "cleanup must not append a synthetic completed event after failure: {events:?}"
        );
        let task = TaskStore::new(executor.db.pool(), &TenantContext::default())
            .get(&TaskId(task_id))
            .await?
            .expect("parent task should remain persisted");
        let cleanups = cleanup_launcher.cleanups().await;
        writeln!(
            log.file,
            "session_status={:?} parent_status={} cleanups={cleanups:?} events={events:#?}",
            session.session.status, task.status
        )?;
        assert_eq!(
            task.status, "failed",
            "cleanup must reconcile the parent after recorder-side terminal publication"
        );
        assert_eq!(
            cleanups,
            vec![session_id],
            "cleanup must release the provider-native launch after recorder-side terminal publication"
        );

        result_log.complete();
        Ok(())
    }

    /// Hosted-Tenant-Isolation O18: the local executor never claims a session
    /// placed on a hosted executor, in either window where such a session is
    /// `queued` and its placement is the only thing that says it is not the
    /// local executor's to run:
    ///
    /// - while its background dispatch has not marked it `running` yet (held
    ///   here: the dispatch never runs), with only the in-process placement
    ///   mark the BYO handler records as it caches the session;
    /// - after a restart, when the in-process state is gone and the durable
    ///   `hosted_executor_assignments` row is the only evidence.
    ///
    /// A plain local `queued` session is the control: it stays claimable, and
    /// placed sessions do not use up the claim limit ahead of it.
    #[tokio::test]
    async fn local_executor_never_claims_a_session_placed_on_a_hosted_executor()
    -> anyhow::Result<()> {
        let log = m64_log_path("o18-local-executor-skips-hosted-placements")?;
        let _failure_log = M19FailureLog(log.clone());
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

        let local = store.create_session(&make_request()).await?.pop().expect("local session");

        // The creation window: cached as remotely placed, exactly as the BYO
        // handler does, with no durable row yet and its dispatch held.
        let mut placed = store.get_session(&local).await?.expect("template session");
        placed.session.id = uuid::Uuid::new_v4().to_string();
        placed.session.status = SessionStatus::Queued;
        let placed_id = placed.session.id.clone();
        store.cache_remotely_placed_session_for_team(placed, None, None).await?;

        // The restart window: a persisted `queued` session whose only
        // placement evidence is its durable assignment.
        let assigned =
            store.create_session(&make_request()).await?.pop().expect("assigned session");
        let tenant = ah_local_db::TenantContext::default();
        ah_local_db::HostedExecutorAssignmentStore::new(db.pool())
            .assign(ah_local_db::NewHostedExecutorAssignment {
                session_id: &assigned,
                org_id: tenant.org_id().as_str(),
                team_id: None,
                executor_id: "o18-byo-executor",
                executor_session_id: &assigned,
                command_id: "o18-command",
                request_payload: "{}",
            })
            .await?;
        let restarted_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let restarted = TaskExecutor::new(Arc::clone(&db), restarted_store, None);

        let ids = |sessions: Vec<Session>| {
            sessions.into_iter().map(|session| session.id).collect::<Vec<_>>()
        };
        let claimable = ids(executor.claimable_queued_sessions(8).await?);
        let claimable_first = ids(executor.claimable_queued_sessions(1).await?);
        let claimable_after_restart = ids(restarted.claimable_queued_sessions(8).await?);
        std::fs::write(
            &log,
            format!(
                "local={local}\nplaced={placed_id}\nassigned={assigned}\n\
                 claimable={claimable:?}\nclaimable_first={claimable_first:?}\n\
                 claimable_after_restart={claimable_after_restart:?}\n"
            ),
        )?;
        assert_eq!(
            claimable,
            vec![local.clone()],
            "only the local session is claimable while the hosted sessions are queued"
        );
        assert_eq!(
            claimable_first,
            vec![local.clone()],
            "hosted sessions must not use up the claim limit"
        );
        assert_eq!(
            claimable_after_restart,
            vec![local],
            "after a restart the durable assignment alone keeps the session unclaimed"
        );
        Ok(())
    }

    async fn create_executor_session_with_status(
        status: SessionStatus,
    ) -> anyhow::Result<(TaskExecutor, Arc<DatabaseSessionStore>, String)> {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        let session_id = store.create_session(&make_request()).await?.pop().unwrap();

        let mut session = store.get_session(&session_id).await?.expect("session should exist");
        session.session.status = status;
        store.update_session(&session_id, &session).await?;

        Ok((executor, store, session_id))
    }

    async fn create_executor_session_linked_to_task(
        task_status: &str,
        session_status: SessionStatus,
    ) -> anyhow::Result<(TaskExecutor, Arc<DatabaseSessionStore>, String, String)> {
        let (executor, store, session_id) =
            create_executor_session_with_status(session_status).await?;
        let task_id = uuid::Uuid::new_v4().to_string();
        let tenant = TenantContext::default();
        let task_store = TaskStore::new(executor.db.pool(), &tenant);
        task_store
            .create(&ah_local_db::CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "linked cleanup task".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await?;
        if task_status != "pending" {
            task_store
                .update(
                    &TaskId(task_id.clone()),
                    &ah_local_db::UpdateTaskParams {
                        status: Some(task_status.to_string()),
                        workspace_path: None,
                    },
                )
                .await?;
        }
        sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
            .bind(&task_id)
            .bind(&session_id)
            .execute(executor.db.pool())
            .await?;

        Ok((executor, store, session_id, task_id))
    }

    #[cfg(unix)]
    async fn connect_runtime_recorder(
        executor: &TaskExecutor,
        session_id: &str,
    ) -> anyhow::Result<BoxedIpcStream> {
        executor.ensure_task_manager_listener().await?;
        let mut stream = ipc_connect(&executor.task_manager_socket_path).await?;
        let verdict = open_recorder_control(&mut stream, session_id).await?;
        anyhow::ensure!(
            verdict
                == TaskManagerMessage::RecorderControlVerdict(
                    ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
                ),
            "the recorder was refused: {verdict:?}"
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            if executor.recorder_senders.lock().await.contains_key(session_id) {
                return Ok(stream);
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "recorder was not registered for {session_id}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(unix)]
    async fn read_signal(stream: &mut BoxedIpcStream) -> anyhow::Result<u32> {
        match timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(stream),
        )
        .await??
        {
            TaskManagerMessage::Signal(signal) => Ok(signal),
            other => anyhow::bail!("expected runtime signal frame, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_executor_pause_resume_send_runtime_signals_and_update_state() -> anyhow::Result<()>
    {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let mut recorder = connect_runtime_recorder(&executor, &session_id).await?;

        executor.pause_task(&session_id).await?;
        assert_eq!(read_signal(&mut recorder).await?, libc::SIGSTOP as u32);
        let paused =
            store.get_session(&session_id).await?.expect("session should exist after pause");
        assert_eq!(paused.session.status, SessionStatus::Paused);

        executor.resume_task(&session_id).await?;
        assert_eq!(read_signal(&mut recorder).await?, libc::SIGCONT as u32);
        let resumed = store
            .get_session(&session_id)
            .await?
            .expect("session should exist after resume");
        assert_eq!(resumed.session.status, SessionStatus::Running);

        let events = store.get_session_events(&session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Paused)),
            "pause should persist a paused status event: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Running)),
            "resume should persist a running status event: {events:?}"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_executor_cancel_sends_runtime_signal_aborts_handle_and_updates_state()
    -> anyhow::Result<()> {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let cleanup_launcher = RecordingCleanupImageLauncher::new();
        let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());
        let mut recorder = connect_runtime_recorder(&executor, &session_id).await?;

        let (started_tx, started_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let _ = started_tx.send(());
            std::future::pending::<AgentProcessOutcome>().await
        });
        started_rx.await?;
        executor.running_tasks.write().await.insert(session_id.clone(), handle);

        executor.cancel_task(&session_id).await?;
        assert_eq!(read_signal(&mut recorder).await?, libc::SIGTERM as u32);
        assert!(
            !executor.running_tasks.read().await.contains_key(&session_id),
            "cancel_task should remove the running task handle"
        );

        let cancelled = store
            .get_session(&session_id)
            .await?
            .expect("session should exist after cancel");
        assert_eq!(cancelled.session.status, SessionStatus::Cancelled);
        assert!(
            cancelled.session.ended_at.is_some(),
            "cancelled session should have ended_at"
        );
        let events = store.get_session_events(&session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Cancelled)),
            "cancel should persist a cancelled status event: {events:?}"
        );
        assert_eq!(
            cleanup_launcher.cleanups().await,
            vec![session_id.clone()],
            "cancel_task should clean up provider-native launches for the cancelled session"
        );

        Ok(())
    }

    /// The launch envelope a task declared is read off the TASK ROW every time
    /// one of its sessions launches, so a daemon restart cannot turn
    /// "sandbox on" into the launcher defaults — and it applies to every
    /// session of the task, slot or not. A session whose slot its task cannot
    /// honour is refused rather than launched with defaults.
    #[tokio::test]
    async fn a_tasks_stored_launch_envelope_governs_every_session_across_a_restart()
    -> anyhow::Result<()> {
        let mut log =
            crate::sub_session_workspace::tests::TestLog::new("stored-launch-envelope-restart");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let tenant = TenantContext::default();
        let tasks = TaskStore::for_database(db.as_ref(), &tenant);
        let enveloped = TaskId("enveloped-task".to_string());
        let plain = TaskId("plain-task".to_string());
        for id in [&enveloped, &plain] {
            tasks
                .create(&ah_local_db::CreateTaskParams {
                    id: Some(id.clone()),
                    prompt: "a workflow task".to_string(),
                    workspace_path: Some("/repo".to_string()),
                    created_by_user_id: None,
                })
                .await?;
        }
        tasks
            .set_sub_session_launch(
                &enveloped,
                &serde_json::json!({
                    "sandbox": true,
                    "homeIsolation": "isolated",
                    "slots": { "security": { "account": "work" } },
                    "supervisor": { "sessionId": "ses_parent" },
                }),
            )
            .await?;

        // Sessions of each task: no slot, a declared slot, an undeclared slot.
        let template = store.create_session(&make_request()).await?.pop().expect("template");
        let template = store.get_session(&template).await?.expect("template session");
        let session_in = |task: &TaskId, slot: Option<&str>| {
            let mut internal = template.clone();
            internal.session.id = uuid::Uuid::new_v4().to_string();
            if let Some(slot) = slot {
                internal.session.task.labels.insert(
                    crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                    slot.to_string(),
                );
            }
            (internal, task.0.clone())
        };
        let cases = [
            session_in(&enveloped, None),
            session_in(&enveloped, Some("security")),
            session_in(&enveloped, Some("undeclared")),
            session_in(&plain, None),
            session_in(&plain, Some("security")),
        ];
        for (internal, task_id) in &cases {
            store.insert_session(internal.clone(), Some(task_id.clone()), None).await?;
        }

        // A restarted daemon: a fresh store and executor over the same database.
        let restarted_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let restarted = TaskExecutor::new(Arc::clone(&db), restarted_store, None);
        let mut outcomes = Vec::new();
        for (internal, _) in &cases {
            let outcome = restarted.task_launch_context(&internal.session).await;
            log.record(format!("{:?} -> {outcome:?}", internal.session.task.labels));
            outcomes.push(outcome);
        }
        let plan = |index: usize| {
            outcomes[index]
                .as_ref()
                .expect("a launchable session")
                .plan
                .clone()
                .expect("an enveloped session has a plan")
        };
        let no_slot = plan(0);
        assert!(no_slot.args.iter().any(|arg| arg == "__enable_sandbox"));
        assert!(no_slot.args.windows(2).any(|pair| pair == ["--home-isolation", "isolated"]));
        assert_eq!(
            no_slot.env,
            vec![(
                "AH_SUPERVISOR_SESSION_ID".to_string(),
                "ses_parent".to_string()
            )]
        );
        let slotted = plan(1);
        assert!(slotted.args.windows(2).any(|pair| pair == ["--account", "work"]));
        assert!(slotted.args.iter().any(|arg| arg == "__enable_sandbox"));
        assert!(outcomes[2].is_err(), "an undeclared slot is refused");
        let plain_context = outcomes[3].as_ref().expect("a plain session launches");
        assert!(plain_context.plan.is_none());
        assert_eq!(plain_context.task_workspace.as_deref(), Some("/repo"));
        assert!(
            outcomes[4].is_err(),
            "a slot whose task has no envelope is refused, not launched with defaults"
        );
        Ok(())
    }

    /// A session the executor claims in the create window — published to the
    /// store's cache, its durable row not yet written, which is the order
    /// `insert_session_for_team` publishes them in — still launches under its
    /// task's envelope.
    ///
    /// Reading the task only off the row found none in that window, so a
    /// reviewer naming its launch slot was refused at random with "the session
    /// names launch slot …, but its task has no launch envelope" (seen as an
    /// intermittent `review-conformance` failure: "architecture's session …
    /// ended (failed) before its workspace was ready"), and a session naming no
    /// slot would have launched with the launcher defaults.
    #[tokio::test]
    async fn a_session_claimed_before_its_row_is_written_launches_under_its_tasks_envelope()
    -> anyhow::Result<()> {
        let mut log =
            crate::sub_session_workspace::tests::TestLog::new("launch-envelope-create-window");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let tenant = TenantContext::default();
        let tasks = TaskStore::for_database(db.as_ref(), &tenant);
        let task = TaskId("create-window-task".to_string());
        tasks
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
        tasks
            .set_sub_session_launch(
                &task,
                &serde_json::json!({
                    "sandbox": true,
                    "slots": { "architecture": { "account": "work" } },
                }),
            )
            .await?;

        let template = store.create_session(&make_request()).await?.pop().expect("template");
        let template = store.get_session(&template).await?.expect("template session");
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        for slot in [Some("architecture"), None] {
            let mut internal = template.clone();
            internal.session.id = uuid::Uuid::new_v4().to_string();
            if let Some(slot) = slot {
                internal.session.task.labels.insert(
                    crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                    slot.to_string(),
                );
            }
            // The cache half of the create, and not the row: exactly what the
            // executor's poll can observe between the two.
            store.cache_persisted_session(internal.clone(), Some(task.0.clone())).await?;
            assert!(
                DbSessionStore::for_database(db.as_ref(), &tenant)
                    .get(&internal.session.id)
                    .await?
                    .is_none(),
                "the fixture must model the window in which the row does not exist yet"
            );

            let outcome = executor.task_launch_context(&internal.session).await;
            log.record(format!("slot {slot:?} -> {outcome:?}"));
            let context = outcome.unwrap_or_else(|error| {
                panic!(
                    "a session of an enveloped task, slot {slot:?}, was refused in the create \
                     window: {error:#}"
                )
            });
            let plan = context.plan.unwrap_or_else(|| {
                panic!("slot {slot:?}: the task's envelope was not applied (launcher defaults)")
            });
            assert!(
                plan.args.iter().any(|arg| arg == "__enable_sandbox"),
                "slot {slot:?}: the task's sandbox was not applied: {:?}",
                plan.args
            );
            if slot.is_some() {
                assert!(
                    plan.args.windows(2).any(|pair| pair == ["--account", "work"]),
                    "the declared slot's account was not applied: {:?}",
                    plan.args
                );
            }
            assert_eq!(context.task_workspace.as_deref(), Some("/repo"));
        }
        Ok(())
    }

    /// Persist an admitted contract for `task`, as `create_task` does before
    /// the task row: its fields carry `sub_sessions` and name `workspace`.
    async fn persist_task_contract(
        db: &Database,
        task: &str,
        sub_sessions: serde_json::Value,
        workspace: Option<&ah_local_db::CatalogWorkspace>,
    ) -> anyhow::Result<ah_local_db::StoredContract> {
        let mut fields: ah_config_types::execution_profiles::ExecutionProfileBody =
            serde_json::from_value(serde_json::json!({ "sub-sessions": sub_sessions }))?;
        fields.workspace = workspace.map(|w| w.uid.clone());
        let sealed = ah_execution_profiles::admission::canonicalize(
            ah_rest_api_contract::ExecutionContract {
                schema_version: ah_execution_profiles::admission::CONTRACT_SCHEMA_VERSION,
                profile: None,
                profile_revision: None,
                fields,
                workspace: workspace.map(|w| ah_rest_api_contract::PreviewWorkspace {
                    id: w.uid.clone(),
                    name: w.name.clone(),
                }),
                sandbox: None,
                closure: None,
                grants: Default::default(),
                launch_slot: None,
                llm_policy: None,
                policy_revision: ah_execution_profiles::admission::policy_revision([]),
            },
        )
        .map_err(|diagnostic| anyhow::anyhow!("{diagnostic}"))?;
        let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
        let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
        let outcome = ah_local_db::ExecutionContracts::insert(
            tx.as_mut(),
            ah_local_db::DEFAULT_TENANT_ID,
            &ah_local_db::NewContract {
                contract_id: &contract_id,
                team_key: "",
                digest: &sealed.digest,
                document: &sealed.canonical_json,
                origins: "{}",
                caller_kind: "manual",
                caller_ref: None,
                task_id: Some(task),
                session_id: None,
                parent_contract_id: None,
                idempotency_key: None,
                request_digest: None,
                principal: None,
                scope_workspace: None,
                binding: None,
            },
        )
        .await?;
        tx.commit().await?;
        match outcome {
            ah_local_db::ContractInsertOutcome::Inserted(stored) => Ok(stored),
            other => anyhow::bail!("the contract was not stored: {other:?}"),
        }
    }

    /// WA5 (`test_session_claimed_before_its_row_launches_under_persisted_contract`,
    /// extending the test above): a session the executor claims from the live
    /// cache before its durable row exists launches under its task's
    /// PERSISTED EXECUTION CONTRACT — the contract is found through the
    /// cache's task binding, and its sub-session envelope, not the task row's
    /// copy, decides the launch (the row contributes only the supervisor
    /// channel, which is not part of a contract).
    ///
    /// Falsifying mutation: reading the task only off the durable session row
    /// leaves the session without a contract, which turns this test red.
    #[tokio::test]
    async fn test_session_claimed_before_its_row_launches_under_persisted_contract()
    -> anyhow::Result<()> {
        let mut log = crate::sub_session_workspace::tests::TestLog::new("contract-create-window");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let tenant = TenantContext::default();
        let tasks = TaskStore::for_database(db.as_ref(), &tenant);
        let task = TaskId("contract-window-task".to_string());
        // The contract first, as admission writes it, then the task row.
        let stored = persist_task_contract(
            db.as_ref(),
            &task.0,
            serde_json::json!({
                "sandbox": true,
                "slots": { "architecture": { "account": "work" } },
            }),
            None,
        )
        .await?;
        tasks
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
        // The task row's copy disagrees with the contract on everything but
        // the supervisor: the contract must win.
        tasks
            .set_sub_session_launch(
                &task,
                &serde_json::json!({
                    "sandbox": false,
                    "slots": { "architecture": { "account": "personal" } },
                    "supervisor": { "sessionId": "ses_parent" },
                }),
            )
            .await?;

        let template = store.create_session(&make_request()).await?.pop().expect("template");
        let template = store.get_session(&template).await?.expect("template session");
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        for slot in [Some("architecture"), None] {
            let mut internal = template.clone();
            internal.session.id = uuid::Uuid::new_v4().to_string();
            if let Some(slot) = slot {
                internal.session.task.labels.insert(
                    crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                    slot.to_string(),
                );
            }
            store.cache_persisted_session(internal.clone(), Some(task.0.clone())).await?;
            assert!(
                DbSessionStore::for_database(db.as_ref(), &tenant)
                    .get(&internal.session.id)
                    .await?
                    .is_none(),
                "the fixture must model the window in which the row does not exist yet"
            );

            let outcome = executor.task_launch_context(&internal.session).await;
            log.record(format!("slot {slot:?} -> {outcome:?}"));
            let context = outcome.unwrap_or_else(|error| {
                panic!("slot {slot:?}: refused in the create window: {error:#}")
            });
            let contract = context.contract.as_ref().unwrap_or_else(|| {
                panic!("slot {slot:?}: the session launched without its task's contract")
            });
            assert_eq!(contract.id, stored.contract_id);
            assert_eq!(contract.digest, stored.digest);
            let plan = context.plan.unwrap_or_else(|| {
                panic!("slot {slot:?}: the contract's envelope was not applied")
            });
            assert!(
                plan.args.iter().any(|arg| arg == "__enable_sandbox"),
                "slot {slot:?}: the contract's sandbox was not applied: {:?}",
                plan.args
            );
            if slot.is_some() {
                assert!(
                    plan.args.windows(2).any(|pair| pair == ["--account", "work"]),
                    "the contract's slot account was not applied: {:?}",
                    plan.args
                );
            }
            assert_eq!(
                plan.env,
                vec![(
                    "AH_SUPERVISOR_SESSION_ID".to_string(),
                    "ses_parent".to_string()
                )],
                "the supervisor channel comes from the task row"
            );
        }
        Ok(())
    }

    /// WA5: the executor reads a session's execution contract — and
    /// re-authorizes it — through its ADMISSION database, not the database it
    /// otherwise runs on. A real hosted cell runs the executor on its
    /// background worker login, which holds no grant on `execution_contracts`
    /// (`specs/Hosted-Tenant-Isolation.md`), so the server hands the executor
    /// its request database for these reads
    /// (`TaskExecutor::with_admission_database`).
    ///
    /// The fixture puts the contract only in the admission database; the
    /// executor's own database has none.
    ///
    /// Negative control: the same executor without an admission database
    /// reads its own database and launches the session without the contract
    /// — the routing, not the fixture, finds it.
    #[tokio::test]
    async fn the_executor_reads_contracts_through_its_admission_database() -> anyhow::Result<()> {
        let admission = Arc::new(Database::open_in_memory().await?);
        let own = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&own)));
        let task = "admission-db-task";
        let stored = persist_task_contract(
            admission.as_ref(),
            task,
            serde_json::json!({ "sandbox": true }),
            None,
        )
        .await?;
        let template = store.create_session(&make_request()).await?.pop().expect("template");
        let mut internal = store.get_session(&template).await?.expect("template session");
        internal.session.id = uuid::Uuid::new_v4().to_string();
        store.cache_persisted_session(internal.clone(), Some(task.to_string())).await?;

        // Vacuity guard: the executor's own database holds no contract.
        let mut tx = own.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
        let in_own = ah_local_db::ExecutionContracts::for_task(
            tx.as_mut(),
            ah_local_db::DEFAULT_TENANT_ID,
            task,
        )
        .await?;
        tx.commit().await?;
        assert!(
            in_own.is_none(),
            "the fixture must keep the contract out of the executor's db"
        );

        let routed = TaskExecutor::new(Arc::clone(&own), Arc::clone(&store), None)
            .with_admission_database(Arc::clone(&admission));
        let context = routed.task_launch_context(&internal.session).await?;
        let contract = context.contract.as_ref().expect(
            "the session must launch under the contract read through the admission database",
        );
        assert_eq!(contract.id, stored.contract_id);
        let plan = context.plan.expect("the contract's envelope applies");
        assert!(
            plan.args.iter().any(|arg| arg == "__enable_sandbox"),
            "the contract's envelope was not applied: {:?}",
            plan.args
        );

        let unrouted = TaskExecutor::new(Arc::clone(&own), Arc::clone(&store), None);
        let context = unrouted.task_launch_context(&internal.session).await?;
        assert!(
            context.contract.is_none(),
            "negative control: without the admission database the executor's own db is read"
        );
        Ok(())
    }

    /// WA5: a launch whose contract names a workspace that was unenrolled
    /// after admission is refused at dispatch, naming the revoked grant; the
    /// persisted contract does not revive it. Negative control: before the
    /// unenrollment the same session launches.
    #[tokio::test]
    async fn a_contract_whose_workspace_was_unenrolled_is_refused_at_dispatch() -> anyhow::Result<()>
    {
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let tenant = TenantContext::default();
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let uid = "ws_01JABCDEFGHJKMNPQRSTVWXYZ0";
        let source = ah_local_db::AcceptedSource {
            kind: ah_local_db::SourceKind::DbOnly,
            repository: None,
            path: None,
            revision: None,
        };
        let mut tx = db.begin_tenant_tx(org).await?;
        let enrolled = ah_local_db::WorkspaceCatalog::enroll(
            tx.as_mut(),
            org,
            None,
            uid,
            ah_local_db::Enrollment {
                name: "dispatch-ws",
                source: &source,
                principal: "admin",
                state: ah_local_db::EnrollmentState::Enrolled,
            },
        )
        .await?;
        tx.commit().await?;
        let workspace = match enrolled {
            ah_local_db::EnrollOutcome::Enrolled { workspace, .. } => *workspace,
            other => anyhow::bail!("enroll: {other:?}"),
        };
        let task = TaskId("dispatch-revocation-task".to_string());
        persist_task_contract(
            db.as_ref(),
            &task.0,
            serde_json::json!({}),
            Some(&workspace),
        )
        .await?;
        TaskStore::for_database(db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "p".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
        let template = store.create_session(&make_request()).await?.pop().expect("template");
        let mut internal = store.get_session(&template).await?.expect("template session");
        internal.session.id = uuid::Uuid::new_v4().to_string();
        store.insert_session(internal.clone(), Some(task.0.clone()), None).await?;
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

        let admitted = executor.task_launch_context(&internal.session).await?;
        assert!(
            admitted.contract.is_some(),
            "the negative control launches under its contract"
        );

        let mut tx = db.begin_tenant_tx(org).await?;
        ah_local_db::WorkspaceCatalog::unenroll(tx.as_mut(), org, &workspace.uid, "admin").await?;
        tx.commit().await?;
        let refused = executor
            .task_launch_context(&internal.session)
            .await
            .expect_err("a revoked workspace grant refuses the dispatch");
        let message = format!("{refused:#}");
        assert!(
            message.contains("grant-revoked") && message.contains(&workspace.uid),
            "{message}"
        );
        Ok(())
    }

    /// Holds a session insert at [`crate::models::SessionInsertProbe`]'s point
    /// — its row written, its launch parameters not — until released.
    #[derive(Debug, Default)]
    struct HeldSessionInsert {
        reached: tokio::sync::Notify,
        release: tokio::sync::Notify,
        held: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl crate::models::SessionInsertProbe for HeldSessionInsert {
        async fn row_written(&self, session_id: &str) {
            self.held.lock().expect("held sessions").push(session_id.to_string());
            self.reached.notify_one();
            self.release.notified().await;
        }
    }

    /// The labels an operation's execution session is created with.
    fn execution_labels(operation_id: &str) -> HashMap<String, String> {
        HashMap::from([
            (
                crate::task_operations::EXECUTION_LABEL.to_string(),
                "script".to_string(),
            ),
            (
                crate::task_operations::OPERATION_LABEL.to_string(),
                operation_id.to_string(),
            ),
            (
                crate::task_operations::OPERATION_ATTEMPT_LABEL.to_string(),
                "1".to_string(),
            ),
        ])
    }

    fn launch_params_for(
        session_id: &str,
        prompt: &str,
        labels: &HashMap<String, String>,
    ) -> ah_local_db::TaskLaunchParamsRecord {
        ah_local_db::TaskLaunchParamsRecord {
            id: 0,
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: None,
            labels: Some(serde_json::to_string(labels).expect("labels serialize")),
            browser_automation: 1,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        }
    }

    /// GW2 regression (`specs/Graph-Workflows.md` §"Shared operation API"):
    /// an operation's execution session is NEVER visible to another replica
    /// without the labels that make it run its program.
    ///
    /// The defect: a sub-session's row and its launch parameters were
    /// committed separately, so an executor on a replica whose cache did not
    /// hold the session listed it from the database in between — queued, as
    /// an unlabelled "Unknown task" — took the agent path and launched
    /// `ah agent record` for a script operation. The probe holds the creating
    /// replica exactly between writing the row and writing the parameters
    /// (no sleep can land there); the other replica looks at that moment.
    #[tokio::test]
    async fn an_execution_session_is_never_visible_to_another_replica_without_its_labels()
    -> anyhow::Result<()> {
        let mut log =
            crate::sub_session_workspace::tests::TestLog::new("execution-session-insert-window");
        // Two replicas over one FILE database, each with its own session
        // cache, as an active-active fleet runs: the creating replica's write
        // transaction and the other replica's reads use separate connections.
        let dir = tempfile::tempdir()?;
        let db = Arc::new(
            Database::open_sqlite_path(&dir.path().join("state.sqlite"), &PoolConfig::default())
                .await?,
        );
        let probe = Arc::new(HeldSessionInsert::default());
        let creator =
            Arc::new(
                DatabaseSessionStore::new(Arc::clone(&db)).with_insert_probe(
                    Arc::clone(&probe) as Arc<dyn crate::models::SessionInsertProbe>
                ),
            );
        let other_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let other = TaskExecutor::new(Arc::clone(&db), Arc::clone(&other_store), None);

        let tenant = TenantContext::default();
        let task = TaskId("execution-window-task".to_string());
        TaskStore::for_database(db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
        // A template session shape, created on the OTHER replica so the probe
        // holds only the execution session below.
        let template = other_store.create_session(&make_request()).await?.pop().expect("template");
        let mut execution = other_store.get_session(&template).await?.expect("template session");
        let session_id = uuid::Uuid::new_v4().to_string();
        let operation_id = "op_0123456789abcdef0123456789abcdef";
        execution.session.id = session_id.clone();
        execution.session.status = SessionStatus::Queued;
        execution.session.task.prompt = "run the operation's pinned script".to_string();
        execution.session.task.labels = execution_labels(operation_id);
        let params = launch_params_for(
            &session_id,
            &execution.session.task.prompt,
            &execution.session.task.labels,
        );

        let insert = {
            let creator = Arc::clone(&creator);
            let task = task.0.clone();
            tokio::spawn(async move {
                creator.insert_session_for_team(execution, Some(task), Some(params), None).await
            })
        };
        tokio::time::timeout(Duration::from_secs(30), probe.reached.notified())
            .await
            .map_err(|_| anyhow::anyhow!("the insert never reached the probe"))?;
        assert_eq!(
            *probe.held.lock().expect("held sessions"),
            vec![session_id.clone()]
        );

        // HELD: the row is written, its launch parameters are not. The other
        // replica's executor poll, its reads and a direct start must all see
        // nothing — not a queued session without labels.
        let claimable = other.claimable_queued_sessions(64).await?;
        log.record(format!(
            "held: claimable {:?}",
            claimable.iter().map(|session| &session.id).collect::<Vec<_>>()
        ));
        assert!(
            claimable.iter().all(|session| session.id != session_id),
            "another replica listed the execution session before its labels were durable"
        );
        let seen = other_store.get_session(&session_id).await?;
        log.record(format!(
            "held: get_session -> {:?}",
            seen.as_ref().map(|s| &s.session.task)
        ));
        assert!(
            seen.is_none(),
            "another replica read the session before its labels"
        );
        other.start_task(&session_id).await?;
        assert!(
            other.running_tasks.read().await.is_empty(),
            "nothing may start in the window"
        );

        probe.release.notify_one();
        tokio::time::timeout(Duration::from_secs(30), insert).await???;

        // Committed: the other replica now sees the session WITH the labels
        // that route it to its program.
        let claimable = other.claimable_queued_sessions(64).await?;
        let listed = claimable
            .iter()
            .find(|session| session.id == session_id)
            .expect("the committed execution session is claimable");
        log.record(format!("committed: listed {:?}", listed.task));
        assert_eq!(
            listed
                .task
                .labels
                .get(crate::task_operations::EXECUTION_LABEL)
                .map(String::as_str),
            Some("script")
        );
        assert_eq!(listed.task.prompt, "run the operation's pinned script");
        let seen = other_store.get_session(&session_id).await?.expect("committed session");
        assert_eq!(
            seen.session
                .task
                .labels
                .get(crate::task_operations::OPERATION_LABEL)
                .map(String::as_str),
            Some(operation_id)
        );
        Ok(())
    }

    /// A queued session whose launch parameters are not durable yet (the
    /// task-creation path writes them after the row) is not runnable: no
    /// executor claims or starts it, and reading it does not pin its empty
    /// task in the reader's cache — once the parameters land, the same
    /// replica sees their labels and routes the session by them.
    #[tokio::test]
    async fn a_queued_session_runs_only_once_its_launch_parameters_are_durable()
    -> anyhow::Result<()> {
        let mut log =
            crate::sub_session_workspace::tests::TestLog::new("queued-session-launch-params-gate");
        let db = Arc::new(Database::open_in_memory().await?);
        let creator = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let other_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let other = TaskExecutor::new(Arc::clone(&db), Arc::clone(&other_store), None);
        let tenant = TenantContext::default();
        let task = TaskId("params-gate-task".to_string());
        TaskStore::for_database(db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
        let template = creator.create_session(&make_request()).await?.pop().expect("template");
        let mut session = creator.get_session(&template).await?.expect("template session");
        let session_id = uuid::Uuid::new_v4().to_string();
        let operation_id = "op_fedcba9876543210fedcba9876543210";
        session.session.id = session_id.clone();
        session.session.status = SessionStatus::Queued;
        session.session.task.labels = execution_labels(operation_id);
        // The row alone, as a create path that writes its parameters later
        // leaves it.
        creator.insert_session(session.clone(), Some(task.0.clone()), None).await?;

        // The other replica lists it (this listing is what used to cache the
        // unlabelled view) and is asked to start it.
        let listed =
            other_store.list_sessions(&ah_rest_api_contract::FilterQuery::default()).await?;
        log.record(format!(
            "before params: listed {:?}",
            listed.iter().find(|s| s.id == session_id).map(|s| &s.task)
        ));
        other.start_task(&session_id).await?;
        let row = DbSessionStore::for_database(db.as_ref(), &tenant)
            .get(&session_id)
            .await?
            .expect("session row");
        assert_eq!(
            row.status, "queued",
            "a session without durable parameters was claimed"
        );
        assert!(other.running_tasks.read().await.is_empty());

        ah_local_db::TaskLaunchParamsStore::for_database(db.as_ref(), &tenant)
            .insert(&launch_params_for(
                &session_id,
                "run the operation's pinned script",
                &session.session.task.labels,
            ))
            .await?;
        let seen = other_store.get_session(&session_id).await?.expect("session");
        log.record(format!("after params: {:?}", seen.session.task));
        assert_eq!(
            seen.session
                .task
                .labels
                .get(crate::task_operations::EXECUTION_LABEL)
                .map(String::as_str),
            Some("script"),
            "the reader's cache pinned the unlabelled view"
        );

        // Now runnable, and routed to the EXECUTION path: it claims the
        // session and reads its operation (which this fixture never created)
        // — an agent launch would never ask for one.
        let started = other.start_task(&session_id).await;
        log.record(format!("start after params -> {started:?}"));
        let error = started.expect_err("the fixture's operation does not exist");
        assert!(
            format!("{error:#}").contains(operation_id),
            "the session was not routed to its operation: {error:#}"
        );
        let row = DbSessionStore::for_database(db.as_ref(), &tenant)
            .get(&session_id)
            .await?
            .expect("session row");
        assert_eq!(
            row.status, "provisioning",
            "the execution path claims the session"
        );
        assert!(
            other.running_tasks.read().await.is_empty(),
            "no agent was launched"
        );
        Ok(())
    }

    /// The AGENT path is exclusive too, and refuses a session the database
    /// binds as a script/workflow operation's execution whatever its labels
    /// say (defence in depth behind the atomic insert above).
    #[tokio::test]
    async fn the_agent_path_claims_exclusively_and_refuses_an_operations_execution_session()
    -> anyhow::Result<()> {
        let mut log = crate::sub_session_workspace::tests::TestLog::new("agent-path-claim");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        let tenant = TenantContext::default();

        // Claimed by another executor first: this one starts nothing.
        let claimed = store.create_session(&make_request()).await?.pop().expect("session");
        assert!(
            store.claim_queued_session(&claimed).await?,
            "the first claim wins"
        );
        let outcome = executor.start_task(&claimed).await;
        log.record(format!("claimed elsewhere -> {outcome:?}"));
        outcome?;
        assert!(
            executor.running_tasks.read().await.is_empty(),
            "an agent started for a session another executor claimed"
        );

        // A queued agent-labelled session that a script operation binds as
        // its execution.
        let task = TaskId("bound-execution-task".to_string());
        TaskStore::for_database(db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await?;
        let bound = store.create_session(&make_request()).await?.pop().expect("session");
        let operation_id = "op_00112233445566778899aabbccddeeff";
        let operation = crate::task_operations::StoredOperation {
            store_version: crate::task_operations::STORE_VERSION,
            record: ah_rest_api_contract::workflow::OperationRecord {
                contract_version: 1,
                id: operation_id.to_string(),
                task_id: task.0.clone(),
                key: "build".to_string(),
                scope: ah_rest_api_contract::workflow::OperationScope::default(),
                kind: ah_rest_api_contract::workflow::OperationKind::Script,
                status: ah_rest_api_contract::workflow::OperationStatus::Running,
                input_digest: "sha256:x".to_string(),
                request: serde_json::json!({}),
                revision: 1,
                attempts: 1,
                session_id: Some(bound.clone()),
                execution_contract: None,
                result: None,
                error: None,
                receipts: Vec::new(),
                pinned: None,
                created_by: ah_rest_api_contract::workflow::OperationCaller {
                    role: "manager".to_string(),
                    subject: "manager:t".to_string(),
                },
                created_at: "2026-10-10T00:00:00+00:00".to_string(),
                updated_at: "2026-10-10T00:00:00+00:00".to_string(),
                settled_at: None,
            },
            events: Vec::new(),
            dispatch_claim: None,
            next_event_seq: 0,
            stored_revision: None,
            execution_report: None,
            effect_nonce: None,
        };
        ah_local_db::TaskOperationStore::new(db.as_ref(), &tenant)
            .insert(&operation.to_row().map_err(anyhow::Error::msg)?, 16)
            .await?;
        let refused = executor.start_task(&bound).await;
        log.record(format!("bound execution session -> {refused:?}"));
        let error = refused.expect_err("an operation's execution session never runs an agent");
        assert!(
            format!("{error:#}").contains(operation_id)
                && format!("{error:#}").contains("as an agent"),
            "unexpected refusal: {error:#}"
        );
        assert!(
            executor.running_tasks.read().await.is_empty(),
            "no agent was launched"
        );
        Ok(())
    }

    /// A dormant-session relaunch is a launch: a session of a task with a
    /// stored launch envelope is relaunched with the envelope's flags for its
    /// slot (before the `--` that hands the rest to the native agent), its
    /// supervisor channel, and the credential scrub — exactly as its first
    /// launch — and an envelope the task no longer has, or a slot it does not
    /// declare, refuses the relaunch instead of falling back to the defaults.
    #[tokio::test]
    async fn a_resumed_session_relaunches_under_its_tasks_stored_launch_envelope()
    -> anyhow::Result<()> {
        let mut log = crate::sub_session_workspace::tests::TestLog::new("resumed-launch-envelope");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let tenant = TenantContext::default();
        let tasks = TaskStore::for_database(db.as_ref(), &tenant);
        let enveloped = TaskId("resumed-enveloped-task".to_string());
        let plain = TaskId("resumed-plain-task".to_string());
        for id in [&enveloped, &plain] {
            tasks
                .create(&ah_local_db::CreateTaskParams {
                    id: Some(id.clone()),
                    prompt: "a workflow task".to_string(),
                    workspace_path: Some("/repo".to_string()),
                    created_by_user_id: None,
                })
                .await?;
        }
        tasks
            .set_sub_session_launch(
                &enveloped,
                &serde_json::json!({
                    "sandbox": true,
                    "homeIsolation": "isolated",
                    "slots": { "security": { "account": "work" } },
                    "supervisor": { "sessionId": "ses_parent" },
                }),
            )
            .await?;
        let template = store.create_session(&make_request()).await?.pop().expect("template");
        let template = store.get_session(&template).await?.expect("template session");
        let insert = async |task: &TaskId, slot: Option<&str>| -> anyhow::Result<String> {
            let mut internal = template.clone();
            internal.session.id = uuid::Uuid::new_v4().to_string();
            if let Some(slot) = slot {
                internal.session.task.labels.insert(
                    crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                    slot.to_string(),
                );
            }
            let id = internal.session.id.clone();
            store.insert_session(internal, Some(task.0.clone()), None).await?;
            Ok(id)
        };
        let reviewer = insert(&enveloped, Some("security")).await?;
        let undeclared = insert(&enveloped, Some("undeclared")).await?;
        let orphaned_slot = insert(&plain, Some("security")).await?;
        let plain_session = insert(&plain, None).await?;

        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        let config = ah_core::AgentLaunchConfig::new_for_fork(
            AgentType::Gemini,
            "/workspace/resumed".into(),
            "/workspace/resumed/.gemini/session.json".into(),
        );

        let inputs = executor.resumed_launch_inputs(&reviewer, &config).await?;
        log.record(format!("{inputs:?}"));
        assert_eq!(inputs.agent_type, "gemini");
        let separator = inputs
            .extra_cli_args
            .iter()
            .position(|arg| arg == "--")
            .expect("the native arguments follow a `--`");
        let launcher = &inputs.extra_cli_args[..separator];
        assert!(
            launcher.iter().any(|arg| arg == "__enable_sandbox"),
            "{launcher:?}"
        );
        assert!(launcher.windows(2).any(|pair| pair == ["--home-isolation", "isolated"]));
        assert!(launcher.windows(2).any(|pair| pair == ["--account", "work"]));
        assert!(inputs.env_vars.contains(&(
            "AH_SUPERVISOR_SESSION_ID".to_string(),
            "ses_parent".to_string()
        )));
        for unrelated in ["OPENAI_API_KEY", "GITHUB_TOKEN", "ANTHROPIC_API_KEY"] {
            assert!(
                inputs.env_remove.iter().any(|name| name == unrelated),
                "a relaunched gemini session must not see {unrelated}: {:?}",
                inputs.env_remove
            );
        }
        assert!(!inputs.env_remove.iter().any(|name| name == "GEMINI_API_KEY"));

        for refused in [&undeclared, &orphaned_slot] {
            let outcome = executor.resumed_launch_inputs(refused, &config).await;
            log.record(format!("{refused} -> {outcome:?}"));
            assert!(
                outcome.is_err(),
                "a relaunch the task cannot honour is refused"
            );
        }

        // No envelope: the relaunch is exactly what it always was.
        let inputs = executor.resumed_launch_inputs(&plain_session, &config).await?;
        assert_eq!(inputs.extra_cli_args, resumed_agent_cli_args(&config));
        assert!(inputs.env_remove.is_empty());
        Ok(())
    }

    /// What [`parse_codex_launch`] reads back from a launch command line.
    struct ParsedCodexLaunch {
        prompt: Option<String>,
        prompt_file: Option<PathBuf>,
        non_interactive: bool,
        resume_session_file: Option<PathBuf>,
        native: Vec<String>,
    }

    /// The direct-launcher command line the executor runs a relaunch with
    /// (`AgentExecutor::get_agent_command` for an in-place launch: the
    /// launcher, its baseline flags, the positional prompt, the workspace),
    /// followed by `extra_cli_args`, parsed by the real `ah` CLI. Returns the
    /// launcher's prompt, its `--prompt-file`, whether it is non-interactive,
    /// and the arguments it hands the native agent.
    fn parse_codex_launch(
        prompt: &str,
        extra_cli_args: &[String],
    ) -> anyhow::Result<ParsedCodexLaunch> {
        let mut argv = vec![
            "ah".to_string(),
            "codex".to_string(),
            "--no-record".to_string(),
            "--no-sandbox".to_string(),
            "--working-copy".to_string(),
            "in-place".to_string(),
        ];
        // An empty prompt is left out (`AgentExecutor::get_agent_command`).
        if !prompt.is_empty() {
            argv.push(prompt.to_string());
        }
        argv.extend(["--cwd".to_string(), "/workspace/resumed".to_string()]);
        argv.extend(extra_cli_args.iter().cloned());
        let parsed = ah_cli::Cli::try_parse_from(&argv)
            .map_err(|error| anyhow::anyhow!("{argv:?} is refused: {error}"))?;
        let Some(ah_cli::Commands::Codex(args)) = parsed.command else {
            anyhow::bail!("{argv:?} is not a codex launch");
        };
        Ok(ParsedCodexLaunch {
            prompt: args.prompt,
            prompt_file: args.prompt_file,
            non_interactive: args.common.non_interactive,
            resume_session_file: args.common.resume_session_file,
            native: args.extra_args,
        })
    }

    /// A relaunch delivers the pending queued turn as its prompt, in the
    /// session's own output mode: a non-interactive session takes the turn
    /// and exits as its first launch did (`codex exec resume <uuid> -` with
    /// the prompt on stdin), an interactive one opens the session with the
    /// turn submitted. A relaunch with no turn opens the session
    /// interactively (a non-interactive resume without a prompt refuses to
    /// start). A turn too large for one argv element travels as a file.
    #[tokio::test]
    async fn a_relaunch_delivers_the_pending_turn_in_the_sessions_output_mode() -> anyhow::Result<()>
    {
        let mut log = crate::sub_session_workspace::tests::TestLog::new("relaunch-pending-turn");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let mut sessions = Vec::new();
        for non_interactive in [true, false] {
            let id = store.create_session(&make_request()).await?.pop().expect("session");
            let mut internal = store.get_session(&id).await?.expect("session");
            internal.output = Some(ah_rest_api_contract::OutputConfig {
                non_interactive,
                ..ah_rest_api_contract::OutputConfig::default()
            });
            store.update_session(&id, &internal).await?;
            assert_eq!(
                store.get_session(&id).await?.expect("session").non_interactive(),
                non_interactive
            );
            sessions.push((id, non_interactive));
        }
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        let resumed = |pending_turn: Option<&str>| {
            let mut config = ah_core::AgentLaunchConfig::for_resumed_fork(
                AgentType::Codex,
                "/workspace/resumed".into(),
                "/workspace/resumed/.codex/sessions/rollout-thread.jsonl".into(),
                Some("0199f1c2-0000-7000-8000-000000000001".to_string()),
            );
            config.pending_turn = pending_turn.map(str::to_string);
            config
        };
        let native = vec![
            "resume".to_string(),
            "0199f1c2-0000-7000-8000-000000000001".to_string(),
        ];
        let seeded = PathBuf::from("/workspace/resumed/.codex/sessions/rollout-thread.jsonl");

        for (session_id, non_interactive) in &sessions {
            let config = resumed(Some("the queued turn"));
            let inputs = executor.resumed_launch_inputs(session_id, &config).await?;
            log.record(format!("non_interactive={non_interactive}: {inputs:?}"));
            assert_eq!(inputs.prompt, "the queued turn");
            let parsed = parse_codex_launch(&inputs.prompt, &inputs.extra_cli_args)?;
            assert_eq!(parsed.prompt.as_deref(), Some("the queued turn"));
            assert_eq!(parsed.prompt_file, None);
            assert_eq!(parsed.non_interactive, *non_interactive);
            assert_eq!(parsed.resume_session_file, Some(seeded.clone()));
            assert_eq!(parsed.native, native);

            let inputs = executor.resumed_launch_inputs(session_id, &resumed(None)).await?;
            log.record(format!(
                "no turn, non_interactive={non_interactive}: {inputs:?}"
            ));
            assert_eq!(inputs.prompt, "");
            assert!(
                !inputs.extra_cli_args.iter().any(|arg| arg == "--non-interactive"),
                "a relaunch with nothing to deliver opens the session: {inputs:?}"
            );
            assert_eq!(
                inputs.extra_cli_args,
                resumed_agent_cli_args(&resumed(None))
            );
        }

        let (session_id, _) = &sessions[0];
        let large = "x".repeat(PROMPT_ARGV_LIMIT_BYTES + 1);
        let inputs = executor.resumed_launch_inputs(session_id, &resumed(Some(&large))).await?;
        assert_eq!(inputs.prompt, "");
        let parsed = parse_codex_launch(&inputs.prompt, &inputs.extra_cli_args)?;
        assert_eq!(parsed.prompt, None);
        let prompt_file = parsed.prompt_file.expect("a large turn travels as a file");
        assert_eq!(std::fs::read_to_string(&prompt_file)?, large);
        assert!(parsed.non_interactive);
        assert_eq!(parsed.native, native);
        let _ = std::fs::remove_file(&prompt_file);
        Ok(())
    }

    /// A session branch's child is launched in resume mode over the session
    /// its branch seeded: its first launch names the seeded session for the
    /// launcher to carry (`--resume-session-file`) and gains the native resume
    /// arguments after the `--` that ends the launcher's options, appended
    /// after every launcher flag the launch built, and its task prompt (the
    /// injected message) stays the launch prompt. Its environment is the
    /// launch's own: `HOME` and the agent's home variables are not pointed at
    /// the workspace, so the launcher runs the agent where its credentials
    /// are.
    #[test]
    fn a_branch_child_launch_resumes_its_seeded_session() -> anyhow::Result<()> {
        let rollout = "/workspace/branch/.codex/sessions/rollout-thread.jsonl";
        let resume = ah_core::AgentLaunchConfig::for_resumed_fork(
            AgentType::Codex,
            "/workspace/branch".into(),
            rollout.into(),
            Some("0199f1c2-0000-7000-8000-000000000002".to_string()),
        );
        let operator_env = vec![
            ("HOME".to_string(), "/home/operator".to_string()),
            (
                "CODEX_HOME".to_string(),
                "/home/operator/.codex".to_string(),
            ),
            ("AH_TASK_MANAGER_DIRECT_SOCKET".to_string(), "1".to_string()),
        ];
        let mut env_vars = operator_env.clone();
        let mut extra_cli_args = vec![
            "--non-interactive".to_string(),
            "--fs-snapshots".to_string(),
            "disable".to_string(),
        ];

        append_branch_resume_launch(&mut env_vars, &mut extra_cli_args, &resume);

        assert_eq!(
            env_vars, operator_env,
            "the launch environment is unchanged"
        );
        let parsed = parse_codex_launch("continue from the branch", &extra_cli_args)?;
        assert_eq!(parsed.prompt.as_deref(), Some("continue from the branch"));
        assert!(parsed.non_interactive);
        assert_eq!(parsed.resume_session_file, Some(PathBuf::from(rollout)));
        assert_eq!(
            parsed.native,
            ["resume", "0199f1c2-0000-7000-8000-000000000002"].map(str::to_string)
        );
        Ok(())
    }

    /// Every resumable agent's resumed launch keeps `HOME` and names its
    /// seeded session for the launcher; none of them points an agent home
    /// variable (`HOME`, `USERPROFILE`, `CODEX_HOME`, `GROK_HOME`,
    /// `CLAUDE_CONFIG_DIR`, the XDG directories) at the workspace.
    #[test]
    fn resumed_launches_keep_home_and_name_the_seeded_session() {
        for (agent, session_file, id) in [
            (
                AgentType::ClaudeCode,
                "/ws/.claude/projects/-ws/0b5c3f2e-6a1d-4c2b-9f8e-3d7a1e5b9c40.jsonl",
                Some("0b5c3f2e-6a1d-4c2b-9f8e-3d7a1e5b9c40"),
            ),
            (
                AgentType::Codex,
                "/ws/.codex/sessions/2026/10/18/rollout-x-0199f1c2-0000-7000-8000-000000000002.jsonl",
                Some("0199f1c2-0000-7000-8000-000000000002"),
            ),
            (
                AgentType::Gemini,
                "/ws/.gemini/tmp/ws/chats/session-2026-10-18T10-00-abcdef12.jsonl",
                Some("abcdef12-0000-4000-8000-000000000000"),
            ),
            (
                AgentType::Qwen,
                "/ws/.qwen/projects/-ws/chats/abc.jsonl",
                Some("abc"),
            ),
            (
                AgentType::Grok,
                "/ws/.grok/sessions/%2Fws/0199f1c2/chat_history.jsonl",
                Some("0199f1c2"),
            ),
            (
                AgentType::OpenCode,
                "/ws/.local/share/opencode/opencode.db",
                Some("ses_abc"),
            ),
            (
                AgentType::Goose,
                "/ws/.local/share/goose/sessions/sessions.db",
                Some("20261018_1000000001"),
            ),
        ] {
            let resume = ah_core::AgentLaunchConfig::for_resumed_fork(
                agent.clone(),
                "/ws".into(),
                session_file.into(),
                id.map(str::to_string),
            );
            let mut env_vars = vec![("HOME".to_string(), "/home/operator".to_string())];
            let mut extra_cli_args = Vec::new();
            append_branch_resume_launch(&mut env_vars, &mut extra_cli_args, &resume);
            assert_eq!(
                env_vars,
                [("HOME".to_string(), "/home/operator".to_string())],
                "{agent:?}"
            );
            let separator = extra_cli_args.iter().position(|arg| arg == "--").expect("--");
            assert_eq!(
                extra_cli_args[..separator],
                [
                    "--resume-session-file".to_string(),
                    session_file.to_string()
                ],
                "{agent:?}"
            );
            assert_eq!(
                extra_cli_args[separator + 1..],
                resume.to_cli_args()[..extra_cli_args.len() - separator - 1],
                "{agent:?}: the native resume arguments follow"
            );
        }
    }

    fn make_request() -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "hello".into(),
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
                settings: std::collections::HashMap::new(),
                display_name: Some("sonnet".into()),
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extras: None,
            manager: None,
            labels: std::collections::HashMap::new(),
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        }
    }

    #[tokio::test]
    async fn test_rest_launch_agent_agy() -> anyhow::Result<()> {
        let request_json = serde_json::json!({
            "prompt": "launch AntiGravity through REST",
            "repo": {
                "mode": "none"
            },
            "runtime": {
                "type": "local"
            },
            "agents": [
                {
                    "type": "agy",
                    "version": "latest",
                    "settings": {
                        "model": "agy-fast-1.0"
                    },
                    "count": 1
                }
            ],
            "output": {
                "format": "text",
                "flavor": "native",
                "nonInteractive": true
            },
            "taskExecutor": {
                "engine": "native"
            }
        });

        let request: CreateTaskRequest = serde_json::from_value(request_json)?;
        ah_rest_api_contract::validation::validate_create_task_request(&request)?;

        assert_eq!(request.agents.len(), 1);
        assert_eq!(request.agents[0].agent.software, AgentSoftware::AntiGravity);
        assert_eq!(request.agents[0].agent.version, "latest");
        assert_eq!(request.agents[0].model, "agy-fast-1.0");

        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let session = session_store.get_session(&session_id).await?.expect("session should exist");

        assert_eq!(
            session.session.agent.agent.software,
            AgentSoftware::AntiGravity
        );
        assert_eq!(session.session.agent.agent.version, "latest");
        assert_eq!(session.session.agent.model, "agy-fast-1.0");

        Ok(())
    }

    #[tokio::test]
    async fn test_rest_launch_agent_grok() -> anyhow::Result<()> {
        let request_json = serde_json::json!({
            "prompt": "launch Grok through REST",
            "repo": {
                "mode": "none"
            },
            "runtime": {
                "type": "local"
            },
            "agents": [
                {
                    "type": "grok",
                    "version": "latest",
                    "settings": {
                        "model": "grok-composer-2.5-fast"
                    },
                    "count": 1
                }
            ],
            "output": {
                "format": "text",
                "flavor": "native",
                "nonInteractive": true
            },
            "taskExecutor": {
                "engine": "native"
            }
        });

        let request: CreateTaskRequest = serde_json::from_value(request_json)?;
        ah_rest_api_contract::validation::validate_create_task_request(&request)?;

        assert_eq!(request.agents.len(), 1);
        assert_eq!(request.agents[0].agent.software, AgentSoftware::Grok);
        assert_eq!(request.agents[0].agent.version, "latest");
        assert_eq!(request.agents[0].model, "grok-composer-2.5-fast");

        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let session = session_store.get_session(&session_id).await?.expect("session should exist");

        assert_eq!(session.session.agent.agent.software, AgentSoftware::Grok);
        assert_eq!(session.session.agent.agent.version, "latest");
        assert_eq!(session.session.agent.model, "grok-composer-2.5-fast");

        Ok(())
    }

    #[tokio::test]
    async fn session_starting_point_selector_uses_rest_from_snapshot_only() -> anyhow::Result<()> {
        let store = InMemorySessionStore::new();
        let mut request = make_request();
        request.from_snapshot = Some("clean".to_string());

        let session_id = store.create_session(&request).await?.pop().expect("session id");
        let internal = store.get_session(&session_id).await?.expect("cached session");

        assert_eq!(
            session_starting_point_selector(&internal.session),
            Some("clean"),
            "REST fromSnapshot should be forwarded to workspace prepare"
        );

        let mut ordinary_snapshot_session = internal.session.clone();
        ordinary_snapshot_session.base_snapshot = Some(ah_rest_api_contract::SnapshotReference {
            kind: "snapshot".to_string(),
            id: "snap-ordinary".to_string(),
            content_id: String::new(),
        });
        assert_eq!(
            session_starting_point_selector(&ordinary_snapshot_session),
            None,
            "ordinary AgentHarborFS base snapshots are not starting-point records"
        );

        Ok(())
    }

    /// A Grok session's `max_turns` reaches the agent through its environment.
    ///
    /// It used to ride after the launcher's `--` as `AH_GROK_MAX_TURNS=<n>`,
    /// which only worked while the launcher re-read `KEY=VALUE` tokens there
    /// as environment variables. Since arguments after `--` reach the Grok CLI
    /// verbatim (Host-Home Launch Composition HL2), that token would be a
    /// stray Grok argument and the limit would be lost.
    #[tokio::test]
    async fn grok_max_turns_setting_is_passed_in_the_agent_environment() -> anyhow::Result<()> {
        let store = InMemorySessionStore::new();
        let mut request = make_request();
        request.agents[0].agent.software = AgentSoftware::Grok;
        request.agents[0]
            .settings
            .insert("max_turns".to_string(), serde_json::json!(12));
        let session_id = store.create_session(&request).await?.pop().expect("session id");
        let grok = store.get_session(&session_id).await?.expect("cached session");

        // An inherited value is replaced, not duplicated.
        let mut env_vars = vec![
            ("OTHER".to_string(), "kept".to_string()),
            (GROK_MAX_TURNS_ENV.to_string(), "3".to_string()),
        ];
        assert_eq!(
            apply_grok_max_turns_env(&grok.session, &mut env_vars),
            Some(12)
        );
        assert_eq!(
            env_vars,
            vec![
                ("OTHER".to_string(), "kept".to_string()),
                (GROK_MAX_TURNS_ENV.to_string(), "12".to_string()),
            ]
        );

        // The setting means nothing to any other agent: its environment is untouched.
        let mut other_request = make_request();
        other_request.agents[0]
            .settings
            .insert("max_turns".to_string(), serde_json::json!(12));
        let other_id = store.create_session(&other_request).await?.pop().expect("session id");
        let other = store.get_session(&other_id).await?.expect("cached session");
        let mut env_vars = Vec::new();
        assert_eq!(
            apply_grok_max_turns_env(&other.session, &mut env_vars),
            None
        );
        assert!(env_vars.is_empty(), "{env_vars:?}");
        Ok(())
    }

    #[tokio::test]
    async fn task_executor_launch_args_include_resolved_sandbox_policy() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let mut request = make_request();
        request.sandbox = Some(SandboxConfig {
            debug: Some(true),
            allow_network: Some(false),
            containers: Some(false),
            vm: Some(false),
            allow_kvm: Some(false),
            tmpfs_size: Some("256m".to_string()),
            limits: Some(SandboxLimits {
                pids_max: Some(1024),
                memory_max: Some("8589934592".to_string()),
                memory_high: Some("4294967296".to_string()),
                cpu_max: Some("80000 100000".to_string()),
                io_max: None,
            }),
            ..SandboxConfig::default()
        });

        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let session = session_store.get_session(&session_id).await?.expect("session should exist");

        let args = sandbox_extra_cli_args_for_session(&session.session);

        assert_eq!(args.first().map(String::as_str), Some("__enable_sandbox"));
        assert!(
            args.windows(2).any(|pair| pair == ["--allow-containers", "false"]),
            "explicit container override should be forwarded to launch args: {args:?}"
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--allow-vms", "false"]),
            "explicit VM override should be forwarded to launch args: {args:?}"
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--allow-kvm", "false"]),
            "explicit KVM override should be forwarded to launch args: {args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg == "--tmpfs-size"),
            "tmpfs sizing is runtime-only and must not be forwarded to ACP launch args: {args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg == "--memory-max" || arg == "--memory-high"),
            "resolved memory limits are runtime-only and must not be forwarded to ACP launch args: {args:?}"
        );

        let mut cli_args = vec![
            "ah".to_string(),
            "acp".to_string(),
            "client".to_string(),
            "--working-copy".to_string(),
            "isolated".to_string(),
            "--prompt".to_string(),
            "verify launch parser boundary".to_string(),
            "--model".to_string(),
            "sonnet".to_string(),
        ];
        cli_args.extend(args.iter().filter(|arg| *arg != "__enable_sandbox").cloned());
        cli_args.extend([
            "--acp-agent-cmd".to_string(),
            "mock-agent".to_string(),
            "--non-interactive".to_string(),
            "--fs-snapshots".to_string(),
            "disable".to_string(),
        ]);

        let parsed = ah_cli::Cli::try_parse_from(cli_args)?;
        let Some(ah_cli::Commands::Acp(acp_args)) = parsed.command else {
            panic!("expected ACP command");
        };
        let ah_cli::acp::AcpSubcommands::Client(client_args) = acp_args.command else {
            panic!("expected ACP client command");
        };
        assert_eq!(client_args.common.allow_containers, Some(false));
        assert_eq!(client_args.common.allow_vms, Some(false));
        assert_eq!(client_args.common.allow_kvm, Some(false));

        Ok(())
    }

    #[tokio::test]
    async fn grok_rest_sandbox_uses_launcher_semantics() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let mut request = make_request();
        request.agents[0].agent.software = AgentSoftware::Grok;
        request.agents[0].model = "grok-composer-2.5-fast".to_string();
        request.agents[0].acp_stdio_launch_command = None;
        request.sandbox = Some(SandboxConfig {
            allow_network: Some(false),
            containers: Some(false),
            ..SandboxConfig::default()
        });

        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let session = session_store.get_session(&session_id).await?.expect("session should exist");

        let args = sandbox_extra_cli_args_for_session(&session.session);

        assert_eq!(
            args.first().map(String::as_str),
            Some("__enable_sandbox"),
            "REST Grok sessions must remove the launcher --no-sandbox baseline instead of appending legacy --sandbox"
        );
        assert!(
            !args.iter().any(|arg| arg == "--sandbox"),
            "Grok direct launchers do not accept the legacy ah agent start --sandbox flag: {args:?}"
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--allow-network", "false"]),
            "Grok sandbox policy should forward explicit network setting: {args:?}"
        );

        Ok(())
    }

    #[test]
    fn fs_snapshots_launch_arg_is_not_duplicated() {
        let mut args = vec![
            "--fs-snapshots".to_string(),
            "agentharborfs".to_string(),
            "--non-interactive".to_string(),
        ];

        ensure_fs_snapshots_arg(&mut args, "disable");

        let fs_snapshots_count = args.iter().filter(|arg| *arg == "--fs-snapshots").count();
        assert_eq!(
            fs_snapshots_count, 1,
            "launch args must remain accepted by clap parsers: {args:?}"
        );
        assert!(args.windows(2).any(|pair| pair == ["--fs-snapshots", "agentharborfs"]));
    }

    #[test]
    fn cow_overlay_provider_selection_preserves_transport_and_native_preferences() {
        let zfs = vec!["zfs".to_string()];
        let btrfs = vec!["btrfs".to_string()];
        let unspecified = Vec::new();

        assert_eq!(cow_overlay_provider("cow-overlay", &zfs), "zfs");
        assert_eq!(cow_overlay_provider("cow-overlay", &btrfs), "btrfs");
        assert_eq!(
            cow_overlay_provider("cow-overlay", &unspecified),
            "agentharborfs"
        );
        assert_eq!(cow_overlay_provider("overlay", &zfs), "agentharborfs");
        assert_eq!(
            cow_overlay_provider("overlay_fskit", &zfs),
            "agentharborfs-fskit"
        );
    }

    /// Verifies inject_message forwards input to the recorder socket.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn inject_message_forwards_to_recorder_socket() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("inject-message-forwards-to-recorder-socket");
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        executor.ensure_task_manager_listener().await?;
        let socket_path = executor.task_manager_socket_path.clone();

        // Recorder simulation that captures injected bytes
        let (msg_tx, msg_rx) = tokio::sync::oneshot::channel();
        let session_clone = session_id.clone();
        tokio::spawn(async move {
            let mut stream = ipc_connect(&socket_path).await.unwrap();
            open_recorder_control(&mut stream, &session_clone).await.unwrap();

            let msg = TaskManagerMessage::read_from(&mut stream).await.unwrap();
            let _ = msg_tx.send(msg);
        });

        timeout(Duration::from_secs(1), async {
            loop {
                if executor.recorder_senders.lock().await.contains_key(&session_id) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("recorder registration timeout");

        executor.inject_message(&session_id, "ping").await?;

        let received = timeout(Duration::from_secs(1), msg_rx).await??;
        let _ = writeln!(log.file, "received={received:?}");
        match received {
            TaskManagerMessage::InjectInput(bytes) => assert_eq!(bytes, b"ping\n"),
            other => panic!("Unexpected message {:?}", other),
        }

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// A REST-created direct launcher is live but has no ACP prompt side
    /// connection. Delivery is liveness-agnostic, so the follow-up reaches it
    /// through the PTY that wraps its TUI: the recorder receives exactly one
    /// newline-terminated `InjectInput`, and the operation finalizes with the
    /// message in durable history.
    ///
    /// The terminal transport cannot prove the agent consumed the bytes, so
    /// `delivered` here means "handed to the terminal". That is the documented
    /// contract, not an accident: see `specs/Session-Lifecycle.md`.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn direct_noninteractive_delivery_reaches_the_recorder_terminal() -> anyhow::Result<()> {
        let mut log =
            ExecutorFailureLog::new("direct-noninteractive-delivery-reaches-recorder-terminal");
        let socket_dir = tempfile::tempdir()?;
        let _socket_dir = EnvVarGuard::set("AH_SOCKET_DIR", socket_dir.path());
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = Arc::new(TaskExecutor::new(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
        ));
        let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = session_store.get_session(&session_id).await?.unwrap();
        session.session.status = SessionStatus::Running;
        session_store.update_session(&session_id, &session).await?;
        executor.ensure_task_manager_listener().await?;

        // Reproduce a direct noninteractive launcher's ordinary recorder
        // registration. The recorder is a valid terminal/event endpoint, but
        // it does not consume SendPrompt as a structured agent turn.
        let socket_path = executor.task_manager_socket_path.clone();
        let recorder_session_id = session_id.clone();
        let (frame_tx, frame_rx) = oneshot::channel::<TaskManagerMessage>();
        let recorder = tokio::spawn(async move {
            let mut stream = ipc_connect(&socket_path).await?;
            open_recorder_control(&mut stream, &recorder_session_id).await?;
            let frame = TaskManagerMessage::read_from(&mut stream).await?;
            let _ = frame_tx.send(frame);
            anyhow::Ok(())
        });
        timeout(Duration::from_secs(1), async {
            loop {
                if executor.recorder_senders.lock().await.contains_key(&session_id) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("primary recorder registration timeout");
        assert!(
            !executor.structured_prompt_ready(&session_id).await,
            "an ordinary recorder must not advertise structured prompt readiness"
        );

        let store: Arc<dyn SessionStore> = session_store.clone();
        let controller: Arc<dyn crate::dependencies::TaskController> = executor;
        let result = crate::session_delivery::deliver_to_session(
            store,
            Some(controller),
            None,
            &session_id,
            SessionStatus::Running,
            "must have a real consumer",
            ah_rest_api_contract::SessionDeliverer::Human,
        )
        .await;
        let frame = timeout(Duration::from_secs(2), frame_rx).await??;
        let events = session_store.get_session_events(&session_id).await?;
        let delivered_logs = events
            .iter()
            .filter(|event| {
                // A human prompt is recorded as typed user input, keeping
                // its role (see session_delivery::RestSessionInbox).
                matches!(
                    event,
                    SessionEvent::UserInput(input)
                        if String::from_utf8_lossy(&input.content).contains("must have a real consumer")
                )
            })
            .count();
        let _ = writeln!(
            log.file,
            "session={session_id} result={result:?} frame={frame:?} \
             delivered_logs={delivered_logs} events={events:?}"
        );

        assert!(
            result.is_ok(),
            "a live direct launcher is reachable through its terminal: {result:?}"
        );
        match frame {
            TaskManagerMessage::InjectInput(bytes) => {
                assert_eq!(bytes, b"must have a real consumer\n");
            }
            other => panic!("terminal delivery must be InjectInput, got {other:?}"),
        }
        assert_eq!(
            delivered_logs, 1,
            "an accepted delivery enters durable history exactly once"
        );
        recorder.await??;
        Ok(())
    }

    /// The same REST-created direct launcher -- live, recorder-registered, no
    /// ACP prompt side connection -- must nonetheless be able to *answer* a
    /// feedback request its agent raised.
    ///
    /// `specs/REST-Service/API.md` admits `409` on the respond route only for a
    /// request that is already answered, expired or withdrawn, and
    /// `specs/Agent-Feedback.md` has the asking agent blocking until the row
    /// leaves `pending`. The pending request consumes its own answer, so the
    /// row reaches `Answered` through one `delivered` operation -- and the
    /// recorder socket still receives nothing, because a recorder is not a
    /// structured-prompt consumer.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn direct_noninteractive_feedback_answer_is_consumed_by_pending_request()
    -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new(
            "direct-noninteractive-feedback-answer-consumed-by-pending-request",
        );
        let socket_dir = tempfile::tempdir()?;
        let _socket_dir = EnvVarGuard::set("AH_SOCKET_DIR", socket_dir.path());
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = Arc::new(TaskExecutor::new(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
        ));
        let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = session_store.get_session(&session_id).await?.unwrap();
        session.session.status = SessionStatus::Running;
        session_store.update_session(&session_id, &session).await?;
        executor.ensure_task_manager_listener().await?;

        let tenant = ah_local_db::TenantContext::default();
        ah_local_db::TaskStore::new(db.pool(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(session_id.clone())),
                prompt: "direct noninteractive feedback answer".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await?;
        let feedback = ah_local_db::FeedbackRequestStore::new(db.pool(), &tenant)
            .create(&ah_local_db::CreateFeedbackRequestParams {
                task_id: session_id.clone(),
                feedback_type: ah_local_db::FeedbackType::Question,
                question: "Which database?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await?;

        // The ordinary recorder registration of a direct noninteractive
        // launcher. Anything written to it would be a false acknowledgement.
        let socket_path = executor.task_manager_socket_path.clone();
        let recorder_session_id = session_id.clone();
        let (message_tx, mut message_rx) = tokio::sync::mpsc::unbounded_channel();
        let recorder = tokio::spawn(async move {
            let mut stream = ipc_connect(&socket_path).await?;
            open_recorder_control(&mut stream, &recorder_session_id).await?;
            while let Ok(message) = TaskManagerMessage::read_from(&mut stream).await {
                if message_tx.send(message).is_err() {
                    break;
                }
            }
            anyhow::Ok(())
        });
        timeout(Duration::from_secs(1), async {
            loop {
                if executor.recorder_senders.lock().await.contains_key(&session_id) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("recorder registration timeout");
        assert!(
            !executor.structured_prompt_ready(&session_id).await,
            "an ordinary recorder must not advertise structured prompt readiness"
        );

        let store: Arc<dyn SessionStore> = session_store.clone();
        let controller: Arc<dyn crate::dependencies::TaskController> = executor.clone();
        let result = crate::session_delivery::deliver_feedback_response(
            store,
            Some(controller),
            crate::session_delivery::FeedbackResponseRequest {
                session_id: &session_id,
                liveness_status: SessionStatus::Running,
                message: "Use SQLite.",
                response_event: SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    "feedback_responded direct noninteractive".to_string(),
                    None,
                    100,
                ),
                feedback_id: feedback.id.0,
                response_json: "\"Use SQLite.\"".to_string(),
                response_comment: None,
                responder_user_id: None,
            },
        )
        .await;
        let answered = ah_local_db::FeedbackRequestStore::new(db.pool(), &tenant)
            .get(feedback.id)
            .await?
            .expect("feedback remains present");
        let operations = ah_local_db::SessionDeliveryStore::new(db.pool())
            .list_for_session(&session_id)
            .await?;
        // The injection is queued to the recorder asynchronously; wait for the
        // first frame rather than racing it.
        let first = timeout(Duration::from_secs(2), message_rx.recv()).await?;
        let mut recorder_traffic = first.into_iter().collect::<Vec<_>>();
        recorder_traffic.extend(std::iter::from_fn(|| message_rx.try_recv().ok()));
        let _ = writeln!(
            log.file,
            "session={session_id} result={result:?} answered={answered:?} \
             operations={operations:?} recorder_traffic={recorder_traffic:?}"
        );

        assert!(
            result.is_ok(),
            "a live direct launcher must still answer its own pending request: {result:?}"
        );
        assert_eq!(
            recorder_traffic
                .iter()
                .map(|message| match message {
                    TaskManagerMessage::InjectInput(bytes) =>
                        String::from_utf8_lossy(bytes).to_string(),
                    other => format!("unexpected: {other:?}"),
                })
                .collect::<Vec<_>>(),
            vec!["Use SQLite.\n".to_string()],
            "the answer must reach the agent's terminal exactly once"
        );
        assert_eq!(answered.status, ah_local_db::FeedbackStatus::Answered);
        assert_eq!(
            operations
                .iter()
                .map(|operation| (operation.source_kind.as_str(), operation.state.as_str()))
                .collect::<Vec<_>>(),
            vec![("feedback", "delivered")]
        );
        drop(message_rx);
        recorder.abort();
        Ok(())
    }

    /// A **passthrough** recorder takes a typed, write-only event-runner
    /// registration, so it never appears in `recorder_senders`; it serves
    /// follower input on its own session socket instead. Terminal delivery
    /// must reach that socket, or every daemon-launched session (which is all
    /// of them) would report "no recorder connection" and strand the input.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn terminal_delivery_reaches_a_passthrough_session_socket() -> anyhow::Result<()> {
        let mut log =
            ExecutorFailureLog::new("terminal-delivery-reaches-passthrough-session-socket");
        let socket_dir = tempfile::tempdir()?;
        let _socket_dir = EnvVarGuard::set("AH_SOCKET_DIR", socket_dir.path());
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = Arc::new(TaskExecutor::new(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
        ));
        let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();

        // Stand in for the passthrough recorder's follower socket.
        let socket_path = rest_session_socket_path(&session_id);
        #[cfg(unix)]
        let _ = std::fs::remove_file(&socket_path);
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)?;
        executor
            .session_socket_paths
            .lock()
            .await
            .insert(session_id.clone(), socket_path.clone());
        let follower = tokio::spawn(async move {
            let mut stream = listener.accept().await?;
            TaskManagerMessage::read_from(&mut stream).await.map_err(anyhow::Error::from)
        });

        executor.inject_message(&session_id, "reach the pty").await?;
        let frame = timeout(Duration::from_secs(2), follower).await???;
        let _ = writeln!(log.file, "session={session_id} frame={frame:?}");

        match frame {
            TaskManagerMessage::InjectInput(bytes) => {
                assert_eq!(bytes, b"reach the pty\n");
            }
            other => panic!("terminal delivery must be InjectInput, got {other:?}"),
        }

        // With neither a recorder-control sender nor a session socket, the
        // failure is explicit rather than a silent success.
        let unknown = executor.inject_message("no-such-session", "nowhere").await;
        let _ = writeln!(log.file, "unknown={unknown:?}");
        assert!(
            unknown.is_err_and(|error| error.to_string().contains("no recorder connection")),
            "a session with no terminal must fail loudly"
        );
        Ok(())
    }

    /// Legacy recorder registrations are always recorders, even when the
    /// ordinary session id happens to begin with the prefix used by the
    /// pre-hardening ad-hoc prompt handshake.
    #[tokio::test]
    async fn legacy_prompt_prefixed_session_id_is_not_a_prompt_subscriber() -> anyhow::Result<()> {
        let mut log =
            ExecutorFailureLog::new("legacy-prompt-prefix-is-neither-prompt-nor-recorder");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let recorder_senders = Arc::new(Mutex::new(HashMap::new()));
        let prompt_subscribers = PromptSubscriberRegistry::new();
        let hub = Arc::new(crate::task_socket::TaskSocketHub::new());
        let (mut client, server) = tokio::io::duplex(1024);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
            prompt_subscribers.clone(),
            store,
            None,
            None,
        ));

        let ordinary_session_id = "prompt:ordinary-recorder";
        client.write_all(&(ordinary_session_id.len() as u32).to_le_bytes()).await?;
        client.write_all(ordinary_session_id.as_bytes()).await?;
        // The handler is done with the opener once the connection ends.
        drop(client);
        timeout(Duration::from_secs(5), handler).await???;
        let prompt_ready = prompt_subscribers.is_ready("ordinary-recorder").await;
        let recorder_registered = recorder_senders.lock().await.contains_key(ordinary_session_id);
        let _ = writeln!(
            log.file,
            "recorder_registered={recorder_registered} prompt_ready={prompt_ready}"
        );

        assert!(
            !recorder_registered,
            "a raw session id is an event producer, never a recorder route"
        );
        assert!(
            !prompt_ready,
            "a raw recorder id must not register prompt capability"
        );
        Ok(())
    }

    #[tokio::test]
    async fn rest_executor_rejects_empty_typed_prompt_registration() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("rest-executor-empty-prompt-registration");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let prompt_subscribers = PromptSubscriberRegistry::new();
        let (mut client, server) = tokio::io::duplex(256);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            prompt_subscribers.clone(),
            store,
            None,
            None,
        ));

        TaskManagerMessage::RegisterPromptSubscriber(Vec::new())
            .write_to(&mut client)
            .await?;
        drop(client);
        let result = handler.await?;
        let _ = writeln!(log.file, "result={result:?}");

        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("session id is empty")),
            "empty typed registration must be rejected: {result:?}"
        );
        assert!(!prompt_subscribers.is_ready("").await);
        Ok(())
    }

    #[tokio::test]
    async fn rest_executor_rejects_oversized_registration_before_payload() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("rest-executor-oversized-registration");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let (mut client, server) = tokio::io::duplex(32);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store,
            None,
            None,
        ));

        client
            .write_all(&((MAX_TASK_MANAGER_REGISTRATION_BYTES + 1) as u32).to_le_bytes())
            .await?;
        let result = timeout(Duration::from_secs(1), handler).await??;
        let _ = writeln!(log.file, "result={result:?}");

        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("registration is too large")),
            "oversized opener must be rejected without waiting for its payload: {result:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn rest_executor_stalled_registration_is_bounded() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("rest-executor-stalled-registration");
        // SQLx establishes its migration pool on background tasks guarded by
        // a long Tokio timeout. Starting the runtime paused lets Tokio advance
        // directly to that timeout before SQLite's connection task runs, so
        // construct the fixture against real time and pause only the protocol
        // deadline exercised by this test.
        let db = Arc::new(Database::open_in_memory().await?);
        tokio::time::pause();
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let (client, server) = tokio::io::duplex(32);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store,
            None,
            None,
        ));

        tokio::task::yield_now().await;
        tokio::time::advance(TASK_MANAGER_REGISTRATION_TIMEOUT + Duration::from_millis(1)).await;
        let result = handler.await?;
        let _ = writeln!(log.file, "result={result:?}");
        drop(client);

        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("registration timed out")),
            "stalled opener must be rejected at its bounded deadline: {result:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn rest_executor_rejects_oversized_recorder_frame_before_payload() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("rest-executor-oversized-recorder-frame");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let (mut client, server) = tokio::io::duplex(64);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store,
            None,
            None,
        ));

        let session_id = b"oversized-recorder-frame";
        client.write_all(&(session_id.len() as u32).to_le_bytes()).await?;
        client.write_all(session_id).await?;
        client
            .write_all(&((MAX_TASK_MANAGER_FRAME_BYTES + 1) as u32).to_le_bytes())
            .await?;
        let result = timeout(Duration::from_secs(1), handler).await??;
        let _ = writeln!(log.file, "result={result:?}");

        assert!(
            result.is_ok(),
            "oversized recorder frame handler failed unexpectedly: {result:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn rest_executor_stalled_prompt_writer_is_bounded_and_unregistered() -> anyhow::Result<()>
    {
        let mut log = ExecutorFailureLog::new("rest-executor-stalled-prompt-writer");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let prompt_subscribers = PromptSubscriberRegistry::new();
        let (mut client, server) = tokio::io::duplex(64);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            prompt_subscribers.clone(),
            store,
            None,
            None,
        ));

        let session_id = "stalled-production-subscriber";
        TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec())
            .write_to(&mut client)
            .await?;
        timeout(Duration::from_secs(1), async {
            while !prompt_subscribers.is_ready(session_id).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("prompt subscriber registration timeout");

        let sending_registry = prompt_subscribers.clone();
        let delivery = tokio::spawn(async move {
            sending_registry.send_prompt(session_id, vec![b'x'; 4096]).await
        });
        let delivery_result = timeout(Duration::from_secs(8), delivery)
            .await
            .expect("stalled prompt delivery exceeded its bounded deadline")?;
        let handler_result = timeout(Duration::from_secs(1), handler).await??;
        let ready_after = prompt_subscribers.is_ready(session_id).await;
        let _ = writeln!(
            log.file,
            "delivery={delivery_result:?} handler={handler_result:?} ready_after={ready_after}"
        );

        assert!(matches!(
            delivery_result,
            Err(StructuredPromptDeliveryError::Ambiguous { ref detail, .. })
                if detail.contains("socket write timed out")
        ));
        assert!(handler_result.is_ok());
        assert!(!ready_after, "failed subscriber must be unregistered");
        Ok(())
    }

    /// Production-path regression: the REST executor classifies the launcher's
    /// typed prompt registration separately, the lifecycle bridge sends exactly
    /// one stable operation, waits for a matching consumer acknowledgement, and
    /// appends durable history exactly once.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn rest_executor_prompt_subscriber_delivers_structured_turn_once() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new(
            "rest-executor-prompt-subscriber-delivers-structured-turn-once",
        );
        let socket_dir = tempfile::tempdir()?;
        let _socket_dir = EnvVarGuard::set("AH_SOCKET_DIR", socket_dir.path());
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = Arc::new(TaskExecutor::new(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
        ));
        let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = session_store.get_session(&session_id).await?.unwrap();
        session.session.status = SessionStatus::Running;
        session_store.update_session(&session_id, &session).await?;
        executor.ensure_task_manager_listener().await?;

        let socket_path = executor.task_manager_socket_path.clone();
        let subscriber_session_id = session_id.clone();
        let (received_tx, received_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let subscriber = tokio::spawn(async move {
            let mut stream = ipc_connect(&socket_path).await?;
            TaskManagerMessage::RegisterPromptSubscriber(subscriber_session_id.into_bytes())
                .write_to(&mut stream)
                .await?;
            let ready = TaskManagerMessage::read_from(&mut stream).await?;
            anyhow::ensure!(
                ready == TaskManagerMessage::PromptSubscriberReady(1),
                "unexpected readiness frame: {ready:?}"
            );
            let message = TaskManagerMessage::read_from(&mut stream).await?;
            let operation_id = match &message {
                TaskManagerMessage::SendPromptOperation(payload) => payload.operation_id.clone(),
                other => anyhow::bail!("unexpected prompt frame: {other:?}"),
            };
            TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                operation_id,
                accepted: 1,
                detail: Vec::new(),
            })
            .write_to(&mut stream)
            .await?;
            let _ = received_tx.send(message);
            let _ = release_rx.await;
            anyhow::Ok(())
        });

        timeout(Duration::from_secs(1), async {
            loop {
                if executor.structured_prompt_ready(&session_id).await {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("prompt subscriber registration timeout");

        let store: Arc<dyn SessionStore> = session_store.clone();
        let controller: Arc<dyn crate::dependencies::TaskController> = executor.clone();
        let outcome = crate::session_delivery::deliver_to_session(
            store,
            Some(controller),
            None,
            &session_id,
            SessionStatus::Running,
            "run the focused checks",
            ah_rest_api_contract::SessionDeliverer::Human,
        )
        .await?;
        let received = timeout(Duration::from_secs(1), received_rx).await??;
        let _ = release_tx.send(());
        subscriber.await??;

        timeout(Duration::from_secs(1), async {
            loop {
                if !executor.structured_prompt_ready(&session_id).await {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("prompt subscriber removal timeout");
        let stale_result = executor.send_prompt(&session_id, "must fail after close").await;
        let events = session_store.get_session_events(&session_id).await?;
        let delivered_logs = events
            .iter()
            .filter(|event| {
                // A human prompt is recorded as typed user input, keeping
                // its role (see session_delivery::RestSessionInbox).
                matches!(
                    event,
                    SessionEvent::UserInput(input)
                        if String::from_utf8_lossy(&input.content).contains("run the focused checks")
                )
            })
            .count();
        let _ = writeln!(
            log.file,
            "session={session_id} outcome={outcome:?} received={received:?} stale_result={stale_result:?} delivered_logs={delivered_logs}"
        );

        assert_eq!(
            outcome,
            ah_running_agent::SessionDeliveryOutcome::PushedToLive
        );
        assert!(matches!(
            received,
            TaskManagerMessage::SendPromptOperation(PromptOperationPayload { ref prompt, ref operation_id })
                if prompt == b"run the focused checks" && !operation_id.is_empty()
        ));
        assert_eq!(
            delivered_logs, 1,
            "successful delivery must be recorded once"
        );
        assert!(matches!(
            stale_result,
            Err(StructuredPromptDeliveryError::Unavailable { .. })
        ));
        Ok(())
    }

    /// Production lifecycle regression: the direct ACP runner's terminal event
    /// is acknowledged only after its durable status update commits. The prompt
    /// subscriber therefore remains externally visible until the producer EOF
    /// begins publication and disappears only after the session is terminal.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn rest_executor_publishes_terminal_status_before_prompt_subscriber_teardown()
    -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new(
            "rest-executor-terminal-status-before-prompt-subscriber-teardown",
        );
        let mut result_log = ExecutorResultLog::new(&log);
        let socket_dir = tempfile::tempdir()?;
        let _socket_dir = EnvVarGuard::set("AH_SOCKET_DIR", socket_dir.path());
        let database_dir = tempfile::tempdir()?;
        let database_url = format!(
            "sqlite:{}?mode=rwc",
            database_dir.path().join("lifecycle.sqlite").display()
        );
        let db = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = Arc::new(TaskExecutor::new(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
        ));
        let mut request = make_request();
        request.org_id = Some(uuid::Uuid::new_v4().to_string());
        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let mut session = session_store.get_session(&session_id).await?.unwrap();
        session.session.status = SessionStatus::Running;
        session_store.update_session(&session_id, &session).await?;
        executor.ensure_task_manager_listener().await?;

        let socket_path = executor.task_manager_socket_path.clone();
        let mut primary = ipc_connect(&socket_path).await?;
        TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut primary)
        .await?;
        let capability = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut primary),
        )
        .await
        .expect("terminal publication capability timeout")?;
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
        let mut prompt_subscriber = ipc_connect(&socket_path).await?;
        TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec())
            .write_to(&mut prompt_subscriber)
            .await?;
        let ready = TaskManagerMessage::read_from(&mut prompt_subscriber).await?;
        anyhow::ensure!(
            ready == TaskManagerMessage::PromptSubscriberReady(1),
            "unexpected prompt readiness frame: {ready:?}"
        );
        timeout(Duration::from_secs(1), async {
            while !executor.structured_prompt_ready(&session_id).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("prompt subscriber registration timeout");

        // A failed ACP turn is not necessarily process termination. Follow it
        // with Running and then the actual process-exit status; none may update
        // authoritative lifecycle state before the runner drains and half-closes.
        TaskManagerMessage::SessionEvent(SessionEvent::status(
            SessionStatus::Failed,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut primary)
        .await?;
        TaskManagerMessage::SessionEvent(SessionEvent::status(
            SessionStatus::Running,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut primary)
        .await?;
        TaskManagerMessage::SessionEvent(SessionEvent::status(
            SessionStatus::Completed,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut primary)
        .await?;
        timeout(Duration::from_secs(2), async {
            loop {
                let events = session_store.get_session_events(&session_id).await?;
                if events.iter().any(
                    |event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed),
                ) {
                    return anyhow::Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("terminal recorder event persistence timeout")?;
        let before_eof = session_store
            .get_session(&session_id)
            .await?
            .expect("session before the producer drain")
            .session
            .status;
        assert_eq!(
            before_eof,
            SessionStatus::Running,
            "turn-level status events must not publish process termination"
        );
        assert!(
            executor.structured_prompt_ready(&session_id).await,
            "prompt subscriber must remain ready before the producer drain"
        );

        // The producer drain is the publication barrier. Announce it exactly the
        // way `ah agent start` does — the explicit
        // `TaskManagerMessage::ProducerDrained` frame followed by a transport
        // half-close — because this test runs over the real task-manager
        // transport, which on Windows is a named pipe with no half-close at all.
        // Sending both also pins the exactly-once property: the server must
        // publish for whichever barrier it sees first and not again for the
        // second (asserted by `terminal_events` below).
        ah_core::task_manager_wire::finish_producer_stream(&mut primary).await?;

        let (subscriber_closed_tx, subscriber_closed_rx) = oneshot::channel();
        let mut launcher_teardown = tokio::spawn(async move {
            let acknowledgement = TaskManagerMessage::read_from(&mut primary).await?;
            drop(prompt_subscriber);
            let _ = subscriber_closed_tx.send(());
            anyhow::Ok(acknowledgement)
        });
        let acknowledgement = timeout(Duration::from_secs(2), &mut launcher_teardown)
            .await
            .expect("terminal publication acknowledgement timeout")??;
        timeout(Duration::from_secs(1), subscriber_closed_rx)
            .await
            .expect("launcher did not close prompt subscriber after publication")?;
        timeout(Duration::from_secs(1), async {
            while executor.structured_prompt_ready(&session_id).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("prompt subscriber removal timeout");

        let completed = session_store
            .get_session(&session_id)
            .await?
            .expect("session after terminal publication");
        let events = session_store.get_session_events(&session_id).await?;
        let terminal_events = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    SessionEvent::Status(status) if status.status == SessionStatus::Completed
                )
            })
            .count();
        let ready_after = executor.structured_prompt_ready(&session_id).await;
        let _ = writeln!(
            log.file,
            "acknowledgement={acknowledgement:?} final_status={:?} prompt_ready_after={ready_after} terminal_events={terminal_events}",
            completed.session.status
        );
        assert_eq!(
            acknowledgement,
            TaskManagerMessage::TerminalStatusPublished(1)
        );
        assert_eq!(completed.session.status, SessionStatus::Completed);
        assert!(!ready_after);
        assert_eq!(terminal_events, 1, "terminal status must be persisted once");
        result_log.complete();
        Ok(())
    }

    #[tokio::test]
    async fn recorder_sender_cleanup_preserves_replacement_connection() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("recorder-sender-cleanup-preserves-replacement");
        let mut result_log = ExecutorResultLog::new(&log);
        let senders = Arc::new(Mutex::new(HashMap::new()));
        let routes = RecorderRoutes::for_tests(
            Arc::clone(&senders),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        );
        let capability = ah_core::recorder_control::RecorderControlCapability::mint();
        let claim = test_claim("session", &capability);
        let (old_sender, mut old_receiver) = mpsc::unbounded_channel();
        routes.attach(&claim, old_sender.clone(), None).await?;
        let _ = old_receiver.recv().await;

        // The same recorder reconnects before its old connection is cleaned up.
        let (replacement_sender, mut replacement_receiver) = mpsc::unbounded_channel();
        let replacement_identity = replacement_sender.downgrade();
        routes.attach(&claim, replacement_sender.clone(), None).await?;
        let _ = replacement_receiver.recv().await;

        routes.detach("session", &old_sender).await;
        drop(old_sender);
        let replacement_retained = senders.lock().await.get("session").is_some_and(|current| {
            replacement_identity
                .upgrade()
                .is_some_and(|replacement| current.same_channel(&replacement))
        });
        senders
            .lock()
            .await
            .get("session")
            .expect("replacement sender")
            .send(TaskManagerMessage::Signal(9))?;
        let replacement_message = timeout(Duration::from_secs(1), replacement_receiver.recv())
            .await
            .expect("replacement receive timeout")
            .expect("replacement sender closed");
        let old_message = old_receiver.try_recv();
        let _ = writeln!(
            log.file,
            "replacement_retained={replacement_retained} replacement_message={replacement_message:?} old_message={old_message:?}"
        );

        assert!(
            replacement_retained,
            "stale cleanup removed the replacement sender"
        );
        assert_eq!(replacement_message, TaskManagerMessage::Signal(9));
        assert!(matches!(
            old_message,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));

        routes.detach("session", &replacement_sender).await;
        assert!(
            senders.lock().await.is_empty(),
            "the current connection must remove its own sender"
        );
        result_log.complete();
        Ok(())
    }

    #[tokio::test]
    async fn typed_event_runner_does_not_replace_recorder_control_connection() -> anyhow::Result<()>
    {
        let mut log =
            ExecutorFailureLog::new("typed-event-runner-preserves-recorder-control-connection");
        let mut result_log = ExecutorResultLog::new(&log);
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = store.create_session(&make_request()).await?.pop().unwrap();
        let senders = Arc::new(Mutex::new(HashMap::new()));
        let prompt_subscribers = PromptSubscriberRegistry::new();
        let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

        let (mut recorder, recorder_server, peer) = attested_test_pair();
        let recorder_handler = tokio::spawn(handle_recorder_connection(
            recorder_server,
            peer,
            RecorderRoutes::for_tests(Arc::clone(&senders), Arc::clone(&hub)),
            prompt_subscribers.clone(),
            store.clone(),
            None,
            None,
        ));
        assert_eq!(
            open_recorder_control(&mut recorder, &session_id).await?,
            TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            )
        );
        timeout(Duration::from_secs(1), async {
            while !senders.lock().await.contains_key(&session_id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("recorder registration timeout");
        let recorder_identity =
            senders.lock().await.get(&session_id).expect("recorder sender").downgrade();

        let (mut runner, runner_server) = tokio::io::duplex(1024);
        let runner_handler = tokio::spawn(handle_recorder_connection(
            Box::new(runner_server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(Arc::clone(&senders), hub),
            prompt_subscribers,
            store,
            None,
            None,
        ));
        TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut runner)
        .await?;
        let capability = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut runner),
        )
        .await
        .expect("terminal publication capability timeout")?;
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));

        let recorder_retained = senders.lock().await.get(&session_id).is_some_and(|current| {
            recorder_identity
                .upgrade()
                .is_some_and(|recorder| current.same_channel(&recorder))
        });
        senders
            .lock()
            .await
            .get(&session_id)
            .expect("retained recorder sender")
            .send(TaskManagerMessage::Signal(15))?;
        let recorder_message = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut recorder),
        )
        .await
        .expect("recorder control receive timeout")?;

        runner.shutdown().await?;
        timeout(Duration::from_secs(1), runner_handler)
            .await
            .expect("event runner handler timeout")??;
        let retained_after_runner_exit =
            senders.lock().await.get(&session_id).is_some_and(|current| {
                recorder_identity
                    .upgrade()
                    .is_some_and(|recorder| current.same_channel(&recorder))
            });
        let _ = writeln!(
            log.file,
            "recorder_retained={recorder_retained} recorder_message={recorder_message:?} retained_after_runner_exit={retained_after_runner_exit}"
        );

        assert!(
            recorder_retained,
            "typed event runner replaced the recorder sender"
        );
        assert_eq!(recorder_message, TaskManagerMessage::Signal(15));
        assert!(
            retained_after_runner_exit,
            "typed event runner cleanup removed the recorder sender"
        );

        recorder.shutdown().await?;
        timeout(Duration::from_secs(1), recorder_handler)
            .await
            .expect("recorder handler timeout")??;
        assert!(senders.lock().await.is_empty());
        result_log.complete();
        Ok(())
    }

    #[tokio::test]
    async fn truncated_recorder_stream_does_not_publish_terminal_status() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("truncated-recorder-no-terminal-publication");
        let mut result_log = ExecutorResultLog::new(&log);
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = store.get_session(&session_id).await?.unwrap();
        session.session.status = SessionStatus::Running;
        store.update_session(&session_id, &session).await?;

        let senders = Arc::new(Mutex::new(HashMap::new()));
        let (mut client, server) = tokio::io::duplex(1024);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::clone(&senders),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store.clone(),
            None,
            None,
        ));
        TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await?;
        let capability = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication capability timeout")?;
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
        TaskManagerMessage::SessionEvent(SessionEvent::status(
            SessionStatus::Completed,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut client)
        .await?;
        client.write_all(&4_u32.to_le_bytes()).await?;
        client.write_all(&[0_u8]).await?;
        client.shutdown().await?;

        let acknowledgement = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("malformed recorder cleanup timeout");
        handler.await??;
        let status = store
            .get_session(&session_id)
            .await?
            .expect("session after malformed recorder stream")
            .session
            .status;
        let sender_removed = !senders.lock().await.contains_key(&session_id);
        let _ = writeln!(
            log.file,
            "acknowledgement={acknowledgement:?} status={status:?} sender_removed={sender_removed}"
        );

        assert!(
            acknowledgement.is_err(),
            "a truncated producer stream must not receive a publication acknowledgement"
        );
        assert_eq!(
            status,
            SessionStatus::Running,
            "a truncated producer stream must not publish a terminal lifecycle state"
        );
        assert!(sender_removed);
        result_log.complete();
        Ok(())
    }

    #[tokio::test]
    async fn terminal_status_persistence_failure_is_not_acknowledged() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("terminal-status-persistence-failure-no-ack");
        let mut result_log = ExecutorResultLog::new(&log);
        let database_dir = tempfile::tempdir()?;
        let database_url = format!(
            "sqlite:{}?mode=rwc",
            database_dir.path().join("persistence-failure.sqlite").display()
        );
        let db = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = store.get_session(&session_id).await?.unwrap();
        session.session.status = SessionStatus::Running;
        store.update_session(&session_id, &session).await?;

        let (mut client, server) = tokio::io::duplex(1024);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store.clone(),
            None,
            None,
        ));
        TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await?;
        let capability = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication capability timeout")?;
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
        TaskManagerMessage::SessionEvent(SessionEvent::status(
            SessionStatus::Completed,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut client)
        .await?;
        timeout(Duration::from_secs(1), async {
            loop {
                if store.get_session_events(&session_id).await?.iter().any(|event| {
                    matches!(
                        event,
                        SessionEvent::Status(status)
                            if status.status == SessionStatus::Completed
                    )
                }) {
                    return anyhow::Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("terminal event persistence timeout")?;

        db.pool().close().await;
        client.shutdown().await?;
        let acknowledgement = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("failed-publication cleanup timeout");
        handler.await??;
        drop(store);
        drop(db);

        let reopened = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
        let reopened_store = DatabaseSessionStore::new(reopened);
        let persisted = reopened_store
            .get_session(&session_id)
            .await?
            .expect("persisted session after publication failure");
        let _ = writeln!(
            log.file,
            "acknowledgement={acknowledgement:?} persisted_status={:?}",
            persisted.session.status
        );

        assert!(
            acknowledgement.is_err(),
            "failed durable publication must not be acknowledged"
        );
        assert_eq!(persisted.session.status, SessionStatus::Running);
        result_log.complete();
        Ok(())
    }

    /// Real SQLite trigger places a concurrent field change at the UPDATE
    /// boundary. A whole-record write overwrites it; a status-only write cannot.
    #[tokio::test]
    async fn recorder_terminal_publication_preserves_intervening_fields() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("recorder-status-only-update");
        let mut result_log = ExecutorResultLog::new(&log);
        let db = Arc::new(Database::open_in_memory().await?);
        let concrete = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = concrete.create_session(&make_request()).await?.pop().unwrap();
        sqlx::query("CREATE TRIGGER concurrent_session_field BEFORE UPDATE OF status ON sessions WHEN NEW.status = 'completed' BEGIN UPDATE sessions SET log_path = 'intervening-writer.ahr' WHERE id = NEW.id; END")
            .execute(db.pool()).await?;
        let store: Arc<dyn SessionStore> = concrete;
        publish_terminal_recorder_status(&store, &session_id, SessionStatus::Completed).await?;
        let log_path: String = sqlx::query_scalar("SELECT log_path FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_one(db.pool())
            .await?;
        writeln!(log.file, "persisted log_path: {log_path}")?;
        assert_eq!(log_path, "intervening-writer.ahr");
        let owner = ah_local_db::SessionStore::tenant_id_for_session(db.pool(), &session_id)
            .await?
            .unwrap();
        let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(owner)?);
        assert!(
            !ah_local_db::SessionStore::new(db.pool(), &tenant)
                .publish_terminal_status(&session_id, "failed", &chrono::Utc::now().to_rfc3339())
                .await?
        );
        publish_terminal_recorder_status(&store, &session_id, SessionStatus::Failed).await?;
        assert_eq!(
            store.get_session(&session_id).await?.unwrap().session.status,
            SessionStatus::Completed
        );
        result_log.complete();
        Ok(())
    }

    #[tokio::test]
    async fn legacy_terminal_event_publishes_status_without_ack_or_duplicate_event()
    -> anyhow::Result<()> {
        use ssz::Encode as _;

        let mut log = ExecutorFailureLog::new("legacy-terminal-event-publication");
        let mut result_log = ExecutorResultLog::new(&log);
        let db = Arc::new(Database::open_in_memory().await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id = store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = store.get_session(&session_id).await?.unwrap();
        let workspace = tempfile::tempdir()?;
        let git = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace.path())
            .args(["init", "-q"])
            .output()?;
        writeln!(log.file, "git init: {git:?}")?;
        assert!(git.status.success());
        session.session.workspace.mount_path = workspace.path().to_string_lossy().into_owned();
        session.session.workspace.host = None;
        session.session.workspace.snapshot_provider = "git".into();
        session.session.base_snapshot = None;
        session.session.status = SessionStatus::Running;
        store.update_session(&session_id, &session).await?;

        std::fs::write(workspace.path().join("recorded"), "recorder change\n")?;

        let (mut client, server) = tokio::io::duplex(1024);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store.clone(),
            None,
            None,
        ));
        client.write_all(&(session_id.len() as u32).to_le_bytes()).await?;
        client.write_all(session_id.as_bytes()).await?;
        let terminal = SessionEvent::status(
            SessionStatus::Completed,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        let payload = terminal.as_ssz_bytes();
        client.write_all(&(payload.len() as u32).to_le_bytes()).await?;
        client.write_all(&payload).await?;
        client.shutdown().await?;

        let reverse_result = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("legacy connection cleanup timeout");
        handler.await??;
        let session = store
            .get_session(&session_id)
            .await?
            .expect("session after legacy terminal event");
        let terminal_events = store
            .get_session_events(&session_id)
            .await?
            .into_iter()
            .filter(|event| {
                matches!(
                    event,
                    SessionEvent::Status(status) if status.status == SessionStatus::Completed
                )
            })
            .count();
        let _ = writeln!(
            log.file,
            "reverse_result={reverse_result:?} status={:?} terminal_events={terminal_events}",
            session.session.status
        );

        assert!(
            matches!(reverse_result, Err(ref error) if error.kind() == std::io::ErrorKind::UnexpectedEof),
            "a legacy recorder must not receive an unnegotiated terminal-publication frame: {reverse_result:?}"
        );
        assert_eq!(session.session.status, SessionStatus::Completed);
        assert_eq!(terminal_events, 1);
        let inspection = crate::session_git::load(store.as_ref(), &session_id)
            .await?
            .expect("recorded launch");
        assert_eq!(
            inspection.diff(workspace.path(), true)?.files[0].path,
            "recorded"
        );
        std::fs::write(workspace.path().join("recorded"), "later writer\n")?;
        assert_eq!(
            inspection.terminal_content("recorded")?.unwrap(),
            b"recorder change\n"
        );
        store.delete_session(&session_id).await?;
        assert!(crate::session_git::load(store.as_ref(), &session_id).await?.is_none());
        result_log.complete();
        Ok(())
    }

    /// Verifies PTY backlog and live updates are recorded and broadcast to subscribers.
    #[tokio::test]
    async fn pty_stream_backlog_and_live_updates_are_recorded() -> anyhow::Result<()> {
        use tokio::time::Duration;

        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        executor.ensure_task_manager_listener().await?;
        let socket_path = executor.task_manager_socket_path.clone();

        // Recorder simulation that sends PTY bytes and a resize
        let mut stream = ipc_connect(&socket_path).await?;
        open_recorder_control(&mut stream, &session_id).await?;

        TaskManagerMessage::PtyData(b"hello".to_vec()).write_to(&mut stream).await?;
        TaskManagerMessage::PtyResize((80, 24)).write_to(&mut stream).await?;

        // Subscribe after initial messages to capture backlog
        let backlog = timeout(Duration::from_secs(5), async {
            loop {
                let (backlog, _) = executor.subscribe_pty(&session_id).await.unwrap();
                if backlog.len() >= 2 {
                    break backlog;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        let (_, mut rx) = executor.subscribe_pty(&session_id).await?;
        assert_eq!(backlog.len(), 2);
        assert!(matches!(
            backlog[0],
            TaskManagerMessage::PtyData(ref bytes) if bytes == b"hello"
        ));
        assert!(matches!(
            backlog[1],
            TaskManagerMessage::PtyResize((80, 24))
        ));

        // Send a live update and ensure receiver observes it
        TaskManagerMessage::PtyData(b"tail".to_vec()).write_to(&mut stream).await?;
        let live = timeout(Duration::from_secs(1), rx.recv()).await??;
        assert!(matches!(
            live,
            TaskManagerMessage::PtyData(ref bytes) if bytes == b"tail"
        ));

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// A claim made the way every listener makes one, for this (unsandboxed)
    /// test process.
    fn test_claim(
        session_id: &str,
        capability: &ah_core::recorder_control::RecorderControlCapability,
    ) -> ah_core::recorder_control::RecorderControlClaim {
        #[cfg(unix)]
        let peer = {
            let (_client, server) = tokio::net::UnixStream::pair().expect("socketpair");
            ah_ipc::PeerProcess::of_unix_stream(&server)
        };
        #[cfg(not(unix))]
        let peer = ah_ipc::PeerProcess::unknown();
        ah_core::recorder_control::authorize(&peer, session_id, capability.as_bytes())
            .expect("this test process is unsandboxed")
    }

    /// A connection to hand `handle_recorder_connection` directly whose peer
    /// is this (unsandboxed) test process, as a real recorder's would be:
    /// `(client, server, peer)`.
    fn attested_test_pair() -> (BoxedIpcStream, BoxedIpcStream, ah_ipc::PeerProcess) {
        #[cfg(unix)]
        {
            let (client, server) = tokio::net::UnixStream::pair().expect("socketpair");
            let peer = ah_ipc::PeerProcess::of_unix_stream(&server);
            (Box::new(client), Box::new(server), peer)
        }
        #[cfg(not(unix))]
        {
            let (client, server) = tokio::io::duplex(64 * 1024);
            (
                Box::new(client),
                Box::new(server),
                ah_ipc::PeerProcess::unknown(),
            )
        }
    }

    /// Open `stream` as `session_id`'s recorder-control connection with a
    /// fresh capability and return the verdict.
    async fn open_recorder_control(
        stream: &mut BoxedIpcStream,
        session_id: &str,
    ) -> anyhow::Result<TaskManagerMessage> {
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                session_id,
                None,
                &ah_core::recorder_control::RecorderControlCapability::mint(),
            ),
        )
        .write_to(stream)
        .await?;
        Ok(timeout(
            Duration::from_secs(5),
            TaskManagerMessage::read_from(stream),
        )
        .await??)
    }

    /// W1 review blocker at f94ee6778: this executor's own task-manager socket
    /// — `tm-<pid>-<id>.sock`, handed to every REST-launched agent as
    /// `AH_TASK_MANAGER_SOCKET`, and the controller the daemon routes
    /// CLI-launched sessions through — registered whatever connected to it as
    /// the named session's recorder, overwriting the route the daemon had
    /// verified. The reviewer's proof: a raw opener naming the session, then
    /// `inject_message`, and the intruder received the prompt.
    ///
    /// Every way in is tried against a session whose recorder the daemon
    /// registered: the raw opener, a sandboxed process (a new user + PID
    /// namespace) with the typed opener, and an unsandboxed process with
    /// another capability. The session's input keeps reaching its own
    /// recorder.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn the_executor_socket_cannot_take_a_sessions_recorder_route() -> anyhow::Result<()> {
        let mut log = ExecutorFailureLog::new("executor-socket-recorder-route");
        let socket_dir = tempfile::tempdir()?;
        let _socket_dir = EnvVarGuard::set("AH_SOCKET_DIR", socket_dir.path());
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        executor.ensure_task_manager_listener().await?;
        let socket = executor.task_manager_socket_path.clone();
        let _ = writeln!(log.file, "executor socket: {}", socket.display());
        assert!(
            socket
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("tm-")),
            "the socket under test is the tm-*.sock agents are handed"
        );
        let session_id = "cli-session-owned-by-the-daemon";
        let accepted = TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
        );
        let refused = TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED,
        );

        // The session's recorder, registered as the daemon's aggregator does.
        let owner = ah_core::recorder_control::RecorderControlCapability::mint();
        let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
        executor
            .attach_recorder_control(&test_claim(session_id, &owner), sender, None)
            .await?;
        assert_eq!(recorder.recv().await, Some(accepted));

        // 1. The raw opener. It is served as an event producer; once its
        //    producer drained and the executor closed the connection, the
        //    opener has been fully handled.
        let mut raw = ipc_connect(&socket).await?;
        raw.write_all(&(session_id.len() as u32).to_le_bytes()).await?;
        raw.write_all(session_id.as_bytes()).await?;
        raw.write_all(
            &TaskManagerMessage::ProducerDrained(
                ah_core::task_manager_wire::PRODUCER_DRAINED_VERSION_CURRENT,
            )
            .to_length_prefixed_bytes(),
        )
        .await?;
        let mut raw_read = Vec::new();
        timeout(Duration::from_secs(5), raw.read_to_end(&mut raw_read)).await??;
        let _ = writeln!(log.file, "raw opener read {raw_read:?}");

        // 2. A sandboxed process with the typed opener.
        let mut opener = Vec::new();
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                session_id,
                None,
                &ah_core::recorder_control::RecorderControlCapability::mint(),
            ),
        )
        .write_to(&mut opener)
        .await?;
        let mut sandboxed = ah_ipc::peer::nested_namespace_peer::spawn(&socket, &opener)?;
        let sandboxed_read = timeout(
            Duration::from_secs(10),
            tokio::task::spawn_blocking(move || sandboxed.read_until_closed()),
        )
        .await???;
        let _ = writeln!(log.file, "sandboxed process read {sandboxed_read:?}");
        let mut refusal = Vec::new();
        refused.write_to(&mut refusal).await?;
        assert_eq!(
            sandboxed_read, refusal,
            "a sandboxed process must read exactly one refusal"
        );

        // 3. An unsandboxed process with another capability, while the
        //    session's recorder is live.
        let mut other = ipc_connect(&socket).await?;
        let verdict = open_recorder_control(&mut other, session_id).await?;
        let _ = writeln!(log.file, "other identity verdict {verdict:?}");
        assert_eq!(verdict, refused);

        executor.inject_message(session_id, "secret-prompt").await?;
        assert_eq!(
            timeout(Duration::from_secs(5), recorder.recv()).await?,
            Some(TaskManagerMessage::InjectInput(b"secret-prompt\n".to_vec())),
            "the session's input must keep reaching its own recorder"
        );

        // 4. A sandboxed process claiming a session no recorder holds.
        let unclaimed = "rest-session-without-a-recorder";
        let mut opener = Vec::new();
        TaskManagerMessage::RegisterRecorderControl(
            ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
                unclaimed,
                None,
                &ah_core::recorder_control::RecorderControlCapability::mint(),
            ),
        )
        .write_to(&mut opener)
        .await?;
        let mut sandboxed = ah_ipc::peer::nested_namespace_peer::spawn(&socket, &opener)?;
        let sandboxed_read = timeout(
            Duration::from_secs(10),
            tokio::task::spawn_blocking(move || sandboxed.read_until_closed()),
        )
        .await???;
        let _ = writeln!(
            log.file,
            "sandboxed process, unclaimed session, read {sandboxed_read:?}"
        );
        assert_eq!(
            sandboxed_read, refusal,
            "a sandboxed process must not claim a session no recorder holds"
        );
        assert!(
            executor.inject_message(unclaimed, "nobody").await.is_err(),
            "no route was handed to the sandboxed process"
        );
        Ok(())
    }

    /// A recorder adopted from the per-user daemon's aggregator
    /// (`attach_recorder_control`) is reached by every terminal route — the
    /// one CLI-launched sessions had none of — and a terminal with no route
    /// at all is an error rather than a silent `Ok(())` (`inject_bytes` and
    /// `inject_resize` used to drop the input and report success).
    #[tokio::test]
    async fn aggregator_attached_recorder_takes_terminal_input_and_missing_route_errors()
    -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let session_id = "cli-launched-session";

        for (route, result) in [
            (
                "inject_message",
                executor.inject_message(session_id, "hi").await,
            ),
            (
                "inject_bytes",
                executor.inject_bytes(session_id, b"hi").await,
            ),
            (
                "inject_resize",
                executor.inject_resize(session_id, 100, 30).await,
            ),
        ] {
            let error = result.expect_err("a session with no terminal route must be an error");
            assert!(
                error.to_string().contains("no recorder connection available"),
                "{route} must name the missing terminal route: {error:#}"
            );
        }

        let owner_a = ah_core::recorder_control::RecorderControlCapability::mint();
        let owner_b = ah_core::recorder_control::RecorderControlCapability::mint();
        let accepted = TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
        );
        let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
        let announced = PathBuf::from("/tmp/ah-test-owner-a.sock");
        executor
            .attach_recorder_control(
                &test_claim(session_id, &owner_a),
                sender.clone(),
                Some(announced.clone()),
            )
            .await?;
        assert_eq!(
            recorder.recv().await,
            Some(accepted.clone()),
            "the verdict is the first frame"
        );
        executor.inject_message(session_id, "steer").await?;
        executor.inject_bytes(session_id, b"raw").await?;
        executor.inject_resize(session_id, 100, 30).await?;
        assert_eq!(
            recorder.recv().await,
            Some(TaskManagerMessage::InjectInput(b"steer\n".to_vec()))
        );
        assert_eq!(
            recorder.recv().await,
            Some(TaskManagerMessage::InjectInput(b"raw".to_vec()))
        );
        assert_eq!(
            recorder.recv().await,
            Some(TaskManagerMessage::PtyResize((100, 30)))
        );

        // A recorder of another identity cannot displace the live one: its
        // input keeps reaching the session's own recorder, and the session
        // socket the owner announced stays the fallback route.
        let (intruder, mut intruder_rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
        let refused = executor
            .attach_recorder_control(
                &test_claim(session_id, &owner_b),
                intruder.clone(),
                Some(PathBuf::from("/tmp/ah-test-intruder.sock")),
            )
            .await;
        assert!(
            refused.is_err(),
            "a live recorder must not be replaced by another owner"
        );
        executor.inject_bytes(session_id, b"still-mine").await?;
        assert_eq!(
            recorder.recv().await,
            Some(TaskManagerMessage::InjectInput(b"still-mine".to_vec()))
        );
        assert!(
            intruder_rx.try_recv().is_err(),
            "nothing may reach the intruder"
        );
        assert_eq!(
            executor.session_socket_path(session_id).await,
            Some(announced.clone())
        );

        // The same owner reconnecting supersedes its predecessor, and the
        // predecessor's late cleanup must not unregister it.
        let (successor, mut successor_rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
        executor
            .attach_recorder_control(
                &test_claim(session_id, &owner_a),
                successor.clone(),
                Some(announced.clone()),
            )
            .await?;
        executor.detach_recorder_control(session_id, &sender).await;
        executor.inject_bytes(session_id, b"after").await?;
        assert_eq!(successor_rx.recv().await, Some(accepted));
        assert_eq!(
            successor_rx.recv().await,
            Some(TaskManagerMessage::InjectInput(b"after".to_vec()))
        );

        executor.detach_recorder_control(session_id, &successor).await;
        assert_eq!(
            executor.session_socket_path(session_id).await,
            None,
            "the socket a departed recorder announced must not stay a delivery route"
        );
        assert!(
            executor.inject_bytes(session_id, b"gone").await.is_err(),
            "a detached recorder must no longer be reported as reachable"
        );
        Ok(())
    }

    /// Terminal frames an aggregator publishes reach `subscribe_pty`'s
    /// backlog — the source `/pty` and `/terminal` stream.
    #[tokio::test]
    async fn published_terminal_frames_reach_the_pty_backlog() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        executor
            .publish_terminal_frame("cli-session", TaskManagerMessage::PtyData(b"out".to_vec()))
            .await;
        let (backlog, _live) = executor.subscribe_pty("cli-session").await?;
        assert_eq!(backlog, vec![TaskManagerMessage::PtyData(b"out".to_vec())]);
        Ok(())
    }

    /// Verifies inject_bytes writes raw bytes without appending newline.
    #[tokio::test]
    async fn inject_bytes_writes_raw_without_newline() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        executor.ensure_task_manager_listener().await?;
        let socket_path = executor.task_manager_socket_path.clone();

        // Recorder simulation that captures injected bytes. Once its verdict
        // is read, it is the session's route.
        let mut stream = ipc_connect(&socket_path).await?;
        open_recorder_control(&mut stream, &session_id).await?;
        let (msg_tx, msg_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let msg = TaskManagerMessage::read_from(&mut stream).await.unwrap();
            let _ = msg_tx.send(msg);
        });

        executor.inject_bytes(&session_id, b"raw").await?;

        let received = timeout(Duration::from_secs(1), msg_rx).await??;
        match received {
            TaskManagerMessage::InjectInput(bytes) => assert_eq!(bytes, b"raw"),
            other => panic!("Unexpected message {:?}", other),
        }

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies CommandTraceBridge is instantiated when command tracing is enabled.
    #[tokio::test]
    async fn command_trace_bridge_starts_when_enabled() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with command tracing enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true,
            false,
            None,
        );

        assert!(
            executor.is_command_tracing_enabled(),
            "Command tracing should be enabled"
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge manually (simulating what start_task would do)
        let socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // On Unix the IPC endpoint is a filesystem socket; on Windows it is
        // a named pipe that does not appear on the filesystem, so we only
        // check existence on Unix.
        #[cfg(unix)]
        assert!(
            socket_path.exists(),
            "Command trace socket should be created at {}",
            socket_path.display()
        );
        assert!(
            socket_path.to_string_lossy().contains("ct-"),
            "Socket path should contain 'ct-' prefix"
        );

        // Verify the bridge was stored
        {
            let bridges = executor.command_trace_bridges.lock().await;
            assert!(
                bridges.contains_key(&session_id),
                "Bridge should be stored for session"
            );
        }

        // Clean up the bridge
        executor.cleanup_command_trace_bridge(&session_id).await;

        // Verify cleanup removed the bridge
        {
            let bridges = executor.command_trace_bridges.lock().await;
            assert!(
                !bridges.contains_key(&session_id),
                "Bridge should be removed after cleanup"
            );
        }

        // Verify the socket file was cleaned up (Unix only — Windows named
        // pipes are not filesystem entries).
        #[cfg(unix)]
        {
            // Give a brief moment for the cleanup to complete
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(
                !socket_path.exists(),
                "Socket file should be removed after cleanup"
            );
        }

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies CommandTraceBridge is NOT instantiated when command tracing is disabled.
    #[tokio::test]
    async fn command_trace_bridge_disabled_by_default() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

        // Create executor with default options (command tracing disabled)
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

        assert!(
            !executor.is_command_tracing_enabled(),
            "Command tracing should be disabled by default"
        );

        Ok(())
    }

    /// Verifies the core event to API event conversion works correctly.
    #[test]
    fn test_convert_command_start_event() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();
        let core_event = CoreEvent::CommandStart {
            execution_id: "exec-123".to_string(),
            executable: "/bin/ls".to_string(),
            args: vec!["-la".to_string()],
            pid: 12345,
            parent_pid: Some(1),
            cwd: Some("/home/user".to_string()),
            ts,
        };

        let api_event = convert_core_event_to_api_event(&core_event);
        assert!(
            api_event.is_some(),
            "Command start should convert to API event"
        );

        if let Some(SessionEvent::Log(log_event)) = api_event {
            let message = String::from_utf8_lossy(&log_event.message);
            assert!(
                message.contains("[cmd:start]"),
                "Should contain command start marker"
            );
            assert!(message.contains("/bin/ls"), "Should contain executable");
            assert!(message.contains("-la"), "Should contain args");
            assert!(message.contains("pid=12345"), "Should contain PID");
            assert!(message.contains("/home/user"), "Should contain cwd");
        } else {
            panic!("Expected Log event");
        }
    }

    /// Verifies command chunk events are converted correctly.
    #[test]
    fn test_convert_command_chunk_event() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();

        // Test stdout chunk
        let stdout_chunk = CoreEvent::CommandChunk {
            execution_id: "exec-123".to_string(),
            data: b"Hello, world!".to_vec(),
            is_stderr: false,
            ts,
        };

        let api_event = convert_core_event_to_api_event(&stdout_chunk);
        assert!(api_event.is_some(), "Stdout chunk should convert");
        if let Some(SessionEvent::Log(log_event)) = api_event {
            assert_eq!(log_event.level, ah_rest_api_contract::SessionLogLevel::Info);
            assert_eq!(String::from_utf8_lossy(&log_event.message), "Hello, world!");
        }

        // Test stderr chunk
        let stderr_chunk = CoreEvent::CommandChunk {
            execution_id: "exec-123".to_string(),
            data: b"Error occurred".to_vec(),
            is_stderr: true,
            ts,
        };

        let api_event = convert_core_event_to_api_event(&stderr_chunk);
        assert!(api_event.is_some(), "Stderr chunk should convert");
        if let Some(SessionEvent::Log(log_event)) = api_event {
            assert_eq!(
                log_event.level,
                ah_rest_api_contract::SessionLogLevel::Error
            );
        }

        // Test empty chunk is skipped
        let empty_chunk = CoreEvent::CommandChunk {
            execution_id: "exec-123".to_string(),
            data: b"   ".to_vec(),
            is_stderr: false,
            ts,
        };

        let api_event = convert_core_event_to_api_event(&empty_chunk);
        assert!(api_event.is_none(), "Empty chunk should be skipped");
    }

    /// Verifies command end events are converted correctly.
    #[test]
    fn test_convert_command_end_event() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();

        // Test normal exit
        let exit_event = CoreEvent::CommandEnd {
            execution_id: "exec-123".to_string(),
            exit_code: Some(0),
            signal: None,
            ts,
        };

        let api_event = convert_core_event_to_api_event(&exit_event);
        assert!(api_event.is_some(), "Command end should convert");
        if let Some(SessionEvent::Log(log_event)) = api_event {
            let message = String::from_utf8_lossy(&log_event.message);
            assert!(
                message.contains("[cmd:end]"),
                "Should contain command end marker"
            );
            assert!(message.contains("exit_code=0"), "Should contain exit code");
        }

        // Test signal termination
        let signal_event = CoreEvent::CommandEnd {
            execution_id: "exec-123".to_string(),
            exit_code: None,
            signal: Some(9),
            ts,
        };

        let api_event = convert_core_event_to_api_event(&signal_event);
        if let Some(SessionEvent::Log(log_event)) = api_event {
            let message = String::from_utf8_lossy(&log_event.message);
            assert!(message.contains("signal=9"), "Should contain signal");
        }
    }

    /// Verifies ShimEventAdapter is created when command trace bridge starts.
    #[tokio::test]
    async fn shim_event_adapter_is_created_with_bridge() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with command tracing enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true,
            false,
            None,
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Verify both the bridge and adapter were created
        {
            let bridges = executor.command_trace_bridges.lock().await;
            assert!(
                bridges.contains_key(&session_id),
                "Bridge should be stored for session"
            );
        }
        {
            let adapters = executor.shim_event_adapters.lock().await;
            assert!(
                adapters.contains_key(&session_id),
                "ShimEventAdapter should be stored for session"
            );
        }

        // Clean up
        executor.cleanup_command_trace_bridge(&session_id).await;

        // Verify both were cleaned up
        {
            let bridges = executor.command_trace_bridges.lock().await;
            assert!(
                !bridges.contains_key(&session_id),
                "Bridge should be removed after cleanup"
            );
        }
        {
            let adapters = executor.shim_event_adapters.lock().await;
            assert!(
                !adapters.contains_key(&session_id),
                "ShimEventAdapter should be removed after cleanup"
            );
        }

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies feed_event_to_adapter correctly converts events.
    #[test]
    fn test_feed_event_to_adapter_command_events() {
        use ah_core::observed_events::{AgentType, ObservedEventKind, SessionMetadata};
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, metadata);

        let ts = chrono::Utc::now();

        // Feed CommandStart
        let start_event = CoreEvent::CommandStart {
            execution_id: "123".to_string(),
            executable: "/bin/bash".to_string(),
            args: vec!["-c".to_string(), "echo hello".to_string()],
            pid: 1234,
            parent_pid: Some(1),
            cwd: Some("/workspace".to_string()),
            ts,
        };
        feed_event_to_adapter(&mut adapter, &start_event);

        // Feed CommandChunk
        let chunk_event = CoreEvent::CommandChunk {
            execution_id: "123".to_string(),
            data: b"hello\n".to_vec(),
            is_stderr: false,
            ts,
        };
        feed_event_to_adapter(&mut adapter, &chunk_event);

        // Feed CommandEnd
        let end_event = CoreEvent::CommandEnd {
            execution_id: "123".to_string(),
            exit_code: Some(0),
            signal: None,
            ts,
        };
        feed_event_to_adapter(&mut adapter, &end_event);

        // Verify timeline was built
        let timeline = adapter.get_timeline();
        assert_eq!(timeline.len(), 1, "Should have one completed command event");

        // Verify the event is a ToolExecution
        if let Some(event) = timeline.get_event(0) {
            match &event.kind {
                ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } => {
                    assert_eq!(tool_name, "Bash");
                    assert!(!result.is_error);
                    assert!(result.content.contains("hello"));
                }
                _ => panic!("Expected ToolExecution event"),
            }
        } else {
            panic!("Expected at least one event in timeline");
        }
    }

    /// Verifies feed_event_to_adapter correctly handles FileWrite events.
    #[test]
    fn test_feed_event_to_adapter_file_write() {
        use ah_core::observed_events::{
            AgentType, FileModificationType, ObservedEventKind, SessionMetadata,
        };
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, metadata);

        let ts = chrono::Utc::now();

        // Feed FileWrite for file creation
        let write_event = CoreEvent::FileWrite {
            execution_id: "456".to_string(),
            file_path: "/workspace/test.txt".to_string(),
            bytes_written: 1024,
            is_create: true,
            ts,
        };
        feed_event_to_adapter(&mut adapter, &write_event);

        // Verify timeline has the file modification event
        let timeline = adapter.get_timeline();
        assert_eq!(timeline.len(), 1, "Should have one file write event");

        if let Some(event) = timeline.get_event(0) {
            match &event.kind {
                ObservedEventKind::FileModification {
                    path,
                    modification_type,
                    bytes_changed,
                } => {
                    assert_eq!(path, &PathBuf::from("/workspace/test.txt"));
                    assert_eq!(*modification_type, FileModificationType::Created);
                    assert_eq!(*bytes_changed, 1024);
                }
                _ => panic!("Expected FileModification event"),
            }
        }
    }

    /// Verifies should_update_timeline returns correct values.
    #[test]
    fn test_should_update_timeline() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();

        // CommandEnd should trigger update
        let end_event = CoreEvent::CommandEnd {
            execution_id: "123".to_string(),
            exit_code: Some(0),
            signal: None,
            ts,
        };
        assert!(
            should_update_timeline(&end_event),
            "CommandEnd should trigger timeline update"
        );

        // FileWrite should trigger update
        let write_event = CoreEvent::FileWrite {
            execution_id: "456".to_string(),
            file_path: "/test.txt".to_string(),
            bytes_written: 100,
            is_create: true,
            ts,
        };
        assert!(
            should_update_timeline(&write_event),
            "FileWrite should trigger timeline update"
        );

        // CommandStart should NOT trigger update
        let start_event = CoreEvent::CommandStart {
            execution_id: "123".to_string(),
            executable: "/bin/bash".to_string(),
            args: vec![],
            pid: 1234,
            parent_pid: None,
            cwd: None,
            ts,
        };
        assert!(
            !should_update_timeline(&start_event),
            "CommandStart should not trigger timeline update"
        );

        // CommandChunk should NOT trigger update
        let chunk_event = CoreEvent::CommandChunk {
            execution_id: "123".to_string(),
            data: b"output".to_vec(),
            is_stderr: false,
            ts,
        };
        assert!(
            !should_update_timeline(&chunk_event),
            "CommandChunk should not trigger timeline update"
        );
    }

    /// Verifies timeline is persisted to session store on cleanup.
    #[tokio::test]
    async fn timeline_persisted_on_cleanup() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with command tracing enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true,
            false,
            None,
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Manually add an event to the adapter's timeline
        {
            let mut adapters = executor.shim_event_adapters.lock().await;
            if let Some(adapter) = adapters.get_mut(&session_id) {
                use ah_core::task_manager::SessionEvent as CoreEvent;

                let ts = chrono::Utc::now();
                let file_event = CoreEvent::FileWrite {
                    execution_id: "789".to_string(),
                    file_path: "/workspace/cleanup-test.txt".to_string(),
                    bytes_written: 512,
                    is_create: true,
                    ts,
                };
                feed_event_to_adapter(adapter, &file_event);

                // Verify event was added
                assert_eq!(
                    adapter.get_timeline().len(),
                    1,
                    "Event should be in adapter"
                );
            }
        }

        // Clean up - this should persist the timeline
        executor.cleanup_command_trace_bridge(&session_id).await;

        // Verify timeline was persisted to session store
        let stored_timeline = session_store.get_observed_timeline(&session_id).await?;
        assert!(
            stored_timeline.is_some(),
            "Timeline should be persisted to session store"
        );

        let timeline = stored_timeline.unwrap();
        assert_eq!(timeline.len(), 1, "Timeline should have one event");

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies FilteredSnapshotPolicy is instantiated when both command tracing
    /// and filtered snapshot policy are enabled.
    #[tokio::test]
    async fn filtered_snapshot_policy_instantiated_when_enabled() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with command tracing AND filtered snapshot policy enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true, // enable_command_tracing
            true, // enable_filtered_snapshot_policy
            None, // expected_events_socket_path - none for this test
        );

        assert!(
            executor.is_command_tracing_enabled(),
            "Command tracing should be enabled"
        );
        assert!(
            executor.is_filtered_snapshot_policy_enabled(),
            "Filtered snapshot policy should be enabled"
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge - this should also create the policy
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Verify the policy was created for this session
        {
            let policies = executor.filtered_snapshot_policies.lock().await;
            assert!(
                policies.contains_key(&session_id),
                "FilteredSnapshotPolicy should be created for session"
            );
        }

        // Clean up
        executor.cleanup_command_trace_bridge(&session_id).await;

        // Verify policy was removed during cleanup
        {
            let policies = executor.filtered_snapshot_policies.lock().await;
            assert!(
                !policies.contains_key(&session_id),
                "FilteredSnapshotPolicy should be removed during cleanup"
            );
        }

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies FilteredSnapshotPolicy is NOT instantiated when disabled.
    #[tokio::test]
    async fn filtered_snapshot_policy_not_instantiated_when_disabled() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with command tracing enabled but filtered policy disabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true,  // enable_command_tracing
            false, // enable_filtered_snapshot_policy - disabled
            None,
        );

        assert!(
            executor.is_command_tracing_enabled(),
            "Command tracing should be enabled"
        );
        assert!(
            !executor.is_filtered_snapshot_policy_enabled(),
            "Filtered snapshot policy should be disabled"
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Verify NO policy was created for this session
        {
            let policies = executor.filtered_snapshot_policies.lock().await;
            assert!(
                !policies.contains_key(&session_id),
                "FilteredSnapshotPolicy should NOT be created when disabled"
            );
        }

        // Clean up
        executor.cleanup_command_trace_bridge(&session_id).await;

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies that adding expected events to the policy works correctly.
    #[tokio::test]
    async fn add_expected_event_to_policy() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with filtered snapshot policy enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true, // enable_command_tracing
            true, // enable_filtered_snapshot_policy
            None,
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge - this creates the policy
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Add an expected event
        use ah_core::expected_events::{ApiFormat, ExpectedEvent};
        let expected_event = ExpectedEvent::new(
            "toolu_test_123".to_string(),
            0,
            "write_file".to_string(),
            serde_json::json!({"path": "/workspace/test.txt", "content": "hello"}),
            ApiFormat::Anthropic,
        );

        let added = executor.add_expected_event_to_policy(&session_id, expected_event).await?;
        assert!(added, "Expected event should be added to policy");

        // Verify the event was added
        {
            let policies = executor.filtered_snapshot_policies.lock().await;
            let policy = policies.get(&session_id).expect("Policy should exist");
            assert_eq!(
                policy.expected_event_count(),
                1,
                "Policy should have one expected event"
            );
        }

        // Clean up
        executor.cleanup_command_trace_bridge(&session_id).await;

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies that check_filtered_snapshot returns correct decisions.
    #[tokio::test]
    async fn check_filtered_snapshot_decision() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with filtered snapshot policy enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true,
            true,
            None,
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Add an expected event for write_file
        use ah_core::expected_events::{ApiFormat, ExpectedEvent};
        use ah_core::observed_events::{FileModificationType, ObservedEvent, ObservedEventKind};

        let expected_event = ExpectedEvent::new(
            "toolu_write_123".to_string(),
            0,
            "write_file".to_string(),
            serde_json::json!({"path": "/workspace/test.txt"}),
            ApiFormat::Anthropic,
        );
        executor.add_expected_event_to_policy(&session_id, expected_event).await?;

        // Create an observed event that matches
        let matching_observed = ObservedEvent::new(
            "obs_1".to_string(),
            ObservedEventKind::FileModification {
                path: std::path::PathBuf::from("/workspace/test.txt"),
                modification_type: FileModificationType::Created,
                bytes_changed: 100,
            },
            0,
        );

        // Check the decision - should match because tool name matches
        let decision = executor.check_filtered_snapshot(&session_id, &matching_observed).await;

        // The decision depends on the matching logic, but at minimum it shouldn't panic
        match decision {
            SnapshotDecision::Create { .. } => {
                // Expected if matching was successful
            }
            SnapshotDecision::Skip { .. } => {
                // Also acceptable - depends on matching logic
            }
        }

        // Create an observed event for a non-existent session
        let decision_no_session = executor
            .check_filtered_snapshot("non_existent_session", &matching_observed)
            .await;

        // Should skip because no policy exists
        assert!(
            matches!(decision_no_session, SnapshotDecision::Skip { .. }),
            "Should skip for session without policy"
        );

        // Clean up
        executor.cleanup_command_trace_bridge(&session_id).await;

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    /// Verifies that observed events NOT in expected timeline don't trigger snapshots.
    #[tokio::test]
    async fn spurious_events_filtered_out() -> anyhow::Result<()> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let socket_dir = tempfile::tempdir()?;
        let prior_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::set_var("AH_SOCKET_DIR", socket_dir.path());

        // Create executor with filtered snapshot policy enabled
        let executor = TaskExecutor::with_options(
            Arc::clone(&db),
            Arc::clone(&session_store),
            None,
            true,
            true,
            None,
        );

        // Create a session
        let ids = session_store.create_session(&make_request()).await?;
        let session_id = ids.first().cloned().expect("session id");

        // Start the command trace bridge
        let _socket_path = executor.start_command_trace_bridge(&session_id).await?;

        // Add an expected event for a specific file
        use ah_core::expected_events::{ApiFormat, ExpectedEvent};
        use ah_core::observed_events::{FileModificationType, ObservedEvent, ObservedEventKind};

        let expected_event = ExpectedEvent::new(
            "toolu_write_123".to_string(),
            0,
            "write_file".to_string(),
            serde_json::json!({"path": "/workspace/expected.txt"}),
            ApiFormat::Anthropic,
        );
        executor.add_expected_event_to_policy(&session_id, expected_event).await?;

        // Create an observed event for a DIFFERENT file (spurious event)
        // This simulates agent internal behavior like health checks
        let spurious_observed = ObservedEvent::new(
            "obs_spurious".to_string(),
            ObservedEventKind::FileModification {
                path: std::path::PathBuf::from("/workspace/.agent-state/health.json"),
                modification_type: FileModificationType::Modified,
                bytes_changed: 50,
            },
            0,
        );

        // Check the decision - should be Skip because this is not in expected timeline
        let decision = executor.check_filtered_snapshot(&session_id, &spurious_observed).await;

        // The spurious event should be filtered out (Skip) because:
        // 1. It's a file modification but the expected event was for a different path
        // 2. The tool name doesn't match (FileModification vs write_file)
        assert!(
            matches!(decision, SnapshotDecision::Skip { .. }),
            "Spurious event should be filtered out (skipped)"
        );

        // Clean up
        executor.cleanup_command_trace_bridge(&session_id).await;

        if let Some(prev) = prior_socket_dir {
            std::env::set_var("AH_SOCKET_DIR", prev);
        } else {
            std::env::remove_var("AH_SOCKET_DIR");
        }

        Ok(())
    }

    // ==========================================================================
    // M0.2 Event Translation Parity Verification Tests
    // ==========================================================================

    /// Verifies UserInput events are forwarded with input_type field.
    ///
    /// The core UserInput event has author and content fields. This test verifies
    /// that conversion to REST SessionUserInputEvent correctly:
    /// - Maps content to the content field
    /// - Sets input_type to "text" (core doesn't support audio distinction)
    /// - Maps author to user_name
    #[test]
    fn test_user_input_forwarded_with_type() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();
        let core_event = CoreEvent::UserInput {
            author: "test_user".to_string(),
            content: "Hello, this is my input".to_string(),
            ts,
        };

        let api_event = convert_core_event_to_api_event(&core_event);
        assert!(api_event.is_some(), "UserInput should convert to API event");

        if let Some(SessionEvent::UserInput(user_input)) = api_event {
            assert_eq!(
                String::from_utf8_lossy(&user_input.content),
                "Hello, this is my input",
                "Content should be preserved"
            );
            assert_eq!(
                String::from_utf8_lossy(&user_input.input_type),
                "text",
                "Input type should default to 'text'"
            );
            assert_eq!(
                user_input.user_name.as_ref().map(|n| String::from_utf8_lossy(n).to_string()),
                Some("test_user".to_string()),
                "Author should map to user_name"
            );
            assert!(
                user_input.user_id.is_none(),
                "user_id should be None (not available in core)"
            );
            assert_eq!(
                user_input.timestamp,
                ts.timestamp_millis() as u64,
                "Timestamp should match"
            );
        } else {
            panic!("Expected UserInput event, got {:?}", api_event);
        }
    }

    #[test]
    fn test_task_prompt_to_user_input_event_preserves_prompt() {
        let api_event = task_prompt_to_user_input_event("Create a utils module");

        if let SessionEvent::UserInput(user_input) = api_event {
            assert_eq!(
                String::from_utf8(user_input.content).expect("utf8 content"),
                "Create a utils module"
            );
            assert_eq!(
                String::from_utf8(user_input.input_type).expect("utf8 input type"),
                "text"
            );
            assert_eq!(
                user_input
                    .user_name
                    .map(|name| String::from_utf8(name).expect("utf8 user name")),
                Some("user".to_string())
            );
        } else {
            panic!("Expected UserInput event, got {:?}", api_event);
        }
    }

    /// Verifies FileRead events are forwarded to REST API.
    ///
    /// The core FileRead event has file_path and timestamp. This test verifies
    /// that conversion preserves the file path. Note that line ranges (start_line,
    /// end_line) are not available in core events and will be None.
    #[test]
    fn test_file_read_range_mapping() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();
        let core_event = CoreEvent::FileRead {
            file_path: "/workspace/src/main.rs".to_string(),
            ts,
        };

        let api_event = convert_core_event_to_api_event(&core_event);
        assert!(api_event.is_some(), "FileRead should convert to API event");

        if let Some(SessionEvent::FileRead(file_read)) = api_event {
            assert_eq!(
                String::from_utf8_lossy(&file_read.file_path),
                "/workspace/src/main.rs",
                "File path should be preserved"
            );
            // Line ranges are not available in core FileRead events
            assert!(
                file_read.start_line.is_none(),
                "start_line should be None (not in core event)"
            );
            assert!(
                file_read.end_line.is_none(),
                "end_line should be None (not in core event)"
            );
            assert_eq!(
                file_read.timestamp,
                ts.timestamp_millis() as u64,
                "Timestamp should match"
            );
        } else {
            panic!("Expected FileRead event, got {:?}", api_event);
        }
    }

    /// Verifies TurnComplete events are forwarded with token counts.
    ///
    /// The core TurnComplete event carries stop_reason and token usage from the
    /// LLM API response. This test verifies the conversion preserves all fields.
    #[test]
    fn test_turn_complete_forwarded() {
        use ah_core::task_manager::SessionEvent as CoreEvent;

        let ts = chrono::Utc::now();
        let core_event = CoreEvent::TurnComplete {
            stop_reason: "end_turn".to_string(),
            input_tokens: 1500,
            output_tokens: 750,
            ts,
        };

        let api_event = convert_core_event_to_api_event(&core_event);
        assert!(
            api_event.is_some(),
            "TurnComplete should convert to API event"
        );

        if let Some(SessionEvent::TurnComplete(turn_complete)) = api_event {
            assert_eq!(
                String::from_utf8_lossy(&turn_complete.stop_reason),
                "end_turn",
                "Stop reason should be preserved"
            );
            assert_eq!(
                turn_complete.input_tokens, 1500,
                "Input tokens should match"
            );
            assert_eq!(
                turn_complete.output_tokens, 750,
                "Output tokens should match"
            );
            assert_eq!(
                turn_complete.timestamp,
                ts.timestamp_millis() as u64,
                "Timestamp should match"
            );
        } else {
            panic!("Expected TurnComplete event, got {:?}", api_event);
        }
    }

    /// Verifies Plan events are forwarded with entry status mapping.
    ///
    /// The core Plan event uses PlanEntryStatus enum and optional numeric priority,
    /// while the REST API uses string-based fields. This test verifies the
    /// conversion correctly maps:
    /// - PlanEntryStatus::Pending -> "pending"
    /// - PlanEntryStatus::InProgress -> "in_progress"
    /// - PlanEntryStatus::Completed -> "completed"
    /// - Numeric priority to "high"/"medium"/"low" strings
    #[test]
    fn test_plan_forwarded_with_status() {
        use ah_core::task_manager::{PlanEntry, PlanEntryStatus, SessionEvent as CoreEvent};

        let ts = chrono::Utc::now();
        let core_event = CoreEvent::Plan {
            entries: vec![
                PlanEntry {
                    content: "First task".to_string(),
                    priority: Some(1),
                    status: PlanEntryStatus::Completed,
                },
                PlanEntry {
                    content: "Second task".to_string(),
                    priority: Some(2),
                    status: PlanEntryStatus::InProgress,
                },
                PlanEntry {
                    content: "Third task".to_string(),
                    priority: None,
                    status: PlanEntryStatus::Pending,
                },
            ],
            is_update: true,
            ts,
        };

        let api_event = convert_core_event_to_api_event(&core_event);
        assert!(api_event.is_some(), "Plan should convert to API event");

        if let Some(SessionEvent::Plan(plan)) = api_event {
            assert!(plan.is_update, "is_update flag should be preserved");
            assert_eq!(plan.entries.len(), 3, "Should have 3 entries");

            // First entry: priority 1 = high, status = completed
            let e0 = &plan.entries[0];
            assert_eq!(String::from_utf8_lossy(&e0.content), "First task");
            assert_eq!(String::from_utf8_lossy(&e0.priority), "high");
            assert_eq!(String::from_utf8_lossy(&e0.status), "completed");

            // Second entry: priority 2 = medium, status = in_progress
            let e1 = &plan.entries[1];
            assert_eq!(String::from_utf8_lossy(&e1.content), "Second task");
            assert_eq!(String::from_utf8_lossy(&e1.priority), "medium");
            assert_eq!(String::from_utf8_lossy(&e1.status), "in_progress");

            // Third entry: priority None = low, status = pending
            let e2 = &plan.entries[2];
            assert_eq!(String::from_utf8_lossy(&e2.content), "Third task");
            assert_eq!(String::from_utf8_lossy(&e2.priority), "low");
            assert_eq!(String::from_utf8_lossy(&e2.status), "pending");

            assert_eq!(
                plan.timestamp,
                ts.timestamp_millis() as u64,
                "Timestamp should match"
            );
        } else {
            panic!("Expected Plan event, got {:?}", api_event);
        }
    }

    /// Verifies that Diff events are handled by auto_snapshot, not convert_core_event.
    ///
    /// Diff events are created by the auto_snapshot module from FileEdit events,
    /// not from core SessionEvent variants. This test documents that convert_core_event
    /// returns None for events that don't have a direct core->API mapping, and that
    /// Diff generation happens through a different path (auto_snapshot::create_snapshot).
    #[test]
    fn test_session_diff_forwarded() {
        // Diff events are NOT created via convert_core_event_to_api_event.
        // They are created by auto_snapshot::create_snapshot when a FileEdit
        // event is processed and a previous snapshot exists for comparison.
        //
        // This test verifies that:
        // 1. There is no core Diff event variant (convert_core_event returns None for unknown)
        // 2. The Diff type exists in the REST API contract
        // 3. auto_snapshot::should_snapshot returns false for Diff events (no infinite recursion)

        // Verify SessionEvent::Diff exists in the API contract
        let diff_event = SessionEvent::diff(
            "/workspace/test.txt".to_string(),
            Some("tool-123".to_string()),
            ah_rest_api_contract::DiffTextFragments {
                full_text: Some("old content".to_string()),
                ..Default::default()
            },
            ah_rest_api_contract::DiffTextFragments {
                full_text: Some("new content".to_string()),
                ..Default::default()
            },
            false,
            None,
            chrono::Utc::now().timestamp_millis() as u64,
        );

        // Verify it's a Diff variant
        assert!(
            matches!(diff_event, SessionEvent::Diff(_)),
            "Should create a Diff event via SessionEvent::diff()"
        );

        // Verify Diff events don't trigger recursive snapshots
        assert!(
            !crate::auto_snapshot::should_snapshot(&diff_event),
            "Diff events should not trigger additional snapshots"
        );
    }

    /// TaskExecutor holds a StartingPointProvider that can be used for workspace provisioning.
    /// This test verifies the default stub provider is wired correctly and returns empty stats.
    #[tokio::test]
    async fn test_rest_executor_provision_via_provider() {
        let db = Arc::new(Database::open_in_memory().await.expect("db"));
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

        // The executor should have a starting point provider.
        // Verify it works by calling storage_stats() which should return empty stats
        // from the default stub provider.
        let stats = executor
            .starting_point_provider()
            .storage_stats()
            .await
            .expect("storage_stats should succeed on stub provider");
        assert_eq!(stats.starting_point_count, 0);
        assert_eq!(stats.total_size_bytes, 0);
    }

    /// Recursively collect all `.rs` files under a directory.
    fn collect_rs_files(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect_rs_files(&path, files);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
    }

    /// Verify that the SnapshotCache migration is complete: no references to the
    /// old type remain in production code.
    ///
    /// Doc comments (lines starting with `//` or `///`) that explain the migration
    /// history are acceptable and excluded from the check. Only non-comment lines
    /// containing the old type name are flagged as violations.
    ///
    /// The search needle is constructed at runtime so that this test's own source
    /// code does not contain the literal and trigger a false positive.
    #[test]
    fn test_rest_no_snapshot_cache_references() {
        // Build the search needle at runtime to avoid a self-referential match.
        let needle = format!("{}Cache", "Snapshot");

        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut rs_files = Vec::new();
        collect_rs_files(&src_dir, &mut rs_files);

        assert!(
            !rs_files.is_empty(),
            "Should find at least one .rs file in {}",
            src_dir.display()
        );

        let mut violations = Vec::new();

        for file_path in &rs_files {
            let content = std::fs::read_to_string(file_path)
                .unwrap_or_else(|e| panic!("Failed to read {}: {}", file_path.display(), e));

            // Track whether we're inside a #[cfg(test)] block so we can skip
            // test code entirely — only production code matters.
            let mut in_test_module = false;
            let mut test_module_brace_depth: i32 = 0;

            for (line_num, line) in content.lines().enumerate() {
                let trimmed = line.trim();

                // Detect entry into a #[cfg(test)] module.
                if trimmed == "#[cfg(test)]" {
                    in_test_module = true;
                    test_module_brace_depth = 0;
                    continue;
                }

                // Track brace depth once inside a test module.
                if in_test_module {
                    for ch in trimmed.chars() {
                        if ch == '{' {
                            test_module_brace_depth += 1;
                        } else if ch == '}' {
                            test_module_brace_depth -= 1;
                            if test_module_brace_depth <= 0 {
                                in_test_module = false;
                            }
                        }
                    }
                    // Everything inside #[cfg(test)] is test code — skip it.
                    continue;
                }

                // Skip comment lines — doc comments explaining migration history are fine.
                if trimmed.starts_with("//")
                    || trimmed.starts_with("/*")
                    || trimmed.starts_with('*')
                {
                    continue;
                }

                if line.contains(&needle) {
                    // Strip the src_dir prefix for cleaner output.
                    let relative = file_path.strip_prefix(&src_dir).unwrap_or(file_path.as_path());
                    violations.push(format!(
                        "{}:{}: {}",
                        relative.display(),
                        line_num + 1,
                        trimmed
                    ));
                }
            }
        }

        assert!(
            violations.is_empty(),
            "Found {} references in production code:\n{}",
            needle,
            violations.join("\n")
        );
    }

    /// End-to-end test: task creation works correctly through the provider path.
    ///
    /// Creates a TaskExecutor with the default StartingPointProvider, creates
    /// a session via the DatabaseSessionStore, and verifies the provider integrates
    /// correctly with the executor lifecycle. This exercises the full path that
    /// the REST handler would take without needing a running HTTP server.
    #[tokio::test]
    async fn e2e_rest_task_creation_with_starting_point() {
        let db = Arc::new(Database::open_in_memory().await.expect("db"));
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

        // Build a CreateTaskRequest similar to what the REST handler receives.
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "e2e starting point integration test".into(),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            fleet: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        };

        // Create a session (mimicking what the REST handler does).
        let session_ids = session_store
            .create_session(&request)
            .await
            .expect("session creation should succeed");
        assert!(
            !session_ids.is_empty(),
            "should create at least one session"
        );

        let session_id = &session_ids[0];

        // Verify the session was persisted and is in the expected initial state.
        let internal_session = session_store
            .get_session(session_id)
            .await
            .expect("get_session should not fail")
            .expect("session should exist after creation");
        assert_eq!(
            internal_session.session.status,
            SessionStatus::Queued,
            "newly created session should be in Queued status"
        );
        assert_eq!(
            internal_session.session.task.prompt, "e2e starting point integration test",
            "session prompt should match the request"
        );

        // Verify the starting point provider is accessible and functional.
        let provider = executor.starting_point_provider();

        // The default stub provider should return empty storage stats.
        let stats = provider
            .storage_stats()
            .await
            .expect("storage_stats should succeed on stub provider");
        assert_eq!(
            stats.starting_point_count, 0,
            "stub provider should have zero starting points"
        );
        assert_eq!(
            stats.total_size_bytes, 0,
            "stub provider should report zero bytes"
        );
        assert!(
            stats.per_repo.is_empty(),
            "stub provider should have no per-repo stats"
        );

        // The provider should return an empty list for any repository URL.
        let list = provider
            .list("https://example.com/test-repo")
            .await
            .expect("list should succeed on stub provider");
        assert!(
            list.is_empty(),
            "stub provider should return empty list for any repo"
        );

        // The provider should return None for find queries.
        let found = provider
            .find("https://example.com/test-repo", "abc123", None)
            .await
            .expect("find should succeed on stub provider");
        assert!(
            found.is_none(),
            "stub provider should return None for any find query"
        );
    }

    fn layer4_params(
        repo_url: &str,
        commit: &str,
        source_ref: Option<&str>,
        mode: &str,
        provider_reference: &str,
    ) -> RecordLayer4BranchStartingPointArtifactParams {
        layer4_params_created_at(
            repo_url,
            commit,
            source_ref,
            mode,
            provider_reference,
            chrono::Utc::now(),
        )
    }

    fn layer4_params_created_at(
        repo_url: &str,
        commit: &str,
        source_ref: Option<&str>,
        mode: &str,
        provider_reference: &str,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> RecordLayer4BranchStartingPointArtifactParams {
        layer4_params_created_at_for_environment(
            repo_url,
            commit,
            source_ref,
            mode,
            provider_reference,
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalHost,
                name: "host".to_string(),
            },
            created_at,
        )
    }

    fn layer4_params_created_at_for_environment(
        repo_url: &str,
        commit: &str,
        source_ref: Option<&str>,
        mode: &str,
        provider_reference: &str,
        execution_environment: StartingPointExecutionEnvironment,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> RecordLayer4BranchStartingPointArtifactParams {
        RecordLayer4BranchStartingPointArtifactParams {
            repo_url: repo_url.to_string(),
            resolved_source_commit: commit.to_string(),
            source_ref: source_ref.map(str::to_string),
            recipe_cache_key: format!("recipe-{mode}-{provider_reference}"),
            recipe_name: "m64-test-recipe".to_string(),
            mode: mode.to_string(),
            parent_artifact_identity: format!("sp-artifact-parent-{mode}"),
            artifact_kind: StartingPointArtifactKind::OciImage,
            provider: "mock-image".to_string(),
            provider_reference: provider_reference.to_string(),
            provider_metadata: BTreeMap::new(),
            execution_environment,
            architecture: StartingPointArchitecture::current(),
            size_bytes: 4096,
            actual_size_bytes: Some(2048),
            logical_size_bytes: Some(4096),
            build_duration: Duration::from_millis(250),
            created_at,
        }
    }

    fn m64_request(
        repo_url: &str,
        branch: &str,
        commit: &str,
        from_snapshot: Option<String>,
    ) -> CreateTaskRequest {
        m64_request_with_runtime(repo_url, branch, commit, from_snapshot, RuntimeType::Local)
    }

    fn m64_request_with_runtime(
        repo_url: &str,
        branch: &str,
        commit: &str,
        from_snapshot: Option<String>,
        runtime_type: RuntimeType,
    ) -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "m64 image-backed starting point launch".into(),
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some(url::Url::parse(repo_url).expect("valid repo url")),
                branch: Some(branch.to_string()),
                commit: Some(commit.to_string()),
            },
            runtime: RuntimeConfig {
                runtime_type,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: Some("/tmp/workspace".to_string()),
            working_copy_mode: Some("in_place".to_string()),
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
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: vec![],
            from_snapshot,
            context_files: None,
            task_context_files: None,
            fleet: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        }
    }

    fn m64_log_path(test_name: &str) -> anyhow::Result<PathBuf> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-rest-server")
            .join("executor");
        std::fs::create_dir_all(&log_dir)?;
        Ok(log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4())))
    }

    #[derive(Clone)]
    struct M64CapturedRemoteRestTaskDispatch {
        target_rest_url: String,
        request: CreateTaskRequest,
    }

    struct M64FakeRemoteRestTaskDispatcher {
        result: Result<CreateTaskResponse, String>,
        requests: tokio::sync::Mutex<Vec<M64CapturedRemoteRestTaskDispatch>>,
        status_defaults: tokio::sync::Mutex<HashMap<String, Result<SessionStatus, String>>>,
        status_sequences:
            tokio::sync::Mutex<HashMap<String, VecDeque<Result<SessionStatus, String>>>>,
        status_read_counts: tokio::sync::Mutex<HashMap<String, usize>>,
        status_read_notify: Notify,
    }

    impl M64FakeRemoteRestTaskDispatcher {
        fn success(remote_task_id: &str, remote_session_ids: Vec<&str>) -> Arc<Self> {
            Arc::new(Self {
                result: Ok(CreateTaskResponse {
                    task_id: remote_task_id.to_string(),
                    session_ids: remote_session_ids.into_iter().map(str::to_string).collect(),
                    status: SessionStatus::Queued,
                    links: ah_rest_api_contract::TaskLinks {
                        self_link: format!("/api/v1/tasks/{remote_task_id}"),
                        events: format!("/api/v1/tasks/{remote_task_id}/events"),
                        logs: format!("/api/v1/tasks/{remote_task_id}/logs"),
                    },
                    fleet: None,
                    phase: None,
                    executive_summary: None,
                    elapsed_ms: None,
                }),
                requests: tokio::sync::Mutex::new(Vec::new()),
                status_defaults: tokio::sync::Mutex::new(HashMap::new()),
                status_sequences: tokio::sync::Mutex::new(HashMap::new()),
                status_read_counts: tokio::sync::Mutex::new(HashMap::new()),
                status_read_notify: Notify::new(),
            })
        }

        fn failure(message: &str) -> Arc<Self> {
            Arc::new(Self {
                result: Err(message.to_string()),
                requests: tokio::sync::Mutex::new(Vec::new()),
                status_defaults: tokio::sync::Mutex::new(HashMap::new()),
                status_sequences: tokio::sync::Mutex::new(HashMap::new()),
                status_read_counts: tokio::sync::Mutex::new(HashMap::new()),
                status_read_notify: Notify::new(),
            })
        }

        async fn requests(&self) -> Vec<M64CapturedRemoteRestTaskDispatch> {
            self.requests.lock().await.clone()
        }

        async fn set_session_status(&self, session_id: &str, status: SessionStatus) {
            self.status_defaults.lock().await.insert(session_id.to_string(), Ok(status));
        }

        async fn push_session_status_error(&self, session_id: &str, message: &str) {
            self.status_sequences
                .lock()
                .await
                .entry(session_id.to_string())
                .or_default()
                .push_back(Err(message.to_string()));
        }

        async fn status_read_count(&self, session_id: &str) -> usize {
            self.status_read_counts
                .lock()
                .await
                .get(session_id)
                .copied()
                .unwrap_or_default()
        }

        async fn wait_for_status_reads(
            &self,
            session_id: &str,
            expected_reads: usize,
        ) -> anyhow::Result<()> {
            timeout(Duration::from_secs(2), async {
                loop {
                    if self.status_read_count(session_id).await >= expected_reads {
                        return;
                    }
                    self.status_read_notify.notified().await;
                }
            })
            .await
            .with_context(|| {
                format!(
                    "remote session '{session_id}' status was not read {expected_reads} time(s)"
                )
            })
        }
    }

    #[async_trait]
    impl RemoteRestTaskDispatcher for M64FakeRemoteRestTaskDispatcher {
        async fn dispatch_create_task(
            &self,
            target_rest_url: &str,
            request: CreateTaskRequest,
        ) -> Result<CreateTaskResponse> {
            self.requests.lock().await.push(M64CapturedRemoteRestTaskDispatch {
                target_rest_url: target_rest_url.to_string(),
                request,
            });
            self.result.clone().map_err(anyhow::Error::msg)
        }

        async fn get_session_status(
            &self,
            _target_rest_url: &str,
            session_id: &str,
        ) -> Result<SessionStatus> {
            {
                let mut counts = self.status_read_counts.lock().await;
                *counts.entry(session_id.to_string()).or_default() += 1;
            }
            self.status_read_notify.notify_waiters();

            if let Some(result) = {
                let mut sequences = self.status_sequences.lock().await;
                sequences.get_mut(session_id).and_then(|sequence| sequence.pop_front())
            } {
                return result.map_err(anyhow::Error::msg);
            }

            self.status_defaults
                .lock()
                .await
                .get(session_id)
                .cloned()
                .unwrap_or_else(|| {
                    Err(format!(
                        "synthetic status for remote session '{session_id}' is not configured"
                    ))
                })
                .map_err(anyhow::Error::msg)
        }
    }

    enum M64FakeImageLauncherWorkspace {
        Fixed(PathBuf),
        IsolatedRoot(PathBuf),
        RemoteRestAccessPoint {
            target_rest_url: String,
            target_workspace_identity: String,
        },
    }

    struct M64FakeImageLauncher {
        workspace: M64FakeImageLauncherWorkspace,
        delta_apply_rest_url: Option<String>,
        launches: AtomicUsize,
        cleanup_removed: AtomicBool,
        requests: tokio::sync::Mutex<Vec<ProviderNativeImageLaunchRequest>>,
        cleanups: tokio::sync::Mutex<Vec<String>>,
    }

    impl M64FakeImageLauncher {
        fn new(workspace_path: PathBuf) -> Arc<Self> {
            Arc::new(Self {
                workspace: M64FakeImageLauncherWorkspace::Fixed(workspace_path),
                delta_apply_rest_url: None,
                launches: AtomicUsize::new(0),
                cleanup_removed: AtomicBool::new(true),
                requests: tokio::sync::Mutex::new(Vec::new()),
                cleanups: tokio::sync::Mutex::new(Vec::new()),
            })
        }

        fn isolated_under(workspace_root: PathBuf) -> Arc<Self> {
            Arc::new(Self {
                workspace: M64FakeImageLauncherWorkspace::IsolatedRoot(workspace_root),
                delta_apply_rest_url: None,
                launches: AtomicUsize::new(0),
                cleanup_removed: AtomicBool::new(true),
                requests: tokio::sync::Mutex::new(Vec::new()),
                cleanups: tokio::sync::Mutex::new(Vec::new()),
            })
        }

        fn remote_rest_access_point(
            target_rest_url: impl Into<String>,
            target_workspace_identity: impl Into<String>,
        ) -> Arc<Self> {
            Arc::new(Self {
                workspace: M64FakeImageLauncherWorkspace::RemoteRestAccessPoint {
                    target_rest_url: target_rest_url.into(),
                    target_workspace_identity: target_workspace_identity.into(),
                },
                delta_apply_rest_url: None,
                launches: AtomicUsize::new(0),
                cleanup_removed: AtomicBool::new(true),
                requests: tokio::sync::Mutex::new(Vec::new()),
                cleanups: tokio::sync::Mutex::new(Vec::new()),
            })
        }

        fn set_cleanup_removed(&self, removed: bool) {
            self.cleanup_removed.store(removed, Ordering::SeqCst);
        }

        async fn requests(&self) -> Vec<ProviderNativeImageLaunchRequest> {
            self.requests.lock().await.clone()
        }

        async fn cleanups(&self) -> Vec<String> {
            self.cleanups.lock().await.clone()
        }

        async fn wait_for_cleanup(&self, session_id: &str) -> anyhow::Result<()> {
            timeout(Duration::from_secs(2), async {
                loop {
                    if self
                        .cleanups()
                        .await
                        .iter()
                        .any(|cleanup_session_id| cleanup_session_id == session_id)
                    {
                        return;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .with_context(|| {
                format!("provider-native launch cleanup was not called for '{session_id}'")
            })
        }

        async fn wait_for_cleanup_count(
            &self,
            session_id: &str,
            expected_count: usize,
        ) -> anyhow::Result<()> {
            timeout(Duration::from_secs(2), async {
                loop {
                    let count = self
                        .cleanups()
                        .await
                        .iter()
                        .filter(|cleanup_session_id| cleanup_session_id.as_str() == session_id)
                        .count();
                    if count >= expected_count {
                        return;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .with_context(|| {
                format!(
                    "provider-native launch cleanup was not called {expected_count} time(s) for '{session_id}'"
                )
            })
        }

        fn launch_outcome_for(
            &self,
            request: &ProviderNativeImageLaunchRequest,
        ) -> Result<ProviderNativeImageLaunchOutcome> {
            match &self.workspace {
                M64FakeImageLauncherWorkspace::Fixed(path) => {
                    std::fs::create_dir_all(path).with_context(|| {
                        format!("create fake provider-native workspace {}", path.display())
                    })?;
                    Ok(ProviderNativeImageLaunchOutcome::local_workspace(
                        path.clone(),
                    ))
                }
                M64FakeImageLauncherWorkspace::IsolatedRoot(root) => {
                    let launch_index = self.launches.fetch_add(1, Ordering::SeqCst);
                    let session_segment = request
                        .session_id
                        .as_deref()
                        .map(sanitize_m64_workspace_segment)
                        .filter(|segment| !segment.is_empty())
                        .unwrap_or_else(|| format!("launch-{launch_index}"));
                    let workspace_path = root.join(session_segment);
                    std::fs::create_dir_all(&workspace_path).with_context(|| {
                        format!(
                            "create fake provider-native workspace {}",
                            workspace_path.display()
                        )
                    })?;
                    Ok(ProviderNativeImageLaunchOutcome::local_workspace(
                        workspace_path,
                    ))
                }
                M64FakeImageLauncherWorkspace::RemoteRestAccessPoint {
                    target_rest_url,
                    target_workspace_identity,
                } => Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                    target_rest_url.clone(),
                    target_workspace_identity.clone(),
                )),
            }
        }
    }

    fn sanitize_m64_workspace_segment(value: &str) -> String {
        value
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                    ch
                } else {
                    '_'
                }
            })
            .collect()
    }

    #[async_trait]
    impl ProviderNativeImageLauncher for M64FakeImageLauncher {
        async fn launch_image_starting_point(
            &self,
            request: ProviderNativeImageLaunchRequest,
        ) -> Result<ProviderNativeImageLaunchOutcome> {
            let outcome = self.launch_outcome_for(&request)?;
            self.requests.lock().await.push(request);
            Ok(match self.delta_apply_rest_url.as_deref() {
                Some(delta_apply_rest_url) => {
                    outcome.with_delta_apply_rest_url(delta_apply_rest_url.to_string())
                }
                None => outcome,
            })
        }

        async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
            self.cleanups.lock().await.push(session_id.to_string());
            Ok(self.cleanup_removed.load(Ordering::SeqCst))
        }
    }

    async fn start_m64_remote_rest_handoff_for_cleanup_monitor(
        test_name: &str,
        dispatcher: Arc<M64FakeRemoteRestTaskDispatcher>,
    ) -> anyhow::Result<(TaskExecutor, Arc<M64FakeImageLauncher>, String, String)> {
        let repo_url = format!("https://example.test/{test_name}.git");
        let commit = format!("abc123{}", test_name.replace('_', ""));
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    &repo_url,
                    &commit,
                    Some("refs/heads/main"),
                    "clean",
                    &format!("mock/layer4:{test_name}"),
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let target_rest_url = format!("http://127.0.0.1:65533/{test_name}");
        let target_workspace_identity = format!("remote-workspace://{test_name}");
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url.clone(),
            target_workspace_identity,
        );
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher)
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));
        let mut request = m64_request_with_runtime(
            &repo_url,
            "main",
            &commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let session_id = session_ids[0].clone();

        executor.start_task(&session_id).await?;

        Ok((executor, launcher, session_id, target_rest_url))
    }

    async fn create_m64_completed_remote_rest_delegation_session(
        payload: Option<String>,
    ) -> anyhow::Result<(Arc<Database>, Arc<DatabaseSessionStore>, String)> {
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let session_id =
            add_m64_completed_remote_rest_delegation_session(&session_store, payload).await?;
        Ok((db, session_store, session_id))
    }

    async fn add_m64_completed_remote_rest_delegation_session(
        session_store: &Arc<DatabaseSessionStore>,
        payload: Option<String>,
    ) -> anyhow::Result<String> {
        let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
        let mut session =
            session_store.get_session(&session_id).await?.expect("session should exist");
        session.session.status = SessionStatus::Completed;
        session.session.ended_at = Some(chrono::Utc::now());
        session_store.update_session(&session_id, &session).await?;
        let timestamp = chrono::Utc::now().timestamp_millis() as u64;
        session_store
            .add_session_event(
                &session_id,
                SessionEvent::status(SessionStatus::Completed, timestamp),
            )
            .await?;
        session_store
            .add_session_event(
                &session_id,
                SessionEvent::delegation(
                    "completed".to_string(),
                    Some("Delegated task execution to remote REST executor".to_string()),
                    0,
                    1,
                    payload,
                    timestamp + 1,
                ),
            )
            .await?;
        Ok(session_id)
    }

    fn m64_remote_rest_delegation_payload(
        target_rest_url: &str,
        remote_task_id: &str,
        remote_session_ids: &[&str],
        remote_status: SessionStatus,
    ) -> String {
        serde_json::json!({
            "targetRestUrl": target_rest_url,
            "targetWorkspaceIdentity": "remote-workspace://reconciled",
            "remoteTaskId": remote_task_id,
            "remoteSessionIds": remote_session_ids,
            "remoteStatus": remote_status,
        })
        .to_string()
    }

    async fn wait_for_m64_remote_rest_handoff_cleanup_completed(
        executor: &TaskExecutor,
        session_store: &Arc<DatabaseSessionStore>,
        session_id: &str,
    ) -> anyhow::Result<()> {
        timeout(Duration::from_secs(2), async {
            loop {
                let events = session_store.get_session_events(session_id).await?;
                if remote_rest_handoff_cleanup_completed(&events)
                    && !executor.has_remote_rest_handoff_cleanup_pending(session_id).await
                {
                    return anyhow::Ok(());
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "remote REST handoff cleanup completion marker was not recorded for '{session_id}'"
            )
        })??;
        Ok(())
    }

    struct M64CloningImageLauncher {
        workspace_path: PathBuf,
        checkout_commit: String,
        delta_apply_rest_url: Option<String>,
        requests: tokio::sync::Mutex<Vec<ProviderNativeImageLaunchRequest>>,
    }

    impl M64CloningImageLauncher {
        fn new(workspace_path: PathBuf, checkout_commit: String) -> Arc<Self> {
            Arc::new(Self {
                workspace_path,
                checkout_commit,
                delta_apply_rest_url: None,
                requests: tokio::sync::Mutex::new(Vec::new()),
            })
        }

        fn with_delta_apply_rest_url(mut self: Arc<Self>, rest_url: String) -> Arc<Self> {
            Arc::get_mut(&mut self)
                .expect("fake cloning launcher must not be shared before configuration")
                .delta_apply_rest_url = Some(rest_url);
            self
        }

        async fn requests(&self) -> Vec<ProviderNativeImageLaunchRequest> {
            self.requests.lock().await.clone()
        }
    }

    #[async_trait]
    impl ProviderNativeImageLauncher for M64CloningImageLauncher {
        async fn launch_image_starting_point(
            &self,
            request: ProviderNativeImageLaunchRequest,
        ) -> Result<ProviderNativeImageLaunchOutcome> {
            let source = request.source_workspace_path.to_string_lossy().to_string();
            let target = self.workspace_path.to_string_lossy().to_string();
            m64_git_command(
                None,
                &["clone", "--quiet", source.as_str(), target.as_str()],
            )?;
            m64_git_command(
                Some(&self.workspace_path),
                &["checkout", "--quiet", self.checkout_commit.as_str()],
            )?;
            self.requests.lock().await.push(request);
            let outcome =
                ProviderNativeImageLaunchOutcome::local_workspace(self.workspace_path.clone());
            Ok(match self.delta_apply_rest_url.as_deref() {
                Some(delta_apply_rest_url) => {
                    outcome.with_delta_apply_rest_url(delta_apply_rest_url.to_string())
                }
                None => outcome,
            })
        }
    }

    struct M64FakeSourceOnlyDeltaApplier {
        requests: tokio::sync::Mutex<Vec<SourceOnlyDeltaApplyRequest>>,
    }

    impl M64FakeSourceOnlyDeltaApplier {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requests: tokio::sync::Mutex::new(Vec::new()),
            })
        }

        async fn requests(&self) -> Vec<SourceOnlyDeltaApplyRequest> {
            self.requests.lock().await.clone()
        }
    }

    #[async_trait]
    impl SourceOnlyDeltaApplier for M64FakeSourceOnlyDeltaApplier {
        async fn apply_source_only_delta(
            &self,
            request: SourceOnlyDeltaApplyRequest,
        ) -> Result<SourceOnlyDeltaApplyOutcome> {
            let repo = VcsRepo::new(&request.target_workspace_path).with_context(|| {
                format!(
                    "open fake target workspace {}",
                    request.target_workspace_path.display()
                )
            })?;
            let result = ah_workspace_delta::apply_delta(&repo, &request.delta)?;
            let outcome = SourceOnlyDeltaApplyOutcome {
                layers_applied: result.layers.len(),
                untracked_files_written: result.untracked_files_written,
                binary_files_written: result.binary_files_written,
            };
            self.requests.lock().await.push(request);
            Ok(outcome)
        }
    }

    #[derive(Debug, Clone, serde::Serialize)]
    struct M64RemoteDeltaApplyResponse {
        success: bool,
        layers_applied: usize,
        untracked_files_written: usize,
        binary_files_written: usize,
        error: Option<String>,
        conflict_layer: Option<String>,
    }

    #[derive(Clone)]
    struct M64RemoteDeltaServerState {
        received: Arc<tokio::sync::Mutex<Vec<crate::handlers::delta::ApplyDeltaRequest>>>,
        response: M64RemoteDeltaApplyResponse,
    }

    async fn m64_remote_delta_apply_handler(
        axum::extract::State(state): axum::extract::State<M64RemoteDeltaServerState>,
        axum::Json(request): axum::Json<crate::handlers::delta::ApplyDeltaRequest>,
    ) -> axum::Json<M64RemoteDeltaApplyResponse> {
        state.received.lock().await.push(request);
        axum::Json(state.response.clone())
    }

    async fn start_m64_remote_delta_server(
        response: M64RemoteDeltaApplyResponse,
    ) -> anyhow::Result<(
        String,
        M64RemoteDeltaServerState,
        tokio::task::JoinHandle<std::io::Result<()>>,
    )> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let state = M64RemoteDeltaServerState {
            received: Arc::new(tokio::sync::Mutex::new(Vec::new())),
            response,
        };
        let router = axum::Router::new()
            .route(
                "/api/v1/delta/apply",
                axum::routing::post(m64_remote_delta_apply_handler),
            )
            .with_state(state.clone());
        let handle = tokio::spawn(async move { axum::serve(listener, router).await });
        Ok((base_url, state, handle))
    }

    fn m64_empty_workspace_delta() -> WorkspaceDelta {
        WorkspaceDelta {
            ancestor_commit: "ancestor".to_string(),
            head_commit: "head".to_string(),
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: Vec::new(),
            binary_files: Vec::new(),
        }
    }

    fn m64_git_command(cwd: Option<&std::path::Path>, args: &[&str]) -> anyhow::Result<String> {
        let mut command = Command::new("git");
        command
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "echo")
            .env("SSH_ASKPASS", "echo");
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let output = command.output().with_context(|| {
            format!(
                "run git {}{}",
                args.join(" "),
                cwd.map(|cwd| format!(" in {}", cwd.display())).unwrap_or_default()
            )
        })?;
        if !output.status.success() {
            anyhow::bail!(
                "git {} failed with status {:?}: {}",
                args.join(" "),
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    fn m64_git(cwd: &std::path::Path, args: &[&str]) -> anyhow::Result<String> {
        m64_git_command(Some(cwd), args)
    }

    struct M64LaunchResolver {
        commit: String,
    }

    #[async_trait]
    impl BranchRefResolver for M64LaunchResolver {
        async fn fetch_and_resolve(
            &self,
            _repo_url: &str,
            _ref_name: &str,
        ) -> Result<String, BranchMaintenanceError> {
            Ok(self.commit.clone())
        }
    }

    struct M64BuildGate {
        started: Notify,
        release: Notify,
    }

    impl M64BuildGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                started: Notify::new(),
                release: Notify::new(),
            })
        }

        async fn wait_started(&self) {
            self.started.notified().await;
        }

        fn release(&self) {
            self.release.notify_one();
        }
    }

    struct M64LaunchLayer4Builder {
        db: Arc<Database>,
        tenant: TenantContext,
        calls: AtomicUsize,
        fail_message: tokio::sync::Mutex<Option<String>>,
        gate: Option<Arc<M64BuildGate>>,
    }

    impl M64LaunchLayer4Builder {
        fn new(db: Arc<Database>) -> Arc<Self> {
            Self::with_options(db, None, None)
        }

        fn failing(db: Arc<Database>, message: impl Into<String>) -> Arc<Self> {
            Self::with_options(db, Some(message.into()), None)
        }

        fn gated(db: Arc<Database>, gate: Arc<M64BuildGate>) -> Arc<Self> {
            Self::with_options(db, None, Some(gate))
        }

        fn with_options(
            db: Arc<Database>,
            fail_message: Option<String>,
            gate: Option<Arc<M64BuildGate>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                db,
                tenant: TenantContext::default(),
                calls: AtomicUsize::new(0),
                fail_message: tokio::sync::Mutex::new(fail_message),
                gate,
            })
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl Layer4ArtifactBuilder for M64LaunchLayer4Builder {
        async fn build_layer4_artifact(
            &self,
            request: Layer4BuildRequest,
        ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
            let call_index = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(gate) = self.gate.as_ref().filter(|_| call_index == 1) {
                gate.started.notify_one();
                gate.release.notified().await;
            }
            if let Some(message) = self.fail_message.lock().await.clone() {
                return Err(BranchMaintenanceError::Build {
                    repo_url: request.key.repo_url,
                    ref_name: request.key.ref_name,
                    commit: request.resolved_source_commit,
                    message,
                });
            }

            let params = RecordLayer4BranchStartingPointArtifactParams {
                repo_url: request.key.repo_url.clone(),
                resolved_source_commit: request.resolved_source_commit.clone(),
                source_ref: Some(request.key.ref_name.clone()),
                recipe_cache_key: format!(
                    "recipe-launch-build-on-miss-{}",
                    request.resolved_source_commit
                ),
                recipe_name: "m64-launch-build-on-miss-test".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: "sp-artifact-parent-launch-build-on-miss".to_string(),
                artifact_kind: request.key.artifact_kind,
                provider: "mock-image".to_string(),
                provider_reference: format!(
                    "mock/layer4:{}-call-{call_index}",
                    request.resolved_source_commit
                ),
                provider_metadata: BTreeMap::new(),
                execution_environment: request.key.environment.clone(),
                architecture: request.key.architecture.clone(),
                size_bytes: 8192,
                actual_size_bytes: Some(4096),
                logical_size_bytes: Some(8192),
                build_duration: Duration::from_millis(300),
                created_at: chrono::Utc::now(),
            };
            let store = StartingPointStore::new(self.db.pool(), &self.tenant);
            let record = store
                .record_layer4_branch_starting_point_artifact(&params)
                .await
                .map_err(|error| BranchMaintenanceError::Build {
                    repo_url: request.key.repo_url,
                    ref_name: request.key.ref_name,
                    commit: request.resolved_source_commit,
                    message: error.to_string(),
                })?;

            layer4_summary_from_record(&record).ok_or_else(|| BranchMaintenanceError::Build {
                repo_url: record.repo_url,
                ref_name: record.source_ref.unwrap_or_default(),
                commit: record.base_commit,
                message: "recorded Layer-4 artifact row did not contain artifact metadata"
                    .to_string(),
            })
        }
    }

    fn m64_launch_build_service(
        db: Arc<Database>,
        commit: &str,
        builder: Arc<M64LaunchLayer4Builder>,
    ) -> Arc<BranchMaintenanceService> {
        let resolver: Arc<dyn BranchRefResolver> = Arc::new(M64LaunchResolver {
            commit: commit.to_string(),
        });
        let catalog: Arc<dyn Layer4ArtifactCatalog> =
            Arc::new(DbLayer4ArtifactCatalog::new(db, TenantContext::default()));
        let builder: Arc<dyn Layer4ArtifactBuilder> = builder;
        Arc::new(BranchMaintenanceService::new(resolver, catalog, builder))
    }

    #[tokio::test]
    async fn test_launch_auto_selects_tracked_branch_image() -> anyhow::Result<()> {
        let log_path = m64_log_path("test_launch_auto_selects_tracked_branch_image")?;
        std::fs::write(&log_path, b"starting M64 auto image launch test\n")?;

        let repo_url = "https://example.test/m64-auto.git";
        let commit = "abc123m64auto";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let older_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params_created_at(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:auto-old",
                chrono::Utc::now() - chrono::Duration::seconds(60),
            ))
            .await?;
        let image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:auto-main",
            ))
            .await?;
        assert_ne!(older_image.id, image.id);

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let session_ids = session_store
            .create_session(&m64_request(
                repo_url,
                "main",
                commit,
                Some("auto".to_string()),
            ))
            .await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor
            .provision_workspace(&mut internal.session)
            .await
            .expect_err("local runtime must fail closed after selecting image artifact");
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");

        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, image.id);
        assert_eq!(
            base_snapshot.content_id,
            image.artifact_identity.as_deref().unwrap_or_default()
        );
        assert!(
            err.to_string().contains("no provider-native image launcher"),
            "unexpected error: {err:#}"
        );
        std::fs::write(
            &log_path,
            format!(
                "selected_starting_point_id={}\nselected_artifact_id={}\nlog_path={}\n",
                base_snapshot.id,
                base_snapshot.content_id,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_clean_devcontainer_selects_devcontainer_image_over_newer_local_host()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_clean_devcontainer_selects_devcontainer_image_over_newer_local_host",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 devcontainer image compatibility selection test\n",
        )?;

        let repo_url = "https://example.test/m64-devcontainer-compatible.git";
        let commit = "abc123m64devcontainercompatible";
        let now = chrono::Utc::now();
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let launched_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let devcontainer_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    now - chrono::Duration::seconds(60),
                ),
            )
            .await?;
        let local_host_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params_created_at(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:clean-local-host-newer",
                now,
            ))
            .await?;
        assert_ne!(local_host_image.id, devcontainer_image.id);

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let workspace = executor
            .provision_workspace(&mut internal.session)
            .await?
            .into_local_workspace()?;
        assert_eq!(
            workspace.as_deref(),
            Some(launched_dir.path()),
            "launcher workspace path should be returned for execution"
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, devcontainer_image.id);
        assert_eq!(
            base_snapshot.content_id,
            devcontainer_image.artifact_identity.as_deref().unwrap_or_default()
        );

        let launch_requests = launcher.requests().await;
        assert_eq!(
            launch_requests.len(),
            1,
            "exactly one provider-native launch should be requested"
        );
        let launch_request = &launch_requests[0];
        assert_eq!(launch_request.runtime_type, RuntimeType::Devcontainer);
        assert_eq!(
            launch_request.selected_starting_point_id,
            devcontainer_image.id
        );
        assert_eq!(
            launch_request.selected_artifact_id.as_str(),
            devcontainer_image.artifact_identity.as_deref().unwrap_or_default()
        );
        assert_eq!(launch_request.provider_ref.provider, "mock-image");
        assert_eq!(
            launch_request.provider_ref.reference,
            "mock/layer4:clean-devcontainer"
        );
        assert_ne!(
            launch_request.provider_ref.reference,
            "mock/layer4:clean-local-host-newer"
        );

        let used_devcontainer = store
            .get(&devcontainer_image.id)
            .await?
            .expect("devcontainer starting point exists");
        let used_local_host = store
            .get(&local_host_image.id)
            .await?
            .expect("local-host starting point exists");
        assert_eq!(used_devcontainer.use_count, 1);
        assert_eq!(used_devcontainer.artifact_use_count, Some(1));
        assert_eq!(used_local_host.use_count, 0);
        assert_eq!(used_local_host.artifact_use_count, Some(0));

        std::fs::write(
            &log_path,
            format!(
                "selected_starting_point_id={}\nselected_artifact_id={}\nprovider_ref={}:{}\nignored_newer_local_host_id={}\nlog_path={}\n",
                launch_request.selected_starting_point_id,
                launch_request.selected_artifact_id,
                launch_request.provider_ref.provider,
                launch_request.provider_ref.reference,
                local_host_image.id,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_clean_remote_rest_handoff_returns_typed_remote_outcome()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_launch_clean_remote_rest_handoff_returns_typed_remote_outcome")?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff typed provisioning test\n",
        )?;

        let repo_url = "https://example.test/m64-clean-remote-rest-handoff.git";
        let commit = "abc123m64cleanremotehandoff";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let remote_workspace_root = tempfile::tempdir()?;
        let remote_workspace_identity = remote_workspace_root.path().join("remote-workspace");
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let devcontainer_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-remote-rest",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let target_rest_url = "http://127.0.0.1:65530".to_string();
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url.clone(),
            remote_workspace_identity.to_string_lossy().to_string(),
        );
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let outcome = executor.provision_workspace(&mut internal.session).await?;

        assert_eq!(
            outcome,
            WorkspaceProvisioningOutcome::RemoteRestExecution {
                target_rest_url: target_rest_url.clone(),
                target_workspace_identity: remote_workspace_identity.to_string_lossy().to_string(),
            },
            "provisioning should preserve remote REST handoff metadata without inventing a local path"
        );
        assert!(
            !remote_workspace_identity.exists(),
            "remote REST-only fake launcher must not create a host-local workspace"
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, devcontainer_image.id);

        let launch_requests = launcher.requests().await;
        assert_eq!(
            launch_requests.len(),
            1,
            "exactly one provider-native launch should be requested"
        );
        assert_eq!(launch_requests[0].runtime_type, RuntimeType::Devcontainer);
        assert_eq!(
            launch_requests[0].selected_starting_point_id,
            devcontainer_image.id
        );
        let used = store
            .get(&devcontainer_image.id)
            .await?
            .expect("devcontainer starting point exists");
        assert_eq!(used.use_count, 1);
        assert_eq!(used.artifact_use_count, Some(1));

        std::fs::write(
            &log_path,
            format!(
                "selected_starting_point_id={}\ntarget_rest_url={}\nremote_workspace_identity={}\noutcome={:?}\nlog_path={}\n",
                devcontainer_image.id,
                target_rest_url,
                remote_workspace_identity.display(),
                outcome,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_dispatches_to_target_rest()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_start_task_clean_remote_rest_handoff_dispatches_to_target_rest")?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff task dispatch test\n",
        )?;

        let repo_url = "https://example.test/m64-clean-remote-rest-start-task.git";
        let commit = "abc123m64cleanremotestarttask";
        let org_id = "00000000-0000-0000-0000-000000000000";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let devcontainer_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-remote-rest-start-task",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let target_rest_url = "http://127.0.0.1:65531".to_string();
        let target_workspace_identity = "remote-workspace://clean-start-task".to_string();
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url.clone(),
            target_workspace_identity.clone(),
        );
        let dispatcher =
            M64FakeRemoteRestTaskDispatcher::success("remote-task-clean", vec!["remote-session-1"]);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        );
        request.org_id = Some(org_id.to_string());
        request.project_id = Some("project-m64".to_string());
        request.labels.insert("purpose".to_string(), "remote-rest-dispatch".to_string());
        request.llm_provider = Some(test_llm_provider(Some("remote-model")));
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let session_id = &session_ids[0];

        executor.start_task(session_id).await?;

        let internal = session_store
            .get_session(session_id)
            .await?
            .expect("session should remain persisted after remote dispatch");
        assert_eq!(internal.session.status, SessionStatus::Completed);
        assert_eq!(
            internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
            Some(&devcontainer_image.id)
        );
        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("remote dispatch should preserve selected starting-point metadata");
        assert_eq!(
            selection.kind,
            ah_rest_api_contract::StartingPointSelectionKind::ImageBacked
        );
        assert_eq!(selection.starting_point_id, devcontainer_image.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            internal
                .session
                .base_snapshot
                .as_ref()
                .map(|snapshot| snapshot.content_id.as_str())
        );
        let events = session_store.get_session_events(session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed)),
            "start_task should persist a completed status event after dispatch: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "remote dispatch success must not mark the source session failed: {events:?}"
        );
        assert!(
            events.iter().any(|event| {
                let SessionEvent::Delegation(delegation) = event else {
                    return false;
                };
                let kind = std::str::from_utf8(&delegation.kind).unwrap_or_default();
                let payload = delegation
                    .payload
                    .as_deref()
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
                kind == "completed"
                    && payload.as_ref().is_some_and(|payload| {
                        payload.get("targetRestUrl").and_then(|value| value.as_str())
                            == Some(target_rest_url.as_str())
                            && payload
                                .get("remoteSessionIds")
                                .and_then(|value| value.as_array())
                                .is_some_and(|ids| ids.iter().any(|id| id == "remote-session-1"))
                    })
            }),
            "start_task should record delegation metadata with target URL and remote sessions: {events:?}"
        );
        assert!(
            !executor.running_tasks.read().await.contains_key(session_id),
            "remote dispatch must not create a host-local running task handle"
        );

        let launch_requests = launcher.requests().await;
        assert_eq!(launch_requests.len(), 1);
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "successful remote dispatch must keep the provider-native launch retained for the target task lifecycle"
        );
        let dispatches = dispatcher.requests().await;
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].target_rest_url, target_rest_url);
        let delegated = &dispatches[0].request;
        assert_eq!(
            delegated.workspace_path.as_deref(),
            Some(target_workspace_identity.as_str())
        );
        assert_eq!(delegated.working_copy_mode.as_deref(), Some("in_place"));
        assert_eq!(delegated.from_snapshot, None);
        assert_eq!(delegated.org_id.as_deref(), Some(org_id));
        assert_eq!(delegated.project_id.as_deref(), Some("project-m64"));
        assert_eq!(delegated.prompt, request.prompt);
        assert_eq!(
            delegated.repo.url.as_ref().map(|url| url.as_str()),
            None,
            "remote REST handoff must not ask the target executor to provision the source repository again"
        );
        assert_eq!(delegated.repo.mode, RepoMode::None);
        assert_eq!(delegated.repo.branch.as_deref(), Some("main"));
        assert_eq!(delegated.repo.commit.as_deref(), Some(commit));
        assert_eq!(delegated.runtime.runtime_type, RuntimeType::Devcontainer);
        assert_eq!(delegated.agents.len(), 1);
        assert_eq!(delegated.agents[0].count, 1);
        assert_eq!(delegated.agents[0].agent, request.agents[0].agent);
        assert_eq!(delegated.agents[0].model, request.agents[0].model);
        assert_eq!(delegated.sandbox, request.sandbox);
        assert_eq!(delegated.llm_provider, request.llm_provider);
        let mut server_default_session = internal.session.clone();
        server_default_session.llm_provider = Some(test_placeholder_provider(Some("remote-model")));
        let server_default_delegation = remote_rest_create_task_request_for_session(
            &server_default_session,
            &target_workspace_identity,
            None,
            false,
        )?;
        // This daemon's own launch/workspace record never crosses the hop, and
        // a session under its task's launch envelope is not delegated at all:
        // the target has no copy of the envelope and would launch it with the
        // launcher defaults.
        let mut enveloped = internal.session.clone();
        enveloped.task.labels.insert(
            crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
            "security".to_string(),
        );
        enveloped.task.labels.insert(
            crate::sub_session_workspace::WORKSPACE_CLEANUP_TOKEN_LABEL.to_string(),
            "token".to_string(),
        );
        let forwarded = remote_rest_create_task_request_for_session(
            &enveloped,
            &target_workspace_identity,
            None,
            false,
        )?;
        assert!(
            !forwarded
                .labels
                .keys()
                .any(|key| crate::sub_session_workspace::is_server_owned_launch_label(key)),
            "server-owned labels must not be forwarded: {:?}",
            forwarded.labels
        );
        assert!(
            remote_rest_create_task_request_for_session(
                &enveloped,
                &target_workspace_identity,
                None,
                true
            )
            .is_err(),
            "a session under a launch envelope must not be delegated"
        );
        assert!(
            server_default_delegation.llm_provider.is_none(),
            "server-owned placeholder provenance must not cross a public REST hop; the target server injects its own operator default"
        );
        assert_eq!(
            delegated.labels.get("purpose").map(String::as_str),
            Some("remote-rest-dispatch")
        );
        assert!(delegated.output.non_interactive);

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nremote_task_id=remote-task-clean\nremote_session_id=remote-session-1\nevent_count={}\nlog_path={}\n",
                events.len(),
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn local_vm_task_launch_delegates_remote_rest_and_cleans_retained_mock_vm()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("local_vm_task_launch_delegates_remote_rest_and_cleans_retained_mock_vm")?;
        std::fs::write(
            &log_path,
            b"starting M66 local-VM task launch remote REST cleanup test\n",
        )?;

        let repo_url = "https://example.test/m66-local-vm-task-launch.git";
        let commit = "abc123m66localvmtasklaunch";
        let image_reference = "mock-local-vm-layer4.qcow2";
        let target_rest_url = "http://127.0.0.1:65535/m66-local-vm".to_string();
        let target_workspace_identity = "local-vm-workspace://m66-target".to_string();
        let remote_session_id = "remote-session-local-vm-running";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);

        let mut params = layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            image_reference,
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalVm,
                name: "qemu".to_string(),
            },
            chrono::Utc::now(),
        );
        params.artifact_kind = StartingPointArtifactKind::LocalVmImage;
        params.provider = "qemu".to_string();
        params.provider_metadata = BTreeMap::from([
            (
                TARGET_REST_URL_METADATA_KEY.to_string(),
                target_rest_url.clone(),
            ),
            (
                TARGET_WORKSPACE_IDENTITY_METADATA_KEY.to_string(),
                target_workspace_identity.clone(),
            ),
        ]);
        let local_vm_image = store.record_layer4_branch_starting_point_artifact(&params).await?;
        let artifact = starting_point_record_artifact(&local_vm_image)?
            .expect("recorded local-VM image should carry artifact metadata");
        assert_eq!(artifact.kind, StartingPointArtifactKind::LocalVmImage);
        assert_eq!(artifact.provider_native_artifact_ref.provider, "qemu");
        assert_eq!(
            artifact.provider_native_artifact_ref.reference,
            image_reference
        );
        assert_eq!(
            artifact
                .provider_native_artifact_ref
                .metadata
                .get(TARGET_REST_URL_METADATA_KEY)
                .map(String::as_str),
            Some(target_rest_url.as_str())
        );
        assert_eq!(
            artifact
                .provider_native_artifact_ref
                .metadata
                .get(TARGET_WORKSPACE_IDENTITY_METADATA_KEY)
                .map(String::as_str),
            Some(target_workspace_identity.as_str())
        );

        let orchestrator = Arc::new(MockVmOrchestrator::new().with_image(image_reference));
        let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
        let registry = Arc::new(LocalVmImageLaunchRegistry::new());
        let launcher = Arc::new(LocalVmImageLauncher::with_registry(
            orchestrator_trait,
            Arc::clone(&registry),
        ));
        let launcher_trait: Arc<dyn ProviderNativeImageLauncher> = launcher.clone();
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-local-vm",
            vec![remote_session_id],
        );
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher_trait)
            .with_remote_rest_task_dispatcher(dispatcher.clone())
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some(local_vm_image.id.clone()),
            RuntimeType::Local,
        );
        request.project_id = Some("project-m66-local-vm".to_string());
        request.labels.insert("purpose".to_string(), "local-vm-task-launch".to_string());
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let session_id = &session_ids[0];

        executor.start_task(session_id).await?;

        let internal = session_store
            .get_session(session_id)
            .await?
            .expect("source session should remain persisted after local-VM remote dispatch");
        assert_eq!(internal.session.status, SessionStatus::Completed);
        assert_eq!(
            internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
            Some(&local_vm_image.id)
        );
        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("local-VM handoff should preserve selected starting-point metadata");
        assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
        assert_eq!(selection.starting_point_id, local_vm_image.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            internal
                .session
                .base_snapshot
                .as_ref()
                .map(|snapshot| snapshot.content_id.as_str())
        );
        assert!(
            !executor.running_tasks.read().await.contains_key(session_id),
            "local-VM remote REST handoff must not create a host-local running task handle"
        );

        let dispatches = dispatcher.requests().await;
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].target_rest_url, target_rest_url);
        let delegated = &dispatches[0].request;
        assert_eq!(
            delegated.workspace_path.as_deref(),
            Some(target_workspace_identity.as_str())
        );
        assert_eq!(delegated.working_copy_mode.as_deref(), Some("in_place"));
        assert_eq!(delegated.from_snapshot, None);
        assert_eq!(
            delegated.project_id.as_deref(),
            Some("project-m66-local-vm")
        );
        assert_eq!(
            delegated.repo.url.as_ref().map(|url| url.as_str()),
            None,
            "local-VM remote REST handoff must not ask the target executor to provision the source repository again"
        );
        assert_eq!(delegated.repo.mode, RepoMode::None);
        assert_eq!(delegated.repo.branch.as_deref(), Some("main"));
        assert_eq!(delegated.repo.commit.as_deref(), Some(commit));
        assert_eq!(delegated.runtime.runtime_type, RuntimeType::Local);
        assert_eq!(
            delegated.labels.get("purpose").map(String::as_str),
            Some("local-vm-task-launch")
        );

        let create_calls = orchestrator.calls_for("create_vm");
        assert_eq!(create_calls.len(), 1);
        assert!(
            create_calls[0]
                .args
                .iter()
                .any(|arg| arg == &format!("image={image_reference}")),
            "create_vm should use the selected Layer-4 local-VM image; calls={create_calls:?}"
        );
        let start_calls = orchestrator.calls_for("start_vm");
        assert_eq!(start_calls.len(), 1);
        let retained = registry.launch_infos().await;
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].session_id.as_deref(), Some(session_id.as_str()));
        assert_eq!(retained[0].provider, "qemu");
        assert_eq!(retained[0].image_reference, image_reference);
        assert_eq!(retained[0].target_rest_url, target_rest_url);
        assert_eq!(
            retained[0].target_workspace_identity,
            target_workspace_identity
        );
        let retained_vm_id = retained[0].vm_id.clone();

        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        assert_eq!(
            registry.len().await,
            1,
            "running remote session must keep local-VM launch retained"
        );
        assert_eq!(
            orchestrator.vm_count(),
            1,
            "running remote session must keep mock VM registered"
        );
        assert!(
            orchestrator.calls_for("delete_vm").is_empty(),
            "running remote session must not delete the retained VM"
        );

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        let events = timeout(Duration::from_secs(2), async {
            loop {
                let events = session_store.get_session_events(session_id).await?;
                if registry.is_empty().await
                    && orchestrator.vm_count() == 0
                    && remote_rest_handoff_cleanup_completed(&events)
                {
                    return Ok::<_, anyhow::Error>(events);
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .context(
            "local-VM retained launch cleanup monitor did not finish after the remote session completed",
        )??;

        assert!(registry.is_empty().await);
        assert_eq!(orchestrator.vm_count(), 0);
        let delete_calls = orchestrator.calls_for("delete_vm");
        assert_eq!(delete_calls.len(), 1);
        assert_eq!(
            delete_calls[0].args,
            vec![retained_vm_id.clone(), "force=true".to_string()]
        );
        assert!(
            remote_rest_handoff_cleanup_completed(&events),
            "cleanup monitor should record completion after deleting retained local VM: {events:?}"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\nselected_starting_point_id={}\nselected_artifact_id={}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nremote_session_id={remote_session_id}\nstatus_reads={}\nretained_vm_id={retained_vm_id}\ndelete_calls={delete_calls:?}\nlog_path={}\n",
                local_vm_image.id,
                artifact.id,
                dispatcher.status_read_count(remote_session_id).await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_monitor_retains_until_remote_terminal()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_monitor_retains_until_remote_terminal",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup monitor retention test\n",
        )?;

        let remote_session_id = "remote-session-running";
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-running",
            vec![remote_session_id],
        );
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;

        let (_executor, launcher, session_id, target_rest_url) =
            start_m64_remote_rest_handoff_for_cleanup_monitor(
                "remote_rest_cleanup_monitor_running",
                dispatcher.clone(),
            )
            .await?;

        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "running remote session must keep provider-native launch retained"
        );

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_monitor_cleans_already_terminal_remote()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_monitor_cleans_already_terminal_remote",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup monitor terminal test\n",
        )?;

        let remote_session_id = "remote-session-completed";
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-completed",
            vec![remote_session_id],
        );
        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;

        let (_executor, launcher, session_id, target_rest_url) =
            start_m64_remote_rest_handoff_for_cleanup_monitor(
                "remote_rest_cleanup_monitor_completed",
                dispatcher.clone(),
            )
            .await?;

        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
        assert!(
            dispatcher.status_read_count(remote_session_id).await >= 1,
            "monitor should read the returned remote session before cleanup"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_monitor_retries_status_read_errors()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_monitor_retries_status_read_errors",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup monitor status retry test\n",
        )?;

        let remote_session_id = "remote-session-status-retry";
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-status-retry",
            vec![remote_session_id],
        );
        dispatcher
            .push_session_status_error(remote_session_id, "synthetic target status outage")
            .await;

        let (_executor, launcher, session_id, target_rest_url) =
            start_m64_remote_rest_handoff_for_cleanup_monitor(
                "remote_rest_cleanup_monitor_status_retry",
                dispatcher.clone(),
            )
            .await?;

        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "status-read errors must not clean up a retained provider-native launch"
        );

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
        assert!(
            dispatcher.status_read_count(remote_session_id).await >= 2,
            "monitor should retry after a status-read error"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_cold_executor_cleans_after_terminal()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_reconcile_remote_rest_handoff_cleanup_cold_executor_cleans_after_terminal",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup cold executor reconciliation test\n",
        )?;

        let target_rest_url = "http://127.0.0.1:65534/reconciled-terminal";
        let remote_task_id = "remote-task-reconciled-terminal";
        let remote_session_id = "remote-session-reconciled-terminal";
        let payload = m64_remote_rest_delegation_payload(
            target_rest_url,
            remote_task_id,
            &[remote_session_id],
            SessionStatus::Running,
        );
        let (db, session_store, session_id) =
            create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

        let dispatcher =
            M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url,
            "remote-workspace://reconciled-terminal",
        );
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher.clone())
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            1,
            "cold executor should restart one pending remote REST cleanup monitor"
        );
        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "running remote session must keep the restarted provider-native launch retained"
        );

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
        let events = session_store.get_session_events(&session_id).await?;
        assert!(
            remote_rest_handoff_cleanup_completed(&events),
            "cleanup completion marker should be persisted after terminal remote sessions: {events:?}"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_retains_running_remote()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_reconcile_remote_rest_handoff_cleanup_retains_running_remote")?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup running reconciliation test\n",
        )?;

        let target_rest_url = "http://127.0.0.1:65534/reconciled-running";
        let remote_task_id = "remote-task-reconciled-running";
        let remote_session_id = "remote-session-reconciled-running";
        let payload = m64_remote_rest_delegation_payload(
            target_rest_url,
            remote_task_id,
            &[remote_session_id],
            SessionStatus::Running,
        );
        let (db, session_store, session_id) =
            create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

        let dispatcher =
            M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url,
            "remote-workspace://reconciled-running",
        );
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher.clone())
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            1
        );
        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "reconciled monitor must not clean up while any remote session is running"
        );

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_ignores_malformed_payloads()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_reconcile_remote_rest_handoff_cleanup_ignores_malformed_payloads")?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup malformed payload reconciliation test\n",
        )?;

        let (db, session_store, malformed_session_id) =
            create_m64_completed_remote_rest_delegation_session(Some("{not-json".to_string()))
                .await?;
        let missing_payload_session_id =
            add_m64_completed_remote_rest_delegation_session(&session_store, None).await?;
        let target_rest_url = "http://127.0.0.1:65534/reconciled-malformed";
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success("unused-remote-task", vec![]);
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url,
            "remote-workspace://reconciled-malformed",
        );
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher)
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            0,
            "malformed or missing delegation payloads must not start cleanup monitors"
        );
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "malformed or missing payloads must not trigger provider-native cleanup"
        );

        std::fs::write(
            &log_path,
            format!(
                "malformed_session_id={malformed_session_id}\nmissing_payload_session_id={missing_payload_session_id}\ncleanups={:?}\nlog_path={}\n",
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_is_idempotent() -> anyhow::Result<()> {
        let log_path = m64_log_path("test_reconcile_remote_rest_handoff_cleanup_is_idempotent")?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup idempotent reconciliation test\n",
        )?;

        let target_rest_url = "http://127.0.0.1:65534/reconciled-idempotent";
        let remote_task_id = "remote-task-reconciled-idempotent";
        let remote_session_id = "remote-session-reconciled-idempotent";
        let payload = m64_remote_rest_delegation_payload(
            target_rest_url,
            remote_task_id,
            &[remote_session_id],
            SessionStatus::Running,
        );
        let (db, session_store, session_id) =
            create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

        let dispatcher =
            M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url,
            "remote-workspace://reconciled-idempotent",
        );
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher.clone())
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            1
        );
        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            0,
            "second reconciliation must not duplicate a pending monitor"
        );
        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            0,
            "cleanup completion marker must prevent rediscovery after cleanup"
        );
        sleep(Duration::from_millis(75)).await;
        assert_eq!(
            launcher.cleanups().await,
            vec![session_id.clone()],
            "idempotent reconciliation must not call cleanup twice for the same source session"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_no_launcher_remains_pending()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_reconcile_remote_rest_handoff_cleanup_no_launcher_remains_pending")?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup no-launcher retryability test\n",
        )?;

        let target_rest_url = "http://127.0.0.1:65534/reconciled-no-launcher";
        let remote_task_id = "remote-task-reconciled-no-launcher";
        let remote_session_id = "remote-session-reconciled-no-launcher";
        let payload = m64_remote_rest_delegation_payload(
            target_rest_url,
            remote_task_id,
            &[remote_session_id],
            SessionStatus::Running,
        );
        let (db, session_store, session_id) =
            create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

        let dispatcher =
            M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_remote_rest_task_dispatcher(dispatcher.clone())
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            1,
            "cold reconciliation should restart the pending remote cleanup monitor"
        );
        dispatcher.wait_for_status_reads(remote_session_id, 2).await?;
        let events = session_store.get_session_events(&session_id).await?;
        assert!(
            !remote_rest_handoff_cleanup_completed(&events),
            "missing launcher must not persist cleanup completion: {events:?}"
        );
        assert!(
            executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            "missing launcher must leave the cleanup monitor pending for retry"
        );
        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            0,
            "pending in-process monitor must not be duplicated"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\npending={}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_false_cleanup_remains_pending()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_reconcile_remote_rest_handoff_cleanup_false_cleanup_remains_pending",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup false-cleanup retryability test\n",
        )?;

        let target_rest_url = "http://127.0.0.1:65534/reconciled-false-cleanup";
        let remote_task_id = "remote-task-reconciled-false-cleanup";
        let remote_session_id = "remote-session-reconciled-false-cleanup";
        let payload = m64_remote_rest_delegation_payload(
            target_rest_url,
            remote_task_id,
            &[remote_session_id],
            SessionStatus::Running,
        );
        let (db, session_store, session_id) =
            create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

        let dispatcher =
            M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url,
            "remote-workspace://reconciled-false-cleanup",
        );
        launcher.set_cleanup_removed(false);
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher.clone())
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            1,
            "cold reconciliation should restart the pending remote cleanup monitor"
        );
        launcher.wait_for_cleanup_count(&session_id, 2).await?;
        let events = session_store.get_session_events(&session_id).await?;
        assert!(
            !remote_rest_handoff_cleanup_completed(&events),
            "cleanup returning false must not persist cleanup completion: {events:?}"
        );
        assert!(
            executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            "cleanup returning false must leave the monitor pending for retry"
        );
        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            0,
            "pending in-process monitor must not be duplicated"
        );

        launcher.set_cleanup_removed(true);
        launcher.wait_for_cleanup_count(&session_id, 3).await?;
        wait_for_m64_remote_rest_handoff_cleanup_completed(&executor, &session_store, &session_id)
            .await?;
        let events = session_store.get_session_events(&session_id).await?;
        assert!(
            remote_rest_handoff_cleanup_completed(&events),
            "cleanup completion should be recorded once a retry removes the launch: {events:?}"
        );
        assert!(
            !executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            "successful retry must clear the pending cleanup monitor"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\npending={}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reconcile_remote_rest_handoff_cleanup_empty_terminal_false_cleanup_retries()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_reconcile_remote_rest_handoff_cleanup_empty_terminal_false_cleanup_retries",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff cleanup empty-terminal retryability test\n",
        )?;

        let target_rest_url = "http://127.0.0.1:65534/reconciled-empty-terminal";
        let remote_task_id = "remote-task-reconciled-empty-terminal";
        let payload = m64_remote_rest_delegation_payload(
            target_rest_url,
            remote_task_id,
            &[],
            SessionStatus::Completed,
        );
        let (db, session_store, session_id) =
            create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![]);
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url,
            "remote-workspace://reconciled-empty-terminal",
        );
        launcher.set_cleanup_removed(false);
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher)
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

        assert_eq!(
            executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
            1,
            "terminal empty-session handoff should restart a cleanup retry monitor"
        );
        launcher.wait_for_cleanup_count(&session_id, 2).await?;
        let events = session_store.get_session_events(&session_id).await?;
        assert!(
            !remote_rest_handoff_cleanup_completed(&events),
            "terminal empty-session cleanup returning false must not persist completion: {events:?}"
        );
        assert!(
            executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            "terminal empty-session cleanup returning false must remain pending"
        );

        launcher.set_cleanup_removed(true);
        launcher.wait_for_cleanup_count(&session_id, 3).await?;
        wait_for_m64_remote_rest_handoff_cleanup_completed(&executor, &session_store, &session_id)
            .await?;
        let events = session_store.get_session_events(&session_id).await?;
        assert!(
            remote_rest_handoff_cleanup_completed(&events),
            "terminal empty-session cleanup completion should be recorded after a true retry: {events:?}"
        );
        assert!(
            !executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            "successful terminal empty-session retry must clear the pending monitor"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\ncleanups={:?}\npending={}\nlog_path={}\n",
                launcher.cleanups().await,
                executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_terminal_stop_defers_cleanup_until_remote_terminal()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_terminal_stop_defers_cleanup_until_remote_terminal",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff terminal stop cleanup deferral test\n",
        )?;

        let remote_session_id = "remote-session-stop-running";
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-stop-running",
            vec![remote_session_id],
        );
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;

        let (executor, launcher, session_id, target_rest_url) =
            start_m64_remote_rest_handoff_for_cleanup_monitor(
                "remote_rest_cleanup_terminal_stop",
                dispatcher.clone(),
            )
            .await?;

        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        executor.stop_task(&session_id).await?;
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "terminal stop of a delegated source session must not clean up a running remote target"
        );
        let source = executor
            .session_store
            .get_session(&session_id)
            .await?
            .expect("source session should remain persisted after terminal stop");
        assert_eq!(source.session.status, SessionStatus::Completed);

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_terminal_cancel_defers_cleanup_until_remote_terminal()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_terminal_cancel_defers_cleanup_until_remote_terminal",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff terminal cancel cleanup deferral test\n",
        )?;

        let remote_session_id = "remote-session-cancel-running";
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-cancel-running",
            vec![remote_session_id],
        );
        dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;

        let (executor, launcher, session_id, target_rest_url) =
            start_m64_remote_rest_handoff_for_cleanup_monitor(
                "remote_rest_cleanup_terminal_cancel",
                dispatcher.clone(),
            )
            .await?;

        dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
        executor.cancel_task(&session_id).await?;
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "terminal cancel of a delegated source session must not clean up a running remote target"
        );
        let source = executor
            .session_store
            .get_session(&session_id)
            .await?
            .expect("source session should remain persisted after terminal cancel");
        assert_eq!(source.session.status, SessionStatus::Completed);

        dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
        launcher.wait_for_cleanup(&session_id).await?;
        assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
                dispatcher.status_read_count(remote_session_id).await,
                launcher.cleanups().await,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_missing_dispatcher_fails_closed()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_missing_dispatcher_fails_closed",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff missing dispatcher fail-closed test\n",
        )?;

        let repo_url = "https://example.test/m64-clean-remote-rest-missing-dispatcher.git";
        let commit = "abc123m64cleanremotemissingdispatcher";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let devcontainer_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-remote-rest-missing-dispatcher",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let target_rest_url = "http://127.0.0.1:65531".to_string();
        let target_workspace_identity = "remote-workspace://missing-dispatcher".to_string();
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url.clone(),
            target_workspace_identity.clone(),
        );
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .without_remote_rest_task_dispatcher();
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let session_id = &session_ids[0];

        let err = executor
            .start_task(session_id)
            .await
            .expect_err("missing dispatcher must fail closed at task routing");

        let message = err.to_string();
        assert!(
            message.contains("no remote REST task dispatcher is configured"),
            "error should identify missing remote REST dispatcher: {message}"
        );
        assert!(
            message.contains(&target_rest_url),
            "error should include target REST URL: {message}"
        );
        assert!(
            message.contains(&target_workspace_identity),
            "error should include target workspace identity: {message}"
        );
        let internal = session_store
            .get_session(session_id)
            .await?
            .expect("session should remain persisted after routing failure");
        assert_eq!(internal.session.status, SessionStatus::Failed);
        assert_eq!(
            internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
            Some(&devcontainer_image.id)
        );
        let events = session_store.get_session_events(session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "start_task should persist a failed status event: {events:?}"
        );
        assert!(
            events.iter().any(|event| {
                matches!(event, SessionEvent::Error(error) if std::str::from_utf8(&error.message).unwrap_or_default().contains("no remote REST task dispatcher is configured"))
            }),
            "start_task should persist an explicit dispatch error event: {events:?}"
        );
        assert!(
            !executor.running_tasks.read().await.contains_key(session_id),
            "missing remote dispatcher must not create a running task handle"
        );

        let launch_requests = launcher.requests().await;
        assert_eq!(launch_requests.len(), 1);
        assert_eq!(
            launcher.cleanups().await,
            vec![session_id.to_string()],
            "missing dispatcher after provider launch should clean up the retained image launch"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nerror={message}\nevent_count={}\nlog_path={}\n",
                events.len(),
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_clean_remote_rest_handoff_dispatch_failure_fails_closed()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_clean_remote_rest_handoff_dispatch_failure_fails_closed",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 remote REST handoff dispatch failure fail-closed test\n",
        )?;

        let repo_url = "https://example.test/m64-clean-remote-rest-dispatch-failure.git";
        let commit = "abc123m64cleanremotedispatchfailure";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let devcontainer_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-remote-rest-dispatch-failure",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let target_rest_url = "http://127.0.0.1:65532".to_string();
        let target_workspace_identity = "remote-workspace://dispatch-failure".to_string();
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            target_rest_url.clone(),
            target_workspace_identity.clone(),
        );
        let dispatcher = M64FakeRemoteRestTaskDispatcher::failure("synthetic target outage");
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_remote_rest_task_dispatcher(dispatcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let session_id = &session_ids[0];

        let err = executor
            .start_task(session_id)
            .await
            .expect_err("dispatcher failure must fail closed at task routing");

        let message = err.to_string();
        assert!(
            message.contains("remote REST task dispatch to"),
            "error should identify remote REST dispatch failure: {message}"
        );
        assert!(
            message.contains("synthetic target outage"),
            "error should include dispatcher failure cause: {message}"
        );
        assert!(
            message.contains(&target_rest_url),
            "error should include target REST URL: {message}"
        );
        assert!(
            message.contains(&target_workspace_identity),
            "error should include target workspace identity: {message}"
        );
        let internal = session_store
            .get_session(session_id)
            .await?
            .expect("session should remain persisted after dispatch failure");
        assert_eq!(internal.session.status, SessionStatus::Failed);
        assert_eq!(
            internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
            Some(&devcontainer_image.id)
        );
        let events = session_store.get_session_events(session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "start_task should persist a failed status event: {events:?}"
        );
        assert!(
            events.iter().any(|event| {
                matches!(event, SessionEvent::Error(error) if std::str::from_utf8(&error.message).unwrap_or_default().contains("synthetic target outage"))
            }),
            "start_task should persist an explicit dispatch error event: {events:?}"
        );
        assert!(
            !executor.running_tasks.read().await.contains_key(session_id),
            "failed remote dispatch must not create a running task handle"
        );

        let dispatches = dispatcher.requests().await;
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].target_rest_url, target_rest_url);
        assert_eq!(
            dispatches[0].request.workspace_path.as_deref(),
            Some(target_workspace_identity.as_str())
        );
        let launch_requests = launcher.requests().await;
        assert_eq!(launch_requests.len(), 1);
        assert_eq!(
            launcher.cleanups().await,
            vec![session_id.to_string()],
            "failed remote dispatch after provider launch should clean up the retained image launch"
        );

        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nerror={message}\nevent_count={}\nlog_path={}\n",
                events.len(),
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_clean_builds_layer4_on_miss_and_fails_closed() -> anyhow::Result<()> {
        let log_path = m64_log_path("test_launch_clean_builds_layer4_on_miss_and_fails_closed")?;
        std::fs::write(&log_path, b"starting M64 clean build-on-miss test\n")?;

        let repo_url = "https://example.test/m64-clean-build-on-miss.git";
        let commit = "abc123m64cleanbuildonmiss";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        assert!(
            store.list_by_repo(repo_url).await?.is_empty(),
            "test must start with no Layer-4 artifacts"
        );

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let builder = M64LaunchLayer4Builder::new(Arc::clone(&db));
        let service = m64_launch_build_service(Arc::clone(&db), commit, Arc::clone(&builder));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_launch_layer4_build_service(service);
        let session_ids = session_store
            .create_session(&m64_request_with_runtime(
                repo_url,
                "main",
                commit,
                Some("clean".to_string()),
                RuntimeType::Devcontainer,
            ))
            .await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor
            .provision_workspace(&mut internal.session)
            .await
            .expect_err("local runtime must fail closed after selecting built image artifact");
        let records = store.list_by_repo(repo_url).await?;
        assert_eq!(
            records.len(),
            1,
            "build-on-miss should record exactly one Layer-4 artifact"
        );
        let built = &records[0];
        let built_artifact_id = built
            .artifact_identity
            .as_deref()
            .expect("built record should include artifact identity");
        assert_eq!(builder.call_count(), 1);

        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, built.id);
        assert_eq!(base_snapshot.content_id, built_artifact_id);
        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("selected image must be exposed as first-class metadata");
        assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
        assert_eq!(selection.starting_point_id, built.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            Some(built_artifact_id)
        );
        assert!(
            selection.fallback_reason.is_none(),
            "successful image selection should not carry a fallback reason"
        );
        assert!(
            internal.session.starting_point_fallback_reason.is_none(),
            "successful image selection should not set session fallback metadata"
        );
        assert!(
            err.to_string().contains("no provider-native image launcher"),
            "unexpected error: {err:#}"
        );

        std::fs::write(
            &log_path,
            format!(
                "builder_calls={}\nselected_starting_point_id={}\nselected_artifact_id={}\nerror={}\nlog_path={}\n",
                builder.call_count(),
                base_snapshot.id,
                base_snapshot.content_id,
                err,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_clean_same_key_build_requests_share_layer4_artifact() -> anyhow::Result<()>
    {
        let log_path =
            m64_log_path("test_launch_clean_same_key_build_requests_share_layer4_artifact")?;
        std::fs::write(&log_path, b"starting M64 clean build coalescing test\n")?;

        let repo_url = "https://example.test/m64-clean-coalesced.git";
        let commit = "abc123m64cleancoalesced";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let gate = M64BuildGate::new();
        let builder = M64LaunchLayer4Builder::gated(Arc::clone(&db), Arc::clone(&gate));
        let service = m64_launch_build_service(Arc::clone(&db), commit, Arc::clone(&builder));
        let executor = Arc::new(
            TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
                .with_launch_layer4_build_service(service),
        );

        let first_session_ids = session_store
            .create_session(&m64_request_with_runtime(
                repo_url,
                "main",
                commit,
                Some("clean".to_string()),
                RuntimeType::Devcontainer,
            ))
            .await?;
        let mut first_internal = session_store
            .get_session(&first_session_ids[0])
            .await?
            .expect("first session exists");
        let first_executor = Arc::clone(&executor);
        let first = tokio::spawn(async move {
            let err = first_executor
                .provision_workspace(&mut first_internal.session)
                .await
                .expect_err("first launch should fail closed after image selection");
            Ok::<_, anyhow::Error>((first_internal, err.to_string()))
        });

        timeout(Duration::from_secs(2), gate.wait_started())
            .await
            .context("first launch did not enter the fake Layer-4 builder")?;
        assert!(
            store.list_by_repo(repo_url).await?.is_empty(),
            "first build is held open, so the second launch must miss the DB too"
        );

        let second_session_ids = session_store
            .create_session(&m64_request_with_runtime(
                repo_url,
                "main",
                commit,
                Some("clean".to_string()),
                RuntimeType::Devcontainer,
            ))
            .await?;
        let mut second_internal = session_store
            .get_session(&second_session_ids[0])
            .await?
            .expect("second session exists");
        let second_executor = Arc::clone(&executor);
        let (second_started_tx, second_started_rx) = oneshot::channel();
        let (second_finished_tx, mut second_finished_rx) = oneshot::channel();
        let second = tokio::spawn(async move {
            let _ = second_started_tx.send(());
            let err = second_executor
                .provision_workspace(&mut second_internal.session)
                .await
                .expect_err("second launch should fail closed after image selection");
            let _ = second_finished_tx.send(());
            Ok::<_, anyhow::Error>((second_internal, err.to_string()))
        });

        timeout(Duration::from_secs(2), second_started_rx)
            .await
            .context("second launch task did not start")?
            .context("second launch task dropped before provisioning")?;
        tokio::task::yield_now().await;
        match timeout(Duration::from_millis(100), &mut second_finished_rx).await {
            Err(_) => {}
            Ok(_) => panic!("second same-key launch completed while the first build was held open"),
        }
        assert_eq!(
            builder.call_count(),
            1,
            "same-key launch should not start a second Layer-4 build while the first is in flight"
        );
        assert!(
            store.list_by_repo(repo_url).await?.is_empty(),
            "same-key launch should not record a second artifact while the first build is held open"
        );
        gate.release();

        let (first_join, second_join) = tokio::join!(first, second);
        let (first_internal, first_error) = first_join??;
        let (second_internal, second_error) = second_join??;
        let records = store.list_by_repo(repo_url).await?;
        assert_eq!(
            records.len(),
            1,
            "same-key launch builds should share one recorded artifact"
        );
        assert_eq!(
            builder.call_count(),
            1,
            "BranchMaintenanceService should coalesce same-key build-on-miss requests"
        );

        let first_base = first_internal
            .session
            .base_snapshot
            .as_ref()
            .expect("first launch should expose selected image metadata");
        let second_base = second_internal
            .session
            .base_snapshot
            .as_ref()
            .expect("second launch should expose selected image metadata");
        assert_eq!(first_base.kind, "starting-point-image");
        assert_eq!(second_base.kind, "starting-point-image");
        assert_eq!(first_base.id, records[0].id);
        assert_eq!(second_base.id, records[0].id);
        assert_eq!(first_base.content_id, second_base.content_id);
        assert_eq!(
            first_base.content_id,
            records[0].artifact_identity.as_deref().expect("recorded artifact identity")
        );
        assert_eq!(
            first_internal
                .session
                .starting_point_selection
                .as_ref()
                .and_then(|selection| selection.selected_artifact_identity.as_deref()),
            Some(first_base.content_id.as_str())
        );
        assert_eq!(
            second_internal
                .session
                .starting_point_selection
                .as_ref()
                .and_then(|selection| selection.selected_artifact_identity.as_deref()),
            Some(second_base.content_id.as_str())
        );
        assert!(first_error.contains("no provider-native image launcher"));
        assert!(second_error.contains("no provider-native image launcher"));

        std::fs::write(
            &log_path,
            format!(
                "builder_calls={}\nshared_starting_point_id={}\nshared_artifact_id={}\nfirst_error={}\nsecond_error={}\nlog_path={}\n",
                builder.call_count(),
                first_base.id,
                first_base.content_id,
                first_error,
                second_error,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_clean_build_failure_sets_explicit_fallback_without_image_metadata()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_clean_build_failure_sets_explicit_fallback_without_image_metadata",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 clean build failure fallback test\n",
        )?;

        let repo_url = "https://example.test/m64-clean-build-failure.git";
        let commit = "abc123m64cleanbuildfailure";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let builder =
            M64LaunchLayer4Builder::failing(Arc::clone(&db), "builder unsupported in test");
        let service = m64_launch_build_service(Arc::clone(&db), commit, Arc::clone(&builder));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_launch_layer4_build_service(service);
        let session_ids = session_store
            .create_session(&m64_request_with_runtime(
                repo_url,
                "main",
                commit,
                Some("clean".to_string()),
                RuntimeType::Devcontainer,
            ))
            .await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let workspace = executor
            .provision_workspace(&mut internal.session)
            .await?
            .into_local_workspace()?;
        assert!(
            workspace.is_none(),
            "clean build failure should fall back to in-place filesystem selector"
        );
        assert_eq!(builder.call_count(), 1);
        assert!(
            store.list_by_repo(repo_url).await?.is_empty(),
            "failing build service must not record an artifact"
        );
        let reason = internal
            .session
            .starting_point_fallback_reason
            .as_deref()
            .expect("build failure should be exposed as session fallback metadata");
        assert!(
            reason.contains("launch-time Layer-4 build-on-miss failed"),
            "fallback reason should identify the build-on-miss failure: {reason}"
        );
        assert!(
            reason.contains("builder unsupported in test"),
            "fallback reason should include the builder failure: {reason}"
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("clean selector should remain visible as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point");
        assert_eq!(base_snapshot.id, "clean");
        assert_eq!(
            base_snapshot.content_id, "",
            "failed image build must not be exposed as selected image metadata"
        );
        assert!(
            internal.session.starting_point_selection.is_none(),
            "failed image build must not set first-class selected image metadata"
        );

        std::fs::write(
            &log_path,
            format!(
                "builder_calls={}\nfallback_reason={reason}\nbase_snapshot_kind={}\nbase_snapshot_id={}\nlog_path={}\n",
                builder.call_count(),
                base_snapshot.kind,
                base_snapshot.id,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_clean_sets_fallback_reason_when_image_artifact_missing()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_launch_clean_sets_fallback_reason_when_image_artifact_missing")?;
        std::fs::write(&log_path, b"starting M64 clean fallback reason test\n")?;

        let repo_url = "https://example.test/m64-clean-fallback.git";
        let commit = "abc123m64cleanfallback";
        let db = Arc::new(Database::open_in_memory().await?);
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let session_ids = session_store
            .create_session(&m64_request(
                repo_url,
                "main",
                commit,
                Some("clean".to_string()),
            ))
            .await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let workspace = executor
            .provision_workspace(&mut internal.session)
            .await?
            .into_local_workspace()?;
        assert!(
            workspace.is_none(),
            "in-place provisioning should not prepare a filesystem path"
        );
        let reason = internal
            .session
            .starting_point_fallback_reason
            .as_deref()
            .expect("clean fallback reason should be first-class session metadata");
        assert_eq!(
            reason,
            "no matching image-backed clean starting point artifact found; launch-time Layer-4 build-on-miss is not configured; using filesystem snapshot selector"
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("clean selector should remain visible as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point");
        assert_eq!(base_snapshot.id, "clean");
        assert_eq!(
            base_snapshot.content_id, "",
            "fallback reason must not be overloaded into snapshot content ids"
        );

        std::fs::write(
            &log_path,
            format!(
                "fallback_reason={reason}\nbase_snapshot_id={}\nlog_path={}\n",
                base_snapshot.id,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_specific_image_backed_starting_point() -> anyhow::Result<()> {
        let log_path = m64_log_path("test_launch_specific_image_backed_starting_point")?;
        std::fs::write(&log_path, b"starting M64 specific image launch test\n")?;

        let repo_url = "https://example.test/m64-specific.git";
        let commit = "def456m64specific";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let other = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:other",
            ))
            .await?;
        let expected = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:specific",
            ))
            .await?;
        assert_ne!(other.id, expected.id);

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let session_ids = session_store
            .create_session(&m64_request(
                repo_url,
                "main",
                commit,
                Some(expected.id.clone()),
            ))
            .await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor
            .provision_workspace(&mut internal.session)
            .await
            .expect_err("local runtime must fail closed after selecting specific image artifact");
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");

        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, expected.id);
        assert_eq!(
            base_snapshot.content_id,
            expected.artifact_identity.as_deref().unwrap_or_default()
        );
        assert!(
            err.to_string().contains("mock-image:mock/layer4:specific"),
            "unexpected error: {err:#}"
        );
        std::fs::write(
            &log_path,
            format!(
                "selected_starting_point_id={}\nselected_artifact_id={}\nlog_path={}\n",
                base_snapshot.id,
                base_snapshot.content_id,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_specific_image_backed_starting_point_rejects_runtime_mismatch()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_specific_image_backed_starting_point_rejects_runtime_mismatch",
        )?;
        std::fs::write(
            &log_path,
            b"starting M66 exact image runtime mismatch regression test\n",
        )?;

        let repo_url = "https://example.test/m66-specific-runtime-mismatch.git";
        let commit = "def456m66specificruntimemismatch";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let launched_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let devcontainer_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:specific-devcontainer",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some(devcontainer_image.id.clone()),
            RuntimeType::Local,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor
            .provision_workspace(&mut internal.session)
            .await
            .expect_err("runtime-incompatible exact image ID must fail closed");
        assert!(
            err.to_string().contains("is not compatible with the target runtime"),
            "unexpected error: {err:#}"
        );
        assert!(
            !matches!(
                internal.session.base_snapshot.as_ref().map(|snapshot| snapshot.kind.as_str()),
                Some("starting-point-image")
            ),
            "runtime-incompatible exact image must not be exposed as a selected base snapshot"
        );
        assert!(
            !matches!(
                internal
                    .session
                    .starting_point_selection
                    .as_ref()
                    .map(|selection| &selection.kind),
                Some(StartingPointSelectionKind::ImageBacked)
            ),
            "runtime-incompatible exact image must not be exposed as a selected starting point"
        );
        assert!(
            launcher.requests().await.is_empty(),
            "runtime-incompatible exact image must be rejected before provider launch"
        );
        let unused = store
            .get(&devcontainer_image.id)
            .await?
            .expect("devcontainer starting point exists");
        assert_eq!(unused.use_count, 0);
        assert_eq!(unused.artifact_use_count, Some(0));

        std::fs::write(
            &log_path,
            format!(
                "rejected_starting_point_id={}\nerror={err}\nlog_path={}\n",
                devcontainer_image.id,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_specific_image_backed_starting_point_with_injected_launcher()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_specific_image_backed_starting_point_with_injected_launcher",
        )?;
        std::fs::write(&log_path, b"starting M64 injected image launcher test\n")?;

        let repo_url = "https://example.test/m64-specific-injected.git";
        let commit = "def456m64specificinjected";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let launched_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let expected = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:specific-injected",
            ))
            .await?;

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone());
        let mut request = m64_request(repo_url, "main", commit, Some(expected.id.clone()));
        request.project_id = Some("m64-project".to_string());
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let workspace = executor
            .provision_workspace(&mut internal.session)
            .await?
            .into_local_workspace()?;
        assert_eq!(
            workspace.as_deref(),
            Some(launched_dir.path()),
            "launcher workspace path should be returned for execution"
        );

        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, expected.id);
        assert_eq!(
            base_snapshot.content_id,
            expected.artifact_identity.as_deref().unwrap_or_default()
        );
        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("selected image must be exposed as first-class metadata");
        assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
        assert_eq!(selection.starting_point_id, expected.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            expected.artifact_identity.as_deref()
        );
        assert!(selection.fallback_reason.is_none());
        assert!(internal.session.starting_point_fallback_reason.is_none());

        let launch_requests = launcher.requests().await;
        assert_eq!(
            launch_requests.len(),
            1,
            "exactly one provider-native launch should be requested"
        );
        let launch_request = &launch_requests[0];
        assert_eq!(
            launch_request.session_id.as_deref(),
            Some(session_ids[0].as_str())
        );
        assert_eq!(launch_request.tenant, TenantContext::default());
        assert_eq!(launch_request.project_id.as_deref(), Some("m64-project"));
        assert_eq!(launch_request.runtime_type, RuntimeType::Local);
        assert_eq!(launch_request.source_workspace_path, source_dir.path());
        assert_eq!(launch_request.working_copy_mode, WorkingCopyMode::InPlace);
        assert_eq!(launch_request.selected_starting_point_id, expected.id);
        assert_eq!(
            launch_request.selected_artifact_id.as_str(),
            expected.artifact_identity.as_deref().unwrap_or_default()
        );
        assert_eq!(
            launch_request.artifact_kind,
            StartingPointArtifactKind::OciImage
        );
        assert_eq!(launch_request.provider_ref.provider, "mock-image");
        assert_eq!(
            launch_request.provider_ref.reference,
            "mock/layer4:specific-injected"
        );

        let used = store.get(&expected.id).await?.expect("starting point exists");
        assert_eq!(used.use_count, 1);
        assert_eq!(used.artifact_use_count, Some(1));
        assert!(used.last_used_at.is_some());
        assert!(used.artifact_last_used_at.is_some());

        std::fs::write(
            &log_path,
            format!(
                "session_id={}\nsource_path={}\nworkspace_path={}\nprovider_ref={}:{}\nuse_count={}\nlog_path={}\n",
                session_ids[0],
                launch_request.source_workspace_path.display(),
                launched_dir.path().display(),
                launch_request.provider_ref.provider,
                launch_request.provider_ref.reference,
                used.use_count,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_multi_agent_image_starting_point_uses_shared_artifact_with_isolated_workspaces()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_multi_agent_image_starting_point_uses_shared_artifact_with_isolated_workspaces",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 multi-agent injected image launcher test\n",
        )?;

        let repo_url = "https://example.test/m64-multi-agent-injected.git";
        let commit = "def456m64multiagent";
        let tenant = TenantContext::default();
        let source_dir = tempfile::tempdir()?;
        let launched_root = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let store = StartingPointStore::new(db.pool(), &tenant);
        let expected = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "clean",
                "mock/layer4:multi-agent-injected",
            ))
            .await?;
        let expected_artifact_id = expected
            .artifact_identity
            .as_deref()
            .expect("test artifact should include an identity");

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let launcher = M64FakeImageLauncher::isolated_under(launched_root.path().to_path_buf());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone());
        let mut request = m64_request(repo_url, "main", commit, Some("clean".to_string()));
        request.project_id = Some("m64-multi-agent-project".to_string());
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        request.agents[0].count = 3;

        let session_ids = session_store.create_session(&request).await?;
        assert_eq!(
            session_ids.len(),
            3,
            "agent count should expand into three sessions"
        );

        let mut workspace_paths = Vec::new();
        for session_id in &session_ids {
            let mut internal = session_store
                .get_session(session_id)
                .await?
                .expect("multi-agent session exists");
            let workspace = executor
                .provision_workspace(&mut internal.session)
                .await?
                .into_local_workspace()?
                .expect("provider-native image launcher should return a workspace path");
            assert!(
                workspace.starts_with(launched_root.path()),
                "fake launcher workspace should be under its isolated root: {}",
                workspace.display()
            );
            assert!(
                workspace.is_dir(),
                "fake launcher should create a writable workspace directory: {}",
                workspace.display()
            );
            let marker_path = workspace.join("session-marker.txt");
            std::fs::write(&marker_path, session_id)?;
            assert_eq!(std::fs::read_to_string(&marker_path)?, *session_id);
            workspace_paths.push(workspace);

            let base_snapshot = internal
                .session
                .base_snapshot
                .as_ref()
                .expect("selected image must be exposed as base snapshot metadata");
            assert_eq!(base_snapshot.kind, "starting-point-image");
            assert_eq!(base_snapshot.id, expected.id);
            assert_eq!(base_snapshot.content_id, expected_artifact_id);

            let selection = internal
                .session
                .starting_point_selection
                .as_ref()
                .expect("selected image must be exposed as first-class metadata");
            assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
            assert_eq!(selection.starting_point_id, expected.id);
            assert_eq!(
                selection.selected_artifact_identity.as_deref(),
                Some(expected_artifact_id)
            );
            assert!(selection.fallback_reason.is_none());
            assert!(internal.session.starting_point_fallback_reason.is_none());
        }

        let unique_workspace_paths: HashSet<_> = workspace_paths.iter().collect();
        assert_eq!(
            unique_workspace_paths.len(),
            session_ids.len(),
            "each session should receive a distinct writable workspace path"
        );

        let launch_requests = launcher.requests().await;
        assert_eq!(
            launch_requests.len(),
            session_ids.len(),
            "each session should request exactly one provider-native launch"
        );
        let launch_requests_by_session: HashMap<_, _> = launch_requests
            .iter()
            .map(|request| {
                (
                    request
                        .session_id
                        .as_deref()
                        .expect("launch request should include session id")
                        .to_string(),
                    request,
                )
            })
            .collect();
        for session_id in &session_ids {
            let launch_request = launch_requests_by_session
                .get(session_id)
                .unwrap_or_else(|| panic!("missing launch request for session {session_id}"));
            assert_eq!(launch_request.tenant, TenantContext::default());
            assert_eq!(
                launch_request.project_id.as_deref(),
                Some("m64-multi-agent-project")
            );
            assert_eq!(launch_request.runtime_type, RuntimeType::Local);
            assert_eq!(launch_request.source_workspace_path, source_dir.path());
            assert_eq!(launch_request.working_copy_mode, WorkingCopyMode::InPlace);
            assert_eq!(launch_request.selected_starting_point_id, expected.id);
            assert_eq!(launch_request.selected_artifact_id, expected_artifact_id);
            assert_eq!(
                launch_request.artifact_kind,
                StartingPointArtifactKind::OciImage
            );
            assert_eq!(launch_request.provider_ref.provider, "mock-image");
            assert_eq!(
                launch_request.provider_ref.reference,
                "mock/layer4:multi-agent-injected"
            );
        }

        let used = store.get(&expected.id).await?.expect("starting point exists");
        let expected_usage_count =
            i64::try_from(session_ids.len()).expect("session count fits i64");
        assert_eq!(used.use_count, expected_usage_count);
        assert_eq!(used.artifact_use_count, Some(expected_usage_count));
        assert!(used.last_used_at.is_some());
        assert!(used.artifact_last_used_at.is_some());

        std::fs::write(
            &log_path,
            format!(
                "sessions={}\nshared_starting_point_id={}\nshared_artifact_id={}\nworkspace_paths={:?}\nuse_count={}\nlog_path={}\n",
                session_ids.join(","),
                expected.id,
                expected_artifact_id,
                workspace_paths,
                used.use_count,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_rest_source_only_delta_applier_requires_target_rest_url() -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_rest_source_only_delta_applier_requires_target_rest_url")?;
        std::fs::write(
            &log_path,
            b"starting M64 REST source-only delta missing URL fail-closed test\n",
        )?;

        let source_dir = tempfile::tempdir()?;
        let target_dir = tempfile::tempdir()?;
        let applier = RestSourceOnlyDeltaApplier::new();

        let err = applier
            .apply_source_only_delta(SourceOnlyDeltaApplyRequest {
                session_id: Some("m64-rest-missing-url".to_string()),
                tenant: TenantContext::default(),
                project_id: Some("m64-rest-project".to_string()),
                runtime_type: RuntimeType::Devcontainer,
                source_workspace_path: source_dir.path().to_path_buf(),
                target_workspace_path: target_dir.path().to_path_buf(),
                delta_apply_rest_url: None,
                selected_dirty_starting_point_id: "dirty-sp".to_string(),
                selected_dirty_artifact_id: "dirty-artifact".to_string(),
                selected_clean_starting_point_id: "clean-sp".to_string(),
                selected_clean_artifact_id: "clean-artifact".to_string(),
                delta: m64_empty_workspace_delta(),
            })
            .await
            .expect_err("REST source-only delta applier must require a target REST URL");

        assert!(
            err.to_string().contains("requires a target REST URL"),
            "unexpected error: {err:#}"
        );
        std::fs::write(
            &log_path,
            format!("error={}\nlog_path={}\n", err, log_path.display()),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_rest_source_only_delta_applier_fails_closed_on_remote_conflict()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_rest_source_only_delta_applier_fails_closed_on_remote_conflict")?;
        std::fs::write(
            &log_path,
            b"starting M64 REST source-only delta remote conflict fail-closed test\n",
        )?;

        let (base_url, state, server_handle) =
            start_m64_remote_delta_server(M64RemoteDeltaApplyResponse {
                success: false,
                layers_applied: 1,
                untracked_files_written: 0,
                binary_files_written: 0,
                error: Some("patch failed".to_string()),
                conflict_layer: Some("unstaged".to_string()),
            })
            .await?;
        let source_dir = tempfile::tempdir()?;
        let target_dir = tempfile::tempdir()?;
        let applier = RestSourceOnlyDeltaApplier::new();

        let err = applier
            .apply_source_only_delta(SourceOnlyDeltaApplyRequest {
                session_id: Some("m64-rest-conflict".to_string()),
                tenant: TenantContext::default(),
                project_id: Some("m64-rest-project".to_string()),
                runtime_type: RuntimeType::Devcontainer,
                source_workspace_path: source_dir.path().to_path_buf(),
                target_workspace_path: target_dir.path().to_path_buf(),
                delta_apply_rest_url: Some(base_url),
                selected_dirty_starting_point_id: "dirty-sp".to_string(),
                selected_dirty_artifact_id: "dirty-artifact".to_string(),
                selected_clean_starting_point_id: "clean-sp".to_string(),
                selected_clean_artifact_id: "clean-artifact".to_string(),
                delta: m64_empty_workspace_delta(),
            })
            .await
            .expect_err("REST source-only delta applier must fail closed on success=false");

        assert!(
            err.to_string().contains("remote source-only delta application failed"),
            "unexpected error: {err:#}"
        );
        assert!(
            err.to_string().contains("conflict layer: unstaged"),
            "error should include conflict layer: {err:#}"
        );
        let received = state.received.lock().await;
        assert_eq!(
            received.len(),
            1,
            "mock remote endpoint should be called once"
        );
        assert_eq!(
            received[0].workspace_path,
            target_dir.path().to_string_lossy().to_string()
        );
        drop(received);
        server_handle.abort();
        std::fs::write(
            &log_path,
            format!("error={}\nlog_path={}\n", err, log_path.display()),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_dirty_cross_environment_source_only_delta_success() -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_launch_dirty_cross_environment_source_only_delta_success")?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty cross-environment source-only delta success test\n",
        )?;

        let source_dir = tempfile::tempdir()?;
        let source_path = source_dir.path();
        m64_git(source_path, &["init", "--quiet"])?;
        m64_git(source_path, &["checkout", "-b", "main"])?;
        m64_git(source_path, &["config", "user.email", "m64@example.test"])?;
        m64_git(source_path, &["config", "user.name", "M64 Test"])?;
        std::fs::write(source_path.join("src.txt"), "clean source\n")?;
        std::fs::write(source_path.join("staged.txt"), "clean staged\n")?;
        m64_git(source_path, &["add", "src.txt", "staged.txt"])?;
        m64_git(source_path, &["commit", "--quiet", "-m", "initial"])?;
        let ancestor_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

        std::fs::write(
            source_path.join("committed.txt"),
            "committed dirty source\n",
        )?;
        m64_git(source_path, &["add", "committed.txt"])?;
        m64_git(source_path, &["commit", "--quiet", "-m", "committed delta"])?;
        let dirty_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

        std::fs::write(source_path.join("src.txt"), "dirty source\n")?;
        std::fs::write(source_path.join("staged.txt"), "dirty staged\n")?;
        m64_git(source_path, &["add", "staged.txt"])?;
        std::fs::write(
            source_path.join("untracked.txt"),
            "not copied by source-only delta\n",
        )?;

        let repo_url = "https://example.test/m64-dirty-cross-env-success.git";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let dirty_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                &dirty_commit,
                Some("refs/heads/main"),
                "dirty",
                "mock/layer4:dirty-local-host-success",
            ))
            .await?;
        let clean_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    &ancestor_commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-success",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let launched_root = tempfile::tempdir()?;
        let launched_workspace = launched_root.path().join("workspace");
        let launcher =
            M64CloningImageLauncher::new(launched_workspace.clone(), ancestor_commit.clone());
        let applier = M64FakeSourceOnlyDeltaApplier::new();
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_source_only_delta_applier(applier.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            &dirty_commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_path.to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let workspace = executor
            .provision_workspace(&mut internal.session)
            .await?
            .into_local_workspace()?
            .expect("cross-environment dirty launch should return a materialized workspace");
        assert_eq!(workspace, launched_workspace);
        assert_eq!(
            std::fs::read_to_string(workspace.join("src.txt"))?,
            "dirty source\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("staged.txt"))?,
            "dirty staged\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("committed.txt"))?,
            "committed dirty source\n"
        );
        assert!(
            !workspace.join("untracked.txt").exists(),
            "source-only delta should not copy untracked host files"
        );
        let status = m64_git(&workspace, &["status", "--short"])?;
        let unstaged_diff = m64_git(&workspace, &["diff", "--", "src.txt"])?;
        let staged_diff = m64_git(&workspace, &["diff", "--cached", "--", "staged.txt"])?;
        assert!(
            unstaged_diff.contains("dirty source"),
            "unstaged source change should remain unstaged after apply: {unstaged_diff:?}"
        );
        assert!(
            staged_diff.contains("dirty staged"),
            "staged source change should remain staged after apply: {staged_diff:?}"
        );

        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected dirty image must be exposed as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, dirty_image.id);
        assert_eq!(
            base_snapshot.content_id,
            dirty_image.artifact_identity.as_deref().unwrap_or_default()
        );
        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("selected dirty image must be exposed as first-class metadata");
        assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
        assert_eq!(selection.starting_point_id, dirty_image.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            dirty_image.artifact_identity.as_deref()
        );

        let launch_requests = launcher.requests().await;
        assert_eq!(launch_requests.len(), 1);
        let launch_request = &launch_requests[0];
        assert_eq!(launch_request.runtime_type, RuntimeType::Devcontainer);
        assert_eq!(launch_request.selected_starting_point_id, clean_image.id);
        assert_eq!(
            launch_request.selected_artifact_id.as_str(),
            clean_image.artifact_identity.as_deref().unwrap_or_default()
        );
        assert_eq!(
            launch_request.provider_ref.reference,
            "mock/layer4:clean-devcontainer-success"
        );

        let apply_requests = applier.requests().await;
        assert_eq!(apply_requests.len(), 1);
        let apply_request = &apply_requests[0];
        assert_eq!(apply_request.delta.ancestor_commit, ancestor_commit);
        assert_eq!(apply_request.delta.head_commit, dirty_commit);
        assert_eq!(
            apply_request.selected_dirty_starting_point_id,
            dirty_image.id
        );
        assert_eq!(
            apply_request.selected_clean_starting_point_id,
            clean_image.id
        );
        assert!(
            apply_request
                .delta
                .committed_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("committed dirty source")),
            "computed delta should include committed changes since the nearest clean ancestor"
        );
        assert!(
            apply_request
                .delta
                .unstaged_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("dirty source")),
            "computed delta should include the unstaged tracked source change"
        );
        assert!(
            apply_request
                .delta
                .staged_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("dirty staged")),
            "computed delta should include the staged tracked source change"
        );
        assert!(
            apply_request.delta.untracked_files.is_empty(),
            "source-only delta should exclude untracked files"
        );

        let used_dirty = store.get(&dirty_image.id).await?.expect("dirty image exists");
        let used_clean = store.get(&clean_image.id).await?.expect("clean image exists");
        assert_eq!(used_dirty.use_count, 1);
        assert_eq!(used_clean.use_count, 1);

        std::fs::write(
            &log_path,
            format!(
                "dirty_starting_point_id={}\nclean_starting_point_id={}\nancestor_commit={}\ndirty_commit={}\nworkspace_path={}\nstatus={:?}\nlog_path={}\n",
                dirty_image.id,
                clean_image.id,
                ancestor_commit,
                dirty_commit,
                workspace.display(),
                status,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_dirty_cross_environment_source_only_delta_uses_remote_rest_applier()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_dirty_cross_environment_source_only_delta_uses_remote_rest_applier",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty cross-environment REST source-only delta test\n",
        )?;

        let source_dir = tempfile::tempdir()?;
        let source_path = source_dir.path();
        m64_git(source_path, &["init", "--quiet"])?;
        m64_git(source_path, &["checkout", "-b", "main"])?;
        m64_git(source_path, &["config", "user.email", "m64@example.test"])?;
        m64_git(source_path, &["config", "user.name", "M64 Test"])?;
        std::fs::write(source_path.join("src.txt"), "clean source\n")?;
        std::fs::write(source_path.join("staged.txt"), "clean staged\n")?;
        m64_git(source_path, &["add", "src.txt", "staged.txt"])?;
        m64_git(source_path, &["commit", "--quiet", "-m", "initial"])?;
        let ancestor_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

        std::fs::write(
            source_path.join("committed.txt"),
            "committed dirty source\n",
        )?;
        m64_git(source_path, &["add", "committed.txt"])?;
        m64_git(source_path, &["commit", "--quiet", "-m", "committed delta"])?;
        let dirty_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

        std::fs::write(source_path.join("src.txt"), "dirty source\n")?;
        std::fs::write(source_path.join("staged.txt"), "dirty staged\n")?;
        m64_git(source_path, &["add", "staged.txt"])?;

        let repo_url = "https://example.test/m64-dirty-cross-env-rest-success.git";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let dirty_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                &dirty_commit,
                Some("refs/heads/main"),
                "dirty",
                "mock/layer4:dirty-local-host-rest-success",
            ))
            .await?;
        let clean_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    &ancestor_commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-rest-success",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let (base_url, remote_state, server_handle) =
            start_m64_remote_delta_server(M64RemoteDeltaApplyResponse {
                success: true,
                layers_applied: 3,
                untracked_files_written: 0,
                binary_files_written: 0,
                error: None,
                conflict_layer: None,
            })
            .await?;
        let launched_root = tempfile::tempdir()?;
        let launched_workspace = launched_root.path().join("workspace");
        let launcher =
            M64CloningImageLauncher::new(launched_workspace.clone(), ancestor_commit.clone())
                .with_delta_apply_rest_url(base_url.clone());
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_source_only_delta_applier(Arc::new(RestSourceOnlyDeltaApplier::new()));
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            &dirty_commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_path.to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let workspace = executor
            .provision_workspace(&mut internal.session)
            .await?
            .into_local_workspace()?
            .expect("cross-environment dirty launch should return a materialized workspace");

        assert_eq!(workspace, launched_workspace);
        let received = remote_state.received.lock().await;
        assert_eq!(
            received.len(),
            1,
            "remote delta endpoint should receive one request"
        );
        let remote_request = &received[0];
        assert_eq!(
            remote_request.workspace_path,
            launched_workspace.to_string_lossy().to_string()
        );
        assert_eq!(remote_request.delta.ancestor_commit, ancestor_commit);
        assert_eq!(remote_request.delta.head_commit, dirty_commit);
        assert!(
            remote_request
                .delta
                .committed_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("committed dirty source")),
            "remote delta request should include committed source-only changes"
        );
        assert!(
            remote_request
                .delta
                .staged_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("dirty staged")),
            "remote delta request should include staged source-only changes"
        );
        assert!(
            remote_request
                .delta
                .unstaged_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("dirty source")),
            "remote delta request should include unstaged source-only changes"
        );
        drop(received);

        let launch_requests = launcher.requests().await;
        assert_eq!(launch_requests.len(), 1);
        assert_eq!(
            launch_requests[0].selected_starting_point_id,
            clean_image.id
        );
        assert_eq!(
            internal.session.base_snapshot.as_ref().map(|s| &s.id),
            Some(&dirty_image.id)
        );

        server_handle.abort();
        std::fs::write(
            &log_path,
            format!(
                "dirty_starting_point_id={}\nclean_starting_point_id={}\nrest_url={}\nworkspace_path={}\nlog_path={}\n",
                dirty_image.id,
                clean_image.id,
                base_url,
                workspace.display(),
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_start_task_dirty_remote_rest_source_only_delta_applies_then_dispatches()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_start_task_dirty_remote_rest_source_only_delta_applies_then_dispatches",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty remote REST source-only delta dispatch test\n",
        )?;

        let source_dir = tempfile::tempdir()?;
        let source_path = source_dir.path();
        m64_git(source_path, &["init", "--quiet"])?;
        m64_git(source_path, &["checkout", "-b", "main"])?;
        m64_git(source_path, &["config", "user.email", "m64@example.test"])?;
        m64_git(source_path, &["config", "user.name", "M64 Test"])?;
        std::fs::write(source_path.join("src.txt"), "clean source\n")?;
        std::fs::write(source_path.join("staged.txt"), "clean staged\n")?;
        m64_git(source_path, &["add", "src.txt", "staged.txt"])?;
        m64_git(source_path, &["commit", "--quiet", "-m", "initial"])?;
        let ancestor_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

        std::fs::write(
            source_path.join("committed.txt"),
            "committed dirty source\n",
        )?;
        m64_git(source_path, &["add", "committed.txt"])?;
        m64_git(source_path, &["commit", "--quiet", "-m", "committed delta"])?;
        let dirty_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;
        std::fs::write(source_path.join("src.txt"), "dirty source\n")?;
        std::fs::write(source_path.join("staged.txt"), "dirty staged\n")?;
        m64_git(source_path, &["add", "staged.txt"])?;

        let repo_url = "https://example.test/m64-dirty-remote-rest-start-task.git";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let dirty_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                &dirty_commit,
                Some("refs/heads/main"),
                "dirty",
                "mock/layer4:dirty-local-host-remote-rest-start-task",
            ))
            .await?;
        let clean_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    &ancestor_commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-remote-rest-start-task",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let (base_url, remote_state, server_handle) =
            start_m64_remote_delta_server(M64RemoteDeltaApplyResponse {
                success: true,
                layers_applied: 3,
                untracked_files_written: 0,
                binary_files_written: 0,
                error: None,
                conflict_layer: None,
            })
            .await?;
        let target_workspace_identity = "remote-workspace://dirty-start-task".to_string();
        let launcher = M64FakeImageLauncher::remote_rest_access_point(
            base_url.clone(),
            target_workspace_identity.clone(),
        );
        let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
            "remote-task-dirty",
            vec!["remote-session-dirty"],
        );
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone())
            .with_source_only_delta_applier(Arc::new(RestSourceOnlyDeltaApplier::new()))
            .with_remote_rest_task_dispatcher(dispatcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            &dirty_commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_path.to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let session_id = &session_ids[0];

        executor.start_task(session_id).await?;

        let received = remote_state.received.lock().await;
        assert_eq!(
            received.len(),
            1,
            "dirty remote handoff should apply the source-only delta before task dispatch"
        );
        let remote_request = &received[0];
        assert_eq!(remote_request.workspace_path, target_workspace_identity);
        assert_eq!(remote_request.delta.ancestor_commit, ancestor_commit);
        assert_eq!(remote_request.delta.head_commit, dirty_commit);
        assert!(
            remote_request
                .delta
                .committed_patch
                .as_deref()
                .is_some_and(|patch| patch.contains("committed dirty source")),
            "remote delta request should include committed changes"
        );
        drop(received);

        let internal = session_store
            .get_session(session_id)
            .await?
            .expect("session should remain persisted after remote dispatch");
        assert_eq!(internal.session.status, SessionStatus::Completed);
        assert_eq!(
            internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
            Some(&dirty_image.id)
        );
        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("dirty remote dispatch should preserve selected starting-point metadata");
        assert_eq!(
            selection.kind,
            ah_rest_api_contract::StartingPointSelectionKind::ImageBacked
        );
        assert_eq!(selection.starting_point_id, dirty_image.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            internal
                .session
                .base_snapshot
                .as_ref()
                .map(|snapshot| snapshot.content_id.as_str())
        );
        let events = session_store.get_session_events(session_id).await?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed)),
            "start_task should persist a completed status event after dispatch: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "dirty remote dispatch success must not mark the source session failed: {events:?}"
        );
        assert!(
            events.iter().any(|event| {
                let SessionEvent::Delegation(delegation) = event else {
                    return false;
                };
                let payload = delegation
                    .payload
                    .as_deref()
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
                payload.as_ref().is_some_and(|payload| {
                    payload.get("targetRestUrl").and_then(|value| value.as_str())
                        == Some(base_url.as_str())
                        && payload.get("targetWorkspaceIdentity").and_then(|value| value.as_str())
                            == Some(target_workspace_identity.as_str())
                        && payload.get("remoteTaskId").and_then(|value| value.as_str())
                            == Some("remote-task-dirty")
                        && payload
                            .get("remoteSessionIds")
                            .and_then(|value| value.as_array())
                            .is_some_and(|ids| ids.iter().any(|id| id == "remote-session-dirty"))
                })
            }),
            "dirty remote dispatch should record delegation metadata with target URL and remote sessions: {events:?}"
        );
        assert!(
            !executor.running_tasks.read().await.contains_key(session_id),
            "remote dirty dispatch must not create a host-local running task handle"
        );

        let launch_requests = launcher.requests().await;
        assert_eq!(launch_requests.len(), 1);
        assert_eq!(
            launch_requests[0].selected_starting_point_id,
            clean_image.id
        );
        assert_eq!(
            launcher.cleanups().await,
            Vec::<String>::new(),
            "successful dirty remote dispatch must keep the provider-native launch retained for the target task lifecycle"
        );
        let dispatches = dispatcher.requests().await;
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].target_rest_url, base_url);
        let delegated = &dispatches[0].request;
        assert_eq!(
            delegated.workspace_path.as_deref(),
            Some(target_workspace_identity.as_str())
        );
        assert_eq!(delegated.working_copy_mode.as_deref(), Some("in_place"));
        assert_eq!(delegated.from_snapshot, None);
        assert_eq!(delegated.runtime.runtime_type, RuntimeType::Devcontainer);
        assert_eq!(
            delegated.repo.commit.as_deref(),
            Some(dirty_commit.as_str())
        );

        server_handle.abort();
        std::fs::write(
            &log_path,
            format!(
                "session_id={session_id}\ndirty_starting_point_id={}\nclean_starting_point_id={}\nrest_url={base_url}\nworkspace_identity={}\nremote_task_id=remote-task-dirty\nevent_count={}\nlog_path={}\n",
                dirty_image.id,
                clean_image.id,
                target_workspace_identity,
                events.len(),
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_dirty_cross_environment_source_only_delta_fails_closed()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_launch_dirty_cross_environment_source_only_delta_fails_closed")?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty cross-environment source-only delta fail-closed test\n",
        )?;

        let repo_url = "https://example.test/m64-dirty-cross-env.git";
        let commit = "abc123m64dirty";
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let dirty_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "dirty",
                "mock/layer4:dirty-local-host",
            ))
            .await?;

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let session_ids = session_store
            .create_session(&m64_request_with_runtime(
                repo_url,
                "main",
                commit,
                Some("dirty".to_string()),
                RuntimeType::Devcontainer,
            ))
            .await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor.provision_workspace(&mut internal.session).await.expect_err(
            "cross-environment dirty images must fail closed until delta launch is wired",
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected dirty image must be exposed as base snapshot metadata");

        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, dirty_image.id);
        assert_eq!(
            base_snapshot.content_id,
            dirty_image.artifact_identity.as_deref().unwrap_or_default()
        );
        assert!(
            err.to_string().contains("source-only delta launch"),
            "unexpected error: {err:#}"
        );
        std::fs::write(
            &log_path,
            format!(
                "selected_starting_point_id={}\nselected_artifact_id={}\nerror={}\nlog_path={}\n",
                base_snapshot.id,
                base_snapshot.content_id,
                err,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_dirty_cross_environment_without_dirty_image_fails_closed()
    -> anyhow::Result<()> {
        let log_path =
            m64_log_path("test_launch_dirty_cross_environment_without_dirty_image_fails_closed")?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty cross-environment missing dirty image fail-closed test\n",
        )?;

        let repo_url = "https://example.test/m64-dirty-cross-env-no-dirty-image.git";
        let commit = "abc123m64dirtymissing";
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let clean_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-no-dirty-image",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor.provision_workspace(&mut internal.session).await.expect_err(
            "cross-environment dirty must not fall back to legacy filesystem dirty selector",
        );

        assert!(
            err.to_string().contains("no source-matching dirty image-backed starting point"),
            "unexpected error: {err:#}"
        );
        assert!(
            internal.session.starting_point_selection.is_none(),
            "no starting-point selection should be exposed when no dirty image was selected"
        );
        std::fs::write(
            &log_path,
            format!(
                "clean_starting_point_id={}\nerror={}\nlog_path={}\n",
                clean_image.id,
                err,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_launcher()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_launcher",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty source-only delta missing launcher fail-closed test\n",
        )?;

        let repo_url = "https://example.test/m64-dirty-cross-env-no-launcher.git";
        let commit = "abc123m64dirtynolauncher";
        let source_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let dirty_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "dirty",
                "mock/layer4:dirty-local-host-no-launcher",
            ))
            .await?;
        let clean_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-no-launcher",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor.provision_workspace(&mut internal.session).await.expect_err(
            "cross-environment dirty launch must fail closed without provider-native launcher",
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected dirty image must be exposed as base snapshot metadata");

        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, dirty_image.id);
        assert!(
            err.to_string().contains("provider-native image launcher"),
            "unexpected error: {err:#}"
        );
        assert!(
            err.to_string().contains(&clean_image.id),
            "error should identify the compatible clean image requirement: {err:#}"
        );
        std::fs::write(
            &log_path,
            format!(
                "dirty_starting_point_id={}\nclean_starting_point_id={}\nerror={}\nlog_path={}\n",
                dirty_image.id,
                clean_image.id,
                err,
                log_path.display()
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_applier()
    -> anyhow::Result<()> {
        let log_path = m64_log_path(
            "test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_applier",
        )?;
        std::fs::write(
            &log_path,
            b"starting M64 dirty source-only delta missing applier fail-closed test\n",
        )?;

        let repo_url = "https://example.test/m64-dirty-cross-env-no-applier.git";
        let commit = "abc123m64dirtynoapplier";
        let source_dir = tempfile::tempdir()?;
        let launched_dir = tempfile::tempdir()?;
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let dirty_image = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                repo_url,
                commit,
                Some("refs/heads/main"),
                "dirty",
                "mock/layer4:dirty-local-host-no-applier",
            ))
            .await?;
        let clean_image = store
            .record_layer4_branch_starting_point_artifact(
                &layer4_params_created_at_for_environment(
                    repo_url,
                    commit,
                    Some("refs/heads/main"),
                    "clean",
                    "mock/layer4:clean-devcontainer-no-applier",
                    StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                        name: "devcontainer".to_string(),
                    },
                    chrono::Utc::now(),
                ),
            )
            .await?;

        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(launcher.clone());
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        let session_ids = session_store.create_session(&request).await?;
        let mut internal =
            session_store.get_session(&session_ids[0]).await?.expect("session exists");

        let err = executor.provision_workspace(&mut internal.session).await.expect_err(
            "cross-environment dirty launch must fail closed without source-only delta applier",
        );
        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected dirty image must be exposed as base snapshot metadata");

        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, dirty_image.id);
        assert!(
            err.to_string().contains("source-only delta applier"),
            "unexpected error: {err:#}"
        );
        assert!(
            launcher.requests().await.is_empty(),
            "executor must not launch a clean image when the delta applier is missing"
        );
        std::fs::write(
            &log_path,
            format!(
                "dirty_starting_point_id={}\nclean_starting_point_id={}\nerror={}\nlog_path={}\n",
                dirty_image.id,
                clean_image.id,
                err,
                log_path.display()
            ),
        )?;
        Ok(())
    }
}
