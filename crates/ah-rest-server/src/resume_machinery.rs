// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle **M2** — the production resume-from-dormant continuation
//! machinery that fills the [`SessionResumer`](ah_running_agent::SessionResumer)
//! seam M1 left open.
//!
//! Where M1's [`crate::session_delivery::RestSessionResumer`] performed a
//! *minimal-but-real* resume (flip the persisted status, drain the durable
//! inbox into canonical history), **M2 wires the real continuation recipe**
//! (`specs/Session-Lifecycle.md` §Resume / Continuation):
//!
//! 1. **Reconstruct the canonical history** — an [`ObservedEventTimeline`] is
//!    rebuilt from the session's durable AHR recording (its persisted
//!    [`SessionEvent`] stream + any accumulated `observed_timeline`), so the
//!    resumed process continues from exactly the history the original produced.
//! 2. **`SessionForker`** — restores the filesystem snapshot, regenerates the
//!    agent's *native* session file from that timeline, and delivers the
//!    queued inbox messages as distinct turns — every one but the last injected
//!    into the file, the last as the launch prompt the resumed process takes
//!    ([`AgentLaunchConfig::launch_prompt`]) — producing an
//!    [`AgentLaunchConfig`] whose CLI args carry the per-agent resume
//!    arguments (`claude --resume <id>`, `codex resume <uuid>`, …).
//! 3. **[`AgentExecutor::import_session`]** — the durable agent state
//!    (the regenerated native session file) is exported into a session archive
//!    and imported back into the fork workspace, from where the launcher
//!    carries it into the home the fresh process runs in
//!    (`ah <agent> --resume-session-file`; `ah_agents::resumed_session`), so
//!    it boots with the same native session the original had.
//! 4. **Launch + adopt** — a fresh [`RunningAgent`](ah_running_agent::RunningAgent)
//!    is materialized from that launch config and adopted by the same
//!    [`Session`](ah_running_agent::Session) id. Whether a turn is served by the
//!    original process or this freshly resumed one is invisible above the
//!    `Session` boundary (the **continuity guarantee**).
//!
//! # The one mocked boundary
//!
//! Everything above runs for real. The single seam that varies between
//! production and test is the *final process spawn* — the LLM/network boundary
//! the M2 brief says to mock. That is the [`ResumeLauncher`] trait: production
//! spawns the agent binary via the executor and wraps it in a live-delivery
//! bridge; tests supply a launcher that returns a
//! [`crate::session_delivery::LiveAgentBridge`] over a recording controller.
//! The forker / timeline-reconstruction / `import_session` / resume-flag
//! machinery is identical on both paths, so the tests genuinely exercise the
//! production continuation recipe.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_agents::AgentExecutor;
use ah_agents::session::export_directory;
use ah_core::{
    AgentLaunchConfig, AgentType, ForkedSession, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, RestoreMethod, SessionForker, SessionMetadata, ToolResult,
};
use ah_fs_snapshots::resource_provider::zfs_identity::ZFS_BRANCH_MARKER;
#[cfg(any(all(feature = "zfs", unix), test))]
use ah_fs_snapshots::resource_provider::zfs_identity::zfs_clone_owning_branch;
use ah_fs_snapshots::{FsSnapshotProvider, SnapshotProviderKind, SnapshotRef, WorkingCopyMode};
use ah_local_db::{Database, ResourceIntent, ResourceIntentStore};
use ah_rest_api_contract::SessionEvent as RestSessionEvent;
use ah_rest_api_contract::{SessionLogLevel, SessionToolStatus};
use ah_running_agent::{
    AgentCapabilities, AgentInput, CommandRedirect, RunningAgent, RunningAgentError,
    RunningAgentResult, SharedRunningAgent,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::models::{InternalSession, SessionStore};

/// The per-session inputs the resume machinery needs, resolved from durable
/// state by the caller (the REST resumer) so this module stays free of the
/// session-store trait object.
pub struct ResumeContext {
    /// Stable session id; the materialized handle is adopted under this id.
    pub session_id: String,
    /// Durable generation of this resume attempt. It is captured from the
    /// persisted dormant session before allocation, so uncertain replay reuses
    /// one substrate identity while a later dormancy receives a new identity.
    pub resume_generation: String,
    /// The session's agent type, resolved from its persisted agent software.
    pub agent_type: AgentType,
    /// The agent name (`AgentExecutor::name`) used to resolve the executor for
    /// `import_session`. `None` for an agent with no executor at all (e.g. a
    /// pure test double), in which case the `import_session` step is skipped;
    /// a name the executor factory does not resolve refuses the resume.
    pub agent_name: Option<String>,
    /// Absolute path to the session's workspace (the filesystem the fork
    /// snapshot is branched from).
    pub workspace_path: PathBuf,
    /// The snapshot provider the session's workspace was made with, when its
    /// recorded working-copy mode names one ([`workspace_provider_for_mode`]):
    /// a Git worktree is branched by the Git provider whatever file system it
    /// is on. `None` lets the provider be detected from the workspace's path.
    pub workspace_provider: Option<SnapshotProviderKind>,
    /// The persisted AHR event stream, in order — the canonical history the
    /// resumed process continues from.
    pub history: Vec<RestSessionEvent>,
    /// Any command-trace-observed timeline accumulated for this session, merged
    /// ahead of the reconstructed history when present.
    pub observed_timeline: Option<ObservedEventTimeline>,
    /// The queued durable-inbox messages delivered at the fork point, in
    /// order: the earlier ones are injected into the regenerated session and
    /// the last is the resumed process's launch prompt, so it consumes them on
    /// startup.
    pub queued_messages: Vec<String>,
}

impl ResumeContext {
    /// Build a resume context from a durable [`InternalSession`] plus the queued
    /// inbox messages. Resolves the agent type/name from the session's agent
    /// software and the workspace path from its persisted workspace info.
    pub fn from_internal(
        session_id: &str,
        resume_generation: String,
        internal: &InternalSession,
        history: Vec<RestSessionEvent>,
        queued_messages: Vec<String>,
    ) -> Self {
        let software = internal.session.agent.agent.software;
        let agent_name = software.cli_arg().to_string();
        let agent_type = AgentType::for_software(software);
        let workspace_path = PathBuf::from(&internal.session.workspace.mount_path);
        let workspace_provider =
            workspace_provider_for_mode(&internal.session.workspace.snapshot_provider);
        Self {
            session_id: session_id.to_string(),
            resume_generation,
            agent_type,
            agent_name: Some(agent_name),
            workspace_path,
            workspace_provider,
            history,
            observed_timeline: internal.observed_timeline.clone(),
            queued_messages,
        }
    }
}

/// The snapshot provider a session's recorded working-copy mode
/// (`WorkspaceInfo::snapshot_provider`) says its workspace was made with, when
/// it says one: `git_worktree` (the CLI's `worktree`) is the Git provider's
/// (`provision_workspace` passes `--fs-snapshots git` for it). Every other mode
/// leaves the provider to detection.
pub fn workspace_provider_for_mode(mode: &str) -> Option<SnapshotProviderKind> {
    match mode {
        "git_worktree" | "worktree" => Some(SnapshotProviderKind::Git),
        _ => None,
    }
}

/// The working-copy mode a provider branches a resumed session's workspace
/// in: a Git worktree for Git, a copy-on-write clone for Btrfs.
fn resume_branch_mode(kind: &SnapshotProviderKind) -> WorkingCopyMode {
    match kind {
        SnapshotProviderKind::Git => WorkingCopyMode::Worktree,
        _ => WorkingCopyMode::CowOverlay,
    }
}

/// The brancher a resume on the Git or Btrfs provider uses: it snapshots the
/// dormant session's own workspace with that provider, which records what
/// the provider needs to branch from it (`shadow_repo`, `snapshot_path`), and
/// branches the resumed workspace from that snapshot. The reference the
/// forker passes in names no snapshot ([`starting_snapshot_ref`]); before
/// this brancher it reached these providers as is, and the Btrfs provider
/// panicked on it while the Git provider refused it, so no dormant session on
/// either could be woken. A workspace that is gone, or that the provider
/// cannot snapshot, refuses the resume with the provider's reason.
fn own_workspace_brancher(
    provider: Arc<dyn FsSnapshotProvider>,
    workspace: PathBuf,
    session_id: String,
) -> ah_core::session_forker::SessionWorkspaceBrancher {
    Arc::new(move |_unused_reference, _requested_mode| {
        let provider = Arc::clone(&provider);
        let workspace = workspace.clone();
        let session_id = session_id.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let kind = provider.kind();
                let mode = resume_branch_mode(&kind);
                if !workspace.is_dir() {
                    return Err(ah_fs_snapshots::Error::provider(format!(
                        "the dormant session's workspace {} no longer exists",
                        workspace.display()
                    )));
                }
                let own = ah_fs_snapshots::PreparedWorkspace {
                    exec_path: workspace,
                    working_copy: mode,
                    provider: kind,
                    cleanup_token: String::new(),
                };
                let label = format!("resume {session_id}");
                let snapshot = provider.snapshot_now(&own, Some(&label))?;
                provider.branch_from_snapshot(&snapshot, mode)
            })
            .await
            .map_err(|error| {
                ah_fs_snapshots::Error::provider(format!(
                    "the resume branch worker failed: {error}"
                ))
            })?
        })
    })
}

/// The production [`KindProviderFactory`]: [`ah_fs_snapshots::provider_for_kind`].
pub fn production_kind_provider_factory() -> KindProviderFactory {
    Arc::new(|workspace: &std::path::Path, kind: SnapshotProviderKind| {
        ah_fs_snapshots::provider_for_kind(workspace, kind.clone())
            .map(Arc::from)
            .map_err(|e| {
                RunningAgentError::Transport(format!(
                    "no {kind:?} snapshot provider for workspace {}: {e}",
                    workspace.display()
                ))
            })
    })
}

/// The `kind` of the `Orchestration` event that records how a restore
/// reconstructed the agent's conversation context.
pub const CONTEXT_RECONSTRUCTION_EVENT_KIND: &str = "context_reconstruction";

/// The durable session events that record a restore by prompt replay
/// (`specs/Agent-Time-Travel.md`, "Restarting the agent from a
/// SessionMoment"): an `Orchestration` event of kind
/// [`CONTEXT_RECONSTRUCTION_EVENT_KIND`] whose payload
/// `{"method": "replay", "warning": …}` the session exposes as
/// `contextReconstruction` / `contextReconstructionWarning`, and a `warn` log
/// that carries the warning to every reader of the session's events.
///
/// Empty for a restore that resumed the agent.
pub fn context_reconstruction_events(
    method: RestoreMethod,
    warning: Option<&str>,
    timestamp_ms: u64,
) -> Vec<RestSessionEvent> {
    if method != RestoreMethod::Replay {
        return Vec::new();
    }
    let warning = warning.unwrap_or(
        "the agent cannot resume a restored session; its conversation context was reconstructed \
         by prompt replay, which is only approximate",
    );
    let payload = serde_json::json!({
        "method": method.as_str(),
        "warning": warning,
    });
    vec![
        RestSessionEvent::orchestration(
            CONTEXT_RECONSTRUCTION_EVENT_KIND.to_string(),
            None,
            Some(warning.to_string()),
            Some(payload.to_string()),
            timestamp_ms,
        ),
        RestSessionEvent::log(
            SessionLogLevel::Warn,
            warning.to_string(),
            None,
            timestamp_ms,
        ),
    ]
}

/// A resumed agent and the durable events recording how its context was
/// restored ([`context_reconstruction_events`]), which the caller persists
/// on the session once the resume has succeeded.
pub struct ResumeOutcome {
    /// The adopted handle.
    pub handle: SharedRunningAgent,
    /// Empty when the agent was resumed from its own session.
    pub restore_events: Vec<RestSessionEvent>,
    /// The workspace the resumed process runs in, when the resume branched a
    /// new one from the dormant session's own: it is the session's workspace
    /// from now on, which the next resume branches from and the session's
    /// completion criteria are evaluated in (`specs/Task-Completion-Criteria.md`
    /// TCC-AREQ3). `None` when the process runs in the workspace it had.
    pub workspace_path: Option<PathBuf>,
}

/// The single mocked boundary (see module docs): materialize a live
/// [`RunningAgent`](ah_running_agent::RunningAgent) from the prepared
/// [`AgentLaunchConfig`] (which already carries the per-agent `--resume` /
/// `--session` flag and the regenerated native session file path).
///
/// The returned handle **must** report `session_id` as its
/// [`session_id`](ah_running_agent::RunningAgent::session_id) so the `Session`
/// can adopt it under the same id.
#[async_trait]
pub trait ResumeLauncher: Send + Sync {
    /// Reserve the entire resume recipe before filesystem allocation. Test
    /// launchers and remote boundaries may use the no-op default; production
    /// rejects duplicate session ids and releases on cancellation via RAII.
    async fn reserve(
        &self,
        _session_id: &str,
    ) -> RunningAgentResult<crate::dependencies::ResumeTaskReservation> {
        Ok(crate::dependencies::ResumeTaskReservation::noop())
    }

    /// Launch the resumed agent process and return the adopted handle.
    async fn launch(
        &self,
        session_id: &str,
        launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent>;
}

/// Factory that resolves the [`FsSnapshotProvider`] for a session's workspace.
/// Production auto-detects via [`ah_fs_snapshots::provider_for`]; tests inject a
/// provider that branches into a real temp workspace.
pub type ProviderFactory =
    Arc<dyn Fn(&std::path::Path) -> RunningAgentResult<Arc<dyn FsSnapshotProvider>> + Send + Sync>;

/// Factory that resolves the snapshot provider of a given kind for a session's
/// workspace ([`ResumeContext::workspace_provider`]). Production uses
/// [`ah_fs_snapshots::provider_for_kind`]; without one the
/// [`ProviderFactory`] is used for every workspace.
pub type KindProviderFactory = Arc<
    dyn Fn(
            &std::path::Path,
            SnapshotProviderKind,
        ) -> RunningAgentResult<Arc<dyn FsSnapshotProvider>>
        + Send
        + Sync,
>;

/// Factory that resolves an [`AgentExecutor`] by name for the `import_session`
/// step. Defaults to [`ah_agents::agent_by_name`] in production; tests inject a
/// specific executor (or a no-op that skips the archive round-trip).
pub type ExecutorFactory = Arc<dyn Fn(&str) -> Option<Box<dyn AgentExecutor>> + Send + Sync>;

#[async_trait]
trait ZfsResumeAllocator: Send + Sync {
    async fn allocate(
        &self,
        workspace: &Path,
        store: &ResourceIntentStore,
        branch_id: &str,
        token: &str,
        owner: &str,
        mode: ah_fs_snapshots::WorkingCopyMode,
    ) -> anyhow::Result<(ah_fs_snapshots::PreparedWorkspace, ResourceIntent)>;
}

struct ProductionZfsResumeAllocator;

#[cfg(all(feature = "zfs", unix))]
#[async_trait]
impl ZfsResumeAllocator for ProductionZfsResumeAllocator {
    async fn allocate(
        &self,
        workspace: &Path,
        store: &ResourceIntentStore,
        branch_id: &str,
        token: &str,
        owner: &str,
        mode: ah_fs_snapshots::WorkingCopyMode,
    ) -> anyhow::Result<(ah_fs_snapshots::PreparedWorkspace, ResourceIntent)> {
        let workspace = workspace.to_path_buf();
        let branch_id = branch_id.to_string();
        let token = token.to_string();
        let owner = owner.to_string();
        let (zfs, plan) = tokio::task::spawn_blocking(move || {
            let zfs = ah_fs_snapshots::ZfsProvider::new();
            let plan = zfs.plan_writable_workspace(&workspace, &branch_id, &token, &owner)?;
            Ok::<_, ah_fs_snapshots::Error>((zfs, plan))
        })
        .await
        .map_err(|error| anyhow::anyhow!("ZFS resume planning worker failed: {error}"))??;
        zfs.allocate_plan_after_intent(store, &plan, mode).await
    }
}

/// Whether this build can resume, fork or re-prompt a session whose workspace
/// is a ZFS clone. Without it every such operation fails with "ZFS resume
/// support is not compiled into this REST server", so a binary that can
/// *create* ZFS workspaces must also carry this; `ah-cli` asserts the pairing.
pub const ZFS_RESUME_SUPPORTED: bool = cfg!(all(feature = "zfs", unix));

#[cfg(not(all(feature = "zfs", unix)))]
#[async_trait]
impl ZfsResumeAllocator for ProductionZfsResumeAllocator {
    async fn allocate(
        &self,
        _workspace: &Path,
        _store: &ResourceIntentStore,
        _branch_id: &str,
        _token: &str,
        _owner: &str,
        _mode: ah_fs_snapshots::WorkingCopyMode,
    ) -> anyhow::Result<(ah_fs_snapshots::PreparedWorkspace, ResourceIntent)> {
        anyhow::bail!("ZFS resume support is not compiled into this REST server")
    }
}

trait ZfsResumeSubstrate: Send + Sync {
    fn cleanup_workspace_exact(
        &self,
        cleanup_token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> anyhow::Result<()>;

    fn confirm_workspace_absent_exact(
        &self,
        cleanup_token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> anyhow::Result<bool>;
}

struct ProductionZfsResumeSubstrate;

#[cfg(all(feature = "zfs", unix))]
impl ZfsResumeSubstrate for ProductionZfsResumeSubstrate {
    fn cleanup_workspace_exact(
        &self,
        cleanup_token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> anyhow::Result<()> {
        ah_fs_snapshots::ZfsProvider::new()
            .cleanup_workspace_exact(cleanup_token, branch_id, lease_id)
            .map_err(anyhow::Error::from)
    }

    fn confirm_workspace_absent_exact(
        &self,
        cleanup_token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> anyhow::Result<bool> {
        ah_fs_snapshots::ZfsProvider::new()
            .confirm_workspace_absent_exact(cleanup_token, branch_id, lease_id)
            .map_err(anyhow::Error::from)
    }
}

#[cfg(not(all(feature = "zfs", unix)))]
impl ZfsResumeSubstrate for ProductionZfsResumeSubstrate {
    fn cleanup_workspace_exact(
        &self,
        _cleanup_token: &str,
        _branch_id: &str,
        _lease_id: &str,
    ) -> anyhow::Result<()> {
        anyhow::bail!("ZFS resume support is not compiled into this REST server")
    }

    fn confirm_workspace_absent_exact(
        &self,
        _cleanup_token: &str,
        _branch_id: &str,
        _lease_id: &str,
    ) -> anyhow::Result<bool> {
        anyhow::bail!("ZFS resume support is not compiled into this REST server")
    }
}

/// The read-only inventory and the single privileged action a dormant resume
/// needs to bring back a surviving but unmounted AH ZFS clone. Production
/// shells out to `zfs list` and re-adopts the clone through the daemon; tests
/// inject an inventory and record the remount.
trait ZfsCloneRemounter: Send + Sync {
    /// `zfs list -H -o name,mountpoint,mounted`; empty on any failure.
    fn list_rows(&self) -> Vec<ZfsListRow>;
    /// Re-adopt the existing clone through the daemon so it is mounted again,
    /// returning its mountpoint. Never creates or destroys state.
    fn remount(&self, clone: &str) -> anyhow::Result<PathBuf>;
}

struct ProductionZfsCloneRemounter;

#[cfg(all(feature = "zfs", unix))]
impl ZfsCloneRemounter for ProductionZfsCloneRemounter {
    fn list_rows(&self) -> Vec<ZfsListRow> {
        read_zfs_list_rows()
    }

    /// Re-issue the clone's own `clone_zfs_owned` request. The daemon adopts
    /// an existing clone only when its stable AH identity and its origin match
    /// the request, and then runs `ensure_zfs_dataset_mounted_at` (`zfs set
    /// canmount=on` + `zfs mount`) on it. The identity is therefore read back
    /// from the dataset's own properties rather than re-derived, so the
    /// request matches exactly what was recorded at creation.
    fn remount(&self, clone: &str) -> anyhow::Result<PathBuf> {
        let output = std::process::Command::new("zfs")
            .args([
                "get",
                "-H",
                "-o",
                "property,value,source",
                ZFS_CLONE_IDENTITY_PROPERTIES,
                clone,
            ])
            .reliable_output()
            .map_err(|error| {
                anyhow::anyhow!("failed to run `zfs get` for clone {clone}: {error}")
            })?;
        if !output.status.success() {
            anyhow::bail!(
                "`zfs get` failed for clone {clone}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let identity = parse_zfs_clone_identity(clone, &String::from_utf8_lossy(&output.stdout))?;
        let daemon_identity = ah_fs_snapshots_daemon::types::ZfsResourceIdentity {
            owner: identity.owner.into_bytes(),
            branch: identity.branch.into_bytes(),
            lease_id: identity.lease_id.into_bytes(),
            lease_expires_epoch: identity.lease_expires_epoch,
            lifecycle: identity.lifecycle.into_bytes(),
        };
        let mountpoint = ah_fs_snapshots_daemon::client::DaemonClient::new()
            .clone_zfs_owned(&identity.origin, clone, daemon_identity)
            .map_err(|error| {
                anyhow::anyhow!("the fs-snapshots daemon did not re-adopt clone {clone}: {error}")
            })?;
        adopted_clone_mountpoint(clone, mountpoint.as_deref())
    }
}

#[cfg(not(all(feature = "zfs", unix)))]
impl ZfsCloneRemounter for ProductionZfsCloneRemounter {
    fn list_rows(&self) -> Vec<ZfsListRow> {
        read_zfs_list_rows()
    }

    fn remount(&self, _clone: &str) -> anyhow::Result<PathBuf> {
        anyhow::bail!("ZFS resume support is not compiled into this REST server")
    }
}

#[async_trait]
trait ResumeOwnerLiveness: Send + Sync {
    async fn remains_active(&self, session_id: &str) -> anyhow::Result<bool>;
}

struct PersistedSessionLiveness {
    store: Arc<dyn SessionStore>,
}

#[async_trait]
impl ResumeOwnerLiveness for PersistedSessionLiveness {
    async fn remains_active(&self, session_id: &str) -> anyhow::Result<bool> {
        let Some(session) = self.store.get_session(session_id).await? else {
            return Ok(false);
        };
        Ok(matches!(
            session.session.status,
            ah_rest_api_contract::SessionStatus::Queued
                | ah_rest_api_contract::SessionStatus::Provisioning
                | ah_rest_api_contract::SessionStatus::Running
                | ah_rest_api_contract::SessionStatus::Pausing
                | ah_rest_api_contract::SessionStatus::Paused
                | ah_rest_api_contract::SessionStatus::Resuming
        ))
    }
}

#[derive(Clone)]
struct ZfsResumeOwnership {
    store: ResourceIntentStore,
    intent_id: String,
    branch_id: String,
    token: String,
    cleanup_token: String,
    cleanup_lock: Arc<tokio::sync::Mutex<()>>,
    substrate: Arc<dyn ZfsResumeSubstrate>,
    liveness: Arc<dyn ResumeOwnerLiveness>,
    session_id: String,
    heartbeat_interval: Duration,
}

impl ZfsResumeOwnership {
    async fn heartbeat(&self) -> anyhow::Result<bool> {
        self.store
            .heartbeat_branch_if_intent_active(&self.intent_id, &self.branch_id)
            .await
            .map_err(anyhow::Error::from)
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        let _guard = self.cleanup_lock.lock().await;
        let Some(intent) = self.store.get(&self.intent_id).await? else {
            anyhow::bail!("ZFS resume intent disappeared before cleanup");
        };
        let delete_substrate = Arc::clone(&self.substrate);
        let delete_cleanup_token = self.cleanup_token.clone();
        let delete_branch_id = self.branch_id.clone();
        let delete_token = self.token.clone();
        let confirm_substrate = Arc::clone(&self.substrate);
        let confirm_cleanup_token = self.cleanup_token.clone();
        let confirm_branch_id = self.branch_id.clone();
        let confirm_token = self.token.clone();
        ah_fs_snapshots::run_zfs_cleanup_state_machine(
            &self.store,
            &intent,
            || async move {
                tokio::task::spawn_blocking(move || {
                    delete_substrate.cleanup_workspace_exact(
                        &delete_cleanup_token,
                        &delete_branch_id,
                        &delete_token,
                    )
                })
                .await
                .map_err(|error| anyhow::anyhow!("ZFS resume cleanup worker failed: {error}"))?
            },
            || async move {
                tokio::task::spawn_blocking(move || {
                    confirm_substrate.confirm_workspace_absent_exact(
                        &confirm_cleanup_token,
                        &confirm_branch_id,
                        &confirm_token,
                    )
                })
                .await
                .map_err(|error| {
                    anyhow::anyhow!("ZFS resume confirmation worker failed: {error}")
                })?
            },
        )
        .await
    }

    fn spawn_lifetime_monitor(&self) {
        let lifecycle = self.clone();
        tokio::spawn(async move {
            // The resume caller persists Running only after the fork and launch
            // return. Waiting one cadence is the activation barrier that keeps
            // the transient REST request object from being mistaken for the
            // durable session owner.
            tokio::time::sleep(lifecycle.heartbeat_interval).await;
            loop {
                match lifecycle.liveness.remains_active(&lifecycle.session_id).await {
                    Ok(true) => match lifecycle.heartbeat().await {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => tracing::warn!(
                            branch_id = %lifecycle.branch_id,
                            error = %error,
                            "ZFS resume owner heartbeat failed; withholding renewal and retrying"
                        ),
                    },
                    Ok(false) => {
                        if let Err(error) = lifecycle.cleanup().await {
                            tracing::warn!(
                                error = %error,
                                "stopped ZFS resume cleanup remains retryable"
                            );
                        }
                        break;
                    }
                    Err(error) => tracing::warn!(
                        session_id = %lifecycle.session_id,
                        error = %error,
                        "cannot prove ZFS resume owner liveness; withholding heartbeat"
                    ),
                }
                tokio::time::sleep(lifecycle.heartbeat_interval).await;
            }
        });
    }
}

struct ZfsOwnedRunningAgent {
    inner: SharedRunningAgent,
    ownership: ZfsResumeOwnership,
}

impl ZfsOwnedRunningAgent {
    fn wrap(inner: SharedRunningAgent, ownership: ZfsResumeOwnership) -> SharedRunningAgent {
        ownership.spawn_lifetime_monitor();
        Arc::new(Self { inner, ownership })
    }
}

#[async_trait]
impl RunningAgent for ZfsOwnedRunningAgent {
    fn session_id(&self) -> &str {
        self.inner.session_id()
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.inner.capabilities()
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        self.inner.send_input(input).await
    }

    fn subscribe_events(&self) -> broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        self.inner.subscribe_events()
    }

    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()> {
        self.inner.set_model(model_id).await
    }

    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()> {
        self.inner.respond_to_permission(req_id, allow).await
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        let stop_result = self.inner.stop().await;
        let cleanup_result = self.ownership.cleanup().await;
        match (stop_result, cleanup_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(stop_error), Ok(())) => Err(stop_error),
            (Ok(()), Err(cleanup_error)) => {
                Err(RunningAgentError::Transport(cleanup_error.to_string()))
            }
            (Err(stop_error), Err(cleanup_error)) => Err(RunningAgentError::Transport(format!(
                "runtime stop failed: {stop_error}; ZFS cleanup remains retryable: {cleanup_error}"
            ))),
        }
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        let wait_result = self.inner.wait_for_exit().await;
        if self.inner.is_running().await {
            return wait_result;
        }
        let cleanup_result = self.ownership.cleanup().await;
        match (wait_result, cleanup_result) {
            (Ok(code), Ok(())) => Ok(code),
            (Err(wait_error), Ok(())) => Err(wait_error),
            (Ok(_), Err(cleanup_error)) => {
                Err(RunningAgentError::Transport(cleanup_error.to_string()))
            }
            (Err(wait_error), Err(cleanup_error)) => Err(RunningAgentError::Transport(format!(
                "runtime wait failed: {wait_error}; ZFS cleanup remains retryable: {cleanup_error}"
            ))),
        }
    }

    async fn is_running(&self) -> bool {
        self.inner.is_running().await
    }

    async fn set_command_redirect(&self, redirect: CommandRedirect) -> RunningAgentResult<()> {
        self.inner.set_command_redirect(redirect).await
    }
}

/// The production resume-from-dormant continuation machinery.
///
/// Owns a snapshot-provider factory, the per-agent session writers the forker
/// needs (registered lazily per-resume), an [`AgentExecutor`] factory for the
/// `import_session` step, and the pluggable [`ResumeLauncher`]. [`Self::resume`]
/// runs the full recipe and returns the adopted handle.
pub struct ProductionResumeMachinery {
    provider_factory: ProviderFactory,
    kind_provider_factory: Option<KindProviderFactory>,
    launcher: Arc<dyn ResumeLauncher>,
    zfs_allocator: Arc<dyn ZfsResumeAllocator>,
    zfs_substrate: Arc<dyn ZfsResumeSubstrate>,
    zfs_remounter: Arc<dyn ZfsCloneRemounter>,
    owner_liveness: Option<Arc<dyn ResumeOwnerLiveness>>,
    zfs_heartbeat_interval: Duration,
    zfs_store_override: Option<ResourceIntentStore>,
    /// Extra writers to register on the forker beyond the built-in defaults.
    extra_writers: Vec<(
        AgentType,
        Arc<dyn ah_core::session_writer::AgentSessionWriter>,
    )>,
    /// Factory that resolves an [`AgentExecutor`] by name for `import_session`.
    /// Defaults to [`ah_agents::agent_by_name`] in production; tests can inject
    /// a factory. A name it does not resolve refuses the resume.
    executor_for: ExecutorFactory,
    /// Whether the `import_session` step runs. Always in production;
    /// [`Self::without_import_session`] turns it off for tests that skip the
    /// archive round-trip.
    import_session: bool,
}

impl ProductionResumeMachinery {
    /// Build the machinery from a provider factory and a launcher.
    pub fn new(provider_factory: ProviderFactory, launcher: Arc<dyn ResumeLauncher>) -> Self {
        Self {
            provider_factory,
            kind_provider_factory: None,
            launcher,
            zfs_allocator: Arc::new(ProductionZfsResumeAllocator),
            zfs_substrate: Arc::new(ProductionZfsResumeSubstrate),
            zfs_remounter: Arc::new(ProductionZfsCloneRemounter),
            owner_liveness: None,
            zfs_heartbeat_interval: Duration::from_secs(5),
            zfs_store_override: None,
            extra_writers: Vec::new(),
            executor_for: Arc::new(ah_agents::agent_by_name),
            import_session: true,
        }
    }

    /// The default production machinery: auto-detect the snapshot provider for
    /// the session's workspace and materialize the resumed handle as a
    /// [`LiveAgentBridge`] over `controller` (the recorder-socket live-delivery
    /// path). The forker / import_session / resume-flag recipe runs for real;
    /// only the process spawn is bridged.
    pub fn for_controller(
        controller: Arc<dyn crate::dependencies::TaskController>,
        session_store: Arc<dyn SessionStore>,
    ) -> Self {
        let provider_factory: ProviderFactory = Arc::new(|workspace: &std::path::Path| {
            ah_fs_snapshots::provider_for(workspace).map(Arc::from).map_err(|e| {
                RunningAgentError::Transport(format!(
                    "no snapshot provider for workspace {}: {e}",
                    workspace.display()
                ))
            })
        });
        let mut machinery = Self::new(
            provider_factory,
            Arc::new(crate::session_delivery::BridgeLauncher::new(controller)),
        )
        .with_kind_provider_factory(production_kind_provider_factory());
        machinery.owner_liveness = Some(Arc::new(PersistedSessionLiveness {
            store: session_store,
        }));
        machinery
    }

    /// Resolve a workspace's provider by the kind its session recorded
    /// ([`ResumeContext::workspace_provider`]) through `factory`.
    pub fn with_kind_provider_factory(mut self, factory: KindProviderFactory) -> Self {
        self.kind_provider_factory = Some(factory);
        self
    }

    /// Override the executor factory used for the `import_session` step. Tests
    /// use this to inject a specific [`AgentExecutor`]; a name the factory
    /// does not resolve refuses the resume.
    pub fn with_executor_factory(mut self, factory: ExecutorFactory) -> Self {
        self.executor_for = factory;
        self
    }

    /// Skip the `import_session` step (the archive round-trip of the
    /// regenerated native session). For tests whose agent adapter would reach
    /// outside the test's directories; production always imports.
    pub fn without_import_session(mut self) -> Self {
        self.import_session = false;
        self
    }

    /// Register an additional session writer (e.g. the mock-agent writer in
    /// tests) with the forker built per-resume.
    pub fn register_writer(
        &mut self,
        agent_type: AgentType,
        writer: Arc<dyn ah_core::session_writer::AgentSessionWriter>,
    ) {
        self.extra_writers.push((agent_type, writer));
    }

    /// Bring back a dormant session's workspace when it is an AH ZFS branch
    /// clone whose dataset survived but is not mounted: clones mount under
    /// `/tmp`, so a reboot or a cleared `/tmp` loses the mount while the
    /// dataset, and the session's work in it, survives. The clone is
    /// re-adopted through the daemon, which re-mounts it; nothing is created
    /// or destroyed. Returns the workspace path to resume from, unchanged when
    /// it exists or when no unmounted AH clone backs it. See
    /// `issues/2026-10-25-a-surviving-but-unmounted-zfs-clone-makes-dormant-resume-fail.org`.
    async fn remount_unmounted_clone(&self, workspace: PathBuf) -> RunningAgentResult<PathBuf> {
        if workspace.exists() {
            return Ok(workspace);
        }
        let remounter = Arc::clone(&self.zfs_remounter);
        tokio::task::spawn_blocking(move || {
            let rows = remounter.list_rows();
            let Some(row) = unmounted_clone_backing(&workspace, &rows) else {
                return Ok(workspace);
            };
            tracing::info!(
                workspace = %workspace.display(),
                clone = %row.name,
                "resume workspace is an unmounted ZFS clone; re-mounting it through the daemon"
            );
            let mountpoint = remounter.remount(&row.name).map_err(|error| {
                RunningAgentError::Transport(format!(
                    "workspace {} is backed by ZFS clone '{}', which exists but is not mounted, \
                     and re-mounting it failed: {error}. The clone, and the session's work, still \
                     exists; mount it with `zfs mount {}` and resume again",
                    workspace.display(),
                    row.name,
                    row.name
                ))
            })?;
            let remounted =
                remounted_workspace_path(&workspace, Path::new(&row.mountpoint), &mountpoint);
            if !remounted.is_dir() {
                return Err(RunningAgentError::Transport(format!(
                    "ZFS clone '{}' was re-mounted at {} but the workspace path {} is not a \
                     directory there",
                    row.name,
                    mountpoint.display(),
                    remounted.display()
                )));
            }
            tracing::info!(
                clone = %row.name,
                mountpoint = %mountpoint.display(),
                workspace = %remounted.display(),
                "re-mounted the dormant session's ZFS clone"
            );
            Ok(remounted)
        })
        .await
        .map_err(|error| {
            RunningAgentError::Transport(format!("ZFS clone remount worker failed: {error}"))
        })?
    }

    /// Build a forker for a resume against `workspace`, with all writers
    /// registered.
    fn build_forker(
        &self,
        workspace: &std::path::Path,
        workspace_provider: Option<SnapshotProviderKind>,
        session_id: &str,
        resume_generation: &str,
    ) -> RunningAgentResult<(SessionForker, Arc<Mutex<Option<ZfsResumeOwnership>>>)> {
        let provider = match (workspace_provider, &self.kind_provider_factory) {
            (Some(kind), Some(factory)) => factory(workspace, kind)?,
            _ => (self.provider_factory)(workspace)?,
        };
        let ownership = Arc::new(Mutex::new(None));
        let mut forker = SessionForker::new(provider.clone());
        if provider.kind() == SnapshotProviderKind::Zfs {
            let branch_id = zfs_resume_branch_id(session_id, resume_generation);
            let token = format!("zfs-workspace:{branch_id}");
            let owner =
                std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string());
            let owner_liveness = self.owner_liveness.clone().ok_or_else(|| {
                RunningAgentError::Transport(
                    "ZFS resume requires authoritative persisted session liveness".to_string(),
                )
            })?;
            let allocator = Arc::clone(&self.zfs_allocator);
            let substrate = Arc::clone(&self.zfs_substrate);
            let heartbeat_interval = self.zfs_heartbeat_interval;
            let store_override = self.zfs_store_override.clone();
            let workspace_path = workspace.to_path_buf();
            let resumed_session_id = session_id.to_string();
            let ownership_out = ownership.clone();
            let brancher: ah_core::session_forker::SessionWorkspaceBrancher =
                Arc::new(move |_snapshot, mode| {
                    let branch_id = branch_id.clone();
                    let token = token.clone();
                    let owner = owner.clone();
                    let owner_liveness = Arc::clone(&owner_liveness);
                    let allocator = Arc::clone(&allocator);
                    let substrate = Arc::clone(&substrate);
                    let store_override = store_override.clone();
                    let workspace_path = workspace_path.clone();
                    let session_id = resumed_session_id.clone();
                    let ownership_out = ownership_out.clone();
                    Box::pin(async move {
                        let store = match store_override {
                            Some(store) => store,
                            None => {
                                let db =
                                    Database::open_daemon_default().await.map_err(|error| {
                                        ah_fs_snapshots::Error::provider(format!(
                                            "failed to open ZFS resume intent ledger: {error}"
                                        ))
                                    })?;
                                ResourceIntentStore::new(db.pool())
                            }
                        };
                        let (workspace, intent) = allocator
                            .allocate(&workspace_path, &store, &branch_id, &token, &owner, mode)
                            .await
                            .map_err(|error| {
                                ah_fs_snapshots::Error::provider(format!(
                                    "durable ZFS resume allocation failed: {error}"
                                ))
                            })?;
                        let lifecycle = ZfsResumeOwnership {
                            store,
                            intent_id: intent.id,
                            branch_id,
                            token,
                            cleanup_token: workspace.cleanup_token.clone(),
                            cleanup_lock: Arc::new(tokio::sync::Mutex::new(())),
                            substrate,
                            liveness: owner_liveness,
                            session_id,
                            heartbeat_interval,
                        };
                        *ownership_out.lock().expect("ZFS resume ownership slot") = Some(lifecycle);
                        Ok(workspace)
                    })
                });
            forker = forker.with_workspace_brancher(brancher);
        } else if matches!(
            provider.kind(),
            SnapshotProviderKind::Git | SnapshotProviderKind::Btrfs
        ) {
            forker = forker.with_workspace_brancher(own_workspace_brancher(
                provider.clone(),
                workspace.to_path_buf(),
                session_id.to_string(),
            ));
        }
        // The production writers, registered exactly as every other
        // production forker registers them (feature-gated writers included).
        ah_agents::register_production_session_writers(&mut forker);
        for (ty, writer) in &self.extra_writers {
            forker.register_writer(ty.clone(), writer.clone());
        }
        Ok((forker, ownership))
    }

    /// Run the full production resume recipe and return the adopted handle.
    ///
    /// Steps (see module docs): reconstruct the timeline → fork (snapshot
    /// restore + native session-file regeneration + queued-message injection +
    /// per-agent resume flags) → `import_session` the regenerated native
    /// session into the fork workspace → launch + adopt under the same session id.
    pub async fn resume(&self, ctx: ResumeContext) -> RunningAgentResult<SharedRunningAgent> {
        Ok(self.resume_with_restore(ctx).await?.handle)
    }

    /// [`Self::resume`], also returning the events that record how the
    /// agent's context was restored, for the caller to persist.
    pub async fn resume_with_restore(
        &self,
        ctx: ResumeContext,
    ) -> RunningAgentResult<ResumeOutcome> {
        let reservation = self.reserve(&ctx.session_id).await?;
        self.resume_reserved_with_restore(ctx, reservation).await
    }

    /// Reserve the complete production recipe before any durable attempt
    /// marker, status transition, or filesystem allocation is performed.
    pub async fn reserve(
        &self,
        session_id: &str,
    ) -> RunningAgentResult<crate::dependencies::ResumeTaskReservation> {
        self.launcher.reserve(session_id).await
    }

    /// Resume under a caller-held reservation. Keeping the guard in this frame
    /// covers reconstruction, allocation, import, and process handoff.
    pub async fn resume_reserved(
        &self,
        ctx: ResumeContext,
        reservation: crate::dependencies::ResumeTaskReservation,
    ) -> RunningAgentResult<SharedRunningAgent> {
        Ok(self.resume_reserved_with_restore(ctx, reservation).await?.handle)
    }

    /// Resume a session whose agent is a generic ACP agent: relaunch it with
    /// `AH_ACP_LOAD_SESSION` set to the session id it reported it can load,
    /// so its ACP client opens that session with `session/load`, and the queued
    /// messages, in order, as the turn it takes. An agent that never reported a
    /// loadable session is refused with `NotSupported` before anything is
    /// launched, so the prompt reads `resume_unsupported`, not uncertain.
    async fn resume_generic_acp(&self, ctx: ResumeContext) -> RunningAgentResult<ResumeOutcome> {
        let Some(native) = acp_loadable_session(&ctx.history) else {
            return Err(RunningAgentError::not_supported(
                "resume_unsupported: the session's ACP agent did not advertise loadSession, \
                 so its conversation cannot be resumed",
            ));
        };
        // The loaded session already holds the conversation, so the queued
        // messages are the next turn, in order. No vendor resume arguments
        // apply (`resume_mode` false): the session id travels in the
        // environment, and the ACP client loads it.
        let pending = (!ctx.queued_messages.is_empty()).then(|| ctx.queued_messages.join("\n\n"));
        let launch_config = AgentLaunchConfig {
            agent_type: ctx.agent_type.clone(),
            workspace_path: ctx.workspace_path.clone(),
            session_file_path: None,
            resume_identifier: Some(native.clone()),
            resume_mode: false,
            replay_turns: Vec::new(),
            pending_turn: pending,
            extra_args: Vec::new(),
            env_vars: vec![(
                ah_agents::acp_session::ACP_LOAD_SESSION_ENV.to_string(),
                native,
            )],
            recover_from_cwd: None,
        };
        let handle = self
            .launcher
            .launch(&ctx.session_id, &launch_config)
            .await
            .map_err(|error| RunningAgentError::Transport(format!("{error}")))?;
        if handle.session_id() != ctx.session_id {
            let actual = handle.session_id().to_string();
            let _ = handle.stop().await;
            return Err(RunningAgentError::Transport(format!(
                "resumed handle identity mismatch: expected {}, got {actual}",
                ctx.session_id
            )));
        }
        Ok(ResumeOutcome {
            handle,
            restore_events: Vec::new(),
            workspace_path: None,
        })
    }

    /// [`Self::resume_reserved`], also returning the events that record how
    /// the agent's context was restored. An agent that cannot resume is
    /// restored by prompt replay; its warning, logged by the forker, is
    /// returned here so the caller records it on the session.
    pub async fn resume_reserved_with_restore(
        &self,
        mut ctx: ResumeContext,
        _reservation: crate::dependencies::ResumeTaskReservation,
    ) -> RunningAgentResult<ResumeOutcome> {
        // A generic ACP agent has no session file this recipe could rebuild:
        // it is resumed by opening its own session with `session/load`, or
        // refused (`specs/REST-Service/API.md` § Send Prompt to Existing
        // Session, the proposed amendment of 2026-12-02).
        if ctx.agent_name.as_deref() == Some("acp") {
            return self.resume_generic_acp(ctx).await;
        }

        // 0. A surviving-but-unmounted ZFS clone is durable state; re-mount it
        //    before resolving the provider against its path.
        ctx.workspace_path = self.remount_unmounted_clone(ctx.workspace_path).await?;
        let (forker, zfs_ownership) = self.build_forker(
            &ctx.workspace_path,
            ctx.workspace_provider.clone(),
            &ctx.session_id,
            &ctx.resume_generation,
        )?;

        // 1. Reconstruct the canonical history the resumed process continues from.
        let timeline = reconstruct_timeline(&ctx);
        let fork_at = timeline.len();

        // 2. SessionForker: restore snapshot + regenerate native session file +
        //    deliver each queued turn separately in durable delivery order (the
        //    last as the launch prompt), producing the per-agent launch config
        //    with the correct `--resume`/`--session` flag.
        let snapshot_ref = starting_snapshot_ref(&ctx);
        let mut forked = match forker
            .fork_session_with_messages(
                &snapshot_ref,
                &timeline,
                fork_at,
                &ctx.queued_messages,
                ctx.agent_type.clone(),
            )
            .await
        {
            Ok(forked) => forked,
            Err(error) => {
                return Err(RunningAgentError::Transport(format!(
                    "session fork failed; durable workspace retained for exact retry: {error}"
                )));
            }
        };

        // The session's workspace is where its lost execution ran. The
        // recorded history the fork was seeded from can be behind that
        // execution's own transcript (the process was lost before the
        // recorder took its last turns, or any of them), so the launcher is
        // told where to find the transcript and resumes the more complete of
        // the two (`ah_agents::resumed_session::recover_lost_claude_session`).
        forked.launch_config.recover_from_cwd = Some(ctx.workspace_path.clone());

        // 3. AgentExecutor::import_session — export the regenerated native
        //    session file into a session archive and import it into the fork
        //    workspace, whence the launcher carries it into the agent's own
        //    home, so the fresh process boots with the original's native
        //    session. This genuinely exercises the per-agent
        //    import_session path (archive round-trip; no agent binary required).
        //    A named agent with no adapter is refused, never skipped: the
        //    process would boot without the session it is meant to continue
        //    (M2 P9b). Only an agent with a session writer gets this far (the
        //    fork above refuses any other), and each production writer's
        //    agent resolves in `ah_agents::agent_by_name` under that crate's
        //    default features, so a miss is a build without the agent's
        //    feature or a name that drifted from that map.
        if let Some(name) = ctx.agent_name.as_deref().filter(|_| self.import_session) {
            let Some(executor) = (self.executor_for)(name) else {
                return Err(RunningAgentError::Transport(format!(
                    "no agent adapter is named {name:?}, so the regenerated native session \
                     cannot be imported; durable workspace retained for exact retry"
                )));
            };
            if let Err(error) = import_native_session(executor.as_ref(), &forked).await {
                return Err(RunningAgentError::Transport(format!(
                    "{error}; durable workspace retained for exact retry"
                )));
            }
        }

        // 4. Launch a fresh process from the prepared config and adopt it under
        //    the same session id (the continuity guarantee is enforced by the
        //    launcher contract: the handle must report `ctx.session_id`).
        let handle = match self.launcher.launch(&ctx.session_id, &forked.launch_config).await {
            Ok(handle) => handle,
            Err(error) => {
                return Err(RunningAgentError::Transport(format!(
                    "{error}; durable workspace retained for exact retry"
                )));
            }
        };
        if handle.session_id() != ctx.session_id {
            let actual = handle.session_id().to_string();
            let stop_failure = handle
                .stop()
                .await
                .err()
                .map(|error| format!("; mismatched runtime stop failed: {error}"))
                .unwrap_or_default();
            return Err(RunningAgentError::Transport(format!(
                "resumed handle identity mismatch: expected {}, got {actual}{stop_failure}; \
                 durable workspace retained for exact retry",
                ctx.session_id
            )));
        }
        let ownership = zfs_ownership.lock().expect("ZFS resume ownership slot").take();
        let handle = match ownership {
            Some(ownership) => ZfsOwnedRunningAgent::wrap(handle, ownership),
            None => handle,
        };
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        let mut restore_events = context_reconstruction_events(
            forked.restore_method,
            forked.restore_warning.as_deref(),
            now_ms,
        );
        // The restart is recorded with what the session last reported (LU-M5).
        restore_events.extend(restart_capture_events(
            &ctx.history,
            ctx.agent_name.as_deref().unwrap_or(""),
            now_ms,
        ));
        Ok(ResumeOutcome {
            handle,
            restore_events,
            workspace_path: Some(forked.launch_config.workspace_path.clone()),
        })
    }
}

/// The agent's own session id that a generic ACP agent reported it can open
/// again (`AgentSessionReport` with source `acp-load-session`), the latest;
/// `None` when it never reported one.
fn acp_loadable_session(history: &[RestSessionEvent]) -> Option<String> {
    history.iter().rev().find_map(|event| match event {
        RestSessionEvent::AgentSessionReport(report) if report.source == b"acp-load-session" => {
            String::from_utf8(report.native_session_id.clone())
                .ok()
                .filter(|id| !id.is_empty())
        }
        _ => None,
    })
}

/// Export the fork's regenerated native session file into a session archive and
/// import it into the fork workspace via [`AgentExecutor::import_session`].
async fn import_native_session(
    executor: &dyn AgentExecutor,
    forked: &ForkedSession,
) -> RunningAgentResult<()> {
    let home = &forked.workspace.exec_path;
    // The forker already wrote the regenerated native session file under the
    // workspace; export the whole config dir into an archive so we can drive it
    // through the real import_session round-trip.
    let config_dir = executor.config_dir(home);
    if !config_dir.exists() {
        // Nothing to round-trip (the writer stored under a different layout);
        // the regenerated file is already in place, so import is a no-op.
        return Ok(());
    }
    let archive = home.join(format!("{}-resume-session.tar.gz", executor.name()));
    export_directory(&config_dir, &archive, home, &executor.credential_paths())
        .await
        .map_err(|e| RunningAgentError::Transport(format!("session export failed: {e}")))?;
    executor
        .import_session(&archive, home)
        .await
        .map_err(|e| RunningAgentError::Transport(format!("import_session failed: {e}")))?;
    Ok(())
}

/// Reconstruct an [`ObservedEventTimeline`] from the session's durable state.
///
/// If a command-trace-observed timeline exists it is used as the base (it is
/// the richest reconstruction); the persisted AHR event stream is then folded
/// in so the conversation the session had is the canonical history the
/// resumed process continues from: the user turns, the agent's messages and
/// its tool calls with their results.
///
/// A tool call is recorded as a `ToolUse` and its outcome as a `ToolResult`
/// naming the same `tool_execution_id`; the two are folded into one
/// [`ObservedEventKind::ToolExecution`] at the call's position, whose event id
/// is that execution id, so a writer can give the regenerated call the id the
/// agent gave it. A call recorded twice (a start and a completion) is one
/// call. A call with no recorded result stays dangling
/// ([`ToolResult::no_result`]), for the writer to handle as it declares; a
/// result with no recorded call is left out, since a conversation cannot
/// carry a tool result without its call.
pub fn reconstruct_timeline(ctx: &ResumeContext) -> ObservedEventTimeline {
    let mut timeline = ctx.observed_timeline.clone().unwrap_or_else(|| {
        let metadata = SessionMetadata::new(ctx.session_id.clone(), ctx.workspace_path.clone());
        ObservedEventTimeline::new(ctx.agent_type.clone(), metadata)
    });

    // The calls folded so far, by execution id: the index of their
    // `ToolExecution` in `timeline.events`.
    let mut calls: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (idx, event) in ctx.history.iter().enumerate() {
        match event {
            RestSessionEvent::ToolUse(tool) => {
                let execution_id = String::from_utf8_lossy(&tool.tool_execution_id).into_owned();
                if !execution_id.is_empty() && calls.contains_key(&execution_id) {
                    continue;
                }
                let id = if execution_id.is_empty() {
                    format!("ahr-{idx}")
                } else {
                    calls.insert(execution_id.clone(), timeline.events.len());
                    execution_id
                };
                timeline.push_event(ObservedEvent::new(
                    id,
                    ObservedEventKind::ToolExecution {
                        tool_name: String::from_utf8_lossy(&tool.tool_name).into_owned(),
                        args: serde_json::from_slice(&tool.tool_args).unwrap_or_else(|_| {
                            serde_json::Value::String(
                                String::from_utf8_lossy(&tool.tool_args).into_owned(),
                            )
                        }),
                        result: ToolResult::no_result(),
                        duration_ms: 0,
                    },
                    0,
                ));
            }
            RestSessionEvent::ToolResult(tool) => {
                let execution_id = String::from_utf8_lossy(&tool.tool_execution_id);
                let Some(&call) = calls.get(execution_id.as_ref()) else {
                    continue;
                };
                let output = String::from_utf8_lossy(&tool.tool_output).into_owned();
                let outcome = if matches!(tool.status, SessionToolStatus::Failed) {
                    ToolResult::error(output)
                } else {
                    ToolResult::success(output)
                };
                if let Some(ObservedEventKind::ToolExecution { result, .. }) =
                    timeline.events.get_mut(call).map(|event| &mut event.kind)
                {
                    *result = outcome;
                }
            }
            _ => {
                if let Some(observed) = rest_event_to_observed(event, idx) {
                    timeline.push_event(observed);
                }
            }
        }
    }
    timeline
}

/// The prefixes the native session-file projection
/// (`ah_agents::session_watchers::recorder_ingest`) records an agent's message
/// and its thinking under, as log lines.
const SESSION_FILE_AGENT_PREFIX: &str = "[session-file:agent] ";
const SESSION_FILE_THINKING_PREFIX: &str = "[session-file:thinking] ";

/// Convert a persisted REST [`SessionEvent`] other than a tool call or result
/// ([`reconstruct_timeline`] pairs those) into an [`ObservedEvent`] for
/// timeline reconstruction. Only the message-bearing events are meaningful for
/// native session-file regeneration; other envelope kinds are dropped.
fn rest_event_to_observed(event: &RestSessionEvent, idx: usize) -> Option<ObservedEvent> {
    let id = format!("ahr-{idx}");
    match event {
        RestSessionEvent::UserInput(input) => Some(ObservedEvent::new(
            id,
            ObservedEventKind::UserMessage {
                content: String::from_utf8_lossy(&input.content).into_owned(),
            },
            0,
        )),
        RestSessionEvent::Log(log) => {
            let text = String::from_utf8_lossy(&log.message).to_string();
            // The unified-delivery path records delivered user messages as
            // `"user: <message>"` log lines; reconstruct them as user turns so
            // they are continuous with the pre-dormant history. The native
            // session-file projection records the agent's own messages and
            // its thinking under a prefix that is not part of the message.
            let kind = if let Some(rest) = text.strip_prefix("user: ") {
                ObservedEventKind::UserMessage {
                    content: rest.to_string(),
                }
            } else if let Some(rest) = text.strip_prefix(SESSION_FILE_AGENT_PREFIX) {
                ObservedEventKind::AgentMessage {
                    content: rest.to_string(),
                    is_thinking: false,
                }
            } else if let Some(rest) = text.strip_prefix(SESSION_FILE_THINKING_PREFIX) {
                ObservedEventKind::AgentMessage {
                    content: rest.to_string(),
                    is_thinking: true,
                }
            } else {
                ObservedEventKind::AgentMessage {
                    content: text,
                    is_thinking: false,
                }
            };
            Some(ObservedEvent::new(id, kind, 0))
        }
        _ => None,
    }
}

/// Resolve the snapshot reference the fork branches from. Prefers the session's
/// recorded workspace provider kind; the id is a stable per-session label so
/// the fork is reproducible.
fn starting_snapshot_ref(ctx: &ResumeContext) -> SnapshotRef {
    SnapshotRef {
        id: format!("resume-{}", ctx.session_id),
        label: Some(format!("resume snapshot for {}", ctx.session_id)),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: std::collections::HashMap::new(),
    }
}

pub(crate) fn zfs_resume_branch_id(session_id: &str, resume_generation: &str) -> String {
    let stable_attempt = format!("{session_id}\0{resume_generation}");
    format!(
        "branch-resume-{}",
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, stable_attempt.as_bytes()).simple()
    )
}

/// One row of `zfs list -H -o name,mountpoint,mounted`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ZfsListRow {
    name: String,
    mountpoint: String,
    mounted: bool,
}

/// Parse a tab-separated `zfs list -H -o name,mountpoint,mounted` row.
fn parse_zfs_list_row(line: &str) -> Option<ZfsListRow> {
    let mut columns = line.split('\t');
    let name = columns.next()?.trim().to_string();
    let mountpoint = columns.next()?.trim().to_string();
    let mounted = columns.next()?.trim() == "yes";
    if name.is_empty() {
        return None;
    }
    Some(ZfsListRow {
        name,
        mountpoint,
        mounted,
    })
}

/// Read the host's ZFS datasets. Returns an empty list on any failure so the
/// diagnostic below never turns a probe error into a hard failure.
fn read_zfs_list_rows() -> Vec<ZfsListRow> {
    let output = std::process::Command::new("zfs")
        .args(["list", "-H", "-o", "name,mountpoint,mounted"])
        .stderr(std::process::Stdio::null())
        .reliable_output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(parse_zfs_list_row)
            .collect(),
        _ => Vec::new(),
    }
}

/// The unmounted AH branch clone whose recorded mountpoint contains
/// `workspace`, if any. A clone's `mountpoint` property is the clone root (a
/// prefix of the session's recorded workspace path), so a read-only
/// `zfs list` locates the dataset behind an absent workspace. Pure over
/// `rows` so the matching is unit-testable without a pool.
fn unmounted_clone_backing<'a>(workspace: &Path, rows: &'a [ZfsListRow]) -> Option<&'a ZfsListRow> {
    rows.iter().find(|row| {
        row.name.contains(ZFS_BRANCH_MARKER)
            && !row.mounted
            && !row.mountpoint.is_empty()
            && !matches!(row.mountpoint.as_str(), "-" | "none" | "legacy")
            && workspace.starts_with(&row.mountpoint)
    })
}

/// The properties a re-adoption request must echo: the clone's origin
/// snapshot plus the AH identity the daemon compares before adopting an
/// existing clone (`ah:owner`, `ah:branch`, `ah:lease-id`, `ah:lifecycle`;
/// `ah:lease-expires` must be locally set and positive).
// Read by the ZFS re-adoption path (`zfs` feature, Unix) only.
#[cfg(all(feature = "zfs", unix))]
const ZFS_CLONE_IDENTITY_PROPERTIES: &str =
    "origin,ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle";

/// The identity a surviving AH ZFS clone carries in its own properties, read
/// back so the re-adoption request matches the dataset exactly.
#[cfg(any(all(feature = "zfs", unix), test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ZfsCloneIdentity {
    origin: String,
    owner: String,
    branch: String,
    lease_id: String,
    lease_expires_epoch: u64,
    lifecycle: String,
}

/// Parse `zfs get -H -o property,value,source <ZFS_CLONE_IDENTITY_PROPERTIES>
/// <clone>`. Every AH property must be locally set: an inherited value belongs
/// to a parent dataset, and the daemon rightly refuses to adopt on it. The
/// `ah:branch` must agree with the branch id in the clone's name, so a
/// mislabelled dataset is never adopted on the strength of its name alone.
#[cfg(any(all(feature = "zfs", unix), test))]
fn parse_zfs_clone_identity(clone: &str, output: &str) -> anyhow::Result<ZfsCloneIdentity> {
    let mut values: std::collections::HashMap<&str, (&str, &str)> =
        std::collections::HashMap::new();
    for line in output.lines() {
        let mut fields = line.split('\t');
        let (Some(property), Some(value), Some(source)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if values.insert(property.trim(), (value.trim(), source.trim())).is_some() {
            anyhow::bail!("duplicate property {property} in the identity of ZFS clone {clone}");
        }
    }
    let local = |property: &str| -> anyhow::Result<String> {
        match values.get(property) {
            Some((value, "local")) if !value.is_empty() && *value != "-" => {
                Ok((*value).to_string())
            }
            Some((_, source)) => anyhow::bail!(
                "ZFS clone {clone} has {property} from source {source:?}, not locally set; \
                 refusing to re-adopt it"
            ),
            None => anyhow::bail!(
                "ZFS clone {clone} has no {property} property; it is not an AH-owned clone"
            ),
        }
    };
    let origin = match values.get("origin") {
        Some((value, _)) if value.contains('@') => (*value).to_string(),
        _ => anyhow::bail!("ZFS dataset {clone} has no origin snapshot; it is not a clone"),
    };
    let branch = local("ah:branch")?;
    match zfs_clone_owning_branch(clone) {
        Some(named) if named == branch => {}
        Some(named) => anyhow::bail!(
            "ZFS clone {clone} is named for branch {named} but carries ah:branch={branch}; \
             refusing to re-adopt it"
        ),
        None => anyhow::bail!("ZFS dataset {clone} is not an AH branch clone"),
    }
    let lease_expires_epoch = local("ah:lease-expires")?
        .parse::<u64>()
        .ok()
        .filter(|expiry| *expiry > 0)
        .ok_or_else(|| anyhow::anyhow!("ZFS clone {clone} has an invalid ah:lease-expires"))?;
    Ok(ZfsCloneIdentity {
        origin,
        owner: local("ah:owner")?,
        branch,
        lease_id: local("ah:lease-id")?,
        lease_expires_epoch,
        lifecycle: local("ah:lifecycle")?,
    })
}

/// The daemon's reply to a clone adoption: the clone's mountpoint, which must
/// be a usable absolute path (never `-`, `none` or `legacy`).
#[cfg(any(all(feature = "zfs", unix), test))]
fn adopted_clone_mountpoint(clone: &str, mountpoint: Option<&str>) -> anyhow::Result<PathBuf> {
    mountpoint
        .map(str::trim)
        .filter(|path| {
            !path.is_empty()
                && !matches!(*path, "-" | "none" | "legacy")
                && Path::new(path).is_absolute()
        })
        .map(PathBuf::from)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the fs-snapshots daemon re-adopted ZFS clone {clone} but returned no usable \
                 mountpoint ({mountpoint:?})"
            )
        })
}

/// Where `workspace` lives once its clone, previously at `old_mountpoint`, is
/// mounted at `new_mountpoint`. Normally the same path: re-adoption keeps the
/// clone's recorded mountpoint. The daemon mounts a clone that lost its
/// mountpoint property at a fresh temporary mountpoint instead, in which case
/// the workspace's dataset-relative path is carried over.
fn remounted_workspace_path(
    workspace: &Path,
    old_mountpoint: &Path,
    new_mountpoint: &Path,
) -> PathBuf {
    match workspace.strip_prefix(old_mountpoint) {
        Ok(relative) => new_mountpoint.join(relative),
        Err(_) => workspace.to_path_buf(),
    }
}

/// The capture of an unplanned restart (LU-M5, Live-Upgrades.md § The restart
/// capture): built from the last activity snapshot the session wrote into its
/// history, marked stale with its age, or, when there is none, saying every
/// class is unobservable. It is recorded beside the restore events of the resume.
pub fn restart_capture_events(
    history: &[RestSessionEvent],
    agent: &str,
    now_ms: u64,
) -> Vec<RestSessionEvent> {
    let snapshot = history.iter().rev().find_map(|event| match event {
        RestSessionEvent::SessionActivityObservation(observation)
            if observation.name.as_slice() == ah_agent_activity::SNAPSHOT_EVENT.as_bytes() =>
        {
            Some((
                String::from_utf8_lossy(&observation.payload).into_owned(),
                now_ms.saturating_sub(observation.timestamp),
            ))
        }
        _ => None,
    });
    let captured_at = chrono::DateTime::from_timestamp_millis(i64::try_from(now_ms).unwrap_or(0))
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339();
    let capture = ah_agent_activity::recovery_capture(
        snapshot.as_ref().map(|(json, age)| (json.as_str(), *age)),
        ah_agent_activity::declaration_for_software(agent),
        &captured_at,
        0,
        agent,
        "unknown",
    );
    let payload = serde_json::to_string(&capture).unwrap_or_default();
    vec![RestSessionEvent::session_activity_observation(
        ah_agent_activity::CAPTURE_EVENT,
        payload,
        now_ms,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{
        ResourceIntentPlan, ResourceIntentState, ResourceProvider as LedgerProvider,
    };
    use std::fs::File;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_list_row_parses_and_skips_malformed() {
        assert_eq!(
            parse_zfs_list_row("pool/home-ah_branch_branch-abc\t/tmp/ah-zfs-clones/x\tno"),
            Some(ZfsListRow {
                name: "pool/home-ah_branch_branch-abc".into(),
                mountpoint: "/tmp/ah-zfs-clones/x".into(),
                mounted: false,
            })
        );
        assert_eq!(
            parse_zfs_list_row("pool/x\t/mnt\tyes").map(|row| row.mounted),
            Some(true)
        );
        assert_eq!(parse_zfs_list_row("only-one-column"), None);
        assert_eq!(parse_zfs_list_row("\t/mnt\tyes"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unmounted_clone_backing_targets_the_dormant_clone() {
        let rows = vec![
            ZfsListRow {
                name: "zfs_root/root/home-ah_branch_branch-49c5".into(),
                mountpoint: "/tmp/ah-zfs-clones/clone-49c5".into(),
                mounted: false,
            },
            ZfsListRow {
                name: "zfs_root/root/home-ah_branch_branch-e99a".into(),
                mountpoint: "/tmp/ah-zfs-clones/clone-e99a".into(),
                mounted: true,
            },
            ZfsListRow {
                name: "zfs_root/root/home-ah_branch_branch-lost".into(),
                mountpoint: "none".into(),
                mounted: false,
            },
        ];
        // A workspace under the unmounted clone's mountpoint resolves to it.
        let missing = Path::new("/tmp/ah-zfs-clones/clone-49c5/home/user/repo");
        assert_eq!(
            unmounted_clone_backing(missing, &rows).map(|row| row.name.as_str()),
            Some("zfs_root/root/home-ah_branch_branch-49c5")
        );
        // A path under the *mounted* clone is not matched (it resolves as is).
        assert!(
            unmounted_clone_backing(Path::new("/tmp/ah-zfs-clones/clone-e99a/x"), &rows).is_none()
        );
        // A path under no known clone, and a clone with no usable mountpoint,
        // are not matched.
        assert!(unmounted_clone_backing(Path::new("/tmp/ah-zfs-clones/other/x"), &rows).is_none());
        assert!(unmounted_clone_backing(Path::new("/none/x"), &rows).is_none());
    }

    const CLONE_49C5: &str = "zfs_root/root/home-ah_branch_branch-49c5";

    fn identity_output(branch: &str, source: &str) -> String {
        [
            format!("origin\tzfs_root/root/home@ah_snapshot_{branch}\t-"),
            format!("ah:owner\tah-local\t{source}"),
            format!("ah:branch\t{branch}\t{source}"),
            format!("ah:lease-id\tzfs-workspace:{branch}\t{source}"),
            format!("ah:lease-expires\t1761300000\t{source}"),
            format!("ah:lifecycle\tephemeral-workspace\t{source}"),
        ]
        .join("\n")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_clone_identity_is_read_back_from_the_dataset() {
        let identity =
            parse_zfs_clone_identity(CLONE_49C5, &identity_output("branch-49c5", "local"))
                .expect("a locally identified AH clone parses");
        assert_eq!(
            identity,
            ZfsCloneIdentity {
                origin: "zfs_root/root/home@ah_snapshot_branch-49c5".into(),
                owner: "ah-local".into(),
                branch: "branch-49c5".into(),
                lease_id: "zfs-workspace:branch-49c5".into(),
                lease_expires_epoch: 1_761_300_000,
                lifecycle: "ephemeral-workspace".into(),
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_clone_identity_refuses_inherited_mismatched_or_non_clone_datasets() {
        // Inherited identity belongs to a parent dataset; the daemon would not
        // adopt on it either.
        let inherited = parse_zfs_clone_identity(
            CLONE_49C5,
            &identity_output("branch-49c5", "inherited from zfs_root/root/home"),
        )
        .expect_err("inherited identity must be refused");
        assert!(
            inherited.to_string().contains("not locally set"),
            "{inherited}"
        );

        // The name's branch id and the ah:branch property must agree.
        let mismatched =
            parse_zfs_clone_identity(CLONE_49C5, &identity_output("branch-other", "local"))
                .expect_err("a mislabelled clone must be refused");
        assert!(
            mismatched.to_string().contains("branch-other"),
            "{mismatched}"
        );

        // A dataset without an origin is not a clone at all.
        let no_origin = identity_output("branch-49c5", "local")
            .replace("zfs_root/root/home@ah_snapshot_branch-49c5", "-");
        let not_a_clone = parse_zfs_clone_identity(CLONE_49C5, &no_origin)
            .expect_err("a non-clone must be refused");
        assert!(
            not_a_clone.to_string().contains("no origin"),
            "{not_a_clone}"
        );

        // A dataset that is not an AH branch clone by name is refused.
        assert!(
            parse_zfs_clone_identity(
                "zfs_root/root/home",
                &identity_output("branch-49c5", "local")
            )
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn adopted_clone_mountpoint_accepts_only_usable_absolute_paths() {
        assert_eq!(
            adopted_clone_mountpoint("pool/x", Some(" /tmp/ah-zfs-clones/x \n")).unwrap(),
            PathBuf::from("/tmp/ah-zfs-clones/x")
        );
        for reply in [
            None,
            Some(""),
            Some("-"),
            Some("none"),
            Some("legacy"),
            Some("relative/x"),
        ] {
            assert!(
                adopted_clone_mountpoint("pool/x", reply).is_err(),
                "{reply:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn remounted_workspace_path_carries_the_dataset_relative_path() {
        let workspace = Path::new("/tmp/ah-zfs-clones/old/home/user/repo");
        // Re-adoption normally keeps the recorded mountpoint.
        assert_eq!(
            remounted_workspace_path(
                workspace,
                Path::new("/tmp/ah-zfs-clones/old"),
                Path::new("/tmp/ah-zfs-clones/old")
            ),
            workspace
        );
        // A fresh temporary mountpoint carries the relative path over.
        assert_eq!(
            remounted_workspace_path(
                workspace,
                Path::new("/tmp/ah-zfs-clones/old"),
                Path::new("/tmp/ah-zfs-clones/new")
            ),
            Path::new("/tmp/ah-zfs-clones/new/home/user/repo")
        );
    }

    /// A remounter over an injected inventory that "mounts" by creating the
    /// clone's workspace directory under a temp root, recording each call.
    struct FakeRemounter {
        rows: Vec<ZfsListRow>,
        mount_at: PathBuf,
        workspace_relpath: &'static str,
        fail: bool,
        calls: Mutex<Vec<String>>,
    }

    impl ZfsCloneRemounter for FakeRemounter {
        fn list_rows(&self) -> Vec<ZfsListRow> {
            self.rows.clone()
        }

        fn remount(&self, clone: &str) -> anyhow::Result<PathBuf> {
            self.calls.lock().expect("remount calls").push(clone.to_string());
            if self.fail {
                anyhow::bail!("daemon unreachable");
            }
            std::fs::create_dir_all(self.mount_at.join(self.workspace_relpath))
                .expect("create fake remounted workspace");
            Ok(self.mount_at.clone())
        }
    }

    struct NeverLaunches;

    #[async_trait]
    impl ResumeLauncher for NeverLaunches {
        async fn launch(
            &self,
            _session_id: &str,
            _launch_config: &AgentLaunchConfig,
        ) -> RunningAgentResult<SharedRunningAgent> {
            unreachable!("the remount tests never launch")
        }
    }

    /// A launcher that records the launch it was asked for and fails it, so a
    /// test reads the launch without running an agent.
    #[derive(Default)]
    struct RecordsLaunch {
        launched: Mutex<Vec<AgentLaunchConfig>>,
    }

    #[async_trait]
    impl ResumeLauncher for RecordsLaunch {
        async fn launch(
            &self,
            _session_id: &str,
            launch_config: &AgentLaunchConfig,
        ) -> RunningAgentResult<SharedRunningAgent> {
            self.launched.lock().expect("launched").push(launch_config.clone());
            Err(RunningAgentError::Transport(
                "recorded, not launched".into(),
            ))
        }
    }

    fn acp_context(history: Vec<RestSessionEvent>, queued: &[&str]) -> ResumeContext {
        ResumeContext {
            session_id: "acp-follow-up".into(),
            resume_generation: "1".into(),
            agent_type: AgentType::for_software(ah_domain_types::AgentSoftware::Acp),
            agent_name: Some("acp".into()),
            workspace_path: PathBuf::from("/nonexistent/acp-workspace"),
            workspace_provider: None,
            history,
            observed_timeline: None,
            queued_messages: queued.iter().map(|message| message.to_string()).collect(),
        }
    }

    fn acp_report(native: &str, source: &str) -> RestSessionEvent {
        RestSessionEvent::AgentSessionReport(
            ah_rest_api_contract::SessionAgentSessionReportEvent::from(
                &ah_domain_types::AgentSessionReport {
                    agent: "acp".into(),
                    native_session_id: native.into(),
                    total_cost_usd: None,
                    resumed: false,
                    reported_at_ms: 1,
                    source: source.into(),
                },
            ),
        )
    }

    /// Note 743, finding (2): a session whose agent is a generic ACP agent is
    /// resumed by opening the agent's own session with `session/load`: the
    /// launch carries `AH_ACP_LOAD_SESSION` with the latest session id the
    /// agent reported it can load, no vendor resume arguments, and the queued
    /// messages, in order, as its turn. Without such a report the resume is
    /// refused as `resume_unsupported` (`NotSupported`) before anything is
    /// launched (control), never sent to the forker, which has no session
    /// format for it.
    ///
    /// @tag ah-rest-server resume
    /// @spec specs/REST-Service/API.md#send-prompt-to-existing-session
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_generic_acp_agent_is_resumed_with_session_load_or_refused() {
        let launcher = Arc::new(RecordsLaunch::default());
        let machinery = ProductionResumeMachinery::new(
            Arc::new(|_: &Path| unreachable!("a generic ACP resume never builds a forker")),
            launcher.clone(),
        );

        let history = vec![
            acp_report("agent-session-old", "acp-load-session"),
            acp_report("agent-session-7", "acp-load-session"),
        ];
        let resumed =
            machinery.resume_with_restore(acp_context(history, &["first", "second"])).await;
        assert!(
            matches!(resumed, Err(RunningAgentError::Transport(ref message)) if message.contains("recorded")),
            "the resume reached the launcher"
        );
        let launched = launcher.launched.lock().expect("launched").clone();
        assert_eq!(launched.len(), 1);
        let config = &launched[0];
        assert_eq!(
            config.env_vars,
            vec![(
                ah_agents::acp_session::ACP_LOAD_SESSION_ENV.to_string(),
                "agent-session-7".to_string()
            )]
        );
        assert!(!config.resume_mode, "no vendor resume arguments");
        assert_eq!(config.launch_prompt().as_deref(), Some("first\n\nsecond"));

        let refused = machinery
            .resume_with_restore(acp_context(
                vec![acp_report("agent-session-x", "acp")],
                &["hello"],
            ))
            .await;
        assert!(
            matches!(refused, Err(RunningAgentError::NotSupported(ref message)) if message.contains("resume_unsupported")),
            "control: an agent that cannot load its session is refused as unsupported"
        );
        assert_eq!(
            launcher.launched.lock().expect("launched").len(),
            1,
            "the refused resume launched nothing"
        );
    }

    fn machinery_with_remounter(remounter: Arc<FakeRemounter>) -> ProductionResumeMachinery {
        let mut machinery = ProductionResumeMachinery::new(
            Arc::new(|_: &Path| unreachable!("the remount tests never resolve a provider")),
            Arc::new(NeverLaunches),
        );
        machinery.zfs_remounter = remounter;
        machinery
    }

    fn gone_clone_rows(gone_root: &Path) -> Vec<ZfsListRow> {
        vec![ZfsListRow {
            name: CLONE_49C5.into(),
            mountpoint: gone_root.to_string_lossy().into_owned(),
            mounted: false,
        }]
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resume_remounts_a_surviving_unmounted_clone_before_resolving_the_provider() {
        let mut log = TestLog::new("resume-remounts-a-surviving-unmounted-clone");
        let root = tempfile::tempdir().expect("tempdir");
        // The clone's recorded mountpoint is gone (a cleared /tmp)...
        let gone_root = root.path().join("gone");
        let workspace = gone_root.join("home/user/repo");
        // ...and the daemon brings it back at the same mountpoint.
        let remounter = Arc::new(FakeRemounter {
            rows: gone_clone_rows(&gone_root),
            mount_at: gone_root.clone(),
            workspace_relpath: "home/user/repo",
            fail: false,
            calls: Mutex::new(Vec::new()),
        });
        let machinery = machinery_with_remounter(remounter.clone());

        let resumed = machinery
            .remount_unmounted_clone(workspace.clone())
            .await
            .expect("an unmounted surviving clone is re-mounted, not rejected");
        let calls = remounter.calls.lock().expect("calls").clone();
        writeln!(log.file, "resumed={} calls={calls:?}", resumed.display())
            .expect("write test log");
        assert_eq!(resumed, workspace);
        assert!(resumed.is_dir());
        assert_eq!(calls, vec![CLONE_49C5.to_string()]);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resume_follows_a_clone_remounted_at_a_fresh_mountpoint() {
        let root = tempfile::tempdir().expect("tempdir");
        let gone_root = root.path().join("gone");
        let fresh_root = root.path().join("fresh");
        let remounter = Arc::new(FakeRemounter {
            rows: gone_clone_rows(&gone_root),
            mount_at: fresh_root.clone(),
            workspace_relpath: "home/user/repo",
            fail: false,
            calls: Mutex::new(Vec::new()),
        });
        let machinery = machinery_with_remounter(remounter);
        let resumed = machinery
            .remount_unmounted_clone(gone_root.join("home/user/repo"))
            .await
            .expect("remount at a fresh mountpoint");
        assert_eq!(resumed, fresh_root.join("home/user/repo"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resume_leaves_present_and_unbacked_workspaces_alone() {
        let root = tempfile::tempdir().expect("tempdir");
        let gone_root = root.path().join("gone");
        let remounter = Arc::new(FakeRemounter {
            rows: gone_clone_rows(&gone_root),
            mount_at: gone_root.clone(),
            workspace_relpath: "home/user/repo",
            fail: true,
            calls: Mutex::new(Vec::new()),
        });
        let machinery = machinery_with_remounter(remounter.clone());

        // A workspace that exists is never touched, even if a row would match.
        let present = root.path().to_path_buf();
        assert_eq!(
            machinery.remount_unmounted_clone(present.clone()).await.unwrap(),
            present
        );
        // An absent workspace under no unmounted clone passes through unchanged
        // (the provider resolution reports it, as before).
        let unbacked = root.path().join("elsewhere/repo");
        assert_eq!(
            machinery.remount_unmounted_clone(unbacked.clone()).await.unwrap(),
            unbacked
        );
        assert!(remounter.calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_failed_remount_names_the_clone_and_the_recovery_command() {
        let root = tempfile::tempdir().expect("tempdir");
        let gone_root = root.path().join("gone");
        let remounter = Arc::new(FakeRemounter {
            rows: gone_clone_rows(&gone_root),
            mount_at: gone_root.clone(),
            workspace_relpath: "home/user/repo",
            fail: true,
            calls: Mutex::new(Vec::new()),
        });
        let machinery = machinery_with_remounter(remounter);
        let error = machinery
            .remount_unmounted_clone(gone_root.join("home/user/repo"))
            .await
            .expect_err("a failed remount is an error, not a silent pass-through");
        let message = error.to_string();
        assert!(message.contains(CLONE_49C5), "{message}");
        assert!(message.contains("daemon unreachable"), "{message}");
        assert!(
            message.contains(&format!("zfs mount {CLONE_49C5}")),
            "{message}"
        );
    }

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-server-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = File::create(&path).expect("create M19 REST test log");
            Self { path, file }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "M19 REST test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[derive(Default)]
    struct FakeResumeSubstrate {
        absent: AtomicBool,
        actions: Mutex<Vec<String>>,
    }

    impl ZfsResumeSubstrate for FakeResumeSubstrate {
        fn cleanup_workspace_exact(
            &self,
            cleanup_token: &str,
            branch_id: &str,
            lease_id: &str,
        ) -> anyhow::Result<()> {
            self.actions
                .lock()
                .expect("substrate actions")
                .push(format!("delete:{cleanup_token}:{branch_id}:{lease_id}"));
            Ok(())
        }

        fn confirm_workspace_absent_exact(
            &self,
            cleanup_token: &str,
            branch_id: &str,
            lease_id: &str,
        ) -> anyhow::Result<bool> {
            self.actions
                .lock()
                .expect("substrate actions")
                .push(format!("confirm:{cleanup_token}:{branch_id}:{lease_id}"));
            Ok(self.absent.load(Ordering::SeqCst))
        }
    }

    struct FakeResumeLiveness {
        active: AtomicBool,
    }

    #[async_trait]
    impl ResumeOwnerLiveness for FakeResumeLiveness {
        async fn remains_active(&self, _session_id: &str) -> anyhow::Result<bool> {
            Ok(self.active.load(Ordering::SeqCst))
        }
    }

    struct ImmediateWaitAgent {
        session_id: String,
        running: AtomicBool,
        wait_fails: bool,
        events: broadcast::Sender<ah_core::task_manager::SessionEvent>,
    }

    impl ImmediateWaitAgent {
        fn new(session_id: &str) -> Self {
            let (events, _) = broadcast::channel(4);
            Self {
                session_id: session_id.to_string(),
                running: AtomicBool::new(true),
                wait_fails: false,
                events,
            }
        }

        fn stopped_with_wait_failure(session_id: &str) -> Self {
            let mut agent = Self::new(session_id);
            agent.running.store(false, Ordering::SeqCst);
            agent.wait_fails = true;
            agent
        }
    }

    #[async_trait]
    impl RunningAgent for ImmediateWaitAgent {
        fn session_id(&self) -> &str {
            &self.session_id
        }

        fn capabilities(&self) -> AgentCapabilities {
            AgentCapabilities::default()
        }

        async fn send_input(&self, _input: AgentInput) -> RunningAgentResult<()> {
            Ok(())
        }

        fn subscribe_events(&self) -> broadcast::Receiver<ah_core::task_manager::SessionEvent> {
            self.events.subscribe()
        }

        async fn set_model(&self, _model_id: &str) -> RunningAgentResult<()> {
            Ok(())
        }

        async fn respond_to_permission(
            &self,
            _req_id: &str,
            _allow: bool,
        ) -> RunningAgentResult<()> {
            Ok(())
        }

        async fn stop(&self) -> RunningAgentResult<()> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }

        async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
            if self.wait_fails {
                Err(RunningAgentError::Transport(
                    "injected stopped-runtime wait failure".to_string(),
                ))
            } else {
                Ok(0)
            }
        }

        async fn is_running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }

        async fn set_command_redirect(&self, _redirect: CommandRedirect) -> RunningAgentResult<()> {
            Ok(())
        }
    }

    async fn test_ownership(
        substrate: Arc<FakeResumeSubstrate>,
        liveness: Arc<FakeResumeLiveness>,
    ) -> (ResourceIntentStore, ZfsResumeOwnership) {
        let db = Database::open_in_memory().await.expect("open resource ledger");
        let store = ResourceIntentStore::new(db.pool());
        let branch_id = "branch-resume-lifetime";
        let token = "zfs-workspace:branch-resume-lifetime";
        store.ensure_branch(branch_id).await.expect("commit branch root");
        let intent = store
            .commit_intent(&ResourceIntentPlan {
                branch_id: branch_id.to_string(),
                provider: LedgerProvider::Zfs,
                resource_kind: "workspace-closure".to_string(),
                planned_name: "tank/work-ah_branch_branch-resume-lifetime".to_string(),
                idempotency_token: token.to_string(),
            })
            .await
            .expect("commit intent");
        let intent = store
            .record_identity(&intent.id, "tank/work-ah_branch_branch-resume-lifetime")
            .await
            .expect("bind allocation identity");
        let ownership = ZfsResumeOwnership {
            store: store.clone(),
            intent_id: intent.id,
            branch_id: branch_id.to_string(),
            token: token.to_string(),
            cleanup_token: "zfs:cow-v2:4:snapclone".to_string(),
            cleanup_lock: Arc::new(tokio::sync::Mutex::new(())),
            substrate,
            liveness,
            session_id: "resume-session".to_string(),
            heartbeat_interval: Duration::from_millis(10),
        };
        (store, ownership)
    }

    async fn wait_for_intent_state(
        store: &ResourceIntentStore,
        intent_id: &str,
        expected: ResourceIntentState,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let state =
                store.get(intent_id).await.expect("read intent").expect("intent exists").state;
            if state == expected {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "intent did not reach {expected:?}; current={state:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_zfs_resume_lifetime_survives_transient_handle_until_session_stops() {
        let mut log =
            TestLog::new("rest-zfs-resume-lifetime-survives-transient-handle-until-session-stops");
        let substrate = Arc::new(FakeResumeSubstrate::default());
        substrate.absent.store(true, Ordering::SeqCst);
        let liveness = Arc::new(FakeResumeLiveness {
            active: AtomicBool::new(true),
        });
        let (store, ownership) = test_ownership(substrate.clone(), liveness.clone()).await;
        let intent_id = ownership.intent_id.clone();
        let before = store
            .branch_last_seen(&ownership.branch_id)
            .await
            .expect("read initial heartbeat")
            .expect("branch exists");
        let agent = ZfsOwnedRunningAgent::wrap(
            Arc::new(ImmediateWaitAgent::new("resume-session")),
            ownership,
        );

        assert_eq!(agent.wait_for_exit().await.expect("bridge wait"), 0);
        assert!(
            agent.is_running().await,
            "bridge still represents a live runtime"
        );
        drop(agent);
        tokio::time::sleep(Duration::from_millis(80)).await;

        let after = store
            .branch_last_seen("branch-resume-lifetime")
            .await
            .expect("read renewed heartbeat")
            .expect("branch exists");
        assert!(
            after > before,
            "transient handle drop must not stop durable ownership"
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Running,
            "healthy persisted session must remain protected"
        );
        assert!(
            substrate.actions.lock().expect("actions").is_empty(),
            "healthy session must not start cleanup"
        );

        liveness.active.store(false, Ordering::SeqCst);
        wait_for_intent_state(&store, &intent_id, ResourceIntentState::Terminated).await;
        let actions = substrate.actions.lock().expect("actions").clone();
        writeln!(
            log.file,
            "heartbeat_before={before} heartbeat_after={after} actions={actions:?}"
        )
        .expect("write test log");
        assert_eq!(actions.len(), 2, "cleanup and list-back must both execute");
        assert!(actions[0].starts_with("delete:zfs:cow-v2:4:snapclone:"));
        assert_eq!(
            actions[1],
            "confirm:zfs:cow-v2:4:snapclone:branch-resume-lifetime:zfs-workspace:branch-resume-lifetime"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_zfs_resume_cleanup_remains_retryable_without_absence_confirmation() {
        let mut log =
            TestLog::new("rest-zfs-resume-cleanup-remains-retryable-without-absence-confirmation");
        let substrate = Arc::new(FakeResumeSubstrate::default());
        let liveness = Arc::new(FakeResumeLiveness {
            active: AtomicBool::new(false),
        });
        let (store, ownership) = test_ownership(substrate.clone(), liveness).await;
        let error = ownership.cleanup().await.expect_err("false list-back must fail closed");
        let state = store
            .get(&ownership.intent_id)
            .await
            .expect("read intent")
            .expect("intent")
            .state;
        let actions = substrate.actions.lock().expect("actions").clone();
        writeln!(
            log.file,
            "error={error:#} state={state:?} actions={actions:?}"
        )
        .expect("write test log");
        assert_eq!(state, ResourceIntentState::Terminating);
        assert_eq!(
            actions.len(),
            2,
            "delete and confirmation must both execute"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_zfs_resume_terminal_replay_requires_confirmed_absence_without_redelete() {
        let mut log = TestLog::new("rest-zfs-resume-terminal-replay-confirms-absence");
        let substrate = Arc::new(FakeResumeSubstrate::default());
        let liveness = Arc::new(FakeResumeLiveness {
            active: AtomicBool::new(false),
        });
        let (store, ownership) = test_ownership(substrate.clone(), liveness).await;
        store
            .mark_terminating(&ownership.intent_id)
            .await
            .expect("mark test intent terminating");
        store
            .mark_terminated(&ownership.intent_id, true)
            .await
            .expect("mark test intent terminal with prior confirmation");

        let present = ownership
            .cleanup()
            .await
            .expect_err("terminal replay must fail closed when the target is present");
        let first_actions = substrate.actions.lock().expect("actions").clone();
        assert_eq!(
            first_actions,
            vec![
                "confirm:zfs:cow-v2:4:snapclone:branch-resume-lifetime:zfs-workspace:branch-resume-lifetime"
                    .to_string()
            ],
            "terminal replay must confirm but never reissue deletion; log={}",
            log.path.display()
        );

        substrate.absent.store(true, Ordering::SeqCst);
        ownership.cleanup().await.expect("confirmed terminal replay");
        let final_actions = substrate.actions.lock().expect("actions").clone();
        let state = store
            .get(&ownership.intent_id)
            .await
            .expect("read intent")
            .expect("intent")
            .state;
        writeln!(
            log.file,
            "present_error={present:#} first_actions={first_actions:?} final_actions={final_actions:?} state={state:?}"
        )
        .expect("write test log");
        assert_eq!(
            final_actions,
            vec![
                "confirm:zfs:cow-v2:4:snapclone:branch-resume-lifetime:zfs-workspace:branch-resume-lifetime"
                    .to_string(),
                "confirm:zfs:cow-v2:4:snapclone:branch-resume-lifetime:zfs-workspace:branch-resume-lifetime"
                    .to_string(),
            ],
            "successful replay must only repeat exact absence confirmation; log={}",
            log.path.display()
        );
        assert_eq!(state, ResourceIntentState::Terminated);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_zfs_resume_wait_failure_still_cleans_confirmed_stopped_runtime() {
        let mut log = TestLog::new("rest-zfs-resume-wait-failure-cleans-stopped-runtime");
        let substrate = Arc::new(FakeResumeSubstrate::default());
        substrate.absent.store(true, Ordering::SeqCst);
        let liveness = Arc::new(FakeResumeLiveness {
            active: AtomicBool::new(true),
        });
        let (store, ownership) = test_ownership(substrate.clone(), liveness).await;
        let intent_id = ownership.intent_id.clone();
        let agent = ZfsOwnedRunningAgent::wrap(
            Arc::new(ImmediateWaitAgent::stopped_with_wait_failure(
                "resume-session",
            )),
            ownership,
        );

        let error = agent
            .wait_for_exit()
            .await
            .expect_err("stopped runtime wait failure must remain visible");
        let intent = store.get(&intent_id).await.expect("read intent").expect("intent exists");
        let actions = substrate.actions.lock().expect("actions").clone();
        writeln!(
            log.file,
            "error={error} state={:?} actions={actions:?}",
            intent.state
        )
        .expect("write test log");

        assert!(error.to_string().contains("injected stopped-runtime wait failure"));
        assert_eq!(intent.state, ResourceIntentState::Terminated);
        assert_eq!(
            actions,
            vec![
                "delete:zfs:cow-v2:4:snapclone:branch-resume-lifetime:zfs-workspace:branch-resume-lifetime"
                    .to_string(),
                "confirm:zfs:cow-v2:4:snapclone:branch-resume-lifetime:zfs-workspace:branch-resume-lifetime"
                    .to_string(),
            ]
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prelaunch_resume_failure_retains_exact_zfs_identity_for_retry() {
        let mut log = TestLog::new("prelaunch-resume-failure-retains-exact-zfs-identity");
        let substrate = Arc::new(FakeResumeSubstrate::default());
        let liveness = Arc::new(FakeResumeLiveness {
            active: AtomicBool::new(false),
        });
        let (store, ownership) = test_ownership(substrate.clone(), liveness).await;
        let intent_id = ownership.intent_id.clone();
        let state = store.get(&intent_id).await.expect("read intent").expect("intent").state;
        let actions = substrate.actions.lock().expect("actions").clone();
        writeln!(log.file, "state={state:?} actions={actions:?}").expect("write test log");
        assert_eq!(
            state,
            ResourceIntentState::Running,
            "a prelaunch failure must retain the exact allocation for an idempotent retry"
        );
        assert!(
            actions.is_empty(),
            "prelaunch failure must not begin teardown"
        );
        drop(ownership);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rest_zfs_resume_identity_is_stable_per_durable_generation() {
        let mut log = TestLog::new("rest-zfs-resume-identity-is-stable-per-durable-generation");
        let first = zfs_resume_branch_id("session-1", "generation-1");
        let replay = zfs_resume_branch_id("session-1", "generation-1");
        let later = zfs_resume_branch_id("session-1", "generation-2");
        writeln!(log.file, "first={first} replay={replay} later={later}").expect("write test log");
        assert_eq!(first, replay, "uncertain replay must reuse exact identity");
        assert_ne!(
            first, later,
            "a later dormancy must receive a fresh identity"
        );
    }

    /// A provider the writer-registry tests never branch through.
    struct UnusedProvider;

    impl FsSnapshotProvider for UnusedProvider {
        fn kind(&self) -> SnapshotProviderKind {
            SnapshotProviderKind::AgentHarborFs
        }
        fn detect_capabilities(&self, _repo: &Path) -> ah_fs_snapshots::ProviderCapabilities {
            ah_fs_snapshots::ProviderCapabilities {
                kind: SnapshotProviderKind::AgentHarborFs,
                score: 0,
                supports_cow_overlay: false,
                notes: vec![],
                metadata: std::collections::HashMap::new(),
            }
        }
        fn prepare_writable_workspace(
            &self,
            _repo: &Path,
            _mode: ah_fs_snapshots::WorkingCopyMode,
        ) -> ah_fs_snapshots::Result<ah_fs_snapshots::PreparedWorkspace> {
            unreachable!("the registry tests do not fork")
        }
        fn snapshot_now(
            &self,
            _ws: &ah_fs_snapshots::PreparedWorkspace,
            _label: Option<&str>,
        ) -> ah_fs_snapshots::Result<SnapshotRef> {
            unreachable!("the registry tests do not fork")
        }
        fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots::Result<PathBuf> {
            unreachable!("the registry tests do not fork")
        }
        fn branch_from_snapshot(
            &self,
            _snap: &SnapshotRef,
            _mode: ah_fs_snapshots::WorkingCopyMode,
        ) -> ah_fs_snapshots::Result<ah_fs_snapshots::PreparedWorkspace> {
            unreachable!("the registry tests do not fork")
        }
        fn list_snapshots(
            &self,
            _directory: &Path,
        ) -> ah_fs_snapshots::Result<Vec<ah_fs_snapshots::SnapshotInfo>> {
            Ok(Vec::new())
        }
        fn cleanup(&self, _token: &str) -> ah_fs_snapshots::Result<()> {
            Ok(())
        }
    }

    /// A dormant session resumes through the production writers: every
    /// agent the recovery capability registry restores by native resume has
    /// one, and every production writer belongs to an agent software.
    #[test]
    #[serial_test::parallel(env)]
    fn every_registry_resume_target_has_a_production_session_writer() {
        let mut forker = SessionForker::new(Arc::new(UnusedProvider));
        ah_agents::register_production_session_writers(&mut forker);
        for software in ah_recovery_capability::registry().seeded_resume_software() {
            let agent_type = AgentType::for_software(software);
            assert!(
                forker.has_writer(&agent_type),
                "{software:?} resumes natively per the registry but {agent_type:?} has no \
                 session writer"
            );
        }
        let mapped: Vec<AgentType> = ah_domain_types::AgentSoftware::all()
            .iter()
            .map(|software| AgentType::for_software(*software))
            .collect();
        // Each registered writer is reachable from an agent software.
        for agent_type in forker.registered_agent_types() {
            assert!(
                mapped.contains(agent_type),
                "no agent software maps to {agent_type:?}, which has a session writer"
            );
        }
    }
}
