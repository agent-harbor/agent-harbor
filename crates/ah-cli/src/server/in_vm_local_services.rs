// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC8 in-VM `LocalServices` implementation.
//!
//! The in-VM `ah` daemon (`ah server enrollment-agent`, running inside
//! the executor VM) installs an [`InVmLocalServices`] so the pull-RPC
//! dispatcher can route requests sent from the host across the
//! enrollment QUIC channel.
//!
//! ## SC8: full recording stack inside the VM
//!
//! When [`LocalServices::execute_agent`] arrives, the in-VM service
//! spawns the agent under the same [`PassthroughRecorder`] pipeline
//! `ah agent start` uses on the host:
//!
//! - A PTY pair is allocated and the agent's stdout / stderr are
//!   merged into a single byte stream (full ANSI fidelity).
//! - The recorder writes the stream to a local AHR file under
//!   `/var/lib/ah/recordings/<session_id>/events.ahr` (with a tmp
//!   fallback when the canonical path is not writable).
//! - When the agent exits, the local AHR file is replayed record-by-
//!   record into an [`AhrUploader`] pointed at the host's REST URL
//!   (`enrollment.server_url` from `bootstrap.json`), which POSTs
//!   the frames to
//!   `POST /api/v1/sessions/{session_id}/recording/append`.
//! - The host's existing `AhrEventWriterRegistry` ingests the
//!   uploaded frames into its own per-session events file, so the
//!   session shows up in `GET /api/v1/sessions` and its SSE event
//!   stream replays the captured PTY bytes exactly like a local
//!   session.
//!
//! The MITM LLM proxy and the command-trace shim are deferred to a
//! follow-up milestone (see `specs/SC8-In-VM-Recording.md` for
//! the gap list). When neither observer is present, the AHR contains
//! the raw PTY byte stream plus whatever the agent's own session-file
//! watcher emits (e.g. codex rollout JSONL).
//!
//! ## Why this lives in `ah-cli`
//!
//! The `LocalServices` trait is defined in
//! [`crate::server::pull_rpc_dispatcher`] (same crate). Pulling the
//! production impl into a separate crate would force a circular
//! workspace dependency (`ah-cli` -> X -> `ah-cli`'s in-VM seam), so
//! the impl sits next to the dispatcher.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Context as _;

use async_trait::async_trait;
use clap::Args;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use tracing::{debug, info, warn};

// SC31: in-VM AgentHarborFS branch wiring. When the host's launch request
// carries `fs_snapshots = agentharborfs*`, the dispatcher uses
// `AgentHarborFsProvider::prepare_writable_workspace` to materialise a CoW
// branch for the session and spawns the agent process so its cwd is
// the branch's `/branches/<id>/...` path. The provider returns a
// `PreparedWorkspace` whose Drop releases the branch — we hold it on
// `InVmAgentHarborFsSession` for the lifetime of the spawn.
use ah_fs_snapshots::{AgentHarborFsMode, AgentHarborFsProvider};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, SnapshotProviderKind, WorkingCopyMode,
};

use ah_domain_types::{AcpLaunchCommand, AgentSoftware};
use ah_executor_control_proto::{
    AgentCredentialEnv, AgentCredentialFile, AgentExitPayload, AgentOutputFile, BranchDiffPayload,
    BranchFilePayload, BranchFileWrittenPayload, BranchStatusPayload, BranchSummary,
    BranchesPayload, PullRpcError, SessionDiffPathPayload, SessionDiffPayload, SessionFilePayload,
    SessionLogEntry, SessionLogsPayload,
};
use ah_recorder::format::{
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_FILE_MODIFICATION, EVENT_TAG_LINK_SPANS,
    EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE, RecAgentEvent,
    Record,
};
use ah_recorder::passthrough_recorder::{
    PassthroughRecorder, PassthroughRecorderConfig, PassthroughRecorderShutdown,
    RecorderSnapshotMoment, default_mitm_proxy_env,
};
use ah_recorder::reader::AhrReader;
use ah_recorder::writer::now_ns;
use ah_rest_api_contract::SessionEvent as RestSessionEvent;
use ah_server::uploader::{AhrUploader, EncodedFrame};
use base64::Engine as _;

// SC21 A2: command-trace shim socket plumbing + sidecar AHR writer.
use ah_agents::command_trace_bridge::convert_request_to_session_event;
use ah_command_trace_server::CommandTraceServer;
use ah_core::task_manager::SessionEvent;

use crate::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices};
// M13 — resolve which OS user an agent session runs as, before spawning it.
use crate::server::session_identity::{self, RequestOrigin};

const AGENT_FAILURE_OUTPUT_TAIL_BYTES: usize = 16 * 1024;
const GIT_WORKSPACE_INSPECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
// Only referenced by the `#[cfg(unix)]` process-group SIGTERM/SIGKILL grace
// path in `terminate_git_inspection_process_group`.
#[cfg(unix)]
const GIT_WORKSPACE_INSPECTION_TERM_GRACE: std::time::Duration =
    std::time::Duration::from_millis(250);
#[cfg(unix)]
const GIT_WORKSPACE_INSPECTION_KILL_GRACE: std::time::Duration =
    std::time::Duration::from_millis(250);
const LIVE_AHR_UPLOAD_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
const NATIVE_SESSION_ROOT_POLL_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(200);
const NATIVE_SESSION_ROOT_WAIT_LOG_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(60);
const NATIVE_SESSION_REPLAY_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const NATIVE_SESSION_REPLAY_POLL_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(25);
const NATIVE_SESSION_SCAN_ENTRY_LIMIT: usize = 100_000;
const NATIVE_SESSION_SCAN_DEPTH_LIMIT: usize = 64;

#[derive(Debug, Clone, Args)]
pub struct NativeSessionEventsArgs {
    /// Agent whose native session file format should be parsed.
    #[arg(long = "agent", value_enum)]
    pub agent: AgentSoftware,

    /// Native session root to scan. Examples:
    /// `/home/agent/.claude/projects`, `/home/agent/.codex/sessions`.
    #[arg(long = "session-root")]
    pub session_root: PathBuf,

    /// Keep watching for newly-created native session files and events.
    #[arg(long = "follow")]
    pub follow: bool,

    /// Unix epoch milliseconds used by the parent uploader to avoid replaying
    /// native transcript files that predate the current Agent Harbor session.
    #[arg(long = "replay-cutoff-ms", hide = true)]
    pub replay_cutoff_ms: Option<u64>,

    /// Workspace cwd expected for the launched agent session. Used to avoid
    /// attaching a recorder to another concurrent native agent transcript.
    #[arg(long = "expected-cwd", hide = true)]
    pub expected_cwd: Option<PathBuf>,

    /// Native session files the parent uploader already consumed during its
    /// live phase (repeatable; snapshot mode only). For AntiGravity the
    /// snapshot reads a pinned transcript rather than its sibling, so one
    /// conversation is never uploaded from both `transcript_full.jsonl` and
    /// `transcript.jsonl`.
    #[arg(long = "pinned-path", hide = true)]
    pub pinned_paths: Vec<PathBuf>,
}

impl NativeSessionEventsArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        run_native_session_events_command(self).await
    }
}

#[derive(Debug, Clone, Args)]
pub struct CollectOutputFilesArgs {
    /// Agent workspace directory used as the base for relative output paths.
    #[arg(long = "cwd")]
    pub cwd: PathBuf,

    /// Workspace-relative output file paths to collect.
    #[arg(value_name = "REL_PATH", required = true, trailing_var_arg = true)]
    pub paths: Vec<String>,
}

impl CollectOutputFilesArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        let files = collect_agent_output_files(Some(&self.cwd), &self.paths).await;
        crate::rest_cli::write_stdout_line(serde_json::to_string(&files)?)
    }
}

#[derive(Debug, Clone, Args)]
pub struct ReadWorkspaceFileArgs {
    /// Agent workspace directory used as the base for the relative file path.
    #[arg(long = "cwd")]
    pub cwd: PathBuf,

    /// Workspace-relative file path to read.
    #[arg(value_name = "REL_PATH")]
    pub path: String,
}

impl ReadWorkspaceFileArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        let payload = read_workspace_file_helper_payload(&self.cwd, &self.path);
        crate::rest_cli::write_stdout_line(serde_json::to_string(&payload)?)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct WorkspaceFileReadPayload {
    path: String,
    content_base64: String,
    error: Option<WorkspaceFileReadError>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct WorkspaceFileReadError {
    kind: String,
    message: String,
}

/// Production `LocalServices` for the in-VM daemon.
///
/// SC8 wires the host REST URL through here so the in-VM recorder can
/// stream its AHR frames back to the same session row the host's
/// `vm-sessions/launch` handler created.
#[derive(Default, Clone)]
pub struct InVmLocalServices {
    /// Default working directory for spawned agents when the request
    /// omits `cwd`. `None` lets the agent process inherit the daemon's
    /// CWD.
    pub default_cwd: Option<PathBuf>,
    /// SC8: host REST base URL (`http(s)://host:port`), used to
    /// construct an [`AhrUploader`] that pushes recorded AHR frames
    /// back to the host. `None` keeps the local-only recording path.
    pub server_url: Option<String>,
    /// SC8: the VM identifier the in-VM daemon registers under. Older
    /// hosts derive the session id from this (`vm-session-<vm_id>`);
    /// newer hosts send the exact launch session id in `ExecuteAgent`.
    pub vm_id: Option<String>,
    /// SC9: per-session working-directory map populated by
    /// `execute_agent`. `get_session_diff` consults this so its
    /// `git diff` runs against the same workspace the agent ran in.
    /// Sessions not in the map fall back to `default_cwd`.
    pub session_workdirs: Arc<RwLock<HashMap<String, PathBuf>>>,
    /// SC31: per-session AgentHarborFS branch handles, populated by
    /// `execute_agent` when the host request carries
    /// `fs_snapshots = agentharborfs*`. The handle keeps the branch alive
    /// for the duration of the spawn; the `LocalServices` branch /
    /// diff methods consult this map first and fall back to the
    /// git-backed implementations when the session never bound a
    /// branch.
    pub agentharborfs_sessions: Arc<RwLock<HashMap<String, InVmAgentHarborFsSession>>>,
    /// M13: where `ExecuteAgent` requests reaching this instance come
    /// from, which selects between identity source 2 (the local
    /// requesting user) and source 3 (the inferred workspace owner).
    ///
    /// Defaults to [`RequestOrigin::Remote`], which is both the truth
    /// for the production daemon — pull-RPCs arrive over the enrollment
    /// QUIC channel from the remote server — and the conservative
    /// choice, since remote is the branch that must infer and may fail
    /// closed.
    pub request_origin: RequestOrigin,
    /// Self-Hosted-Fleet M5: the enrollment's recording-upload credentials.
    /// When set, the recording uploader authenticates with a token the hub
    /// issues over the enrollment's SVID-authenticated connection for the one
    /// session being uploaded, instead of a REST credential from the
    /// environment (`AH_REST_TOKEN` / `AH_REST_BEARER`).
    pub recording_credentials:
        Option<Arc<dyn crate::server::recording_credentials::RecordingCredentialSource>>,
    /// The hosted workspace verb's state: per-file write locks and this
    /// executor's AgentHarborFS snapshot service
    /// ([`crate::server::executor_workspace`]). Shared by every clone, so the
    /// compare-and-set of a write holds across the connection's streams.
    pub workspace: Arc<crate::server::executor_workspace::ExecutorWorkspaceState>,
    /// Runs task operations' pinned programs (`ExecuteOperation`) when this
    /// executor offers them (`operations.program`); `None` refuses them as
    /// `not_implemented`, and such an executor never advertises the
    /// capability.
    pub operation_runner: Option<Arc<crate::server::operation_runner::OperationRunner>>,
}

impl std::fmt::Debug for InVmLocalServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InVmLocalServices")
            .field("default_cwd", &self.default_cwd)
            .field("server_url", &self.server_url)
            .field("vm_id", &self.vm_id)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct RecorderShutdownState {
    handle: Option<PassthroughRecorderShutdown>,
    cancel_requested: bool,
    completed: bool,
}

/// Requests recorder shutdown if the controlling `execute_agent` future is
/// dropped while the agent process is still running.
struct RecorderShutdownGuard {
    state: Arc<StdMutex<RecorderShutdownState>>,
    session_id: String,
}

impl RecorderShutdownGuard {
    fn new(session_id: String) -> Self {
        Self {
            state: Arc::new(StdMutex::new(RecorderShutdownState::default())),
            session_id,
        }
    }

    fn state(&self) -> Arc<StdMutex<RecorderShutdownState>> {
        self.state.clone()
    }

    fn disarm(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        state.completed = true;
        state.handle = None;
    }
}

impl Drop for RecorderShutdownGuard {
    fn drop(&mut self) {
        let handle = {
            let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
            if state.completed {
                None
            } else {
                state.cancel_requested = true;
                state.handle.take()
            }
        };
        if let Some(handle) = handle {
            warn!(
                component = "in-vm-local-services",
                session_id = %self.session_id,
                "SC8: execute_agent future dropped; requesting recorder shutdown"
            );
            handle.shutdown();
        }
    }
}

fn install_recorder_shutdown_handle(
    state: &Arc<StdMutex<RecorderShutdownState>>,
    handle: PassthroughRecorderShutdown,
) {
    let shutdown_now = {
        let mut state = state.lock().unwrap_or_else(|poison| poison.into_inner());
        if state.completed || state.cancel_requested {
            Some(handle)
        } else {
            state.handle = Some(handle);
            None
        }
    };
    if let Some(handle) = shutdown_now {
        handle.shutdown();
    }
}

/// SC31: bookkeeping for a session that was launched under an AgentHarborFS
/// branch. The Drop on `PreparedWorkspace` invokes the provider's
/// cleanup path (cleans up the branch's overlay storage).
pub struct InVmAgentHarborFsSession {
    /// The provider that minted the branch. Kept alongside the
    /// workspace so the AgentHarborFS session state (sockets, branch ids)
    /// isn't reaped before we tear it down.
    pub provider: Arc<dyn FsSnapshotProvider>,
    /// The materialised workspace handle. `exec_path` is the
    /// branch-rooted directory the agent ran in; `cleanup_token`
    /// identifies the branch inside the provider's session table.
    pub workspace: PreparedWorkspace,
}

impl std::fmt::Debug for InVmAgentHarborFsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InVmAgentHarborFsSession")
            .field("provider_kind", &self.provider.kind())
            .field("exec_path", &self.workspace.exec_path)
            .field("cleanup_token", &self.workspace.cleanup_token)
            .finish()
    }
}

impl InVmLocalServices {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_default_cwd(mut self, cwd: PathBuf) -> Self {
        self.default_cwd = Some(cwd);
        self
    }

    /// Share `state` (the process's hosted-workspace state) with this instance.
    pub fn with_workspace_state(
        mut self,
        state: Arc<crate::server::executor_workspace::ExecutorWorkspaceState>,
    ) -> Self {
        self.workspace = state;
        self
    }

    async fn release_session_workspace_state(&self, session_id: &str, reason: &str) {
        if let Some(session) = self.agentharborfs_sessions.write().await.remove(session_id) {
            debug!(
                component = "in-vm-local-services",
                session_id,
                cleanup_token = %session.workspace.cleanup_token,
                reason,
                "SC31: releasing AgentHarborFS branch handle for session"
            );
            drop(session);
        }
        if self.session_workdirs.write().await.remove(session_id).is_some() {
            debug!(
                component = "in-vm-local-services",
                session_id, reason, "SC9: removed session working directory registration"
            );
        }
    }

    /// SC8: pin the host REST URL the recorder should upload AHR
    /// frames to. Typically the value the in-VM enrollment daemon
    /// read from `bootstrap.json`'s `enrollment.server_url`.
    pub fn with_server_url(mut self, url: String) -> Self {
        self.server_url = Some(url);
        self
    }

    /// SC8: pin the VM identifier so the recorder can derive the
    /// legacy fallback session id (`vm-session-<vm_id>`) when the
    /// host does not send an explicit launch session id.
    /// Self-Hosted-Fleet M5: authenticate recording uploads with the
    /// enrollment's recording-upload credentials
    /// ([`Self::recording_credentials`]).
    pub fn with_recording_credentials(
        mut self,
        credentials: impl crate::server::recording_credentials::RecordingCredentialSource + 'static,
    ) -> Self {
        self.recording_credentials = Some(Arc::new(credentials));
        self
    }

    pub fn with_vm_id(mut self, vm_id: String) -> Self {
        self.vm_id = Some(vm_id);
        self
    }

    /// Run task operations' pinned programs with `runner`
    /// (`ExecuteOperation`, `CancelOperation`).
    pub fn with_operation_runner(
        mut self,
        runner: Arc<crate::server::operation_runner::OperationRunner>,
    ) -> Self {
        self.operation_runner = Some(runner);
        self
    }

    /// M13: declare where the `ExecuteAgent` requests this instance
    /// serves come from.
    ///
    /// The origin is a property of the transport, never of the request
    /// payload — a payload field naming the requester would be
    /// attacker-controlled, and identity source 2 is only trustworthy
    /// because *this machine* identifies the requester rather than
    /// taking their word for it.
    pub fn with_request_origin(mut self, origin: RequestOrigin) -> Self {
        self.request_origin = origin;
        self
    }

    /// SC21 D3: resolve the workspace cwd for branch operations. For
    /// the in-VM daemon, every branch lives inside the single workspace
    /// checkout `default_cwd` points at — we use the same dir as the
    /// session_workdirs map when one is registered, otherwise fall back
    /// to `default_cwd`. The caller is `branch_id`-aware so we can
    /// surface a useful error when the daemon was started without a
    /// `default_cwd` pin.
    async fn resolve_branch_cwd(&self, branch_id: &str) -> Result<PathBuf, PullRpcError> {
        // SC31: if `branch_id` matches a live AgentHarborFS session id, prefer
        // its branch-rooted exec_path so reads/writes/diffs land on the
        // CoW overlay rather than the bare lower layer. This makes the
        // SC21-D3 methods "branch-aware" for AgentHarborFS-backed sessions —
        // a `branch_diff(<session-id>, "main")` returns the same overlay
        // delta the agent's snapshots fuse with.
        if let Some(session) = self.agentharborfs_sessions.read().await.get(branch_id) {
            return Ok(session.workspace.exec_path.clone());
        }
        if let Some(cwd) = self.default_cwd.clone() {
            return Ok(cwd);
        }
        // Last resort: pick the first session_workdirs entry. Useful
        // when an SC9 execute_agent invocation registered a session cwd
        // but the daemon itself was never told about a default.
        let guard = self.session_workdirs.read().await;
        if let Some((_, cwd)) = guard.iter().next() {
            return Ok(cwd.clone());
        }
        Err(PullRpcError::not_found(format!(
            "in-VM branch service: no working directory registered for branch_id={branch_id}; \
             InVmLocalServices.default_cwd was not pinned and no session has run yet"
        )))
    }

    /// SC21 D3: resolve the workspace cwd for `list_branches` — uses
    /// the supplied `workspace_path` when present, otherwise the
    /// daemon's `default_cwd`.
    async fn resolve_workspace_cwd(
        &self,
        workspace_path: Option<&str>,
    ) -> Result<PathBuf, PullRpcError> {
        if let Some(p) = workspace_path {
            return Ok(PathBuf::from(p));
        }
        if let Some(cwd) = self.default_cwd.clone() {
            return Ok(cwd);
        }
        let guard = self.session_workdirs.read().await;
        if let Some((_, cwd)) = guard.iter().next() {
            return Ok(cwd.clone());
        }
        Err(PullRpcError::not_found(
            "in-VM list_branches: no workspace path provided and no default_cwd configured",
        ))
    }
}

/// The Node.js interpreter that runs the manager harness on this executor.
///
/// Looked up on Tokio's blocking pool: the lookup probes each runtime it
/// finds, and waits up to 20 s for one that hangs, which must not hold the
/// executor's async worker.
async fn manager_harness_node(
    interpreter: &ah_domain_types::NodejsInterpreter,
) -> Result<ah_core::nodejs_interpreter::NodejsCommand, PullRpcError> {
    ah_core::nodejs_interpreter::find_nodejs_interpreter_async(interpreter)
        .await
        .map_err(|err| {
            PullRpcError::internal(format!(
                "execute_agent: the manager-harness agent needs a Node.js interpreter on this \
                 executor: {err}"
            ))
        })
}

/// The command that runs the manager harness for a hosted
/// `taskExecutor.engine: "manager-harness"` task placed on this executor.
///
/// Everything the harness needs to reach the hosted API arrives with the
/// command, after placement: the task-scoped SDK token and the API base URL
/// (`AH_SDK_TOKEN`, `AH_SDK_BASE_URL`, exported to the harness through the
/// scoped credential environment), the task id, and the session its
/// sub-sessions fan out to (`AH_PARENT_SESSION_ID`). The harness's own LLM
/// endpoint is this host's (`AH_MANAGER_HARNESS_LLM_ENDPOINT` in the
/// executor's environment): a hosted task request carries no provider
/// credentials. The script is this host's install
/// ([`ah_core::task_executor::resolve_manager_harness_script`]); a missing one
/// is refused before anything is spawned, naming what to install.
fn manager_harness_launch(
    nodejs: &ah_core::nodejs_interpreter::NodejsCommand,
    script: &Path,
    prompt: Option<&str>,
    cwd: Option<&Path>,
    credential_env: &[AgentCredentialEnv],
    llm_endpoint: Option<&str>,
) -> Result<ah_core::task_executor::ManagerHarnessInvocation, PullRpcError> {
    let named = |name: &str| {
        credential_env
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.value.as_str())
            .filter(|value| !value.trim().is_empty())
    };
    let api_url = named("AH_SDK_BASE_URL").ok_or_else(|| {
        PullRpcError::bad_request(
            "execute_agent: the manager-harness agent needs AH_SDK_BASE_URL (the hosted API \
             the harness calls) in its credential environment",
        )
    })?;
    if named("AH_SDK_TOKEN").is_none() {
        return Err(PullRpcError::bad_request(
            "execute_agent: the manager-harness agent needs its task-scoped AH_SDK_TOKEN",
        ));
    }
    let task = prompt.filter(|task| !task.trim().is_empty()).ok_or_else(|| {
        PullRpcError::bad_request("execute_agent: the manager-harness agent needs the task prompt")
    })?;
    if !script.is_file() {
        return Err(PullRpcError::internal(format!(
            "execute_agent: the manager harness is not installed on this executor (no script at \
             '{}'); build packages/workspace-manager-harness and set AH_MANAGER_HARNESS_SCRIPT",
            script.display()
        )));
    }
    Ok(ah_core::task_executor::manager_harness_invocation(
        nodejs,
        script,
        task,
        cwd.unwrap_or_else(|| Path::new(".")),
        api_url,
        llm_endpoint,
        named("AH_PARENT_SESSION_ID"),
    ))
}

mod session_spawn;

/// Resolve the on-PATH binary for `agent_kind` ("codex", "claude", …).
///
/// We use the raw kind string as the executable name; the SC5 VM image
/// already installs each agent under `/usr/local/bin/<kind>` and
/// PATH-prepends that directory. Falling through to the bare name lets
/// operators drop a wrapper script onto PATH without rebuilding the
/// image.
///
/// On the macOS LaunchDaemon path, the daemon inherits the system
/// default `PATH=/usr/bin:/bin:/usr/sbin:/sbin` from launchd —
/// `/usr/local/bin` is NOT included. We therefore probe the canonical
/// `/usr/local/bin/<kind>` path explicitly before falling back to a
/// bare name (which would rely on `Command::new` doing a `PATH` lookup
/// the daemon can't satisfy by default).
fn resolve_agent_binary(agent_kind: &str) -> String {
    // Defensive: strip any path components that may have slipped into
    // the request — we only execute the basename (or the canonical
    // installation path) to avoid spawning a path-traversed binary.
    let basename = std::path::Path::new(agent_kind)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| agent_kind.to_string());

    // Try the canonical install path first (works for the SC5 image
    // layout where every agent lives under /usr/local/bin/<kind>).
    // When the path resolves we return it; otherwise fall through to
    // the bare name so an operator who PATH-prepends a wrapper script
    // still wins.
    let canonical = format!("/usr/local/bin/{}", basename);
    if std::path::Path::new(&canonical).exists() {
        return canonical;
    }
    basename
}

fn captured_output_tail(buffer: &Arc<StdMutex<Vec<u8>>>, max_bytes: usize) -> String {
    let guard = buffer.lock().unwrap_or_else(|poison| poison.into_inner());
    let start = guard.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&guard[start..]).into_owned()
}

fn agent_failure_stderr(
    binary: &str,
    exit_code: i32,
    output_buffer: &Arc<StdMutex<Vec<u8>>>,
) -> String {
    let tail = captured_output_tail(output_buffer, AGENT_FAILURE_OUTPUT_TAIL_BYTES);
    let tail = tail.trim();
    if tail.is_empty() {
        return format!("agent '{binary}' exited with status {exit_code}; no PTY output captured");
    }
    format!("agent '{binary}' exited with status {exit_code}; PTY output tail:\n{tail}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentArgPlan {
    args: Vec<String>,
    stdin_prompt: Option<String>,
    prompt_dir: Option<&'static str>,
}

fn is_agent_binary(binary: &str, agent_name: &str) -> bool {
    binary == agent_name || binary.ends_with(&format!("/{agent_name}"))
}

fn apply_agent_launch_env_overrides(
    env_vars: &mut Vec<(String, String)>,
    binary: &str,
    non_interactive: bool,
) {
    if is_agent_binary(binary, "gemini") && non_interactive {
        upsert_launch_env(env_vars, "GEMINI_CLI_TRUST_WORKSPACE", "true".to_string());
    }
}

fn acp_agent_cmd_for_request(
    request: &ExecuteAgentRequest<'_>,
) -> Result<Option<String>, PullRpcError> {
    let Some(cmd) = request.acp_agent_cmd.map(str::trim).filter(|cmd| !cmd.is_empty()) else {
        return Ok(None);
    };

    if !request.agent.eq_ignore_ascii_case("acp") {
        return Err(PullRpcError::bad_request(format!(
            "acp_agent_cmd is only valid for agent='acp', got agent='{}'",
            request.agent
        )));
    }
    AcpLaunchCommand::from_command_string(cmd).map_err(|err| {
        PullRpcError::bad_request(format!("invalid acp_agent_cmd for in-VM ACP launch: {err}"))
    })?;
    Ok(Some(cmd.to_string()))
}

fn build_acp_client_arg_plan(
    acp_agent_cmd: &str,
    prompt: Option<&str>,
    model: Option<&str>,
    non_interactive: bool,
    fs_snapshots: Option<&str>,
    session_home: &Path,
) -> Result<Vec<String>, PullRpcError> {
    AcpLaunchCommand::from_command_string(acp_agent_cmd).map_err(|err| {
        PullRpcError::bad_request(format!("invalid acp_agent_cmd for in-VM ACP launch: {err}"))
    })?;

    let mut args = vec![
        "tui".to_string(),
        "acp-client".to_string(),
        "--acp-agent-cmd".to_string(),
        acp_agent_cmd.to_string(),
        "--session-home".to_string(),
        session_home.display().to_string(),
    ];
    if let Some(prompt) = prompt {
        // One `--prompt=<text>` argument: the prompt is passed on as text.
        args.push(format!("--prompt={prompt}"));
    }
    if let Some(model) = model {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    if non_interactive {
        args.push("--non-interactive".to_string());
        args.push("--output-format".to_string());
        args.push("basic-text".to_string());
    }
    if let Some(fs_snapshots) = fs_snapshots {
        args.push("--fs-snapshots".to_string());
        args.push(fs_snapshots.to_string());
    }
    Ok(args)
}

/// Build the argv (excluding the binary itself) for a given agent.
///
/// Prompt-mode agents must not receive long prompts as argv: process
/// observers can read argv and some CLIs (notably Claude `--print` and
/// Codex `exec -`) require stdin EOF before they begin work. The in-VM
/// executor therefore stores the prompt in an agent-owned temp file and
/// wraps the real command with shell stdin redirection.
///
/// OpenCode's top-level positional is the TUI's project directory
/// (`opencode [project]`), never a prompt, so it gets its own arm. It picks
/// the subcommand as the host-side launcher does (`ah_agents::opencode`,
/// `prepare_launch`), but delivers a non-interactive prompt on stdin, not as
/// `run -- <prompt>`:
///
/// - Non-interactive: `opencode run [--model M]` with the prompt on stdin.
///   `--model` is an option of `run`, so it follows the subcommand. When its
///   stdin is not a terminal, `run` reads it to the end and, with no message
///   argument, takes it verbatim as the message (the bundled `run` handler of
///   OpenCode 1.18.31, the release the AWS session image pins:
///   `process.stdin.isTTY ? void 0 : await Bun.stdin.text()`). A prompt that
///   starts with `-` therefore never reaches the option parser, and argv
///   arguments, which `run` re-quotes when they contain a space, are avoided.
/// - Interactive: the TUI with `--prompt=<prompt>`; the `=` form keeps a
///   prompt that starts with `-` from being parsed as an option.
fn build_agent_arg_plan(
    binary: &str,
    model: Option<&str>,
    prompt: Option<&str>,
    non_interactive: bool,
) -> AgentArgPlan {
    let mut args: Vec<String> = Vec::new();
    let is_codex = is_agent_binary(binary, "codex");
    let is_claude = is_agent_binary(binary, "claude");
    let is_gemini = is_agent_binary(binary, "gemini");
    let is_opencode = is_agent_binary(binary, "opencode");
    if is_codex {
        args.push("exec".to_string());
        args.push("--dangerously-bypass-approvals-and-sandbox".to_string());
        // The enrollment daemon builds a curated runtime env for VM/container
        // sessions; Codex tool subprocesses must inherit it to see project tools.
        args.push("-c".to_string());
        args.push("shell_environment_policy.inherit=all".to_string());
    }
    if is_claude && non_interactive {
        args.push("--print".to_string());
        args.push("--permission-mode".to_string());
        args.push("bypassPermissions".to_string());
    }
    if is_opencode && non_interactive {
        args.push("run".to_string());
    }
    if let Some(model) = model {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    let mut stdin_prompt = None;
    let mut prompt_dir = None;
    if let Some(prompt) = prompt {
        if is_codex {
            args.push("-".to_string());
            stdin_prompt = Some(prompt.to_string());
            prompt_dir = Some(".codex/agent-harbor-prompts");
        } else if is_claude && non_interactive {
            stdin_prompt = Some(prompt.to_string());
            prompt_dir = Some(".claude/agent-harbor-prompts");
        } else if is_gemini && non_interactive {
            stdin_prompt = Some(prompt.to_string());
            prompt_dir = Some(".gemini/agent-harbor-prompts");
        } else if is_opencode && non_interactive {
            stdin_prompt = Some(prompt.to_string());
            // OpenCode's own state directory (`$XDG_STATE_HOME/opencode`),
            // which, unlike `~/.opencode` and `~/.config/opencode`, it does
            // not scan for configuration, agents, commands or plugins.
            prompt_dir = Some(".local/state/opencode/agent-harbor-prompts");
        } else if is_opencode {
            args.push(format!("--prompt={prompt}"));
        } else {
            if prompt.starts_with('-') {
                args.push("--".to_string());
            }
            args.push(prompt.to_string());
        }
    }
    AgentArgPlan {
        args,
        stdin_prompt,
        prompt_dir,
    }
}

/// The capability this executor advertises in its `Hello` because
/// [`InVmLocalServices::execute_agent`] delivers an `ExecuteAgent`'s
/// `prompt_snapshot` (`sessions.prompt_snapshot`, Executor-Enrollment.md
/// §6.8): the hub places a session whose prompt it assembles only on an
/// executor that advertises it, `Available`. The enrollment daemon adds it
/// before the manifest merge, so a manifest override can force-disable it.
pub fn prompt_snapshot_feature() -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
    };
    FeatureDescriptor {
        name: canonical::SESSIONS_PROMPT_SNAPSHOT.clone(),
        version: ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE_VERSION.to_string(),
        attributes: std::collections::BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// What an agent receives of the session's server-assembled prompt
/// (Enabled-Practices EP2, `specs/Enabled-Practices.md` § "Prompt
/// assembly"): the system text for the agent's own system-prompt channel,
/// and its first user turn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DeliveredPrompt {
    /// The system text and whether it is appended (`--append-system-prompt`)
    /// rather than replacing the agent's own (`--system-prompt`); `None` when
    /// the agent has no such channel, or there is no snapshot.
    system_prompt: Option<(String, bool)>,
    /// The first user turn: the task prompt, preceded by the system text when
    /// the agent has no channel for it and by the task fragments.
    prompt: Option<String>,
}

/// Deliver `snapshot` (the JSON document `ExecuteAgent.prompt_snapshot`
/// carries) to `agent` with the task `prompt`, exactly as a local launcher's
/// `--prompt-snapshot` does (`ah_cli::agent::start`'s `build_agent_config`):
/// the system text on the channel the agent has, else in front of the first
/// user turn, and the task fragments in front of the first user turn. With no
/// snapshot the prompt is delivered as given.
///
/// # Errors
///
/// [`PullRpcError::prompt_snapshot_refused`] when the snapshot does not
/// verify (malformed, an unknown format or delivery, a system text that does
/// not match its hash), when the agent cannot be identified (so no one can
/// tell which channel carries the text), and when the snapshot has text for a
/// first user turn the run does not have: an agent started without its
/// instructions is what assembly exists to prevent.
fn deliver_prompt_snapshot(
    snapshot: Option<&str>,
    agent: Option<AgentSoftware>,
    prompt: Option<&str>,
) -> Result<DeliveredPrompt, PullRpcError> {
    let Some(snapshot) = snapshot else {
        return Ok(DeliveredPrompt {
            system_prompt: None,
            prompt: prompt.map(str::to_string),
        });
    };
    let refused = |detail: String| {
        PullRpcError::prompt_snapshot_refused(format!(
            "execute_agent: the session's assembled prompt cannot be delivered: {detail}"
        ))
    };
    let snapshot = ah_prompt_assembly::PromptSnapshot::from_json(snapshot)
        .map_err(|err| refused(format!("{err:#}")))?;
    let agent = agent.ok_or_else(|| {
        refused("the agent is not one whose system-prompt channel is known".to_string())
    })?;
    let system_prompt =
        snapshot.system_prompt_for(agent).map_err(|err| refused(format!("{err:#}")))?;
    let prompt = match prompt {
        Some(prompt) => Some(
            snapshot
                .compose_first_turn_for(agent, prompt)
                .map_err(|err| refused(format!("{err:#}")))?,
        ),
        None => {
            if snapshot
                .first_turn_preamble_for(agent)
                .map_err(|err| refused(format!("{err:#}")))?
                .is_some()
            {
                return Err(refused(
                    "the run has no first user turn to carry the session's instructions"
                        .to_string(),
                ));
            }
            None
        }
    };
    Ok(DeliveredPrompt {
        system_prompt,
        prompt,
    })
}

/// `plan` with the session's system text on the agent's own channel, in front
/// of every other argument (the flags of `AgentSoftware::
/// supports_{append,replace}_system_prompt`, as the Claude Code adapter passes
/// them: `crates/ah-agents/src/claude.rs`).
fn with_system_prompt(
    mut plan: AgentArgPlan,
    system_prompt: Option<&(String, bool)>,
) -> AgentArgPlan {
    if let Some((text, append)) = system_prompt {
        let flag = if *append {
            "--append-system-prompt"
        } else {
            "--system-prompt"
        };
        plan.args.splice(0..0, [flag.to_string(), text.clone()]);
    }
    plan
}

fn wrap_agent_command_with_prompt_stdin(
    binary: String,
    args: Vec<String>,
    prompt_file: &Path,
) -> (String, Vec<String>) {
    // The shared Unix stdin-prompt script: it also marks the agent it runs
    // with its own pid, so the agent — not this `sh -c` — is what a live
    // Anti-Halting Monitor takes the agent's commands to be started by.
    let mut wrapped = vec![
        "-c".to_string(),
        ah_agents::prompt_stdin::PROMPT_STDIN_WRAPPER_SCRIPT.to_string(),
        "ah-agent-stdin-prompt".to_string(),
        prompt_file.display().to_string(),
        binary,
    ];
    wrapped.extend(args);
    ("/bin/sh".to_string(), wrapped)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentNixDevelopMode {
    Auto,
    Always,
    Never,
}

fn parse_agent_nix_develop_mode(value: Option<String>) -> AgentNixDevelopMode {
    let Some(value) = value else {
        return AgentNixDevelopMode::Auto;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => AgentNixDevelopMode::Auto,
        "1" | "true" | "yes" | "on" | "always" | "require" | "required" => {
            AgentNixDevelopMode::Always
        }
        "0" | "false" | "no" | "off" | "never" | "disable" | "disabled" => {
            AgentNixDevelopMode::Never
        }
        _ => AgentNixDevelopMode::Auto,
    }
}

fn resolve_agent_nix_binary() -> Option<String> {
    if let Ok(path) = which::which("nix") {
        return Some(path.display().to_string());
    }
    [
        "/bin/nix",
        "/run/current-system/sw/bin/nix",
        "/nix/var/nix/profiles/default/bin/nix",
        "/usr/bin/nix",
    ]
    .into_iter()
    .find(|path| Path::new(path).exists())
    .map(str::to_string)
}

fn resolve_agent_devshell_exec() -> Option<String> {
    if let Ok(path) = which::which("ah-agent-devshell-exec") {
        return Some(path.display().to_string());
    }
    let mut candidates = vec!["/usr/local/bin/ah-agent-devshell-exec".to_string()];
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(format!("{home}/.local/bin/ah-agent-devshell-exec"));
    }
    candidates.into_iter().find(|path| Path::new(path).is_file())
}

fn agent_nix_develop_ref<F>(cwd: &Path, env_lookup: &F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let shell = env_lookup("AH_AGENT_NIX_DEVSHELL")
        .or_else(|| env_lookup("AH_NIX_DEVSHELL"))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != "default");
    let mut reference = format!("path:{}", cwd.display());
    if let Some(shell) = shell {
        reference.push('#');
        reference.push_str(&shell);
    }
    reference
}

fn maybe_wrap_agent_command_in_nix_develop<F>(
    cwd: Option<&Path>,
    program: String,
    args: Vec<String>,
    env_lookup: F,
    nix_binary: Option<String>,
    devshell_exec: Option<String>,
) -> (String, Vec<String>)
where
    F: Fn(&str) -> Option<String>,
{
    let mode = parse_agent_nix_develop_mode(env_lookup("AH_AGENT_NIX_DEVELOP"));
    if mode == AgentNixDevelopMode::Never {
        return (program, args);
    }
    let Some(cwd) = cwd else {
        return (program, args);
    };
    if mode == AgentNixDevelopMode::Auto && !cwd.join("flake.nix").is_file() {
        return (program, args);
    }
    if let Some(devshell_exec) = devshell_exec {
        let mut wrapped = vec![program];
        wrapped.extend(args);
        return (devshell_exec, wrapped);
    }
    let Some(nix_binary) = nix_binary else {
        return (program, args);
    };

    let mut wrapped = vec![
        "develop".to_string(),
        agent_nix_develop_ref(cwd, &env_lookup),
        "--accept-flake-config".to_string(),
        "--command".to_string(),
        program,
    ];
    wrapped.extend(args);
    (nix_binary, wrapped)
}

async fn write_agent_prompt_file(
    home: &Path,
    relative_dir: &str,
    prompt: &str,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Result<PathBuf, PullRpcError> {
    let relative_path =
        PathBuf::from(relative_dir).join(format!("{}.prompt", uuid::Uuid::new_v4()));
    if let Some(target) = drop_target {
        write_credential_file_via_drop_privs(target, home, &relative_path, prompt).await?;
    } else {
        write_credential_file_direct(home, &relative_path, prompt).await?;
    }
    Ok(home.join(relative_path))
}

/// `DirectDrop` and `SudoDrop` are only constructed by
/// `agent_privilege_wrapper_for`, which is only reached from
/// `session_run_as`'s Unix arm. On Windows the enum is still
/// referenced through function signatures and pattern matches (which need
/// the variant names to remain in scope), but no code path ever produces a
/// value. Suppress "variants never constructed" on Windows rather than
/// gating the variants themselves — gating would break the match arms.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
enum AgentPrivilegeWrapper {
    DirectDrop { user: String, home: PathBuf },
    SudoDrop { user: String, home: PathBuf },
}

#[cfg(windows)]
const INTERNAL_HELPER_LOG_FILE: &str = "NUL";
#[cfg(not(windows))]
const INTERNAL_HELPER_LOG_FILE: &str = "/dev/null";

/// The privilege-drop wrapper a Unix daemon of kind `daemon` switches to
/// `account` through: `ah server drop-privs-exec` run directly by root, or
/// through the `sudo` bridge by the `ah-enroll` service account. A user's own
/// daemon cannot switch at all (`None`).
///
/// `home` is set as `HOME` in the spawned environment so the agent (codex,
/// claude, …) creates its per-user state under the right directory.
///
/// Platform-independent so it is compiled and tested on every host; only Unix
/// produces a wrapper from it.
#[cfg_attr(not(unix), allow(dead_code))]
fn agent_privilege_wrapper_for(
    daemon: session_identity::UnixDaemonAccount,
    account: &session_identity::UnixAccount,
) -> Option<AgentPrivilegeWrapper> {
    let user = account.name.clone();
    let home = account.home.clone();
    match daemon {
        session_identity::UnixDaemonAccount::Superuser => {
            Some(AgentPrivilegeWrapper::DirectDrop { user, home })
        }
        session_identity::UnixDaemonAccount::ServiceAccount => {
            Some(AgentPrivilegeWrapper::SudoDrop { user, home })
        }
        session_identity::UnixDaemonAccount::User => None,
    }
}

/// The identity this executor runs a session in `workspace` as
/// ([`session_run_as`]).
struct SessionRunAs {
    /// What the recorder is told about the identity (Windows applies it with
    /// `ah server run-as-user`; on Unix it is the record of the switch).
    spawn_identity: ah_core::session_identity::SpawnIdentity,
    /// Unix: the wrapper that switches to it. `None`: the session runs as
    /// this process's own user (a user's own daemon, or off Unix).
    drop_target: Option<AgentPrivilegeWrapper>,
}

/// Decide the identity this executor runs a session in `workspace` as
/// (`specs/Executor-Enrollment.md` §2.3.3), for the agent and for everything
/// that must run with exactly the agent's privilege (its hosted workspace
/// operations, the `git` inspections and session-file reads in its workspace,
/// its credential files).
///
/// `agent-session-user` at the workspace's configuration scope, then:
///
/// - Unix ([`session_identity::decide_unix_session_account`]): the built-in
///   `agent` account, else the lower sources (the requesting user for a local
///   request, the workspace owner for a remote one) for a daemon running as
///   root or `ah-enroll`; a user's own daemon runs sessions as that user.
/// - Windows ([`session_identity::resolve_for_agent_spawn`]): the lower
///   sources for a service-hosted daemon; any other process runs sessions as
///   its own user.
///
/// Whichever source names it, an account that does not exist, is privileged,
/// or is equivalent to the daemon (its own account, or one that can read one
/// of `secrets`) is refused, and so is an identity that cannot be resolved:
/// nothing runs as the daemon in its place.
fn session_run_as(
    workspace: Option<&Path>,
    origin: &RequestOrigin,
    secrets: &[session_identity::DaemonSecret],
) -> Result<SessionRunAs, ah_core::session_identity::SessionIdentityError> {
    let configured = session_identity::configured_agent_session_user(workspace);
    #[cfg(unix)]
    {
        session_run_as_on_unix(
            session_identity::unix_daemon_account(),
            configured.as_deref(),
            workspace,
            origin,
            secrets,
        )
    }
    #[cfg(not(unix))]
    {
        let spawn_identity = session_identity::resolve_for_agent_spawn(
            &session_identity::IdentityResolutionInput {
                configured: configured.as_deref(),
                origin,
                workspace,
            },
            secrets,
        )?;
        Ok(SessionRunAs {
            spawn_identity,
            drop_target: None,
        })
    }
}

#[cfg(unix)]
fn session_run_as_on_unix(
    daemon: session_identity::UnixDaemonAccount,
    configured: Option<&str>,
    workspace: Option<&Path>,
    origin: &RequestOrigin,
    secrets: &[session_identity::DaemonSecret],
) -> Result<SessionRunAs, ah_core::session_identity::SessionIdentityError> {
    use ah_core::session_identity::{ResolvedSessionIdentity, SpawnIdentity};
    let decision = session_identity::decide_unix_session_account(
        daemon,
        configured,
        session_identity::unix_account_named,
        || {
            session_identity::resolve_session_identity(
                &session_identity::IdentityResolutionInput {
                    configured: None,
                    origin,
                    workspace,
                },
                session_identity::workspace_owner,
                session_identity::active_console_session_user,
            )
        },
        |user, source| session_identity::refuse_daemon_equivalent_account(user, source, secrets),
    )
    .inspect_err(|err| {
        warn!(
            component = "in-vm-local-services",
            origin = origin.tag(),
            workspace = ?workspace,
            daemon = ?daemon,
            error = %err,
            "failing closed: no session identity other than the daemon's own resolves, so \
             nothing runs in this workspace"
        );
    })?;
    match decision {
        session_identity::UnixSessionAccount::DaemonUser => Ok(SessionRunAs {
            spawn_identity: SpawnIdentity::InheritCallerToken,
            drop_target: None,
        }),
        session_identity::UnixSessionAccount::Switch {
            account,
            source,
            built_in,
        } => {
            if let Some(workspace) = workspace {
                session_identity::verify_workspace_readable(&account.name, workspace)?;
            }
            let drop_target = agent_privilege_wrapper_for(daemon, &account);
            debug!(
                component = "in-vm-local-services",
                user = %account.name,
                source = %source.tag(),
                built_in,
                inferred = source.is_inference(),
                "session identity resolved"
            );
            Ok(SessionRunAs {
                spawn_identity: SpawnIdentity::RunAs(ResolvedSessionIdentity::new(
                    account.name,
                    source,
                    Some(account.home),
                )),
                drop_target,
            })
        }
    }
}

/// The account this executor runs its agent sessions as when no request
/// decides it, and how to run a command as it: the subject of the
/// session-root probe (`crate::server::session_root_probe`,
/// `specs/Executor-Enrollment.md` §3.1.1).
///
/// Decided exactly as [`session_run_as`] decides it with no workspace (so a
/// workspace-scoped `agent-session-user` is not seen), but without its
/// fail-closed warning: a host whose session account depends on the request
/// is reported as such, not logged as a refused session.
pub(crate) struct SessionAccountForReport {
    account: String,
    superuser: bool,
    /// Unix: how to run a command as the account. `None`: the daemon's own
    /// user is the account.
    #[cfg_attr(not(unix), allow(dead_code))]
    wrapper: Option<AgentPrivilegeWrapper>,
}

impl SessionAccountForReport {
    /// The account's name.
    pub(crate) fn account(&self) -> &str {
        &self.account
    }

    /// Whether the account is the superuser (uid 0) under any name.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn is_superuser(&self) -> bool {
        self.superuser
    }

    /// The `sudo` binary, when this host has one.
    #[cfg(unix)]
    pub(crate) fn sudo_binary(&self) -> Option<String> {
        select_sudo_binary(SUDO_BINARY_CANDIDATES).map(|path| path.display().to_string())
    }

    /// The command that lists the account's `sudo` rules without prompting:
    /// `sudo -n -l` as the account itself (directly when it is the daemon's
    /// own user, through the privilege-drop wrapper from the `ah-enroll`
    /// service account), or `sudo -n -l -U <account>` from a root daemon,
    /// which may list any account's rules.
    #[cfg(unix)]
    pub(crate) fn sudo_listing_argv(&self, sudo: &str) -> (String, Vec<String>) {
        let own = vec![sudo.to_string(), "-n".to_string(), "-l".to_string()];
        match &self.wrapper {
            Some(AgentPrivilegeWrapper::DirectDrop { user, .. }) => (
                sudo.to_string(),
                vec![
                    "-n".to_string(),
                    "-l".to_string(),
                    "-U".to_string(),
                    user.clone(),
                ],
            ),
            Some(_) | None => self.as_account(own),
        }
    }

    /// `argv` run as the account.
    #[cfg(unix)]
    pub(crate) fn as_account(&self, mut argv: Vec<String>) -> (String, Vec<String>) {
        match &self.wrapper {
            Some(target) => drop_privs_command_for(target, argv),
            None => {
                let program = argv.remove(0);
                (program, argv)
            }
        }
    }
}

/// Resolve [`SessionAccountForReport`]; the error explains why no account
/// resolves without a request.
pub(crate) fn session_account_for_report() -> Result<SessionAccountForReport, String> {
    let configured = session_identity::configured_agent_session_user(None);
    #[cfg(unix)]
    {
        let daemon = session_identity::unix_daemon_account();
        let decision = session_identity::decide_unix_session_account(
            daemon,
            configured.as_deref(),
            session_identity::unix_account_named,
            || {
                Err(
                    ah_core::session_identity::SessionIdentityError::Unresolvable {
                        reason: "it is the requesting user or the workspace owner".to_string(),
                    },
                )
            },
            |_, _| Ok(()),
        )
        .map_err(|err| err.to_string())?;
        match decision {
            session_identity::UnixSessionAccount::DaemonUser => {
                let uid = nix::unistd::geteuid();
                let name = nix::unistd::User::from_uid(uid)
                    .ok()
                    .flatten()
                    .map(|user| user.name)
                    .unwrap_or_else(|| uid.to_string());
                Ok(SessionAccountForReport {
                    account: name,
                    superuser: uid.is_root(),
                    wrapper: None,
                })
            }
            session_identity::UnixSessionAccount::Switch { account, .. } => {
                Ok(SessionAccountForReport {
                    superuser: account.is_superuser,
                    wrapper: agent_privilege_wrapper_for(daemon, &account),
                    account: account.name,
                })
            }
        }
    }
    #[cfg(not(unix))]
    {
        let configured = configured.map(|name| name.trim().to_string()).filter(|n| !n.is_empty());
        let account = match configured {
            Some(name) => name,
            None if !session_identity::daemon_service_account().is_service() => {
                current_windows_account()
                    .ok_or_else(|| "this process's account name is unknown".to_string())?
            }
            None => {
                return Err(
                    "this daemon is a machine service and `agent-session-user` is not set, so \
                     it is the requesting user or the workspace owner"
                        .to_string(),
                );
            }
        };
        Ok(SessionAccountForReport {
            account,
            superuser: false,
            wrapper: None,
        })
    }
}

/// This process's account, as `DOMAIN\name` when it is not a local account.
#[cfg(not(unix))]
fn current_windows_account() -> Option<String> {
    let name = std::env::var("USERNAME").ok().filter(|n| !n.is_empty())?;
    let domain = std::env::var("USERDOMAIN").ok().filter(|d| !d.is_empty());
    let computer = std::env::var("COMPUTERNAME").ok();
    // A local account's domain is the computer name, which Windows compares
    // case-insensitively.
    let local = |domain: &str| {
        computer
            .as_deref()
            .is_some_and(|computer| computer.eq_ignore_ascii_case(domain))
    };
    Some(match domain {
        Some(domain) if !local(&domain) => format!("{domain}\\{name}"),
        _ => name,
    })
}

/// The drop-privs target for the ancillary Unix helpers (`git`, session-file
/// reads) that must run as the same account the agent does in `cwd`
/// ([`session_run_as`]). A refusal is an error: they never run as the daemon
/// in the session account's place.
fn unix_drop_target_for(cwd: Option<&Path>) -> Result<Option<AgentPrivilegeWrapper>, String> {
    // Off Unix there is no drop-privs wrapper, so reading the configuration
    // there would be a file-system round trip per `git` invocation for an
    // answer that cannot change.
    if !cfg!(unix) {
        let _ = cwd;
        return Ok(None);
    }
    session_run_as(cwd, &RequestOrigin::default(), &[])
        .map(|run_as| run_as.drop_target)
        .map_err(|err| err.to_string())
}

/// The `ah` program an internal helper (`ah server workspace-op`, …) runs as.
pub(crate) fn internal_helper_program() -> PathBuf {
    locate_ah_binary()
}

/// The `--log-file` an internal helper is started with: the null device, so
/// a helper run as the session identity writes no log of its own.
pub(crate) fn internal_helper_log_file() -> &'static str {
    INTERNAL_HELPER_LOG_FILE
}

/// The home of the identity agent sessions run as on this executor, when it is
/// known before any session is resolved
/// ([`crate::server::executor_workspace::production_policy`]'s default served
/// directory), and whether sessions run as an identity other than the
/// daemon's.
///
/// - Unix, when the daemon switches to another account ([`session_run_as`]:
///   the host's `agent-session-user`, else the built-in `agent`): that
///   account's own home (`/home/agent`), never the directory holding every
///   user's home: on a multi-user executor that would let one session's
///   operations reach another user's home.
/// - A service daemon whose sessions' identities are resolved per session
///   (Unix root or `ah-enroll` with neither, a Windows service): no home is
///   known ahead of them (`None`); such an executor serves the directories its
///   configuration names (`enrollment.workspace-roots`).
/// - A user's own daemon: sessions run as its user, so that user's home.
pub(crate) fn default_session_identity_home() -> (Option<PathBuf>, bool) {
    #[cfg(unix)]
    {
        match session_run_as(None, &RequestOrigin::default(), &[]) {
            Ok(SessionRunAs {
                drop_target: Some(target),
                ..
            }) => {
                let home = match target {
                    AgentPrivilegeWrapper::DirectDrop { home, .. }
                    | AgentPrivilegeWrapper::SudoDrop { home, .. } => home,
                };
                (Some(home), true)
            }
            Ok(SessionRunAs {
                drop_target: None, ..
            }) => (dirs::home_dir(), false),
            Err(_) => (None, true),
        }
    }
    #[cfg(not(unix))]
    {
        if ah_core::session_identity::service_account_kind().is_service() {
            return (None, true);
        }
        (dirs::home_dir(), false)
    }
}

/// Wrap `child_command` so it runs as the identity this executor runs an
/// agent session in `workspace` as, decided exactly as `execute_agent`
/// decides it ([`session_run_as`]).
///
/// - Unix: through `ah server drop-privs-exec` (directly, or through the
///   `sudo` bridge for the `ah-enroll` service user).
/// - Windows: through `ah server run-as-user` when the identity resolves to a
///   user other than the daemon's own token (a service-hosted daemon).
///
/// `Ok(None)`: the daemon is a user's own and runs its sessions as that user,
/// so the command runs in-process with exactly the agent's privilege. Every
/// refusal of [`session_run_as`] is `session_identity_refused`: nothing runs
/// as the daemon in the session account's place.
pub(crate) fn as_session_identity(
    workspace: &Path,
    origin: &RequestOrigin,
    secrets: &[session_identity::DaemonSecret],
    child_command: Vec<String>,
) -> Result<Option<(String, Vec<String>)>, PullRpcError> {
    let run_as = session_run_as(Some(workspace), origin, secrets).map_err(|err| {
        PullRpcError::session_identity_refused(format!(
            "no workspace operation runs in '{}': {err}",
            workspace.display()
        ))
    })?;
    if let Some(target) = run_as.drop_target {
        return Ok(Some(drop_privs_command_for(&target, child_command)));
    }
    #[cfg(windows)]
    if let Some(identity) = run_as.spawn_identity.resolved() {
        let mut wrapped = crate::server::run_as_user::run_as_user_command_args(
            &locate_ah_binary(),
            identity.user(),
            identity.source().tag(),
            Some(workspace),
            Some(workspace),
        );
        wrapped.extend(child_command);
        let program = wrapped.remove(0);
        return Ok(Some((program, wrapped)));
    }
    #[cfg(not(windows))]
    let _ = run_as.spawn_identity;
    Ok(None)
}

fn agent_home_for_credentials(drop_target: Option<&AgentPrivilegeWrapper>) -> PathBuf {
    if let Some(target) = drop_target {
        return match target {
            AgentPrivilegeWrapper::DirectDrop { home, .. }
            | AgentPrivilegeWrapper::SudoDrop { home, .. } => home.clone(),
        };
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/agent"))
}

const AGENT_RUNTIME_PATH: &str = "/usr/local/bin:/home/agent/.nix-profile/bin:/home/agent/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin";

/// A test's own fixed agent `PATH` in place of [`AGENT_RUNTIME_PATH`], so
/// that no test depends on, or looks into, this host's agent folders.
#[cfg(test)]
static AGENT_RUNTIME_PATH_FOR_TESTS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn agent_runtime_path_env(existing: Option<&str>) -> String {
    #[cfg(test)]
    let fixed = AGENT_RUNTIME_PATH_FOR_TESTS.lock().ok().and_then(|fixed| fixed.clone());
    #[cfg(not(test))]
    let fixed: Option<String> = None;
    let mut parts: Vec<&str> = fixed.as_deref().unwrap_or(AGENT_RUNTIME_PATH).split(':').collect();
    if let Some(existing) = existing {
        for entry in existing.split(':').filter(|entry| !entry.is_empty()) {
            if !parts.contains(&entry) {
                parts.push(entry);
            }
        }
    }
    parts.join(":")
}

fn validate_credential_relative_path(path: &str) -> Result<PathBuf, PullRpcError> {
    let raw = Path::new(path);
    if raw.as_os_str().is_empty() || raw.is_absolute() {
        return Err(PullRpcError::bad_request(
            "credential file path must be a non-empty relative path",
        ));
    }

    let mut normalized = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PullRpcError::bad_request(format!(
                    "credential file path '{}' must stay inside the agent HOME",
                    path
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(PullRpcError::bad_request(
            "credential file path must contain at least one normal component",
        ));
    }
    Ok(normalized)
}

async fn write_credential_file_direct(
    home: &Path,
    relative_path: &Path,
    contents: &str,
) -> Result<(), PullRpcError> {
    let target = home.join(relative_path);
    let parent = target.parent().ok_or_else(|| {
        PullRpcError::bad_request(format!(
            "credential file path '{}' has no parent directory",
            relative_path.display()
        ))
    })?;
    tokio::fs::create_dir_all(parent).await.map_err(|err| {
        PullRpcError::internal(format!(
            "create credential parent '{}': {err}",
            parent.display()
        ))
    })?;
    tokio::fs::write(&target, contents).await.map_err(|err| {
        PullRpcError::internal(format!(
            "write credential file '{}': {err}",
            target.display()
        ))
    })?;
    set_owner_read_write_mode(&target).await?;
    Ok(())
}

async fn set_owner_read_write_mode(path: &Path) -> Result<(), PullRpcError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = tokio::fs::metadata(path)
            .await
            .map_err(|err| {
                PullRpcError::internal(format!("stat credential file '{}': {err}", path.display()))
            })?
            .permissions();
        permissions.set_mode(0o600);
        tokio::fs::set_permissions(path, permissions).await.map_err(|err| {
            PullRpcError::internal(format!("chmod credential file '{}': {err}", path.display()))
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn drop_privs_command_for(
    target: &AgentPrivilegeWrapper,
    child_command: Vec<String>,
) -> (String, Vec<String>) {
    let (user, home, sudo_bridge) = match target {
        AgentPrivilegeWrapper::DirectDrop { user, home } => (user, home, false),
        AgentPrivilegeWrapper::SudoDrop { user, home } => (user, home, true),
    };
    let ah_bin = if sudo_bridge {
        locate_sudo_ah_binary()
    } else {
        locate_ah_binary()
    }
    .display()
    .to_string();
    let mut wrapped = drop_privs_exec_command_args(ah_bin.clone(), user, home, None);
    wrapped.extend(child_command);
    if sudo_bridge {
        let mut sudo_args = vec!["-n".to_string(), "-E".to_string(), "--".to_string()];
        sudo_args.extend(wrapped);
        (locate_sudo_binary().display().to_string(), sudo_args)
    } else {
        let command = wrapped.remove(0);
        (command, wrapped)
    }
}

fn drop_privs_exec_command_args(
    ah_bin: String,
    user: &str,
    home: &Path,
    cwd: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        ah_bin,
        "--log-file".to_string(),
        INTERNAL_HELPER_LOG_FILE.to_string(),
        "server".to_string(),
        "drop-privs-exec".to_string(),
        "--user".to_string(),
        user.to_string(),
        "--home".to_string(),
        home.display().to_string(),
    ];
    if let Some(cwd) = cwd {
        args.push("--cwd".to_string());
        args.push(cwd.display().to_string());
    }
    args.push("--".to_string());
    args
}

async fn write_credential_file_via_drop_privs(
    drop_target: &AgentPrivilegeWrapper,
    home: &Path,
    relative_path: &Path,
    contents: &str,
) -> Result<(), PullRpcError> {
    let target = home.join(relative_path);
    let parent = target.parent().ok_or_else(|| {
        PullRpcError::bad_request(format!(
            "credential file path '{}' has no parent directory",
            relative_path.display()
        ))
    })?;
    let child_command = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "umask 077; mkdir -p -- \"$1\" && cat > \"$2\" && chmod 600 -- \"$2\"".to_string(),
        "ah-install-credential-file".to_string(),
        parent.display().to_string(),
        target.display().to_string(),
    ];
    let (program, args) = drop_privs_command_for(drop_target, child_command);
    let mut child = tokio::process::Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| {
            PullRpcError::internal(format!(
                "spawn credential installer through drop-privs-exec: {err}"
            ))
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(contents.as_bytes()).await.map_err(|err| {
            PullRpcError::internal(format!(
                "write credential payload to drop-privs-exec stdin: {err}"
            ))
        })?;
    }
    let output = child.wait_with_output().await.map_err(|err| {
        PullRpcError::internal(format!(
            "wait for drop-privs-exec credential installer: {err}"
        ))
    })?;
    if !output.status.success() {
        return Err(PullRpcError::internal(format!(
            "credential installer exited with status {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

async fn install_remote_credential_files(
    files: &[AgentCredentialFile],
    home: &Path,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Result<(), PullRpcError> {
    for file in files {
        let relative_path = validate_credential_relative_path(&file.relative_path)?;
        if let Some(target) = drop_target {
            write_credential_file_via_drop_privs(target, home, &relative_path, &file.contents_utf8)
                .await?;
        } else {
            write_credential_file_direct(home, &relative_path, &file.contents_utf8).await?;
        }
    }
    Ok(())
}

/// EX4/D6 remote-executor Extra delivery: unpack the base64 gzip-tar bundle
/// carried in `AH_EXTRAS_BUNDLE_BASE64` and materialize each home-relative
/// skill/MCP artifact into the agent HOME, writing through the SAME
/// privilege-aware writer as scoped credential files so the files land under
/// the agent user's ownership. Returns the number of files written. Fails
/// closed on a malformed bundle or an entry that would escape the agent HOME.
async fn install_remote_extras_bundle(
    bundle_env: &str,
    home: &Path,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Result<usize, PullRpcError> {
    let files =
        crate::agent::extensions_remote::decode_bundle_files(bundle_env).map_err(|err| {
            PullRpcError::bad_request(format!(
                "decoding delivered Extras bundle (fail-closed): {err}"
            ))
        })?;
    let mut written = 0usize;
    for file in files {
        let relative_path = validate_credential_relative_path(&file.relative_path)?;
        let contents = String::from_utf8(file.contents).map_err(|err| {
            PullRpcError::bad_request(format!(
                "delivered Extra file '{}' is not valid UTF-8 (fail-closed): {err}",
                relative_path.display()
            ))
        })?;
        if let Some(target) = drop_target {
            write_credential_file_via_drop_privs(target, home, &relative_path, &contents).await?;
        } else {
            write_credential_file_direct(home, &relative_path, &contents).await?;
        }
        written += 1;
    }
    Ok(written)
}

/// The scoped credential variables of an `ExecuteAgent`, for an agent whose
/// home is `agent_home`. A value starting with
/// [`crate::agent::remote_llm_proxy::guest::AGENT_HOME_REFERENCE`] names a
/// file of the request's credential files, whose path the host could not
/// know; the reference is replaced by `agent_home` (RLP-AREQ5, decision Q65).
pub(crate) fn scoped_credential_env(
    env: &[AgentCredentialEnv],
    agent_home: &Path,
) -> Vec<(String, String)> {
    env.iter()
        .filter(|entry| !entry.name.trim().is_empty())
        .map(|entry| {
            (
                entry.name.clone(),
                crate::agent::remote_llm_proxy::guest::expand_agent_home_reference(
                    &entry.value,
                    agent_home,
                ),
            )
        })
        .collect()
}

/// Whether the scoped credential variables mark a session served by a guest
/// relay on the host (RLP-AREQ5, decision Q65): the agent's `HTTPS_PROXY` is
/// that relay, so this executor must not start a capture proxy of its own.
pub(crate) fn is_remote_llm_proxy_guest_session(env: &[(String, String)]) -> bool {
    env.iter().any(|(name, value)| {
        name == crate::agent::remote_llm_proxy::guest::GUEST_SESSION_ENV && value == "1"
    })
}

fn upsert_agent_env(env: &mut Vec<(String, String)>, key: &str, value: &str) {
    env.retain(|(existing, _)| existing != key);
    env.push((key.to_string(), value.to_string()));
}

fn mark_cached_agent_devshell_active(env: &mut Vec<(String, String)>) {
    upsert_agent_env(env, "IN_NIX_SHELL", "cached-ah-agent-devshell");
    upsert_agent_env(env, "AH_DEV_MODE", "1");
}

/// SC21 E1+E2: locate the current `ah` binary so we can spawn
/// `ah server drop-privs-exec ...` as the wrapper. Falls back to the
/// canonical install path `/usr/local/bin/ah` when `std::env::current_exe`
/// fails (e.g. an oddly-deployed binary that lost its argv0).
fn locate_ah_binary() -> PathBuf {
    match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => PathBuf::from("/usr/local/bin/ah"),
    }
}

/// Locate a stable `ah` path for sudoers-mediated execution.
///
/// `std::env::current_exe()` resolves symlinks to immutable Nix-store
/// paths in Family-A devcontainers. Sudoers rules cannot pre-authorize
/// those content-addressed paths, so the image/package contract grants
/// `ah-enroll` permission for stable launchers. Prefer `/usr/local/bin/ah`
/// because project devcontainer recipes install the host-built dogfood
/// binary there before falling back to packaged paths.
#[cfg(unix)]
fn locate_sudo_ah_binary() -> PathBuf {
    select_sudo_ah_binary(&[
        "/usr/local/bin/ah",
        "/bin/ah",
        "/run/current-system/sw/bin/ah",
        "/usr/bin/ah",
    ])
    .unwrap_or_else(locate_ah_binary)
}

#[cfg(unix)]
fn select_sudo_ah_binary(candidates: &[&str]) -> Option<PathBuf> {
    for candidate in candidates {
        let path = PathBuf::from(candidate);
        if path.exists() {
            return Some(path);
        }
    }
    None
}

#[cfg(not(unix))]
fn locate_sudo_ah_binary() -> PathBuf {
    locate_ah_binary()
}

/// Locate sudo for the ah-enroll -> root -> agent bridge.
///
/// NixOS exposes setuid programs through `/run/wrappers/bin`, and
/// hardened systemd services do not necessarily inherit a `PATH` that
/// includes that directory. Using `Command::new("sudo")` therefore
/// fails before sudoers can authorize the narrow `drop-privs-exec`
/// bridge. Prefer the wrapper explicitly, then fall back to common FHS
/// locations used by Debian/RPM/devcontainer packages.
#[cfg(unix)]
const SUDO_BINARY_CANDIDATES: &[&str] = &[
    "/run/wrappers/bin/sudo",
    "/usr/bin/sudo",
    "/bin/sudo",
    "/usr/local/bin/sudo",
];

#[cfg(unix)]
fn locate_sudo_binary() -> PathBuf {
    select_sudo_binary(SUDO_BINARY_CANDIDATES).unwrap_or_else(|| PathBuf::from("sudo"))
}

#[cfg(unix)]
fn select_sudo_binary(candidates: &[&str]) -> Option<PathBuf> {
    for candidate in candidates {
        let path = PathBuf::from(candidate);
        if path.exists() {
            return Some(path);
        }
    }
    None
}

#[cfg(not(unix))]
fn locate_sudo_binary() -> PathBuf {
    PathBuf::from("sudo")
}

/// SC17: probe the canonical install path for the command-trace shim
/// baked into the image by `install-ah-trace-shim.sh` (Linux) or
/// `build-tart-image.sh --trace-shim` (macOS).
///
/// Returns `Some(path)` when the shim is present and the recorder
/// should inject `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`; `None` when
/// the shim is absent and the recorder should fall back to PTY-only
/// recording with a clean warning.
///
/// The path is platform-specific:
///
/// - Linux : `/usr/local/lib/ah-trace-shim.so`
/// - macOS : `/usr/local/lib/ah-trace-shim.dylib`
///
/// This is intentionally a static probe rather than a search through
/// `LD_LIBRARY_PATH`: the recording stack relies on the image bake
/// having put the shim at the canonical location, and ambiguous
/// search paths would silently degrade reproducibility.
fn probe_trace_shim() -> Option<PathBuf> {
    let candidate = if cfg!(target_os = "macos") {
        PathBuf::from("/usr/local/lib/ah-trace-shim.dylib")
    } else if cfg!(target_os = "linux") {
        PathBuf::from("/usr/local/lib/ah-trace-shim.so")
    } else {
        return None;
    };
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

/// SC17 / SC29 (AF 1.3): the outcome of auditing the image-baked MITM
/// dev CA against the live system trust store before the recorder
/// activates the in-VM MITM proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MitmActivationDecision {
    /// The system trust store holds a CA whose SHA-256 matches the
    /// pinned `ca.fingerprint`; MITM may activate. Carries the public CA
    /// cert path the recorder advertises as a fallback trust anchor.
    Activate { ca_cert: PathBuf },
    /// No MITM CA is baked into the image (`ca.pem` absent). Not an
    /// error — the recorder degrades to PTY-only recording.
    NotConfigured,
    /// A MITM CA is baked in but the audit failed closed: the
    /// fingerprint marker or the system trust bundle is missing /
    /// unreadable / malformed, or the trust store does not contain a CA
    /// matching the pinned fingerprint (a stale or tampered trust store).
    AuditFailed { reason: String },
}

/// SC17: probe + audit the canonical install path for the MITM dev CA
/// cert baked into the image by `install-ah-mitm-ca.sh` (Linux) or
/// `build-tart-image.sh` (macOS).
///
/// On a clean image bake, the script writes:
///
/// - `/usr/local/share/ah-mitm/ca.pem` — the public CA cert (PEM).
/// - `/usr/local/share/ah-mitm/ca.fingerprint` — the lowercase-hex
///   SHA-256 fingerprint of the CA cert's DER (colons stripped), pinned
///   at bake time.
///
/// SC29 (AF 1.3): the probe no longer merely confirms both files exist.
/// It audits the pinned fingerprint against the certificates actually
/// present in the system trust bundle (`/etc/ssl/certs/ca-certificates.crt`)
/// so that a stale or tampered trust store fails the audit and the MITM
/// path stays disabled (fail closed) rather than activating against a
/// CA the agent's TLS clients do not actually trust.
fn probe_mitm_ca() -> MitmActivationDecision {
    audit_mitm_ca(
        Path::new("/usr/local/share/ah-mitm/ca.pem"),
        Path::new("/usr/local/share/ah-mitm/ca.fingerprint"),
        Path::new("/etc/ssl/certs/ca-certificates.crt"),
    )
}

/// Audit a baked MITM CA against the system trust bundle. Split out from
/// [`probe_mitm_ca`] with explicit paths so the failure modes are
/// unit-testable against tempfiles.
///
/// The fingerprint marker holds the lowercase-hex SHA-256 of the CA
/// certificate's DER (see `install-ah-mitm-ca.sh`); the audit recomputes
/// that digest over every certificate in the system trust bundle and
/// requires a match. Any missing/malformed input, or the absence of a
/// matching cert, returns [`MitmActivationDecision::AuditFailed`] so the
/// caller fails closed.
fn audit_mitm_ca(
    ca_pem: &Path,
    fingerprint_marker: &Path,
    system_bundle: &Path,
) -> MitmActivationDecision {
    // No CA baked at all → not configured (the common dev-box case).
    if !ca_pem.exists() {
        return MitmActivationDecision::NotConfigured;
    }

    let expected = match std::fs::read_to_string(fingerprint_marker) {
        Ok(raw) => normalize_sha256_fingerprint(&raw),
        Err(err) => {
            return MitmActivationDecision::AuditFailed {
                reason: format!(
                    "MITM CA fingerprint marker {} is unreadable: {err}",
                    fingerprint_marker.display()
                ),
            };
        }
    };
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return MitmActivationDecision::AuditFailed {
            reason: format!(
                "MITM CA fingerprint marker {} is not a SHA-256 hex digest",
                fingerprint_marker.display()
            ),
        };
    }

    let bundle = match std::fs::read_to_string(system_bundle) {
        Ok(s) => s,
        Err(err) => {
            return MitmActivationDecision::AuditFailed {
                reason: format!(
                    "system trust bundle {} is unreadable: {err}",
                    system_bundle.display()
                ),
            };
        }
    };

    let trust_store_holds_ca =
        pem_certificate_ders(&bundle).iter().any(|der| sha256_hex(der) == expected);
    if !trust_store_holds_ca {
        return MitmActivationDecision::AuditFailed {
            reason: format!(
                "system trust bundle {} contains no CA matching the pinned \
                 fingerprint {}… — stale or tampered trust store; MITM disabled",
                system_bundle.display(),
                &expected[..16]
            ),
        };
    }

    MitmActivationDecision::Activate {
        ca_cert: ca_pem.to_path_buf(),
    }
}

/// Normalize an openssl-style fingerprint (`AB:CD:…`, upper-case,
/// colon-separated) or a bare hex string into lowercase hex with no
/// separators or surrounding whitespace.
fn normalize_sha256_fingerprint(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Extract the DER bytes of every `CERTIFICATE` PEM block in `pem`.
/// Malformed base64 blocks are skipped rather than aborting the scan.
fn pem_certificate_ders(pem: &str) -> Vec<Vec<u8>> {
    let mut ders = Vec::new();
    let mut body = String::new();
    let mut in_cert = false;
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed == "-----BEGIN CERTIFICATE-----" {
            in_cert = true;
            body.clear();
        } else if trimmed == "-----END CERTIFICATE-----" {
            if in_cert {
                if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body.as_bytes()) {
                    ders.push(der);
                }
            }
            in_cert = false;
            body.clear();
        } else if in_cert {
            body.push_str(trimmed);
        }
    }
    ders
}

/// Lowercase-hex SHA-256 of `bytes` (matches `openssl x509 -fingerprint
/// -sha256` over a certificate's DER).
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// SC17: allocate an ephemeral localhost port for the in-VM MITM
/// proxy listener. The port is bound briefly to confirm availability
/// and the bound `SocketAddr` is returned — the caller embeds this
/// into `PassthroughRecorderConfig::mitm_proxy_listen` and the
/// provider base-URL env vars derived from it.
///
/// Why bind-then-drop instead of just `:0` and let the recorder bind
/// later? Because the recorder hands the listen address to the agent
/// via env vars BEFORE the proxy itself starts accepting; if the
/// recorder's own bind raced with another listener on the host the
/// agent would silently connect to the wrong service. Binding here
/// guarantees the kernel reserves the port long enough to write it
/// into the agent's env (Linux uses `SO_REUSEADDR` semantics on the
/// rebind; the brief drop-and-rebind window is empirically narrow
/// enough that the host's other listeners cannot win the race in a
/// shared dev VM).
///
/// Fallback for non-Linux/macOS hosts: returns a default
/// `127.0.0.1:0` placeholder — the recorder will then skip the proxy
/// activation entirely.
fn allocate_mitm_proxy_addr() -> std::net::SocketAddr {
    use std::net::TcpListener;
    let placeholder: std::net::SocketAddr = "127.0.0.1:0".parse().expect("placeholder addr");
    match TcpListener::bind(placeholder) {
        Ok(listener) => match listener.local_addr() {
            Ok(addr) => addr,
            Err(_) => placeholder,
        },
        Err(_) => placeholder,
    }
}

/// SC31: parse the host's `ExecuteAgentRequest.fs_snapshots` string
/// into a snapshot-provider kind tagged with the AgentHarborFS mode (where
/// relevant). Returns:
///
/// - `Some((kind, mode))` when the request asked for an AgentHarborFS-backed
///   workspace (variants: `agentharborfs`, `agentharborfs-fuse`, `agentharborfs-interpose`,
///   `agentharborfs-fskit`).
/// - For `auto` and `agentharborfs` the mode depends on the guest OS, via
///   [`in_vm_default_agentharborfs_mode`]: a Linux/Windows guest resolves to
///   `AgentHarborFsMode::Interpose` (its VM/devcontainer base exposes an
///   `agentharborfs-daemon` interpose socket at boot, not a pre-mounted FUSE
///   workspace), while a macOS guest resolves to `AgentHarborFsMode::Auto` so
///   it defers to the provider's `effective_mode()` — which selects FSKit on
///   macOS 15.4+ and interpose otherwise — matching the host `--fs-snapshots
///   auto` / `agentharborfs` path (`AgentHarborFsProvider::new()`) rather than
///   silently diverging from it on a macOS target.
/// - `None` for `git`, `disable`, an empty string, or an unrecognised
///   value (caller falls back to the SC21-D3 git path).
///
/// Mirrors the local CLI's `FsSnapshotsType` to-provider mapping in
/// `crates/ah-cli/src/agent/workspace.rs` lines 255-360 so the in-VM
/// path uses the same vocabulary as `ah agent start --fs-snapshots`.
fn parse_agentharborfs_request(value: &str) -> Option<(SnapshotProviderKind, AgentHarborFsMode)> {
    match value.trim().to_ascii_lowercase().as_str() {
        // Bare `auto` / `agentharborfs`: let the guest OS decide. On a
        // Linux/Windows guest this is the interpose socket baked into the
        // SC27/SC28 image; on a macOS guest it defers to the provider's
        // `effective_mode()` so FSKit is chosen where the host would choose it
        // (see `in_vm_default_agentharborfs_mode`).
        "auto" | "agentharborfs" => Some((
            SnapshotProviderKind::AgentHarborFs,
            in_vm_default_agentharborfs_mode(std::env::consts::OS),
        )),
        "agentharborfs-fuse" => {
            Some((SnapshotProviderKind::AgentHarborFs, AgentHarborFsMode::Fuse))
        }
        "agentharborfs-interpose" => Some((
            SnapshotProviderKind::AgentHarborFs,
            AgentHarborFsMode::Interpose,
        )),
        // FSKit on macOS guests; on Linux the provider rejects the
        // mode at `prepare_writable_workspace` time and we fall back.
        "agentharborfs-fskit" => Some((
            SnapshotProviderKind::AgentHarborFs,
            AgentHarborFsMode::FSKit,
        )),
        _ => None,
    }
}

/// The AgentHarborFS mode a bare `auto` / `agentharborfs` in-VM request
/// resolves to for a guest whose OS is `guest_os` (`std::env::consts::OS` of
/// the process serving the request, which runs inside the guest).
///
/// - A **macOS** guest resolves to `AgentHarborFsMode::Auto` so the provider's
///   `effective_mode()` decides: FSKit on macOS 15.4+ with the extension
///   registered, interpose otherwise. This matches the host's `--fs-snapshots
///   auto` / `agentharborfs` path, which also builds an `Auto` provider, so the
///   in-VM default does not silently diverge from the host default on a macOS
///   target (`specs/CLI-FS-Snapshot-Provider-Selection.md`).
/// - Every other guest (**Linux**, **Windows**) resolves to
///   `AgentHarborFsMode::Interpose`: the VM/devcontainer bases expose an
///   `agentharborfs-daemon` interpose socket at boot rather than a pre-mounted
///   FUSE/FSKit workspace, and `Auto` would otherwise resolve to FUSE, which
///   only works once a separate mount has placed the workspace under an
///   `.agentharborfs/control` tree.
fn in_vm_default_agentharborfs_mode(guest_os: &str) -> AgentHarborFsMode {
    match guest_os {
        "macos" => AgentHarborFsMode::Auto,
        _ => AgentHarborFsMode::Interpose,
    }
}

/// SC31: try to materialise an AgentHarborFS branch for an in-VM session.
///
/// Returns:
/// - `Ok(Some(session))` on success — caller swaps the agent's cwd
///   to the branch's `exec_path` and stores `session` in
///   `agentharborfs_sessions` so the branch survives the spawn.
/// - `Ok(None)` when the daemon socket isn't reachable (image bake
///   didn't include `agentharborfs-daemon` or the systemd unit hasn't
///   started yet) — caller falls back to the raw-cwd path with a
///   structured warn line.
/// - `Err(e)` for unrecoverable errors (e.g. the provider rejected
///   the cwd as a system directory). The caller surfaces this as a
///   PullRpcError so the host knows the launch failed for a
///   non-recoverable reason.
fn prepare_agentharborfs_session(
    cwd: &Path,
    mode: AgentHarborFsMode,
) -> Result<Option<InVmAgentHarborFsSession>, String> {
    let provider: Arc<dyn FsSnapshotProvider> = Arc::new(AgentHarborFsProvider::with_mode(mode));
    // Probe first: when the in-VM AgentHarborFS daemon isn't running the
    // provider's capability score collapses to zero. Honour the
    // fallback contract instead of failing the whole launch.
    let caps = provider.detect_capabilities(cwd);
    if caps.score == 0 {
        debug!(
            component = "in-vm-local-services",
            cwd = %cwd.display(),
            mode = ?mode,
            notes = ?caps.notes,
            "SC31: AgentHarborFS provider reports no capability; falling back to raw cwd"
        );
        return Ok(None);
    }
    match provider.prepare_writable_workspace(cwd, WorkingCopyMode::CowOverlay) {
        Ok(workspace) => {
            info!(
                component = "in-vm-local-services",
                cwd = %cwd.display(),
                exec_path = %workspace.exec_path.display(),
                cleanup_token = %workspace.cleanup_token,
                mode = ?mode,
                "SC31: prepared AgentHarborFS branch for in-VM session"
            );
            Ok(Some(InVmAgentHarborFsSession {
                provider,
                workspace,
            }))
        }
        Err(e) => {
            // Best-effort: AgentHarborFS preparation can fail for benign
            // reasons (daemon socket missing, FUSE not mounted on
            // this host, branch quota exceeded, …). Treat any
            // missing-daemon / not-mounted error as a "fall back"
            // signal (Ok(None)) rather than aborting the launch.
            // The detect_capabilities probe already returned a
            // positive score, so the only failures we hit here are
            // runtime ones the dispatcher can recover from.
            let msg = e.to_string();
            let benign = msg.contains("not found")
                || msg.contains("control file")
                || msg.contains("no daemon")
                || msg.contains("FUSE mount unavailable")
                || msg.contains("FUSE mode failed")
                || msg.contains("Failed to connect")
                || msg.contains("connection refused");
            if benign {
                debug!(
                    component = "in-vm-local-services",
                    cwd = %cwd.display(),
                    mode = ?mode,
                    error = %msg,
                    "SC31: AgentHarborFS prep failed for a benign reason; falling back to raw cwd"
                );
                return Ok(None);
            }
            Err(format!("AgentHarborFS prepare_writable_workspace: {e}"))
        }
    }
}

/// Whether this daemon switches to a session's account with `sudo`
/// ([`agent_privilege_wrapper_for`]).
fn sessions_start_through_sudo() -> bool {
    #[cfg(unix)]
    {
        matches!(
            session_identity::unix_daemon_account(),
            session_identity::UnixDaemonAccount::ServiceAccount
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Refuse an agent whose prepared workspace is an interpose branch (by its
/// `cleanup_token`) when the interpose library, which the launch loads into the
/// agent to bind it, is absent, or when the agent starts `through_sudo`, which
/// drops the variable that loads it. A Windows guest loads it another way.
fn refuse_unbound_guest_agent(
    cleanup_token: &str,
    library: Option<&Path>,
    through_sudo: bool,
    workspace: &Path,
    guest_os: &str,
) -> anyhow::Result<()> {
    let needs_library =
        guest_os != "windows" && cleanup_token.trim().starts_with("agentharborfs:interpose");
    if needs_library && through_sudo {
        anyhow::bail!(
            "refusing to start the agent on an AgentHarborFS interpose branch of {}: this daemon \
             starts agents through sudo, which does not pass the interpose library on.\n\
             Name another provider, for example `--fs-snapshots git`.",
            workspace.display()
        );
    }
    crate::launch_copy::refuse_without_library(!needs_library, library, workspace)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn agentharborfs_interpose_preload_var() -> &'static str {
    if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn prepend_launch_path_value(var: &str, path: &Path, existing: Option<&str>) -> String {
    let sep = if var.eq_ignore_ascii_case("PATH") {
        if cfg!(windows) { ';' } else { ':' }
    } else {
        ':'
    };
    let path = path.to_string_lossy();
    let existing = existing.unwrap_or_default();
    if existing.split(sep).any(|entry| entry == path) {
        return existing.to_string();
    }
    if existing.is_empty() {
        path.into_owned()
    } else {
        format!("{path}{sep}{existing}")
    }
}

fn upsert_launch_env(env_vars: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some((_, existing)) = env_vars.iter_mut().find(|(name, _)| name == key) {
        *existing = value;
    } else {
        env_vars.push((key.to_string(), value));
    }
}

fn ensure_launch_env(env_vars: &mut Vec<(String, String)>, key: &str, value: &str) {
    if env_vars.iter().any(|(name, _)| name == key) || std::env::var_os(key).is_some() {
        return;
    }
    env_vars.push((key.to_string(), value.to_string()));
}

/// Bind the agent to the session this executor runs it as, and return the
/// variables its recorder must withhold (`PassthroughRecorderConfig::env_remove`).
///
/// The recorder's child starts from this daemon's own environment, and the
/// daemon may have been started from inside another Agent Harbor session (an
/// agent that ran `ah login` spawned it), so it can carry that session's
/// `AH_SESSION_ID`, fork endpoint, supervisor socket, task-manager socket and
/// notification endpoints. An agent's `ah` commands default to them
/// (`specs/Agent-Notification-Channel.md`), so inherited ones would make them
/// act on another session. A placed agent is therefore given what a local
/// `ah agent start` gives its agent: every variable that launch scrubs
/// ([`crate::agent::start::INTERNAL_ENV_VARS`], the daemon locators such as
/// `AH_HOME` included, for the same reasons — DS-159/DS-167: an agent's test
/// suite must not reach the daemon running it) is withheld. `session_id`, when
/// the request names one, is set explicitly as `AH_SESSION_ID`, which wins
/// over the withholding; a request that names no session (the VM fallback id
/// names none) gets no `AH_SESSION_ID` at all.
fn bind_placed_session_identity_env(
    env_vars: &mut Vec<(String, String)>,
    session_id: Option<&str>,
) -> Vec<String> {
    if let Some(session_id) = session_id {
        upsert_launch_env(env_vars, "AH_SESSION_ID", session_id.to_string());
    }
    placed_session_withheld_env()
}

/// The variables a placed agent is started without
/// ([`bind_placed_session_identity_env`]). The question asked of a placed
/// `cursor-agent` first is asked without them too
/// (`session_spawn::placed_question`).
fn placed_session_withheld_env() -> Vec<String> {
    crate::agent::start::INTERNAL_ENV_VARS
        .iter()
        // The fork endpoint is not in that list (a local launch sets its own),
        // but an inherited one is the launching session's just the same.
        .chain(std::iter::once(
            &crate::session_fork::ENV_SESSION_FORK_SOCKET,
        ))
        .map(|key| (*key).to_string())
        .collect()
}

fn ensure_agent_git_identity_env(env_vars: &mut Vec<(String, String)>) {
    ensure_launch_env(env_vars, "GIT_AUTHOR_NAME", "Agent Harbor Agent");
    ensure_launch_env(env_vars, "GIT_AUTHOR_EMAIL", "agent@agent-harbor.local");
    ensure_launch_env(env_vars, "GIT_COMMITTER_NAME", "Agent Harbor Agent");
    ensure_launch_env(env_vars, "GIT_COMMITTER_EMAIL", "agent@agent-harbor.local");
}

fn propagate_agentharborfs_interpose_launch_env(
    env_vars: &mut Vec<(String, String)>,
    session_id: &str,
) {
    for key in [
        "AGENTHARBORFS_INTERPOSE_SOCKET",
        "AGENTHARBORFS_INTERPOSE_EXE",
        "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR",
        "AGENTHARBORFS_BRANCH_ID",
    ] {
        if let Ok(value) = std::env::var(key) {
            upsert_launch_env(env_vars, key, value);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if let Some(shim_path) = crate::sandbox::find_agentharborfs_interpose_shim() {
            let preload_var = agentharborfs_interpose_preload_var();
            let inherited_preload = std::env::var(preload_var).ok();
            let existing = env_vars
                .iter()
                .find(|(name, _)| name == preload_var)
                .map(|(_, value)| value.as_str())
                .or(inherited_preload.as_deref());
            let merged = prepend_launch_path_value(preload_var, &shim_path, existing);
            upsert_launch_env(env_vars, preload_var, merged);
            info!(
                component = "in-vm-local-services",
                session_id = %session_id,
                shim = %shim_path.display(),
                preload_var,
                "SC31: injecting AgentHarborFS interpose shim into VM agent environment"
            );
        } else {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                "SC31: AgentHarborFS interpose session prepared but interpose shim was not found; \
                 agent writes may bypass the AgentHarborFS branch"
            );
        }
    }
    // On Windows the AgentHarborFS interpose is loaded via a DLL install rather than
    // LD_PRELOAD/DYLD_INSERT_LIBRARIES, so `session_id` is unused in the shim
    // injection path — consume it here to keep the signature stable.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = session_id;
    }
}

fn read_workspace_file_helper_payload(
    cwd: &Path,
    requested_path: &str,
) -> WorkspaceFileReadPayload {
    let rel = match safe_in_vm_workspace_relative_path(requested_path) {
        Ok(path) => path,
        Err(err) => {
            return WorkspaceFileReadPayload {
                path: requested_path.to_string(),
                content_base64: String::new(),
                error: Some(WorkspaceFileReadError {
                    kind: "bad_request".to_string(),
                    message: err.message,
                }),
            };
        }
    };
    let path = relative_path_for_git(&rel);
    match read_regular_file_no_follow(cwd, &rel) {
        Ok(bytes) => WorkspaceFileReadPayload {
            path,
            content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            error: None,
        },
        Err(err) => WorkspaceFileReadPayload {
            path,
            content_base64: String::new(),
            error: Some(workspace_file_read_error(err)),
        },
    }
}

fn workspace_file_read_error(err: std::io::Error) -> WorkspaceFileReadError {
    let kind = if err.kind() == std::io::ErrorKind::NotFound {
        "not_found"
    } else if is_symlink_follow_error(&err) {
        "symlink"
    } else {
        "internal"
    };
    WorkspaceFileReadError {
        kind: kind.to_string(),
        message: err.to_string(),
    }
}

async fn collect_agent_output_files(
    cwd: Option<&Path>,
    requested: &[String],
) -> Vec<AgentOutputFile> {
    if requested.is_empty() {
        return Vec::new();
    }

    let Some(cwd) = cwd else {
        return requested
            .iter()
            .map(|path| AgentOutputFile {
                path: path.clone(),
                content_base64: String::new(),
                error: Some("agent cwd was unavailable".to_string()),
            })
            .collect();
    };

    let cwd_canonical = match tokio::fs::canonicalize(cwd).await {
        Ok(path) => path,
        Err(err) => {
            return requested
                .iter()
                .map(|path| AgentOutputFile {
                    path: path.clone(),
                    content_base64: String::new(),
                    error: Some(format!("canonicalize cwd '{}': {err}", cwd.display())),
                })
                .collect();
        }
    };

    let mut output_files = Vec::with_capacity(requested.len());
    for requested_path in requested {
        let rel = match safe_in_vm_workspace_relative_path(requested_path) {
            Ok(path) => path,
            Err(err) => {
                output_files.push(AgentOutputFile {
                    path: requested_path.clone(),
                    content_base64: String::new(),
                    error: Some(err.message),
                });
                continue;
            }
        };
        let candidate = cwd.join(&rel);
        let canonical = match tokio::fs::canonicalize(&candidate).await {
            Ok(path) => path,
            Err(err) => {
                output_files.push(AgentOutputFile {
                    path: relative_path_for_git(&rel),
                    content_base64: String::new(),
                    error: Some(format!(
                        "canonicalize output file '{}': {err}",
                        rel.display()
                    )),
                });
                continue;
            }
        };
        if !canonical.starts_with(&cwd_canonical) {
            output_files.push(AgentOutputFile {
                path: relative_path_for_git(&rel),
                content_base64: String::new(),
                error: Some(format!(
                    "output file '{}' resolves outside the agent workspace",
                    rel.display()
                )),
            });
            continue;
        }
        match tokio::fs::read(&canonical).await {
            Ok(bytes) => output_files.push(AgentOutputFile {
                path: relative_path_for_git(&rel),
                content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                error: None,
            }),
            Err(err) => output_files.push(AgentOutputFile {
                path: relative_path_for_git(&rel),
                content_base64: String::new(),
                error: Some(format!("read output file '{}': {err}", rel.display())),
            }),
        }
    }

    output_files
}

fn output_file_errors(requested: &[String], message: impl Into<String>) -> Vec<AgentOutputFile> {
    let message = message.into();
    requested
        .iter()
        .map(|path| AgentOutputFile {
            path: path.clone(),
            content_base64: String::new(),
            error: Some(message.clone()),
        })
        .collect()
}

fn read_workspace_file_child_command(cwd: &Path, relative_path: &str) -> Vec<String> {
    vec![
        locate_ah_binary().display().to_string(),
        "--log-file".to_string(),
        INTERNAL_HELPER_LOG_FILE.to_string(),
        "server".to_string(),
        "read-workspace-file".to_string(),
        "--cwd".to_string(),
        cwd.display().to_string(),
        relative_path.to_string(),
    ]
}

fn read_workspace_file_command_parts(
    cwd: &Path,
    relative_path: &str,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> (String, Vec<String>) {
    let mut child_command = read_workspace_file_child_command(cwd, relative_path);
    if let Some(target) = drop_target {
        return drop_privs_command_for(target, child_command);
    }
    let program = child_command.remove(0);
    (program, child_command)
}

async fn read_regular_file_no_follow_for_session(
    cwd: &Path,
    rel: &Path,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Result<Vec<u8>, PullRpcError> {
    let relative_path = relative_path_for_git(rel);
    let Some(drop_target) = drop_target else {
        return read_regular_file_no_follow(cwd, rel)
            .map_err(|err| pull_error_for_session_file_read(&relative_path, cwd, err));
    };

    let (program, args) = read_workspace_file_command_parts(cwd, &relative_path, Some(drop_target));
    let mut command = tokio::process::Command::new(&program);
    command.args(&args);
    let output = command_output_with_timeout(
        command,
        "read workspace file",
        GIT_WORKSPACE_INSPECTION_TIMEOUT,
    )
    .await
    .map_err(|err| {
        PullRpcError::internal(format!(
            "read workspace file helper failed for '{}': {err}",
            relative_path
        ))
    })?;
    if !output.status.success() {
        return Err(PullRpcError::internal(format!(
            "read workspace file helper exited with status {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let payload: WorkspaceFileReadPayload =
        serde_json::from_slice(&output.stdout).map_err(|err| {
            PullRpcError::internal(format!(
                "decode read workspace file helper JSON for '{}': {err}",
                relative_path
            ))
        })?;
    if let Some(error) = payload.error {
        return Err(pull_error_from_workspace_file_read_error(
            &relative_path,
            Some(cwd),
            error,
        ));
    }
    base64::engine::general_purpose::STANDARD
        .decode(payload.content_base64)
        .map_err(|err| {
            PullRpcError::internal(format!(
                "read workspace file helper returned invalid base64 for '{}': {err}",
                relative_path
            ))
        })
}

fn pull_error_for_session_file_read(
    path_for_git: &str,
    cwd: &Path,
    err: std::io::Error,
) -> PullRpcError {
    let error = workspace_file_read_error(err);
    pull_error_from_workspace_file_read_error(path_for_git, Some(cwd), error)
}

fn pull_error_from_workspace_file_read_error(
    path_for_git: &str,
    cwd: Option<&Path>,
    error: WorkspaceFileReadError,
) -> PullRpcError {
    match error.kind.as_str() {
        "not_found" => PullRpcError::not_found(format!(
            "in-VM read_session_file: '{}' was not found{}",
            path_for_git,
            cwd.map(|cwd| format!(" in {}", cwd.display())).unwrap_or_default()
        )),
        "symlink" => PullRpcError::bad_request(format!(
            "in-VM read_session_file: '{}' is a symlink; refusing to follow it",
            path_for_git
        )),
        "bad_request" => PullRpcError::bad_request(error.message),
        _ => PullRpcError::internal(format!(
            "in-VM read_session_file: failed to read '{}'{}: {}",
            path_for_git,
            cwd.map(|cwd| format!(" in {}", cwd.display())).unwrap_or_default(),
            error.message
        )),
    }
}

fn collect_output_files_child_command(cwd: &Path, requested: &[String]) -> Vec<String> {
    let mut command = vec![
        locate_ah_binary().display().to_string(),
        "--log-file".to_string(),
        INTERNAL_HELPER_LOG_FILE.to_string(),
        "server".to_string(),
        "collect-output-files".to_string(),
        "--cwd".to_string(),
        cwd.display().to_string(),
        "--".to_string(),
    ];
    command.extend(requested.iter().cloned());
    command
}

fn collect_output_files_command_parts(
    cwd: &Path,
    requested: &[String],
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> (String, Vec<String>) {
    let mut child_command = collect_output_files_child_command(cwd, requested);
    if let Some(target) = drop_target {
        return drop_privs_command_for(target, child_command);
    }
    let program = child_command.remove(0);
    (program, child_command)
}

async fn collect_agent_output_files_via_command(
    cwd: &Path,
    requested: &[String],
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Vec<AgentOutputFile> {
    let (program, args) = collect_output_files_command_parts(cwd, requested, drop_target);
    let output = match tokio::process::Command::new(&program)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
    {
        Ok(output) => output,
        Err(err) => {
            return output_file_errors(
                requested,
                format!("spawn collect-output-files helper '{program}': {err}"),
            );
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return output_file_errors(
            requested,
            format!(
                "collect-output-files helper exited with status {}: {}",
                output.status,
                stderr.trim()
            ),
        );
    }
    match serde_json::from_slice::<Vec<AgentOutputFile>>(&output.stdout) {
        Ok(files) => files,
        Err(err) => output_file_errors(
            requested,
            format!("decode collect-output-files helper JSON: {err}"),
        ),
    }
}

async fn collect_agent_output_files_for_agent(
    cwd: Option<&Path>,
    requested: &[String],
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Vec<AgentOutputFile> {
    if requested.is_empty() {
        return Vec::new();
    }
    if let (Some(cwd), Some(target)) = (cwd, drop_target) {
        return collect_agent_output_files_via_command(cwd, requested, Some(target)).await;
    }
    collect_agent_output_files(cwd, requested).await
}

/// Reserved placeholder used when a session_id would escape the recordings
/// root (see [`is_safe_session_id_component`]). Mirrors the corresponding
/// sentinel in `ah_rest_server::ahr_events::events_ahr_path` so that a
/// misrouted or malicious request writes to a fixed, easy-to-spot directory
/// instead of following the attacker-controlled path.
const INVALID_SESSION_ID_PLACEHOLDER: &str = "__invalid_session_id__";

/// Validate that `session_id` is a single safe path component before it is
/// joined onto the recordings root. Rejects empty strings, path separators
/// (`/`, `\\`), NUL bytes, and the `.` / `..` traversal tokens. Production
/// session ids are UUIDs (see `create_session` in `handlers::sessions`) or
/// `mux:<window>:<pane>` identifiers; anything else arriving at a
/// path-construction site is either a bug or a traversal attempt.
///
/// Kept as a local helper (rather than importing the equivalent from
/// `ah_rest_server::ahr_events`) so the in-VM daemon does not have to pull
/// the REST server crate into its runtime graph solely for a validator.
/// Create the scratch workspace of a session the hub names no working
/// directory for ([`ah_core::scratch_workspace`]): `<scratch root>/<session>`
/// owned by this daemon's account, or, for a session that drops to another
/// account, under that account's own data directory
/// (`~/.local/share/agent-harbor/scratch-workspaces/<session>`), created
/// through the same drop-privs wrapper the agent runs under so the agent
/// owns it.
async fn create_executor_scratch_workspace(
    session_id: &str,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> Result<PathBuf, PullRpcError> {
    let Some(target) = drop_target else {
        let root = ah_core::scratch_workspace::scratch_workspaces_root();
        return ah_core::scratch_workspace::create_scratch_workspace(&root, session_id).map_err(
            |err| {
                PullRpcError::internal(format!(
                    "create a scratch workspace for session '{session_id}' under {}: {err}",
                    root.display()
                ))
            },
        );
    };
    if !is_safe_session_id_component(session_id) {
        return Err(PullRpcError::bad_request(format!(
            "session id '{session_id}' is not a safe path component"
        )));
    }
    let home = match target {
        AgentPrivilegeWrapper::DirectDrop { home, .. }
        | AgentPrivilegeWrapper::SudoDrop { home, .. } => home,
    };
    let path = home.join(".local/share/agent-harbor/scratch-workspaces").join(session_id);
    let child_command = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "umask 077; mkdir -p -- \"$1\"".to_string(),
        "ah-create-scratch-workspace".to_string(),
        path.display().to_string(),
    ];
    let (program, args) = drop_privs_command_for(target, child_command);
    let output = tokio::process::Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .await
        .map_err(|err| {
            PullRpcError::internal(format!(
                "spawn the scratch workspace creation through drop-privs-exec: {err}"
            ))
        })?;
    if !output.status.success() {
        return Err(PullRpcError::internal(format!(
            "create the scratch workspace {} as the session account failed ({}): {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(path)
}

/// The recorder socket a session this executor runs listens on, so the
/// terminal attach the daemon serves on its fleet connection reaches it
/// (`crate::agent::enroll::executor_session_socket_path`, the path the attach
/// stream looks up).
///
/// `None` — the session runs without an attach socket, and an attach is
/// answered "no session here" — when no socket directory is known, when the
/// directory cannot be created owner-only, or when the path would not fit a
/// Unix socket address (`sun_path`, 104 bytes on macOS, 108 on Linux): a
/// socket the recorder could not bind would fail the whole session, and
/// attach is not worth that.
fn attachable_session_socket(session_id: &str) -> Option<PathBuf> {
    /// The smaller of the platforms' `sun_path` sizes, less its terminator.
    const MAX_SOCKET_PATH_BYTES: usize = 103;
    let path = crate::agent::enroll::executor_session_socket_path(session_id)?;
    if path.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        warn!(
            component = "in-vm-local-services",
            session_id = %session_id,
            path = %path.display(),
            "the session's attach socket path is too long for a Unix socket; \
             the session runs without one and cannot be attached to"
        );
        return None;
    }
    let dir = path.parent()?;
    let created = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(dir)
        }
    };
    if let Err(error) = created {
        warn!(
            component = "in-vm-local-services",
            session_id = %session_id,
            dir = %dir.display(),
            error = %error,
            "cannot create the session socket directory; the session runs without an \
             attach socket"
        );
        return None;
    }
    Some(path)
}

fn is_safe_session_id_component(session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    if session_id == "." || session_id == ".." {
        return false;
    }
    for c in session_id.chars() {
        if c == '/' || c == '\\' || c == '\0' {
            return false;
        }
    }
    // Belt-and-braces: ensure the OS sees this as a single Normal component
    // (catches platform-specific oddities like Windows drive prefixes that
    // the char scan above may miss).
    let mut iter = Path::new(session_id).components();
    let first = iter.next();
    if iter.next().is_some() {
        return false;
    }
    matches!(first, Some(std::path::Component::Normal(_)))
}

/// The recordings root a guest runner set for this process
/// ([`set_recordings_root_override`]).
static RECORDINGS_ROOT_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keep every session recording of this process below `root` (Batch K2c): a
/// guest runner (`ah server guest-runner serve`) keeps its session's recording
/// on the guest's own disk, never where a host daemon would. Only the first
/// call takes effect; a host daemon never makes one.
pub fn set_recordings_root_override(root: PathBuf) {
    let _ = RECORDINGS_ROOT_OVERRIDE.set(root);
}

/// The recordings root a guest runner set ([`set_recordings_root_override`]).
pub fn recordings_root_override() -> Option<&'static std::path::Path> {
    RECORDINGS_ROOT_OVERRIDE.get().map(PathBuf::as_path)
}

/// SC8: best-effort recordings directory inside the VM.
///
/// Prefers `/var/lib/ah/recordings/<session_id>` so the recordings
/// outlive the daemon process; falls back to `/tmp/ah-recordings/`
/// when the canonical path is not writable (the SC5 image bakes the
/// directory in, but dev VMs and macOS guests may not).
///
/// Defense-in-depth: unsafe session_ids (traversal tokens, absolute paths,
/// embedded separators, NUL) are redirected to a reserved
/// [`INVALID_SESSION_ID_PLACEHOLDER`] under the recordings root instead of
/// being joined verbatim. Callers should reject the request upstream via
/// [`is_safe_session_id_component`]; this fallback exists so a bug or
/// misrouted RPC that reaches this helper still cannot cause the daemon to
/// create directories or read files outside the recordings root.
///
/// A guest runner's override ([`set_recordings_root_override`]) replaces
/// both roots.
fn pick_recordings_dir(session_id: &str) -> PathBuf {
    let safe_component: &str = if is_safe_session_id_component(session_id) {
        session_id
    } else {
        INVALID_SESSION_ID_PLACEHOLDER
    };
    if let Some(root) = recordings_root_override() {
        let dir = root.join(safe_component);
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    let canonical = PathBuf::from("/var/lib/ah/recordings").join(safe_component);
    if std::fs::create_dir_all(&canonical).is_ok() {
        return canonical;
    }
    let fallback = std::env::temp_dir().join("ah-recordings").join(safe_component);
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// Session-Sharing M15: resolve the executor's on-disk recording path for a
/// session, rejecting unsafe session ids at the RPC boundary (defense in depth
/// on top of `pick_recordings_dir`'s own sanitisation). The in-VM
/// `PassthroughRecorder` writes its PTY recording to `events.ahr` under
/// `pick_recordings_dir(session_id)`, so that is the file the shared M13
/// renderer must read on this node.
fn in_vm_recording_path(session_id: &str) -> Result<PathBuf, PullRpcError> {
    if !is_safe_session_id_component(session_id) {
        return Err(PullRpcError::bad_request(format!(
            "recording rpc: session_id '{session_id}' is not a safe path component"
        )));
    }
    Ok(pick_recordings_dir(session_id).join("events.ahr"))
}

/// Run a blocking M13 render closure off the async runtime and normalise its
/// result: `Ok(Some(_))` is the rendered response, `Ok(None)` (recording not
/// held on this executor) maps to a `not_found` envelope, and a render
/// `ServerError` maps to `internal`.
async fn render_recording_off_thread<T, F>(render: F) -> Result<T, PullRpcError>
where
    T: Send + 'static,
    F: FnOnce() -> ah_rest_server::ServerResult<Option<T>> + Send + 'static,
{
    tokio::task::spawn_blocking(render)
        .await
        .map_err(|e| PullRpcError::internal(format!("recording render task panicked: {e}")))?
        .map_err(|e| PullRpcError::internal(format!("recording render failed: {e}")))?
        .ok_or_else(|| {
            PullRpcError::not_found("recording is not held on this executor".to_string())
        })
}

/// Serialize a rendered M13 recording response into a `RecordingRpcPayload` for
/// the front door to relay verbatim.
fn recording_payload<T: serde::Serialize>(
    session_id: &str,
    rendered: &T,
) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
    let body_json = serde_json::to_string(rendered).map_err(|e| {
        PullRpcError::internal(format!("failed to encode rendered recording body: {e}"))
    })?;
    Ok(ah_executor_control_proto::RecordingRpcPayload {
        session_id: session_id.to_string(),
        body_json,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AhrUploadProgress {
    total_records: usize,
    uploaded_records: usize,
    last_seq: u64,
}

trait AhrFrameEnqueuer {
    fn enqueue_frame(&self, session_id: &str, frame: EncodedFrame);
}

impl AhrFrameEnqueuer for AhrUploader {
    fn enqueue_frame(&self, session_id: &str, frame: EncodedFrame) {
        self.enqueue(session_id, frame);
    }
}

/// SC8: walk the AHR file and stream every record into the uploader.
///
/// Returns the last enqueued sequence number so the caller can issue
/// a matching `finalize` RPC against the host.
async fn upload_ahr_to_host(
    uploader: &AhrUploader,
    session_id: &str,
    ahr_path: &std::path::Path,
    upload_seq: &AtomicU64,
) -> Result<u64, String> {
    Ok(
        upload_ahr_to_host_from_index(uploader, session_id, ahr_path, upload_seq, 0)
            .await?
            .last_seq,
    )
}

async fn upload_ahr_to_host_from_index(
    uploader: &AhrUploader,
    session_id: &str,
    ahr_path: &std::path::Path,
    upload_seq: &AtomicU64,
    start_record_index: usize,
) -> Result<AhrUploadProgress, String> {
    let mut reader = AhrReader::new(ahr_path)
        .map_err(|e| format!("open AHR file {}: {e}", ahr_path.display()))?;
    let records = reader
        .read_all_records()
        .map_err(|e| format!("read records from AHR file {}: {e}", ahr_path.display()))?;

    info!(
        component = "in-vm-local-services",
        session_id,
        ahr = %ahr_path.display(),
        record_count = records.len(),
        "SC8: uploading recorded AHR records to host"
    );

    let progress = enqueue_ahr_records_to_sink(
        uploader,
        session_id,
        records,
        upload_seq,
        start_record_index,
    );
    let last_seq = progress.last_seq;
    if last_seq > 0
        && !uploader
            .wait_until_observed_seq(session_id, last_seq, std::time::Duration::from_secs(5))
            .await
    {
        warn!(
            component = "in-vm-local-services",
            session_id,
            seq = last_seq,
            "SC8: timed out waiting for AHR uploader ingest task to observe enqueued records"
        );
    }
    Ok(progress)
}

fn enqueue_ahr_records_to_sink<S>(
    sink: &S,
    session_id: &str,
    records: Vec<Record>,
    upload_seq: &AtomicU64,
    start_record_index: usize,
) -> AhrUploadProgress
where
    S: AhrFrameEnqueuer + ?Sized,
{
    let total_records = records.len();
    let start_record_index = start_record_index.min(total_records);
    let mut uploaded_records = 0usize;
    let mut last_seq = 0u64;
    for record in records.into_iter().skip(start_record_index) {
        let seq = next_upload_seq(upload_seq);
        last_seq = seq;
        match EncodedFrame::from_record(seq, &record) {
            Ok(frame) => {
                sink.enqueue_frame(session_id, frame);
                uploaded_records += 1;
            }
            Err(err) => {
                warn!(
                    component = "in-vm-local-services",
                    session_id,
                    seq,
                    error = %err,
                    "SC8: failed to encode AHR record for upload; skipping"
                );
            }
        }
    }
    AhrUploadProgress {
        total_records,
        uploaded_records,
        last_seq,
    }
}

fn next_upload_seq(upload_seq: &AtomicU64) -> u64 {
    upload_seq.fetch_add(1, Ordering::SeqCst) + 1
}

struct LiveAhrUploadGuard {
    stop: Arc<AtomicBool>,
    uploaded_records: Arc<AtomicU64>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl LiveAhrUploadGuard {
    async fn stop(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
        }
        self.uploaded_records.load(Ordering::SeqCst) as usize
    }
}

impl Drop for LiveAhrUploadGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn spawn_live_ahr_file_uploader(
    session_id: String,
    ahr_path: PathBuf,
    uploader: Arc<AhrUploader>,
    upload_seq: Arc<AtomicU64>,
) -> LiveAhrUploadGuard {
    let stop = Arc::new(AtomicBool::new(false));
    let uploaded_records = Arc::new(AtomicU64::new(0));
    let handle = tokio::spawn(run_live_ahr_file_uploader(
        session_id,
        ahr_path,
        uploader,
        upload_seq,
        stop.clone(),
        uploaded_records.clone(),
    ));
    LiveAhrUploadGuard {
        stop,
        uploaded_records,
        handle: Some(handle),
    }
}

async fn run_live_ahr_file_uploader(
    session_id: String,
    ahr_path: PathBuf,
    uploader: Arc<AhrUploader>,
    upload_seq: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    uploaded_records: Arc<AtomicU64>,
) {
    while !stop.load(Ordering::SeqCst) {
        let start_record_index = uploaded_records.load(Ordering::SeqCst) as usize;
        match upload_ahr_to_host_from_index(
            uploader.as_ref(),
            &session_id,
            &ahr_path,
            upload_seq.as_ref(),
            start_record_index,
        )
        .await
        {
            Ok(progress) => {
                let previous = uploaded_records.load(Ordering::SeqCst) as usize;
                if progress.total_records > previous {
                    uploaded_records.store(progress.total_records as u64, Ordering::SeqCst);
                }
                if progress.uploaded_records > 0 {
                    debug!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        uploaded_records = progress.uploaded_records,
                        total_records = progress.total_records,
                        "SC8: live-uploaded new AHR records"
                    );
                }
            }
            Err(err) => {
                debug!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    ahr = %ahr_path.display(),
                    error = %err,
                    "SC8: live AHR upload poll did not find a complete readable file yet"
                );
            }
        }
        tokio::time::sleep(LIVE_AHR_UPLOAD_INTERVAL).await;
    }
}

struct NativeSessionUploadGuard {
    stop: Arc<AtomicBool>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

/// The native events already uploaded, by `(path, file offset, record part)`.
/// A record can produce several events, all at its offset
/// ([`ah_agents::session_watchers::SessionFileEvent::record_part`]), so the
/// offset alone would let only the first of them through.
type NativeSessionSeenSet = Arc<AsyncMutex<HashSet<(PathBuf, u64, u32)>>>;
type NativeSessionApiProjectionState =
    Arc<AsyncMutex<HashMap<PathBuf, ah_agents::NativeSessionApiProjector>>>;

fn native_session_replay_cutoff_ms(cutoff: std::time::SystemTime) -> Option<u64> {
    cutoff.duration_since(std::time::UNIX_EPOCH).ok().and_then(|duration| {
        let millis = duration.as_millis();
        (millis <= u64::MAX as u128).then_some(millis as u64)
    })
}

fn native_session_replay_cutoff_from_ms(ms: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)
}

fn native_session_replay_start_offset(
    path: &Path,
    replay_cutoff: Option<std::time::SystemTime>,
    ownership_proven: bool,
) -> u64 {
    // Canonical workspace, stable session ID, and launch-adjacent creation
    // time are stronger ownership evidence than a mutable filesystem mtime.
    // Some guest filesystems can report an older mtime for a newly created
    // source, so do not let that discard history from a proven session.
    if ownership_proven {
        return 0;
    }
    let Some(cutoff) = replay_cutoff else {
        return 0;
    };
    let Ok(metadata) = std::fs::metadata(path) else {
        return 0;
    };
    let modified_after_cutoff =
        metadata.modified().map(|modified| modified >= cutoff).unwrap_or(true);
    if modified_after_cutoff {
        0
    } else {
        metadata.len()
    }
}

fn native_session_filter_replay_events_after_offset(
    events: Vec<ah_agents::session_watchers::SessionFileEvent>,
    replay_start_offset: u64,
) -> Vec<ah_agents::session_watchers::SessionFileEvent> {
    if replay_start_offset == 0 {
        return events;
    }
    events
        .into_iter()
        .filter(|event| event.file_offset >= replay_start_offset)
        .collect()
}

impl NativeSessionUploadGuard {
    async fn stop(mut self) {
        // Let file watchers pick up transcript writes flushed as the agent exits.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            // The worker's shutdown path performs the final native transcript
            // replay. Do not cut it short: a large Codex/Claude JSONL can take
            // longer than a small fixed timeout, and aborting here leaves the
            // host AHR missing late tool/message events.
            if let Err(err) = handle.await {
                warn!(
                    component = "in-vm-local-services",
                    error = %err,
                    "SC8: native session uploader task failed during graceful shutdown"
                );
            }
        }
    }
}

impl Drop for NativeSessionUploadGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

struct NativeSessionUploadConfig {
    session_id: String,
    agent: AgentSoftware,
    session_root: PathBuf,
    expected_cwd: Option<PathBuf>,
    uploader: Arc<AhrUploader>,
    upload_seq: Arc<AtomicU64>,
    drop_target: Option<AgentPrivilegeWrapper>,
}

struct NativeSessionUploadWorker {
    config: NativeSessionUploadConfig,
    stop: Arc<AtomicBool>,
}

fn spawn_native_session_event_uploader(
    config: NativeSessionUploadConfig,
) -> Option<NativeSessionUploadGuard> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_for_task = stop.clone();
    let worker = NativeSessionUploadWorker {
        config,
        stop: stop_for_task,
    };
    let handle = tokio::spawn(async move {
        run_native_session_event_uploader(worker).await;
    });
    Some(NativeSessionUploadGuard {
        stop,
        handle: Some(handle),
    })
}

async fn run_native_session_event_uploader(worker: NativeSessionUploadWorker) {
    // SDS3: the watchers parse the third-party agents' SQLite stores, which a
    // process that holds the history key must never do (the daemon declares
    // `require_isolation`). With a drop target the reader already runs in a
    // child as the agent's user; in an isolated process it runs in a child of
    // the same user when there is none.
    if worker.config.drop_target.is_some() || ah_foreign_helper::isolation_required() {
        run_native_session_event_uploader_via_child(worker).await;
        return;
    }

    use ah_agents::session_watchers::SessionFileWatcher;

    let NativeSessionUploadWorker { config, stop } = worker;
    let NativeSessionUploadConfig {
        session_id,
        agent,
        session_root,
        expected_cwd,
        uploader,
        upload_seq,
        drop_target: _,
    } = config;
    let upload_started_at = std::time::SystemTime::now();
    if !wait_for_native_session_root(&session_id, agent, &session_root, &stop).await {
        return;
    }

    let mut watched = HashSet::new();
    let mut replay_start_offsets = HashMap::new();
    let mut watcher_tasks = Vec::new();
    let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
    let projection_state: NativeSessionApiProjectionState =
        Arc::new(AsyncMutex::new(HashMap::new()));
    while !stop.load(Ordering::SeqCst) {
        let candidates = match find_vm_native_session_files(
            &session_root,
            agent,
            expected_cwd.as_deref(),
            Some(upload_started_at),
            |path| watched.contains(path),
        ) {
            Ok(candidates) => candidates,
            Err(error) => {
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    agent = ?agent,
                    %error,
                    "SC8: native session discovery failed closed"
                );
                stop.store(true, Ordering::SeqCst);
                break;
            }
        };
        for candidate in candidates {
            let ownership_proven = candidate.ownership_proven;
            let path = candidate.path;
            if !watched.insert(path.clone()) {
                continue;
            }

            let mut watcher: Box<dyn SessionFileWatcher> =
                match native_session_watcher(agent, path.clone(), candidate.session_id) {
                    Some(watcher) => watcher,
                    None => continue,
                };
            let replay_start_offset = native_session_replay_start_offset(
                &path,
                Some(upload_started_at),
                ownership_proven,
            );
            replay_start_offsets.insert(path.clone(), replay_start_offset);
            let start_from_end = replay_start_offset > 0;
            let mut rx = match watcher.start(start_from_end).await {
                Ok(rx) => rx,
                Err(err) => {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        agent = ?agent,
                        path = %path.display(),
                        error = %err,
                        "SC8: failed to start native session watcher"
                    );
                    continue;
                }
            };

            info!(
                component = "in-vm-local-services",
                session_id = %session_id,
                agent = ?agent,
                path = %path.display(),
                replay_start_offset,
                start_from_end,
                "SC8: native session watcher uploading live AHR events"
            );
            let session_id_for_events = session_id.clone();
            let uploader_for_events = uploader.clone();
            let upload_seq_for_events = upload_seq.clone();
            let stop_for_events = stop.clone();
            let seen_events_for_events = seen_events.clone();
            let projection_state_for_events = projection_state.clone();
            let path_for_events = path.clone();
            watcher_tasks.push(tokio::spawn(async move {
                while !stop_for_events.load(Ordering::SeqCst) {
                    match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
                        .await
                    {
                        Ok(Some(session_file_event)) => {
                            if let Err(err) = upload_native_session_file_event_once(
                                &uploader_for_events,
                                &session_id_for_events,
                                &upload_seq_for_events,
                                &path_for_events,
                                &seen_events_for_events,
                                &projection_state_for_events,
                                &session_file_event,
                            )
                            .await
                            {
                                warn!(
                                    component = "in-vm-local-services",
                                    session_id = %session_id_for_events,
                                    error = %err,
                                    "SC8: failed to encode native session event for live upload"
                                );
                            }
                        }
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
                // Stopping ends the watcher's polling task (dropping it would
                // too, see `signal_watch_task_stop`). What the watcher still
                // holds is not uploaded from here, because this pass may not
                // have read the file to its end yet; the final replay below
                // reads each file to its end, stops its watcher and uploads
                // everything this pass missed, held records included, in file
                // order.
                let _ = watcher.stop().await;
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }

    for task in watcher_tasks {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
    }

    let replayed = replay_native_session_files(NativeSessionReplayConfig {
        session_id: &session_id,
        agent,
        session_root: &session_root,
        uploader: uploader.as_ref(),
        upload_seq: upload_seq.as_ref(),
        seen_events,
        projection_state,
        replay_cutoff: Some(upload_started_at),
        replay_start_offsets: &replay_start_offsets,
        expected_cwd: expected_cwd.as_deref(),
    })
    .await;
    if replayed > 0 {
        info!(
            component = "in-vm-local-services",
            session_id = %session_id,
            agent = ?agent,
            replayed,
            "SC8: replayed native session events during final recording sweep"
        );
    }
}

async fn run_native_session_event_uploader_via_child(worker: NativeSessionUploadWorker) {
    let NativeSessionUploadWorker { config, stop } = worker;
    let NativeSessionUploadConfig {
        session_id,
        agent,
        session_root,
        expected_cwd,
        uploader,
        upload_seq,
        drop_target,
    } = config;
    let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
    let projection_state: NativeSessionApiProjectionState =
        Arc::new(AsyncMutex::new(HashMap::new()));
    let upload_started_at = std::time::SystemTime::now();
    let replay_cutoff_ms = native_session_replay_cutoff_ms(upload_started_at);
    let mut live_child = match spawn_native_session_events_child(
        agent,
        &session_root,
        NativeSessionEventsMode::Follow,
        drop_target.as_ref(),
        std::process::Stdio::piped(),
        replay_cutoff_ms,
        expected_cwd.as_deref(),
    ) {
        Ok(child) => child,
        Err(err) => {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                agent = ?agent,
                session_root = %session_root.display(),
                error = %err,
                "SC8: failed to spawn dropped native session reader"
            );
            return;
        }
    };

    let Some(stdout) = live_child.stdout.take() else {
        warn!(
            component = "in-vm-local-services",
            session_id = %session_id,
            "SC8: dropped native session reader started without stdout pipe"
        );
        let _ = live_child.start_kill();
        let _ = live_child.wait().await;
        return;
    };
    let stderr_task = live_child.stderr.take().map(|stderr| {
        tokio::spawn(log_native_session_child_stderr(
            session_id.clone(),
            agent,
            stderr,
        ))
    });

    info!(
        component = "in-vm-local-services",
        session_id = %session_id,
        agent = ?agent,
        session_root = %session_root.display(),
        "SC8: native session reader running under dropped agent privileges"
    );

    let mut lines = BufReader::new(stdout).lines();
    while !stop.load(Ordering::SeqCst) {
        match tokio::time::timeout(std::time::Duration::from_millis(200), lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                if let Err(err) = upload_native_session_event_line_once(
                    uploader.as_ref(),
                    &session_id,
                    upload_seq.as_ref(),
                    seen_events.as_ref(),
                    projection_state.as_ref(),
                    &line,
                )
                .await
                {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        error = %err,
                        "SC8: failed to upload native session event from dropped reader"
                    );
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    error = %err,
                    "SC8: failed to read dropped native session reader stdout"
                );
                break;
            }
            Err(_) => {}
        }
    }

    let _ = live_child.start_kill();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), live_child.wait()).await;
    if let Some(task) = stderr_task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
    }

    let replayed = replay_native_session_files_via_child(NativeSessionReplayViaChildConfig {
        session_id: &session_id,
        agent,
        session_root: &session_root,
        uploader: uploader.as_ref(),
        upload_seq: upload_seq.as_ref(),
        seen_events,
        projection_state,
        drop_target: drop_target.as_ref(),
        replay_cutoff_ms,
        expected_cwd: expected_cwd.as_deref(),
    })
    .await;
    if replayed > 0 {
        info!(
            component = "in-vm-local-services",
            session_id = %session_id,
            agent = ?agent,
            replayed,
            "SC8: replayed native session events through dropped agent reader"
        );
    }
}

async fn log_native_session_child_stderr(
    session_id: String,
    agent: AgentSoftware,
    stderr: tokio::process::ChildStderr,
) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        warn!(
            component = "in-vm-local-services",
            session_id = %session_id,
            agent = ?agent,
            message = %line,
            "SC8: dropped native session reader stderr"
        );
    }
}

async fn wait_for_native_session_root(
    session_id: &str,
    agent: AgentSoftware,
    session_root: &Path,
    stop: &AtomicBool,
) -> bool {
    let mut next_log_at = tokio::time::Instant::now() + NATIVE_SESSION_ROOT_WAIT_LOG_INTERVAL;
    while !stop.load(Ordering::SeqCst) {
        if session_root.exists() {
            return true;
        }

        let now = tokio::time::Instant::now();
        if now >= next_log_at {
            debug!(
                component = "in-vm-local-services",
                session_id = %session_id,
                agent = ?agent,
                session_root = %session_root.display(),
                "SC8: still waiting for native session root"
            );
            next_log_at = now + NATIVE_SESSION_ROOT_WAIT_LOG_INTERVAL;
        }

        tokio::time::sleep(NATIVE_SESSION_ROOT_POLL_INTERVAL).await;
    }

    debug!(
        component = "in-vm-local-services",
        session_id = %session_id,
        agent = ?agent,
        session_root = %session_root.display(),
        "SC8: native session uploader stopped before session root appeared"
    );
    false
}

fn agent_software_from_binary(binary: &str) -> Option<AgentSoftware> {
    let file_name = Path::new(binary)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(binary)
        .to_ascii_lowercase();
    match file_name.as_str() {
        "claude" => Some(AgentSoftware::Claude),
        "codex" => Some(AgentSoftware::Codex),
        "gemini" => Some(AgentSoftware::Gemini),
        "goose" => Some(AgentSoftware::Goose),
        "opencode" => Some(AgentSoftware::Opencode),
        "copilot" => Some(AgentSoftware::Copilot),
        _ => None,
    }
}

fn agent_software_from_launch_shape(binary: &str, args: &[String]) -> Option<AgentSoftware> {
    agent_software_from_binary(binary)
        .or_else(|| args.iter().find_map(|arg| agent_software_from_binary(arg)))
}

fn launch_env_value(env_vars: &[(String, String)], key: &str) -> Option<String> {
    env_vars
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
}

fn is_ah_binary_arg(value: &str) -> bool {
    Path::new(value)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "ah" | "ah.exe"))
}

fn launch_shape_invokes_ah_agent_launcher(
    program: &str,
    args: &[String],
    agent: AgentSoftware,
) -> bool {
    let mut words = std::iter::once(program).chain(args.iter().map(String::as_str));
    while let Some(word) = words.next() {
        if !is_ah_binary_arg(word) {
            continue;
        }

        for candidate in words.by_ref() {
            if candidate == "--" {
                break;
            }
            if candidate == agent.cli_arg() {
                return true;
            }
        }
    }
    false
}

fn launch_shape_uses_home_isolation_host(args: &[String]) -> bool {
    args.iter().enumerate().any(|(idx, arg)| {
        arg == "--home-isolation=host"
            || arg.strip_prefix("--home-isolation=") == Some("host")
            || (arg == "--home-isolation" && args.get(idx + 1).is_some_and(|value| value == "host"))
    })
}

fn managed_agent_home_name(agent: AgentSoftware) -> Option<&'static str> {
    match agent {
        AgentSoftware::Claude => Some("claude"),
        AgentSoftware::Codex => Some("codex"),
        AgentSoftware::Goose => Some("goose"),
        AgentSoftware::Opencode => Some("opencode"),
        AgentSoftware::Grok => Some("grok"),
        AgentSoftware::Copilot => Some("copilot"),
        AgentSoftware::AntiGravity => Some("agy"),
        _ => None,
    }
}

fn managed_agent_home_for(agent_home: &Path, agent: AgentSoftware) -> Option<PathBuf> {
    let agent_name = managed_agent_home_name(agent)?;
    let base_dir = std::env::var_os("AH_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| agent_home.join(".agent-harbor"));
    Some(base_dir.join("agents").join(agent_name))
}

fn vm_native_session_watch_root(agent_home: &Path, agent: AgentSoftware) -> Option<PathBuf> {
    match agent {
        AgentSoftware::Claude => Some(agent_home.join(".claude").join("projects")),
        AgentSoftware::Codex => Some(agent_home.join(".codex").join("sessions")),
        AgentSoftware::Goose => {
            Some(agent_home.join(".local").join("share").join("goose").join("sessions"))
        }
        AgentSoftware::Opencode => Some(agent_home.join(".local").join("share").join("opencode")),
        AgentSoftware::Grok => Some(agent_home.join(".grok").join("sessions")),
        AgentSoftware::Copilot => Some(agent_home.join(".copilot").join("session-state")),
        AgentSoftware::AntiGravity => {
            Some(agent_home.join(".gemini").join("antigravity-cli").join("brain"))
        }
        _ => None,
    }
}

fn vm_native_session_watch_root_for_launch(
    agent_home: &Path,
    agent: AgentSoftware,
    program: &str,
    args: &[String],
    env_vars: &[(String, String)],
) -> Option<PathBuf> {
    let uses_ah_launcher = launch_shape_invokes_ah_agent_launcher(program, args, agent);
    let uses_isolated_home = uses_ah_launcher && !launch_shape_uses_home_isolation_host(args);

    if uses_isolated_home {
        return managed_agent_home_for(agent_home, agent)
            .and_then(|managed_home| vm_native_session_watch_root(&managed_home, agent));
    }

    if agent == AgentSoftware::Codex {
        if let Some(codex_home) = launch_env_value(env_vars, "CODEX_HOME") {
            return Some(PathBuf::from(codex_home).join("sessions"));
        }
    }
    if agent == AgentSoftware::AntiGravity {
        if let Some(gemini_dir) = launch_env_value(env_vars, "GEMINI_DIR") {
            return Some(PathBuf::from(gemini_dir).join("antigravity-cli").join("brain"));
        }
    }
    if agent == AgentSoftware::Copilot {
        if let Some(copilot_home) = launch_env_value(env_vars, "COPILOT_HOME") {
            return Some(PathBuf::from(copilot_home).join("session-state"));
        }
    }

    vm_native_session_watch_root(agent_home, agent)
}

/// How a `native-session-events` reader child runs.
#[derive(Debug, Clone, Copy)]
enum NativeSessionEventsMode<'a> {
    /// Keep watching for new files and events (`--follow`).
    Follow,
    /// One pass over the files present now. `pinned` are the paths the live
    /// phase already forwarded events from: the pass reads those rather than
    /// a sibling transcript of the same AntiGravity conversation.
    Snapshot { pinned: &'a [PathBuf] },
}

fn native_session_events_child_command(
    agent: AgentSoftware,
    session_root: &Path,
    mode: NativeSessionEventsMode<'_>,
    replay_cutoff_ms: Option<u64>,
    expected_cwd: Option<&Path>,
) -> Vec<String> {
    let mut command = vec![
        locate_ah_binary().display().to_string(),
        "--log-file".to_string(),
        INTERNAL_HELPER_LOG_FILE.to_string(),
        "server".to_string(),
        "native-session-events".to_string(),
        "--agent".to_string(),
        agent.cli_arg().to_string(),
        "--session-root".to_string(),
        session_root.display().to_string(),
    ];
    match mode {
        NativeSessionEventsMode::Follow => command.push("--follow".to_string()),
        NativeSessionEventsMode::Snapshot { pinned } => {
            // `--flag=value` keeps a path that begins with `-` (the paths come
            // from the dropped reader's own output) from parsing as a flag.
            for path in pinned {
                command.push(format!("--pinned-path={}", path.display()));
            }
        }
    }
    if let Some(replay_cutoff_ms) = replay_cutoff_ms {
        command.push("--replay-cutoff-ms".to_string());
        command.push(replay_cutoff_ms.to_string());
    }
    if let Some(expected_cwd) = expected_cwd {
        command.push("--expected-cwd".to_string());
        command.push(expected_cwd.display().to_string());
    }
    command
}

fn native_session_events_command_parts(
    agent: AgentSoftware,
    session_root: &Path,
    mode: NativeSessionEventsMode<'_>,
    drop_target: Option<&AgentPrivilegeWrapper>,
    replay_cutoff_ms: Option<u64>,
    expected_cwd: Option<&Path>,
) -> (String, Vec<String>) {
    let mut child_command = native_session_events_child_command(
        agent,
        session_root,
        mode,
        replay_cutoff_ms,
        expected_cwd,
    );
    if let Some(target) = drop_target {
        return drop_privs_command_for(target, child_command);
    }
    let program = child_command.remove(0);
    (program, child_command)
}

fn spawn_native_session_events_child(
    agent: AgentSoftware,
    session_root: &Path,
    mode: NativeSessionEventsMode<'_>,
    drop_target: Option<&AgentPrivilegeWrapper>,
    stdout: std::process::Stdio,
    replay_cutoff_ms: Option<u64>,
    expected_cwd: Option<&Path>,
) -> std::io::Result<tokio::process::Child> {
    let (program, args) = native_session_events_command_parts(
        agent,
        session_root,
        mode,
        drop_target,
        replay_cutoff_ms,
        expected_cwd,
    );
    tokio::process::Command::new(program)
        .args(args)
        .stdout(stdout)
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct NativeSessionEventLine {
    path: PathBuf,
    event: ah_agents::session_watchers::SessionFileEvent,
}

async fn run_native_session_events_command(args: NativeSessionEventsArgs) -> anyhow::Result<()> {
    let replay_cutoff = args.replay_cutoff_ms.map(native_session_replay_cutoff_from_ms);
    if args.follow {
        follow_native_session_events_as_json_lines(
            args.agent,
            args.session_root,
            replay_cutoff,
            args.expected_cwd,
        )
        .await
    } else {
        write_native_session_events_snapshot_as_json_lines(
            args.agent,
            &args.session_root,
            replay_cutoff,
            args.expected_cwd.as_deref(),
            &args.pinned_paths,
        )
        .await
    }
}

async fn follow_native_session_events_as_json_lines(
    agent: AgentSoftware,
    session_root: PathBuf,
    replay_cutoff: Option<std::time::SystemTime>,
    expected_cwd: Option<PathBuf>,
) -> anyhow::Result<()> {
    use ah_agents::session_watchers::SessionFileWatcher;

    while !session_root.exists() {
        tokio::time::sleep(NATIVE_SESSION_ROOT_POLL_INTERVAL).await;
    }

    let stdout = Arc::new(AsyncMutex::new(tokio::io::stdout()));
    let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
    let mut watched = HashSet::new();
    let mut replay_start_offsets = HashMap::new();
    let mut watcher_tasks = Vec::new();

    loop {
        let candidates = find_vm_native_session_files(
            &session_root,
            agent,
            expected_cwd.as_deref(),
            replay_cutoff,
            |path| watched.contains(path),
        )
        .map_err(anyhow::Error::msg)?;
        for candidate in candidates {
            let ownership_proven = candidate.ownership_proven;
            let path = candidate.path;
            if !watched.insert(path.clone()) {
                continue;
            }

            let mut watcher: Box<dyn SessionFileWatcher> =
                match native_session_watcher(agent, path.clone(), candidate.session_id) {
                    Some(watcher) => watcher,
                    None => continue,
                };
            let replay_start_offset =
                native_session_replay_start_offset(&path, replay_cutoff, ownership_proven);
            replay_start_offsets.insert(path.clone(), replay_start_offset);
            let mut rx = match watcher.start(replay_start_offset > 0).await {
                Ok(rx) => rx,
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to start native session watcher"
                    );
                    continue;
                }
            };
            let stdout_for_task = stdout.clone();
            let seen_events_for_task = seen_events.clone();
            let path_for_task = path.clone();
            watcher_tasks.push(tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    if !mark_native_session_event_seen(
                        &path_for_task,
                        seen_events_for_task.as_ref(),
                        &event,
                    )
                    .await
                    {
                        continue;
                    }
                    if let Err(err) =
                        write_native_session_event_line(&stdout_for_task, &path_for_task, &event)
                            .await
                    {
                        warn!(
                            path = %path_for_task.display(),
                            error = %err,
                            "failed to write native session event"
                        );
                        break;
                    }
                }
                drop(watcher);
            }));
        }
        watcher_tasks.retain(|task| !task.is_finished());
        tokio::time::sleep(NATIVE_SESSION_ROOT_POLL_INTERVAL).await;
    }
}

async fn write_native_session_events_snapshot_as_json_lines(
    agent: AgentSoftware,
    session_root: &Path,
    replay_cutoff: Option<std::time::SystemTime>,
    expected_cwd: Option<&Path>,
    pinned_paths: &[PathBuf],
) -> anyhow::Result<()> {
    let stdout = Arc::new(AsyncMutex::new(tokio::io::stdout()));
    let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
    for line in collect_native_session_event_lines_once(
        agent,
        session_root,
        seen_events,
        replay_cutoff,
        expected_cwd,
        |path| pinned_paths.iter().any(|pinned| pinned == path),
    )
    .await
    .map_err(anyhow::Error::msg)?
    {
        write_native_session_event_line(&stdout, &line.path, &line.event).await?;
    }
    Ok(())
}

fn native_session_watcher(
    agent: AgentSoftware,
    path: PathBuf,
    pinned_session_id: Option<String>,
) -> Option<Box<dyn ah_agents::session_watchers::SessionFileWatcher>> {
    match agent {
        AgentSoftware::Claude => Some(Box::new(
            ah_agents::session_watchers::ClaudeCodeSessionWatcher::new(path),
        )),
        AgentSoftware::Codex => Some(Box::new(
            ah_agents::session_watchers::CodexSessionWatcher::new(path),
        )),
        AgentSoftware::Goose
            if path.extension().is_some_and(|ext| ext == "db") && pinned_session_id.is_some() =>
        {
            Some(Box::new(
                ah_agents::session_watchers::GooseSessionWatcher::new_pinned(
                    path,
                    pinned_session_id?,
                ),
            ))
        }
        AgentSoftware::Goose => Some(Box::new(
            ah_agents::session_watchers::GooseSessionWatcher::new(path),
        )),
        AgentSoftware::Opencode
            if path.extension().is_some_and(|ext| ext == "db") && pinned_session_id.is_some() =>
        {
            Some(Box::new(
                ah_agents::session_watchers::OpenCodeSessionWatcher::new_pinned(
                    path,
                    pinned_session_id?,
                ),
            ))
        }
        AgentSoftware::Opencode => Some(Box::new(
            ah_agents::session_watchers::OpenCodeSessionWatcher::new(path),
        )),
        AgentSoftware::Grok => Some(Box::new(
            ah_agents::session_watchers::GrokSessionWatcher::new(path),
        )),
        AgentSoftware::Copilot => Some(Box::new(
            ah_agents::session_watchers::CopilotSessionWatcher::new(path),
        )),
        AgentSoftware::AntiGravity => Some(Box::new(
            ah_agents::session_watchers::AntiGravitySessionWatcher::new(path),
        )),
        _ => None,
    }
}

#[derive(Debug)]
struct NativeSessionCandidate {
    path: PathBuf,
    session_id: Option<String>,
    ownership_proven: bool,
}

/// Discover the native session files of `agent` below `root`.
///
/// Every returned candidate gets its own watcher and event stream, so a
/// conversation must appear once: for AntiGravity, which writes the same steps
/// to `transcript_full.jsonl` and the lossy `transcript.jsonl`, the result
/// keeps one transcript per conversation. `is_pinned` names the paths the
/// caller already consumes; a pinned transcript is kept rather than switched
/// to its sibling (see
/// `ah_agents::agy_session::source::keep_one_transcript_per_conversation`).
fn find_vm_native_session_files(
    root: &Path,
    agent: AgentSoftware,
    expected_cwd: Option<&Path>,
    session_start_cutoff: Option<std::time::SystemTime>,
    is_pinned: impl Fn(&Path) -> bool,
) -> Result<Vec<NativeSessionCandidate>, String> {
    let mut files = Vec::new();
    let mut directories = vec![(root.to_path_buf(), 0_usize)];
    let mut scanned_entries = 0_usize;
    while let Some((directory, depth)) = directories.pop() {
        if depth > NATIVE_SESSION_SCAN_DEPTH_LIMIT {
            return Err(format!(
                "native session root {} exceeds the maximum scan depth of {}",
                root.display(),
                NATIVE_SESSION_SCAN_DEPTH_LIMIT
            ));
        }
        let entries = std::fs::read_dir(&directory).map_err(|error| {
            format!(
                "read native session directory {}: {error}",
                directory.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "read native session entry below {}: {error}",
                    directory.display()
                )
            })?;
            scanned_entries = scanned_entries.saturating_add(1);
            if scanned_entries > NATIVE_SESSION_SCAN_ENTRY_LIMIT {
                return Err(format!(
                    "native session root {} exceeds the maximum scan size of {} entries",
                    root.display(),
                    NATIVE_SESSION_SCAN_ENTRY_LIMIT
                ));
            }
            let path = entry.path();
            let file_type = entry.file_type().map_err(|error| {
                format!("inspect native session path {}: {error}", path.display())
            })?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                directories.push((path, depth.saturating_add(1)));
                continue;
            }
            if !file_type.is_file() || !is_vm_native_session_file(&path, agent) {
                continue;
            }
            let shared_sqlite_agent = if path.extension().is_some_and(|ext| ext == "db") {
                match agent {
                    AgentSoftware::Goose => Some(ah_core::observed_events::AgentType::Goose),
                    AgentSoftware::Opencode => Some(ah_core::observed_events::AgentType::OpenCode),
                    _ => None,
                }
            } else {
                None
            };
            let (session_id, ownership_proven) = if let Some(agent_type) = shared_sqlite_agent {
                match (expected_cwd, session_start_cutoff) {
                    (Some(expected_cwd), Some(cutoff)) => {
                        let Some(metadata) = ah_agents::native_session_file_matching_metadata(
                            &path,
                            &agent_type,
                            expected_cwd,
                            cutoff,
                        ) else {
                            continue;
                        };
                        (metadata.session_id, true)
                    }
                    // An explicit unscoped inspection command retains its
                    // historical "latest session" behavior. Production guest
                    // upload always supplies both ownership inputs and can
                    // never enter this branch.
                    (None, None) => (None, false),
                    _ => continue,
                }
            } else {
                if !native_session_file_matches_launch_filters(
                    &path,
                    agent,
                    expected_cwd,
                    session_start_cutoff,
                ) {
                    continue;
                }
                (
                    None,
                    expected_cwd.is_some() && session_start_cutoff.is_some(),
                )
            };
            files.push(NativeSessionCandidate {
                path,
                session_id,
                ownership_proven,
            });
        }
    }
    if agent == AgentSoftware::AntiGravity {
        let kept = ah_agents::agy_session::source::keep_one_transcript_per_conversation(
            files.iter().map(|candidate| candidate.path.clone()).collect(),
            is_pinned,
        )
        .into_iter()
        .collect::<HashSet<_>>();
        files.retain(|candidate| kept.contains(&candidate.path));
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

fn is_vm_native_session_file(path: &Path, agent: AgentSoftware) -> bool {
    let path_str = path.to_string_lossy();
    match agent {
        AgentSoftware::Claude => path.extension().is_some_and(|ext| ext == "jsonl"),
        AgentSoftware::Goose => path.extension().is_some_and(|ext| ext == "jsonl" || ext == "db"),
        AgentSoftware::Codex => {
            path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                (name.starts_with("rollout-") && name.ends_with(".jsonl"))
                    || name.ends_with(".rollout.jsonl")
            })
        }
        AgentSoftware::Opencode => {
            path.extension().is_some_and(|ext| ext == "db")
                || (path.extension().is_some_and(|ext| ext == "json")
                    && path_str.replace('\\', "/").contains("/storage/session/"))
        }
        AgentSoftware::Grok => path.file_name().is_some_and(|name| name == "chat_history.jsonl"),
        AgentSoftware::Copilot => {
            path.file_name().is_some_and(|name| name == "events.jsonl")
                && ah_agents::infer_agent_type_from_path(path)
                    == ah_core::observed_events::AgentType::Copilot
        }
        // Both transcripts of a conversation qualify here; discovery then
        // keeps one per conversation (`keep_one_transcript_per_conversation`).
        AgentSoftware::AntiGravity => ah_agents::agy_session::source::is_agy_transcript_path(path),
        _ => false,
    }
}

fn native_session_file_matches_launch_filters(
    path: &Path,
    agent: AgentSoftware,
    expected_cwd: Option<&Path>,
    session_start_cutoff: Option<std::time::SystemTime>,
) -> bool {
    // The canonical conversion, for the agents whose native session files
    // this upload discovers (`native_session_file_belongs_to_agent`).
    use ah_core::observed_events::AgentType;
    let Some(agent_type) = AgentType::from_software(agent).filter(|agent_type| {
        matches!(
            agent_type,
            AgentType::ClaudeCode
                | AgentType::Codex
                | AgentType::Goose
                | AgentType::OpenCode
                | AgentType::Grok
                | AgentType::Copilot
                | AgentType::AntiGravity
        )
    }) else {
        return expected_cwd.is_none() && session_start_cutoff.is_none();
    };
    match (expected_cwd, session_start_cutoff) {
        (Some(expected_cwd), Some(cutoff)) => {
            ah_agents::native_session_file_matches_launch_filters(
                path,
                &agent_type,
                expected_cwd,
                cutoff,
            )
        }
        // A user-invoked inspection with no ownership scope retains the
        // historical all-sessions behavior. Supplying only half of the scope
        // is ambiguous and fails closed; production guest upload supplies both.
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
fn native_session_timestamp_from_rfc3339(value: &str) -> Option<std::time::SystemTime> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    let millis = u64::try_from(parsed.timestamp_millis()).ok()?;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(millis))
}

struct NativeSessionReplayConfig<'a> {
    session_id: &'a str,
    agent: AgentSoftware,
    session_root: &'a Path,
    uploader: &'a AhrUploader,
    upload_seq: &'a AtomicU64,
    seen_events: NativeSessionSeenSet,
    projection_state: NativeSessionApiProjectionState,
    replay_cutoff: Option<std::time::SystemTime>,
    replay_start_offsets: &'a HashMap<PathBuf, u64>,
    expected_cwd: Option<&'a Path>,
}

async fn replay_native_session_files(config: NativeSessionReplayConfig<'_>) -> usize {
    let mut uploaded = 0usize;
    // The live phase's watched paths are pinned so the final sweep replays
    // the transcript the live watchers forwarded, never its sibling.
    let candidates = match find_vm_native_session_files(
        config.session_root,
        config.agent,
        config.expected_cwd,
        config.replay_cutoff,
        |path| config.replay_start_offsets.contains_key(path),
    ) {
        Ok(candidates) => candidates,
        Err(error) => {
            warn!(
                component = "in-vm-local-services",
                session_id = config.session_id,
                agent = ?config.agent,
                %error,
                "SC8: final native session replay failed closed"
            );
            return 0;
        }
    };
    for candidate in candidates {
        let ownership_proven = candidate.ownership_proven;
        let path = candidate.path;
        let replay_start_offset =
            config.replay_start_offsets.get(&path).copied().unwrap_or_else(|| {
                native_session_replay_start_offset(&path, config.replay_cutoff, ownership_proven)
            });
        match collect_unseen_native_session_file_events(
            config.agent,
            &path,
            candidate.session_id,
            config.seen_events.clone(),
        )
        .await
        {
            Ok(events) => {
                for event in
                    native_session_filter_replay_events_after_offset(events, replay_start_offset)
                {
                    let mut projectors = config.projection_state.lock().await;
                    let projector = projectors.entry(path.clone()).or_default();
                    match upload_native_session_file_event(
                        config.uploader,
                        config.session_id,
                        config.upload_seq,
                        &event,
                        projector,
                    ) {
                        Ok(Some(_)) => uploaded += 1,
                        Ok(None) => {}
                        Err(err) => warn!(
                            component = "in-vm-local-services",
                            session_id = config.session_id,
                            path = %path.display(),
                            error = %err,
                            "SC8: failed to encode native session event during final replay"
                        ),
                    }
                }
            }
            Err(err) => warn!(
                component = "in-vm-local-services",
                session_id = config.session_id,
                path = %path.display(),
                error = %err,
                "SC8: failed to replay native session file during final sweep"
            ),
        }
    }
    uploaded
}

struct NativeSessionReplayViaChildConfig<'a> {
    session_id: &'a str,
    agent: AgentSoftware,
    session_root: &'a Path,
    uploader: &'a AhrUploader,
    upload_seq: &'a AtomicU64,
    seen_events: NativeSessionSeenSet,
    projection_state: NativeSessionApiProjectionState,
    /// The agent's user to read as; `None` reads as this process's user, in a
    /// child all the same (an isolated process never parses the stores).
    drop_target: Option<&'a AgentPrivilegeWrapper>,
    replay_cutoff_ms: Option<u64>,
    expected_cwd: Option<&'a Path>,
}

async fn replay_native_session_files_via_child(
    config: NativeSessionReplayViaChildConfig<'_>,
) -> usize {
    let pinned = native_session_replay_pinned_paths(config.agent, &config.seen_events).await;
    let mut child = match spawn_native_session_events_child(
        config.agent,
        config.session_root,
        NativeSessionEventsMode::Snapshot { pinned: &pinned },
        config.drop_target,
        std::process::Stdio::piped(),
        config.replay_cutoff_ms,
        config.expected_cwd,
    ) {
        Ok(child) => child,
        Err(err) => {
            warn!(
                component = "in-vm-local-services",
                session_id = config.session_id,
                agent = ?config.agent,
                error = %err,
                "SC8: failed to spawn dropped native session replay reader"
            );
            return 0;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        warn!(
            component = "in-vm-local-services",
            session_id = config.session_id,
            "SC8: dropped native session replay reader started without stdout pipe"
        );
        let _ = child.start_kill();
        let _ = child.wait().await;
        return 0;
    };
    let stderr_task = child.stderr.take().map(|stderr| {
        tokio::spawn(log_native_session_child_stderr(
            config.session_id.to_string(),
            config.agent,
            stderr,
        ))
    });
    let mut uploaded = 0usize;
    let mut lines = BufReader::new(stdout).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                match upload_native_session_event_line_once(
                    config.uploader,
                    config.session_id,
                    config.upload_seq,
                    config.seen_events.as_ref(),
                    config.projection_state.as_ref(),
                    &line,
                )
                .await
                {
                    Ok(true) => uploaded += 1,
                    Ok(false) => {}
                    Err(err) => warn!(
                        component = "in-vm-local-services",
                        session_id = config.session_id,
                        error = %err,
                        "SC8: failed to replay native event from dropped reader"
                    ),
                }
            }
            Ok(None) => break,
            Err(err) => {
                warn!(
                    component = "in-vm-local-services",
                    session_id = config.session_id,
                    error = %err,
                    "SC8: failed to read dropped native session replay stdout"
                );
                break;
            }
        }
    }
    match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
        Ok(Ok(status)) if status.success() => {}
        Ok(Ok(status)) => warn!(
            component = "in-vm-local-services",
            session_id = config.session_id,
            status = %status,
            "SC8: dropped native session replay reader exited unsuccessfully"
        ),
        Ok(Err(err)) => warn!(
            component = "in-vm-local-services",
            session_id = config.session_id,
            error = %err,
            "SC8: failed to wait for dropped native session replay reader"
        ),
        Err(_) => {
            let _ = child.start_kill();
            warn!(
                component = "in-vm-local-services",
                session_id = config.session_id,
                "SC8: timed out waiting for dropped native session replay reader"
            );
        }
    }
    if let Some(task) = stderr_task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
    }
    uploaded
}

/// The paths the live phase forwarded events from, which the final snapshot
/// replay must keep reading. Only AntiGravity distinguishes sibling files of
/// one conversation, so other agents pin nothing and keep their historical
/// reader command line.
async fn native_session_replay_pinned_paths(
    agent: AgentSoftware,
    seen_events: &NativeSessionSeenSet,
) -> Vec<PathBuf> {
    if agent != AgentSoftware::AntiGravity {
        return Vec::new();
    }
    seen_events
        .lock()
        .await
        .iter()
        .map(|(path, _, _)| path.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

async fn collect_native_session_event_lines_once(
    agent: AgentSoftware,
    session_root: &Path,
    seen_events: NativeSessionSeenSet,
    replay_cutoff: Option<std::time::SystemTime>,
    expected_cwd: Option<&Path>,
    is_pinned: impl Fn(&Path) -> bool,
) -> Result<Vec<NativeSessionEventLine>, String> {
    let mut lines = Vec::new();
    for candidate in
        find_vm_native_session_files(session_root, agent, expected_cwd, replay_cutoff, is_pinned)?
    {
        let ownership_proven = candidate.ownership_proven;
        let path = candidate.path;
        let replay_start_offset =
            native_session_replay_start_offset(&path, replay_cutoff, ownership_proven);
        let events = collect_unseen_native_session_file_events(
            agent,
            &path,
            candidate.session_id,
            seen_events.clone(),
        )
        .await?;
        lines.extend(
            native_session_filter_replay_events_after_offset(events, replay_start_offset)
                .into_iter()
                .map(|event| NativeSessionEventLine {
                    path: path.clone(),
                    event,
                }),
        );
    }
    Ok(lines)
}

async fn collect_unseen_native_session_file_events(
    agent: AgentSoftware,
    path: &Path,
    pinned_session_id: Option<String>,
    seen_events: NativeSessionSeenSet,
) -> std::result::Result<Vec<ah_agents::session_watchers::SessionFileEvent>, String> {
    let mut watcher = native_session_watcher(agent, path.to_path_buf(), pinned_session_id)
        .ok_or_else(|| format!("no native session watcher available for {agent:?}"))?;
    collect_unseen_native_session_events_from_watcher(watcher.as_mut(), path, seen_events, false)
        .await
}

async fn collect_unseen_native_session_events_from_watcher(
    watcher: &mut dyn ah_agents::session_watchers::SessionFileWatcher,
    path: &Path,
    seen_events: NativeSessionSeenSet,
    start_from_end: bool,
) -> std::result::Result<Vec<ah_agents::session_watchers::SessionFileEvent>, String> {
    let mut rx = watcher
        .start(start_from_end)
        .await
        .map_err(|err| format!("start native session replay watcher: {err}"))?;
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + NATIVE_SESSION_REPLAY_DRAIN_TIMEOUT;
    let drain_result = loop {
        while let Ok(event) = rx.try_recv() {
            if mark_native_session_event_seen(path, seen_events.as_ref(), &event).await {
                events.push(event);
            }
        }

        // The end of the input, not `is_caught_up`: records Claude Code's
        // causal gate still holds wait for a wall-clock limit that may outlast
        // the deadline below. Stopping the watcher releases them, and the
        // drain after the loop collects them (`stop_and_drain`). A record the
        // agent never completed (a last line without its newline, an
        // unfinished OpenCode part) will not complete at the end of a session.
        if watcher.has_read_to_end() {
            break Ok(());
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            break Err(format!(
                "native session replay watcher did not catch up within {:?}: {}",
                NATIVE_SESSION_REPLAY_DRAIN_TIMEOUT,
                path.display()
            ));
        }

        let wait = NATIVE_SESSION_REPLAY_POLL_INTERVAL.min(deadline - now);
        match tokio::time::timeout(wait, rx.recv()).await {
            Ok(Some(event)) => {
                if mark_native_session_event_seen(path, seen_events.as_ref(), &event).await {
                    events.push(event);
                }
            }
            Ok(None) => {
                break Err(format!(
                    "native session replay watcher stopped before catching up: {}",
                    path.display()
                ));
            }
            Err(_) => {}
        }
    };
    if let Err(error) = drain_result {
        let _ = watcher.stop().await;
        return Err(error);
    }
    // Watchers publish events before advancing their progress marker, so the
    // scan's events are queued by now, and stopping releases everything the
    // watcher holds into the channel before it closes.
    let released = ah_agents::session_watchers::stop_and_drain(watcher, &mut rx)
        .await
        .map_err(|err| format!("stop native session replay watcher: {err}"))?;
    for event in released {
        if mark_native_session_event_seen(path, seen_events.as_ref(), &event).await {
            events.push(event);
        }
    }
    Ok(events)
}

async fn mark_native_session_event_seen(
    path: &Path,
    seen_events: &AsyncMutex<HashSet<(PathBuf, u64, u32)>>,
    event: &ah_agents::session_watchers::SessionFileEvent,
) -> bool {
    seen_events
        .lock()
        .await
        .insert((path.to_path_buf(), event.file_offset, event.record_part))
}

async fn upload_native_session_file_event_once(
    uploader: &AhrUploader,
    session_id: &str,
    upload_seq: &AtomicU64,
    path: &Path,
    seen_events: &AsyncMutex<HashSet<(PathBuf, u64, u32)>>,
    projection_state: &AsyncMutex<HashMap<PathBuf, ah_agents::NativeSessionApiProjector>>,
    event: &ah_agents::session_watchers::SessionFileEvent,
) -> std::io::Result<Option<u64>> {
    if !mark_native_session_event_seen(path, seen_events, event).await {
        return Ok(None);
    }
    let mut projectors = projection_state.lock().await;
    let projector = projectors.entry(path.to_path_buf()).or_default();
    upload_native_session_file_event(uploader, session_id, upload_seq, event, projector)
}

async fn upload_native_session_event_line_once(
    uploader: &AhrUploader,
    session_id: &str,
    upload_seq: &AtomicU64,
    seen_events: &AsyncMutex<HashSet<(PathBuf, u64, u32)>>,
    projection_state: &AsyncMutex<HashMap<PathBuf, ah_agents::NativeSessionApiProjector>>,
    line: &str,
) -> std::result::Result<bool, String> {
    let event_line: NativeSessionEventLine =
        serde_json::from_str(line).map_err(|err| format!("parse native event JSON line: {err}"))?;
    let uploaded = upload_native_session_file_event_once(
        uploader,
        session_id,
        upload_seq,
        &event_line.path,
        seen_events,
        projection_state,
        &event_line.event,
    )
    .await
    .map_err(|err| format!("upload native event: {err}"))?
    .is_some();
    Ok(uploaded)
}

async fn write_native_session_event_line(
    stdout: &Arc<AsyncMutex<tokio::io::Stdout>>,
    path: &Path,
    event: &ah_agents::session_watchers::SessionFileEvent,
) -> anyhow::Result<()> {
    let line = serde_json::to_string(&NativeSessionEventLine {
        path: path.to_path_buf(),
        event: event.clone(),
    })?;
    let mut stdout = stdout.lock().await;
    stdout.write_all(line.as_bytes()).await?;
    stdout.write_all(b"\n").await?;
    stdout.flush().await?;
    Ok(())
}

fn upload_native_session_file_event(
    uploader: &AhrUploader,
    session_id: &str,
    upload_seq: &AtomicU64,
    event: &ah_agents::session_watchers::SessionFileEvent,
    projector: &mut ah_agents::NativeSessionApiProjector,
) -> std::io::Result<Option<u64>> {
    let Some(rest_event) = projector.project(event) else {
        return Ok(None);
    };
    let seq = next_upload_seq(upload_seq);
    let record = native_session_rest_event_to_ahr_record(&rest_event, seq)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let frame = EncodedFrame::from_record(seq, &record)?;
    uploader.enqueue(session_id, frame);
    Ok(Some(seq))
}

#[cfg(test)]
fn native_session_file_event_to_ahr_record(
    event: &ah_agents::session_watchers::SessionFileEvent,
    seq: u64,
) -> Result<Option<Record>, serde_json::Error> {
    let mut projector = ah_agents::NativeSessionApiProjector::default();
    native_session_file_event_to_ahr_record_with_projector(event, seq, &mut projector)
}

#[cfg(test)]
fn native_session_file_event_to_ahr_record_with_projector(
    event: &ah_agents::session_watchers::SessionFileEvent,
    seq: u64,
    projector: &mut ah_agents::NativeSessionApiProjector,
) -> Result<Option<Record>, serde_json::Error> {
    let Some(rest_event) = projector.project(event) else {
        return Ok(None);
    };
    native_session_rest_event_to_ahr_record(&rest_event, seq).map(Some)
}

fn native_session_rest_event_to_ahr_record(
    rest_event: &RestSessionEvent,
    seq: u64,
) -> Result<Record, serde_json::Error> {
    let payload = serde_json::to_vec(&rest_event)?;
    Ok(Record::AgentEvent(RecAgentEvent::new(
        now_ns(),
        seq.min(u32::MAX as u64) as u32,
        rest_session_event_kind_tag(rest_event),
        payload,
    )))
}

#[cfg(test)]
fn native_session_file_event_to_rest_event(
    event: &ah_agents::session_watchers::SessionFileEvent,
) -> Option<RestSessionEvent> {
    ah_agents::native_session_file_event_to_api_event(event)
}

fn rest_session_event_kind_tag(event: &RestSessionEvent) -> u8 {
    match event {
        RestSessionEvent::ToolUse(_) | RestSessionEvent::ToolResult(_) => EVENT_TAG_TOOL_EXECUTION,
        RestSessionEvent::FileEdit(_)
        | RestSessionEvent::FileRead(_)
        | RestSessionEvent::Diff(_) => EVENT_TAG_FILE_MODIFICATION,
        RestSessionEvent::UserInput(_) => EVENT_TAG_USER_MESSAGE,
        RestSessionEvent::Status(_)
        | RestSessionEvent::Workspace(_)
        | RestSessionEvent::TurnComplete(_)
        | RestSessionEvent::Orchestration(_)
        | RestSessionEvent::FleetFence(_)
        | RestSessionEvent::FleetHost(_)
        | RestSessionEvent::SessionStarted(_)
        | RestSessionEvent::SessionAwaitingInput(_)
        | RestSessionEvent::SessionResumed(_)
        | RestSessionEvent::SessionEnded(_)
        | RestSessionEvent::ProxyCredentialRotated(_)
        | RestSessionEvent::ProxyRateLimitAbsorbed(_)
        | RestSessionEvent::SpendWarning(_)
        | RestSessionEvent::BudgetCircuitBreakerTripped(_)
        | RestSessionEvent::BudgetOverrideApproved(_)
        | RestSessionEvent::BudgetConstraintExpired(_)
        | RestSessionEvent::DispatcherRestarted(_)
        | RestSessionEvent::AntiHaltingResumeConfirmed(_)
        | RestSessionEvent::SessionLeadershipMigrated(_)
        | RestSessionEvent::AgentQuestion(_)
        | RestSessionEvent::Participant(_)
        | RestSessionEvent::ContextInjection(_)
        | RestSessionEvent::LoginRequired(_)
        | RestSessionEvent::ApprovalRequired(_)
        | RestSessionEvent::SessionWaitingForRateLimitReset(_)
        | RestSessionEvent::SessionRateLimitWaitCompleted(_)
        | RestSessionEvent::SessionAccountSwitched(_)
        | RestSessionEvent::PriorityChanged(_)
        | RestSessionEvent::LlmTrafficCapReached(_)
        | RestSessionEvent::ProxySilence(_)
        | RestSessionEvent::ProxyOverloadHold(_)
        | RestSessionEvent::OverloadResume(_)
        | RestSessionEvent::AntiHalting(_)
        | RestSessionEvent::InvestigationVerdict(_)
        | RestSessionEvent::SessionAwaitingInputKind(_)
        | RestSessionEvent::ProxyRateLimitAbsorbedReason(_)
        | RestSessionEvent::SessionResumedKind(_)
        | RestSessionEvent::SessionActivityObservation(_)
        | RestSessionEvent::SessionGitCommitAttributed(_)
        | RestSessionEvent::SessionPullRequestAttributed(_)
        | RestSessionEvent::SessionRepoInventorySample(_)
        | RestSessionEvent::SessionGitCommitPatchId(_)
        | RestSessionEvent::SessionGitCommitMessageDigest(_)
        | RestSessionEvent::SessionPullRequestMergeObserved(_)
        | RestSessionEvent::SessionPullRequestBaseBranch(_)
        | RestSessionEvent::SessionDeepResearchCompleted(_)
        | RestSessionEvent::AgentSessionReport(_)
        | RestSessionEvent::LlmUsageTiming(_)
        | RestSessionEvent::AgentCacheReport(_)
        // The derived prevented-halts level (PHM-AREQ1), never written to an AHR.
        | RestSessionEvent::PreventedHalts(_)
        | RestSessionEvent::RunnerReport(_)
        | RestSessionEvent::SessionAccountHandoff(_)
        // A command handed to a person and its return (ICH1 D0).
        | RestSessionEvent::CommandHandedToPerson(_)
        | RestSessionEvent::CommandReturned(_)
        // A supervision record (Agent Session Supervision §10.1).
        | RestSessionEvent::SessionSupervision(_) => EVENT_TAG_SESSION_INFO,
        RestSessionEvent::LlmTraffic(_) => EVENT_TAG_AGENT_MESSAGE,
        RestSessionEvent::LinkSpans(_) => EVENT_TAG_LINK_SPANS,
        RestSessionEvent::SubAgent(_) | RestSessionEvent::Delegation(_) => EVENT_TAG_SESSION_INFO,
        RestSessionEvent::Log(_)
        | RestSessionEvent::Error(_)
        | RestSessionEvent::Thought(_)
        | RestSessionEvent::Plan(_)
        | RestSessionEvent::LlmRequest(_)
        | RestSessionEvent::LlmUsage(_)
        | RestSessionEvent::ContextFiles(_) => EVENT_TAG_AGENT_MESSAGE,
    }
}

#[async_trait]
impl LocalServices for InVmLocalServices {
    /// Hosted workspace operations: a hosted task's `.ah/` state and a hosted
    /// session's workspace, confined below the root the server names
    /// ([`crate::server::executor_workspace`]).
    async fn workspace(
        &self,
        session_id: &str,
        root: &str,
        op: ah_executor_control_proto::WorkspaceOp,
    ) -> Result<ah_executor_control_proto::WorkspaceResult, PullRpcError> {
        crate::server::executor_workspace::serve_from(
            &self.workspace,
            &self.request_origin,
            session_id,
            root,
            op,
        )
        .await
    }

    /// Fleet-Session-Archive FSA7: resume an archived session here
    /// ([`crate::server::archived_resume_executor`]). The working directory is
    /// checked against the roots this executor serves and the session's OS
    /// account is decided exactly as for an `ExecuteAgent`.
    async fn resume_agent(
        &self,
        request: ah_executor_control_proto::ResumeAgentRequest,
    ) -> Result<ah_executor_control_proto::ResumeAgentPayload, PullRpcError> {
        let executor = self.vm_id.clone().unwrap_or_else(|| "(this executor)".to_string());
        let workspace = Arc::clone(&self.workspace);
        let check_cwd = move |cwd: &str| workspace.check_agent_cwd(cwd);
        let origin = self.request_origin.clone();
        let secrets = self.workspace.daemon_secrets();
        let runs_as_daemon = move |cwd: &Path| {
            let run_as = session_run_as(Some(cwd), &origin, &secrets)
                .map_err(|err| PullRpcError::session_identity_refused(err.to_string()))?;
            Ok(run_as.drop_target.is_none()
                && (cfg!(unix)
                    || matches!(
                        run_as.spawn_identity,
                        ah_core::session_identity::SpawnIdentity::InheritCallerToken
                    )))
        };
        let context = crate::server::archived_resume_executor::ExecutorResumeContext {
            executor: &executor,
            server_url: self.server_url.as_deref(),
            credentials: self.recording_credentials.as_deref(),
            check_cwd: &check_cwd,
            runs_as_daemon: &runs_as_daemon,
        };
        crate::server::archived_resume_executor::resume_agent_here(&context, request).await
    }

    async fn execute_operation(
        &self,
        request: ah_executor_control_proto::OperationExecutionRequest,
    ) -> Result<ah_executor_control_proto::OperationExitPayload, PullRpcError> {
        match self.operation_runner.as_ref() {
            Some(runner) => runner.execute(request).await,
            None => Err(PullRpcError::not_implemented(
                "execute_operation: this executor does not run operation programs",
            )),
        }
    }

    async fn cancel_operation(&self, session_id: &str) -> Result<(), PullRpcError> {
        match self.operation_runner.as_ref() {
            Some(runner) => {
                runner.cancel(session_id);
                Ok(())
            }
            None => Err(PullRpcError::not_implemented(
                "cancel_operation: this executor does not run operation programs",
            )),
        }
    }

    /// Host mode's answer to `EndSession` (D8): nothing on disk is released.
    /// The session's per-run state (its working-directory registration, its
    /// AgentHarborFS branch handle, its recorder) is released when its agent
    /// exits, and a run still going keeps it. Its workspace, its snapshots and
    /// its recording are kept exactly as before `EndSession` existed: a host
    /// that runs sessions itself never deletes a user's workspace when the
    /// server says the session ended.
    async fn end_session(&self, session_id: &str) -> Result<(), PullRpcError> {
        debug!(
            component = "in-vm-local-services",
            session_id, "the server ended the session; host mode keeps its workspace"
        );
        Ok(())
    }

    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        // SC9: resolve the session's working directory. The map is
        // populated by `execute_agent`. A session that never ran on THIS
        // executor has no workspace here: answering the diff of the default
        // workspace would report another session's changes as its own
        // (Self-Hosted-Fleet M20), so it is not found.
        let cwd = {
            let guard = self.session_workdirs.read().await;
            guard.get(session_id).cloned()
        }
        .ok_or_else(|| {
            PullRpcError::not_found(format!(
                "in-VM diff: session_id={session_id} did not run on this executor, so it has \
                 no workspace here"
            ))
        })?;

        info!(
            component = "in-vm-local-services",
            session_id,
            cwd = %cwd.display(),
            "SC9: get_session_diff via `git diff` against session cwd"
        );

        let diff_text = run_git_diff(&cwd).await.map_err(|err| {
            warn!(
                component = "in-vm-local-services",
                session_id,
                cwd = %cwd.display(),
                error = %err,
                "SC9: `git diff` failed; reporting executor inspection failure"
            );
            PullRpcError::internal(format!(
                "in-VM diff failed for workspace '{}': {err}",
                cwd.display()
            ))
        })?;
        let stat = match run_git_diff_stat(&cwd).await {
            Ok(s) => s,
            Err(err) => {
                debug!(
                    component = "in-vm-local-services",
                    session_id,
                    cwd = %cwd.display(),
                    error = %err,
                    "SC9: `git diff --stat` failed; leaving stat empty"
                );
                String::new()
            }
        };

        // Split on `diff --git` boundaries for the scalar totals, and
        // (SC29 AF 5.2) synthesize per-file `SnapshotDiffFileStat`-shaped
        // entries so `GET /api/v1/sessions/{id}/files` can paginate
        // without the server re-parsing the unified diff.
        let (files_changed, lines_added, lines_removed) = summarize_unified_diff(&diff_text);
        let files = parse_unified_diff_files(&diff_text);

        Ok(SessionDiffPayload {
            session_id: session_id.to_string(),
            from_snapshot_id: "git-head".to_string(),
            to_snapshot_id: "git-worktree".to_string(),
            diff: diff_text,
            stat,
            files_changed,
            lines_added,
            lines_removed,
            files,
        })
    }

    /// SC21 D3: read a tracked file from the branch's HEAD via `git show`.
    ///
    /// `branch_id` is interpreted as a git refname (typically a branch
    /// name or commit SHA). When the file resolves, the response carries
    /// the bytes (base64) and a `snapshot_id` set to the branch's HEAD
    /// commit SHA.
    async fn read_branch_file(
        &self,
        branch_id: &str,
        path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        let rel = safe_in_vm_workspace_relative_path(path)?;
        let path_for_git = relative_path_for_git(&rel);
        let cwd = self.resolve_branch_cwd(branch_id).await?;
        let head = run_git_rev_parse(&cwd, branch_id).await.map_err(|err| {
            PullRpcError::not_found(format!(
                "in-VM read_branch_file: cannot resolve branch '{branch_id}' in {}: {err}",
                cwd.display()
            ))
        })?;
        let bytes = run_git_show(&cwd, &head, &path_for_git).await.map_err(|err| {
            PullRpcError::not_found(format!(
                "in-VM read_branch_file: `git show {head}:{path_for_git}` failed in {}: {err}",
                cwd.display()
            ))
        })?;
        let size_bytes = bytes.len() as u64;
        let bytes_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(BranchFilePayload {
            branch_id: branch_id.to_string(),
            path: path_for_git,
            snapshot_id: head,
            content_type: "application/octet-stream".to_string(),
            size_bytes,
            bytes_b64,
        })
    }

    /// SC21 D3: write a file on the named branch and commit the change.
    ///
    /// Steps:
    ///   1. Checkout the branch (creating it if it doesn't exist; the
    ///      latter falls back to `git checkout -b`).
    ///   2. Write the file contents to disk.
    ///   3. `git add` + `git commit` with a deterministic SC21 subject.
    ///
    /// Returns the new HEAD commit SHA so the host can correlate.
    async fn write_branch_file(
        &self,
        branch_id: &str,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        let rel = safe_in_vm_workspace_relative_path(path)?;
        let path_for_git = relative_path_for_git(&rel);
        let cwd = self.resolve_branch_cwd(branch_id).await?;
        run_git_checkout(&cwd, branch_id).await.map_err(|err| {
            PullRpcError::internal(format!(
                "in-VM write_branch_file: checkout '{branch_id}' failed in {}: {err}",
                cwd.display()
            ))
        })?;

        let bytes_written = bytes.len() as u64;
        write_in_vm_branch_file_bytes(&cwd, &rel, &bytes)?;

        run_git_command(&cwd, &["add", "--", &path_for_git]).await.map_err(|err| {
            PullRpcError::internal(format!(
                "in-VM write_branch_file: `git add {path_for_git}` failed in {}: {err}",
                cwd.display()
            ))
        })?;
        // Commit. -m "..." carries a structured SC21 subject so the
        // history is searchable. We tolerate "nothing to commit" and
        // still resolve the current HEAD so the caller can short-circuit
        // a no-op write without seeing an error.
        let commit_out = run_git_command(
            &cwd,
            &[
                "commit",
                "-q",
                "-m",
                &format!("SC21 write_branch_file: {}", path_for_git),
                "--allow-empty",
            ],
        )
        .await;
        if let Err(err) = commit_out {
            return Err(PullRpcError::internal(format!(
                "in-VM write_branch_file: `git commit` failed in {}: {err}",
                cwd.display()
            )));
        }
        let head_snapshot_id = run_git_rev_parse(&cwd, "HEAD").await.map_err(|err| {
            PullRpcError::internal(format!(
                "in-VM write_branch_file: `git rev-parse HEAD` failed in {}: {err}",
                cwd.display()
            ))
        })?;
        Ok(BranchFileWrittenPayload {
            branch_id: branch_id.to_string(),
            path: path_for_git,
            head_snapshot_id,
            bytes_written,
        })
    }

    /// SC21 D3: enumerate local git branches from `default_cwd` (or
    /// `workspace_path` when supplied). One [`BranchSummary`] per local
    /// ref.
    async fn list_branches(
        &self,
        workspace_path: Option<&str>,
    ) -> Result<BranchesPayload, PullRpcError> {
        let cwd = self.resolve_workspace_cwd(workspace_path).await?;
        let out = run_git_command(
            &cwd,
            &[
                "for-each-ref",
                "--format=%(refname:short)\t%(objectname)",
                "refs/heads",
            ],
        )
        .await
        .map_err(|err| {
            PullRpcError::internal(format!(
                "in-VM list_branches: `git for-each-ref` failed in {}: {err}",
                cwd.display()
            ))
        })?;
        let mut branches = Vec::new();
        for line in out.lines() {
            let mut parts = line.splitn(2, '\t');
            let name = parts.next().unwrap_or("").trim();
            let sha = parts.next().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            branches.push(BranchSummary {
                id: name.to_string(),
                head_snapshot_id: sha.to_string(),
                workspace_path: Some(cwd.display().to_string()),
                session_id: None,
                name: Some(name.to_string()),
            });
        }
        Ok(BranchesPayload { branches })
    }

    /// SC21 D3: branch status — HEAD commit SHA + dirty marker derived
    /// from `git status --porcelain` on the current worktree when the
    /// branch is checked out, otherwise `dirty=false` (we can only
    /// observe staged/unstaged changes on the active branch).
    async fn branch_status(&self, branch_id: &str) -> Result<BranchStatusPayload, PullRpcError> {
        let cwd = self.resolve_branch_cwd(branch_id).await?;
        let head = run_git_rev_parse(&cwd, branch_id).await.map_err(|err| {
            PullRpcError::not_found(format!(
                "in-VM branch_status: cannot resolve '{branch_id}' in {}: {err}",
                cwd.display()
            ))
        })?;
        // Determine dirty only when the requested branch matches the
        // current HEAD (matching by SHA so detached HEADs work).
        let current_head = run_git_rev_parse(&cwd, "HEAD").await.unwrap_or_default();
        let dirty = if current_head == head {
            match run_git_command(&cwd, &["status", "--porcelain"]).await {
                Ok(s) => !s.trim().is_empty(),
                Err(_) => false,
            }
        } else {
            false
        };
        Ok(BranchStatusPayload {
            branch_id: branch_id.to_string(),
            head_snapshot_id: head,
            dirty,
        })
    }

    /// SC21 D3: branch diff — `git diff <against>..<branch_id>` (or
    /// `git diff <branch_id>` when `against` is absent, to surface the
    /// branch's own working-tree changes).
    async fn branch_diff(
        &self,
        branch_id: &str,
        against: Option<&str>,
    ) -> Result<BranchDiffPayload, PullRpcError> {
        let cwd = self.resolve_branch_cwd(branch_id).await?;
        let to = run_git_rev_parse(&cwd, branch_id).await.map_err(|err| {
            PullRpcError::not_found(format!(
                "in-VM branch_diff: cannot resolve '{branch_id}' in {}: {err}",
                cwd.display()
            ))
        })?;
        let (diff, stat, from_id) = if let Some(against) = against {
            let from = run_git_rev_parse(&cwd, against).await.map_err(|err| {
                PullRpcError::not_found(format!(
                    "in-VM branch_diff: cannot resolve '{against}' in {}: {err}",
                    cwd.display()
                ))
            })?;
            let range = format!("{from}..{to}");
            let diff = run_git_command(&cwd, &["diff", &range]).await.unwrap_or_default();
            let stat = run_git_command(&cwd, &["diff", "--stat", &range]).await.unwrap_or_default();
            (diff, stat, from)
        } else {
            let diff = run_git_command(&cwd, &["diff", &to]).await.unwrap_or_default();
            let stat = run_git_command(&cwd, &["diff", "--stat", &to]).await.unwrap_or_default();
            (diff, stat, String::new())
        };
        let (files_changed, lines_added, lines_removed) = summarize_unified_diff(&diff);
        let files = parse_unified_diff_files(&diff);
        Ok(BranchDiffPayload {
            branch_id: branch_id.to_string(),
            from_snapshot_id: from_id,
            to_snapshot_id: to,
            diff,
            stat,
            files_changed,
            lines_added,
            lines_removed,
            files,
        })
    }

    /// SC21 D3: per-path session diff (mirrors `get_session_diff` but
    /// scoped to one path). Uses the same `session_workdirs` map as
    /// `get_session_diff`.
    async fn get_session_diff_path(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionDiffPathPayload, PullRpcError> {
        let cwd = {
            let guard = self.session_workdirs.read().await;
            guard.get(session_id).cloned()
        }
        .or_else(|| self.default_cwd.clone())
        .ok_or_else(|| {
            PullRpcError::not_found(format!(
                "in-VM get_session_diff_path: no working directory registered for \
                 session_id={session_id}"
            ))
        })?;
        let rel = safe_in_vm_workspace_relative_path(path)?;
        let path_for_git = relative_path_for_git(&rel);
        let diff = run_git_diff_path(&cwd, &path_for_git).await.map_err(|err| {
            warn!(
                component = "in-vm-local-services",
                session_id,
                cwd = %cwd.display(),
                path = %path_for_git,
                error = %err,
                "SC21: path-scoped `git diff` failed; reporting executor inspection failure"
            );
            PullRpcError::internal(format!(
                "in-VM path diff failed for workspace '{}' path '{}': {err}",
                cwd.display(),
                path_for_git
            ))
        })?;
        Ok(SessionDiffPathPayload {
            session_id: session_id.to_string(),
            path: path_for_git,
            diff,
        })
    }

    async fn read_session_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionFilePayload, PullRpcError> {
        let cwd = {
            let guard = self.session_workdirs.read().await;
            guard.get(session_id).cloned()
        }
        .or_else(|| self.default_cwd.clone())
        .ok_or_else(|| {
            PullRpcError::not_found(format!(
                "in-VM read_session_file: no working directory registered for \
                 session_id={session_id}"
            ))
        })?;
        let rel = safe_in_vm_workspace_relative_path(path)?;
        let path_for_git = relative_path_for_git(&rel);
        let bytes = read_regular_file_no_follow_for_session(
            &cwd,
            &rel,
            unix_drop_target_for(Some(&cwd))
                .map_err(PullRpcError::session_identity_refused)?
                .as_ref(),
        )
        .await?;
        let head = run_git_rev_parse(&cwd, "HEAD").await.unwrap_or_else(|_| "git-worktree".into());
        let size_bytes = bytes.len() as u64;
        let content_type = if std::str::from_utf8(&bytes).is_ok() {
            "text/plain; charset=utf-8"
        } else {
            "application/octet-stream"
        }
        .to_string();
        let bytes_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(SessionFilePayload {
            session_id: session_id.to_string(),
            path: path_for_git,
            snapshot_id: head,
            content_type,
            size_bytes,
            bytes_b64,
        })
    }

    /// SC21 D3: session logs surfaced from the in-VM recorder's AHR
    /// file. Each [`AhrEvent::AgentEvent`] becomes one
    /// [`SessionLogEntry`]; PTY data, snapshots, and resize records are
    /// excluded (they are streamed via the SSE event channel).
    ///
    /// `since` / `until` bound the entries' `event_idx`; `limit` caps
    /// the result count. `next_since` carries the highest emitted
    /// `event_idx` so the host can paginate.
    async fn get_session_logs(
        &self,
        session_id: &str,
        since: Option<u64>,
        until: Option<u64>,
        limit: Option<u32>,
    ) -> Result<SessionLogsPayload, PullRpcError> {
        // Reject session_ids that would escape the recordings root before we
        // read files off disk. `pick_recordings_dir` still sanitises in
        // defense-in-depth, but rejecting at the RPC boundary keeps the
        // error surface clear and matches the parallel guard on the host
        // ah-daemon side (see faddf6c75).
        if !is_safe_session_id_component(session_id) {
            return Err(PullRpcError::bad_request(format!(
                "get_session_logs: session_id '{session_id}' is not a safe path component"
            )));
        }
        let ahr_path = pick_recordings_dir(session_id).join("events.ahr");
        if !ahr_path.exists() {
            return Ok(SessionLogsPayload {
                session_id: session_id.to_string(),
                entries: Vec::new(),
                next_since: None,
            });
        }
        let ahr_path_clone = ahr_path.clone();
        let records = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let mut reader = AhrReader::new(&ahr_path_clone)
                .map_err(|e| format!("open AHR file {}: {e}", ahr_path_clone.display()))?;
            reader
                .read_all_records()
                .map_err(|e| format!("read AHR records from {}: {e}", ahr_path_clone.display()))
        })
        .await
        .map_err(|e| PullRpcError::internal(format!("ahr read task panicked: {e}")))?
        .map_err(PullRpcError::internal)?;

        let mut entries: Vec<SessionLogEntry> = Vec::new();
        let mut next_since: Option<u64> = None;
        let limit = limit.map(|n| n as usize);
        for record in records {
            if let ah_recorder::format::Record::AgentEvent(rec) = record {
                let idx_u64 = rec.event_idx as u64;
                if let Some(since) = since {
                    if idx_u64 <= since {
                        continue;
                    }
                }
                if let Some(until) = until {
                    if idx_u64 > until {
                        continue;
                    }
                }
                let payload_b64 = base64::engine::general_purpose::STANDARD.encode(&rec.payload);
                entries.push(SessionLogEntry {
                    event_idx: idx_u64,
                    timestamp_us: rec.header.ts_ns / 1_000,
                    kind: format!("agent_event_tag_{}", rec.event_kind_tag),
                    payload_b64,
                });
                next_since = Some(idx_u64);
                if let Some(limit) = limit {
                    if entries.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(SessionLogsPayload {
            session_id: session_id.to_string(),
            entries,
            next_since,
        })
    }

    /// Session-Sharing M15: render the terminal snapshot-moment index for a
    /// session whose recording this executor holds on disk. Runs the SAME M13
    /// read+replay+render path the front-door REST handler uses
    /// (`ah_rest_server::handlers::recording_rpc`), pointed at the executor's
    /// on-disk recording under `pick_recordings_dir(session_id)/events.ahr` —
    /// the file the in-VM `PassthroughRecorder` writes (see [`Self::execute_agent`]).
    async fn get_recording_moments(
        &self,
        session_id: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        let path = in_vm_recording_path(session_id)?;
        let session_id_owned = session_id.to_string();
        let rendered = render_recording_off_thread(move || {
            ah_rest_server::handlers::recording_rpc::render_moment_index_from_file(
                &path,
                &session_id_owned,
            )
        })
        .await?;
        recording_payload(session_id, &rendered)
    }

    /// Session-Sharing M15: seek-at-moment against the executor-held recording.
    /// `request_json` is a serialized [`ah_rest_api_contract::RecordingSeekRequest`].
    async fn recording_seek(
        &self,
        session_id: &str,
        request_json: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        let request: ah_rest_api_contract::RecordingSeekRequest =
            serde_json::from_str(request_json).map_err(|e| {
                PullRpcError::bad_request(format!("recording_seek: undecodable request json: {e}"))
            })?;
        let path = in_vm_recording_path(session_id)?;
        let session_id_owned = session_id.to_string();
        let rendered = render_recording_off_thread(move || {
            ah_rest_server::handlers::recording_rpc::render_seek_from_file(
                &path,
                &session_id_owned,
                &request,
            )
        })
        .await?;
        recording_payload(session_id, &rendered)
    }

    /// Session-Sharing M15: bounded history range from the executor-held
    /// recording. `query_json` is a serialized
    /// [`ah_rest_api_contract::RecordingHistoryQuery`].
    async fn get_recording_history(
        &self,
        session_id: &str,
        query_json: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        let query: ah_rest_api_contract::RecordingHistoryQuery = serde_json::from_str(query_json)
            .map_err(|e| {
            PullRpcError::bad_request(format!(
                "get_recording_history: undecodable query json: {e}"
            ))
        })?;
        let path = in_vm_recording_path(session_id)?;
        let session_id_owned = session_id.to_string();
        let rendered = render_recording_off_thread(move || {
            ah_rest_server::handlers::recording_rpc::render_history_from_file(
                &path,
                &session_id_owned,
                &query,
            )
        })
        .await?;
        recording_payload(session_id, &rendered)
    }

    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        let acp_agent_cmd = acp_agent_cmd_for_request(&request)?;
        // A hosted deployment places `taskExecutor.engine: "manager-harness"`
        // work here as the `manager-harness` agent: this executor runs the
        // harness, never the hosted server.
        let manager_harness = if request.agent == ah_executor_control_proto::MANAGER_HARNESS_AGENT {
            Some(manager_harness_node(&ah_domain_types::NodejsInterpreter::Auto).await?)
        } else {
            None
        };
        let binary = if acp_agent_cmd.is_some() {
            locate_ah_binary().display().to_string()
        } else if let Some(nodejs) = manager_harness.as_ref() {
            nodejs.path.display().to_string()
        } else {
            resolve_agent_binary(request.agent)
        };
        // Enabled-Practices EP2: the session's server-assembled prompt,
        // verified and delivered unchanged before anything is prepared. An
        // external ACP agent has no system-prompt channel (the snapshot rides
        // its first user turn, as `ah acp client --prompt-snapshot` delivers
        // it); the manager harness is never sent one.
        let delivery_agent = if acp_agent_cmd.is_some() {
            Some(AgentSoftware::Acp)
        } else if manager_harness.is_some() {
            None
        } else {
            agent_software_from_binary(&binary).or_else(|| request.agent.parse().ok())
        };
        let delivered =
            deliver_prompt_snapshot(request.prompt_snapshot, delivery_agent, request.prompt)?;
        let vm_id = self.vm_id.clone().unwrap_or_else(|| "unknown-vm".to_string());
        // The session the request names, if any: the fallback id below names
        // no real session, so it is never bound as the agent's `AH_SESSION_ID`.
        let requested_session_id = request.session_id.as_ref().map(ToString::to_string);
        let session_id = request
            .session_id
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("vm-session-{vm_id}"));
        // The daemon writes recordings under `pick_recordings_dir(session_id)`
        // (which the SC8 recorder later opens for appends) and re-uses this id
        // as a HashMap key for in-flight session state. Reject inputs that
        // would escape the recordings root before any of that happens; the
        // corresponding guard on the host ah-daemon side landed in faddf6c75.
        if !is_safe_session_id_component(&session_id) {
            return Err(PullRpcError::bad_request(format!(
                "execute_agent: session_id '{session_id}' is not a safe path component"
            )));
        }
        info!(
            component = "in-vm-local-services",
            agent = %binary,
            session_id = %session_id,
            cwd = ?request.cwd,
            model = ?request.model,
            non_interactive = request.non_interactive,
            has_prompt = request.prompt.is_some(),
            server_url = ?self.server_url,
            "SC8: execute_agent — spawning agent under PassthroughRecorder"
        );

        // A `cwd` the server names is checked like a hosted workspace root
        // before anything is prepared or spawned in it: never one of this
        // daemon's own directories, always inside the roots it serves
        // (`specs/Executor-Enrollment.md` §6.9). The configured default is the
        // daemon's own choice.
        if let Some(cwd) = request.cwd {
            self.workspace.check_agent_cwd(cwd)?;
        }
        let raw_cwd = request.cwd.map(PathBuf::from).or_else(|| self.default_cwd.clone());
        // An ACP agent is started through `ah acp client`, which asks this for
        // itself. The caller is on another computer: it is told no path of this one.
        if acp_agent_cmd.is_none() {
            if let Err(refusal) = crate::shield_refusal::refuse_an_agent_without_the_proxy(
                raw_cwd.as_deref(),
                "an executor",
            ) {
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    "execute_agent refused: {refusal:#}"
                );
                return Err(PullRpcError::bad_request(
                    "execute_agent: the settings of the computer that runs the session, or of its \
                     checkout, ask for secret shielding, which a session placed there does not \
                     get; nothing was started",
                ));
            }
        }

        // SC31: when the host's launch request asked for an AgentHarborFS-
        // backed workspace, materialise a CoW branch and pivot the
        // agent's cwd to its `/branches/<id>/...` exec path. Failures
        // and missing-daemon scenarios fall back to the raw cwd so
        // the SC21-E1/E2 drop-privs path keeps working on substrates
        // without a baked daemon (lightest-weight path is preserved).
        let mut cwd_override = raw_cwd.clone();
        let agentharborfs_request = request.fs_snapshots.and_then(parse_agentharborfs_request);
        if let (Some((_kind, mode)), Some(ref base_cwd)) = (agentharborfs_request, &raw_cwd) {
            match prepare_agentharborfs_session(base_cwd, mode) {
                Ok(Some(session)) => {
                    let token = &session.workspace.cleanup_token;
                    let shim = crate::sandbox::find_agentharborfs_interpose_shim();
                    if let Err(refusal) = refuse_unbound_guest_agent(
                        token,
                        shim.as_deref(),
                        sessions_start_through_sudo(),
                        base_cwd,
                        std::env::consts::OS,
                    ) {
                        let removed = match session.provider.cleanup(token) {
                            Ok(()) => String::new(),
                            Err(error) => format!("; its branch could not be removed: {error}"),
                        };
                        return Err(PullRpcError::internal(format!("{refusal:#}{removed}")));
                    }
                    cwd_override = Some(session.workspace.exec_path.clone());
                    info!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        from = %base_cwd.display(),
                        to = %session.workspace.exec_path.display(),
                        provider = ?session.provider.kind(),
                        "SC31: pivoting agent cwd onto AgentHarborFS branch"
                    );
                    self.agentharborfs_sessions.write().await.insert(session_id.clone(), session);
                }
                Ok(None) => {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        cwd = %base_cwd.display(),
                        mode = ?mode,
                        "SC31: AgentHarborFS requested but daemon unreachable; falling back to raw cwd"
                    );
                }
                Err(err) => {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        cwd = %base_cwd.display(),
                        mode = ?mode,
                        error = %err,
                        "SC31: AgentHarborFS preparation failed; falling back to raw cwd"
                    );
                }
            }
        } else if let Some(req_kind) = request.fs_snapshots {
            // Honour the request even when it's git/disable so the
            // log line lines up with what the host asked for; the
            // git-backed methods on this service already do the
            // right thing.
            debug!(
                component = "in-vm-local-services",
                session_id = %session_id,
                fs_snapshots = req_kind,
                "SC31: non-AgentHarborFS snapshot kind requested; using raw cwd + git-backed branch ops"
            );
        }

        // SC9: register the session's working directory so a later
        // `get_session_diff` call can run `git diff` against the
        // same path the agent ran in. We record `cwd_override` (the
        // post-default path) so even an inherited-cwd run is still
        // resolvable as long as `default_cwd` was configured.
        if let Some(ref cwd) = cwd_override {
            self.session_workdirs.write().await.insert(session_id.clone(), cwd.clone());
            debug!(
                component = "in-vm-local-services",
                session_id = %session_id,
                cwd = %cwd.display(),
                "SC9: recorded session working directory for later get_session_diff"
            );
        }

        // Build the recorder config. Most fields are inherited from
        // `PassthroughRecorderConfig::default()`; only the agent-shape
        // ones get explicit values.
        let recordings_dir = pick_recordings_dir(&session_id);
        let ahr_path = recordings_dir.join("events.ahr");
        let recordings_root = recordings_dir.parent().unwrap_or(&recordings_dir).to_path_buf();
        let upload_seq = Arc::new(AtomicU64::new(0));
        let (live_uploader, uploader_init_error): (Option<Arc<AhrUploader>>, Option<String>) =
            if let Some(ref url) = self.server_url {
                let uploader = match self.recording_credentials.as_ref() {
                    // Self-Hosted-Fleet M5: the enrollment's own credential,
                    // scoped by the hub to this one session.
                    Some(credentials) => {
                        let credential = credentials.for_session(&session_id);
                        let initial = credential.initial().await;
                        let renewal: Arc<dyn ah_rest_client::CredentialRenewal> = credential;
                        AhrUploader::new_with_renewal(url, recordings_root, initial, renewal)
                    }
                    None => AhrUploader::new(url, recordings_root),
                };
                match uploader {
                    Ok(uploader) => (Some(Arc::new(uploader)), None),
                    Err(err) => {
                        warn!(
                            component = "in-vm-local-services",
                            session_id = %session_id,
                            server_url = %url,
                            error = %err,
                            "SC8: failed to construct AhrUploader; recording stays VM-local only"
                        );
                        (
                            None,
                            Some(format!("AhrUploader construction failed for {url}: {err}")),
                        )
                    }
                }
            } else {
                (None, None)
            };

        // The recorder's PTY is created in its own thread — match the
        // host terminal size if we can sniff it, otherwise fall back
        // to a reasonable default.
        let (cols, rows) = (120u16, 40u16);

        // Pass the working directory via PWD so codex / claude / etc.
        // pick it up at startup. PassthroughRecorder spawns through
        // portable-pty which inherits the daemon's CWD; explicitly
        // setting PWD + chdir-by-env-var means the agent sees the
        // requested workdir without us having to change the daemon's
        // own process state.
        let mut env_vars: Vec<(String, String)> = Vec::new();
        if let Some(ref cwd) = cwd_override {
            env_vars.push(("PWD".to_string(), cwd.display().to_string()));
        }

        // SC21 E1+E2: when the recorder runs inside the in-VM
        // enrollment daemon (uid ah-enroll, HOME=/var/empty), and the
        // image bake created an `agent` user, set HOME / USER /
        // LOGNAME in the spawned env so codex / claude / … create
        // their per-user state under `/home/agent/` instead of
        // `/var/empty/` (where it fails `EACCES`). The actual uid
        // switch happens via the `ah server drop-privs-exec` wrapper
        // below — but even when the wrapper is skipped (test sandbox
        // running as the developer's uid), pinning HOME prevents
        // codex's `$HOME/.codex/state_5.sqlite` open from inheriting
        // the daemon's bogus value.
        // Decide, before anything is spawned, which OS user this session runs
        // as (`specs/Executor-Enrollment.md` §2.3.3): configuration first
        // (authoritative; on Unix the built-in `agent` account when no layer
        // sets it), then the requesting user for a local request, then, for a
        // remote request, the workspace owner, logged as the inference it is.
        // The daemon's own account is never the answer: a failure here is a
        // refusal, and no agent is spawned at all.
        let SessionRunAs {
            spawn_identity,
            drop_target,
        } = session_run_as(
            cwd_override.as_deref(),
            &self.request_origin,
            &self.workspace.daemon_secrets(),
        )
        .map_err(|err| PullRpcError::session_identity_refused(err.to_string()))?;
        #[cfg(unix)]
        if let Some(identity) = spawn_identity.resolved() {
            if identity.source().is_inference() {
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    user = %identity.user(),
                    source = %identity.source().tag(),
                    inferred = true,
                    "M13: {}",
                    identity.record_line()
                );
            } else {
                info!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    user = %identity.user(),
                    source = %identity.source().tag(),
                    inferred = false,
                    "M13: {}",
                    identity.record_line()
                );
            }
        }
        if let Some(ref target) = drop_target {
            // M13: name the account the wrapper actually drops to rather
            // than the literal "agent" — identical output when
            // `agent-session-user` is unset, correct when it is set.
            let (user, home) = match target {
                AgentPrivilegeWrapper::DirectDrop { user, home }
                | AgentPrivilegeWrapper::SudoDrop { user, home } => (user, home),
            };
            env_vars.push(("HOME".to_string(), home.display().to_string()));
            env_vars.push(("USER".to_string(), user.clone()));
            env_vars.push(("LOGNAME".to_string(), user.clone()));
        }

        // Self-Hosted-Fleet M14: a session the hub names no working directory
        // for (a task without a repository) and that this executor has no
        // default checkout for runs in a scratch workspace of its own,
        // created now as the identity the session runs as, rather than in
        // whatever directory this daemon happens to run in.
        if cwd_override.is_none() {
            let scratch =
                create_executor_scratch_workspace(&session_id, drop_target.as_ref()).await?;
            info!(
                component = "in-vm-local-services",
                session_id = %session_id,
                workspace = %scratch.display(),
                "the session names no working directory; it runs in a scratch workspace"
            );
            env_vars.push(("PWD".to_string(), scratch.display().to_string()));
            self.session_workdirs.write().await.insert(session_id.clone(), scratch.clone());
            cwd_override = Some(scratch);
        }

        // A program of Cursor CLI's name must answer as Cursor CLI, asked as
        // the session starts it, before any file or variable of the session
        // reaches it; the session starts the program that answered.
        let binary = session_spawn::ensure_placed_program_is_cursor_cli(
            binary,
            drop_target.as_ref(),
            &spawn_identity,
            cwd_override.as_deref(),
        )
        .await?;

        let agent_home = agent_home_for_credentials(drop_target.as_ref());
        if !request.credential_files.is_empty() {
            install_remote_credential_files(
                request.credential_files,
                &agent_home,
                drop_target.as_ref(),
            )
            .await?;
            info!(
                component = "in-vm-local-services",
                session_id = %session_id,
                home = %agent_home.display(),
                credential_file_count = request.credential_files.len(),
                "SC32: installed scoped remote credential files"
            );
        }
        // EX4/D6: materialize the delivered Extra set into the agent HOME on
        // this remote executor. The launcher carried the non-secret,
        // per-agent-translated skill/MCP bundle in AH_EXTRAS_BUNDLE_BASE64
        // (relayed as `docker run --env`, forwarded through the enrollment
        // command's env allowlist). Unpack it into the agent HOME where the
        // agent reads it, writing each file through the SAME privilege-aware
        // writer as scoped credential files. Credentials are NOT in the bundle
        // (they ride the vault sync); fail-closed on a malformed bundle.
        if let Ok(bundle_env) = std::env::var(crate::agent::extensions_remote::EXTRAS_BUNDLE_ENV) {
            if !bundle_env.trim().is_empty() {
                let count =
                    install_remote_extras_bundle(&bundle_env, &agent_home, drop_target.as_ref())
                        .await?;
                info!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    home = %agent_home.display(),
                    extra_file_count = count,
                    "EX4/D6: materialized delivered Extras into the agent HOME"
                );
            }
        }
        let credential_env = scoped_credential_env(request.credential_env, &agent_home);
        let remote_llm_proxy_guest = is_remote_llm_proxy_guest_session(&credential_env);
        if !credential_env.is_empty() {
            env_vars.extend(credential_env);
            info!(
                component = "in-vm-local-services",
                session_id = %session_id,
                credential_env_count = request.credential_env.len(),
                "SC32: attached scoped remote credential env"
            );
        }
        ensure_agent_git_identity_env(&mut env_vars);
        let withheld_env =
            bind_placed_session_identity_env(&mut env_vars, requested_session_id.as_deref());
        apply_agent_launch_env_overrides(&mut env_vars, &binary, request.non_interactive);
        if self.agentharborfs_sessions.read().await.contains_key(&session_id) {
            propagate_agentharborfs_interpose_launch_env(&mut env_vars, &session_id);
        }
        // The in-VM launch chain may execute scripts with
        // `#!/usr/bin/env bash` before the cached devshell has a chance to
        // source its environment. Systemd services and sudo frequently carry a
        // minimal PATH, so pin a known runtime PATH after scoped credential env
        // is attached and prevent a credential payload from overriding it.
        env_vars.retain(|(key, _)| key != "PATH");
        let inherited_path = std::env::var("PATH").ok();
        env_vars.push((
            "PATH".to_string(),
            agent_runtime_path_env(inherited_path.as_deref()),
        ));

        // SC17: probe for the image-baked MITM CA + command-trace shim
        // so we can extend the recording stack to byte-for-byte parity
        // with the local one. When either piece is absent the recorder
        // degrades to PTY-only recording with a structured log line:
        // the host UI's snapshot indicator still works; only the
        // LlmRequest / CommandExecuted AHR events are missing.
        let mitm_decision = probe_mitm_ca();
        let trace_shim_path = probe_trace_shim();
        let mitm_proxy_listen: Option<SocketAddr> = match &mitm_decision {
            MitmActivationDecision::Activate { .. } => {
                // The actual env-var set (provider base URLs + per-
                // session CA path overrides) is built inside
                // `spawn_session_mitm_proxy` against the FRESH CA the
                // proxy generates per session. The baked CA stays in
                // /etc/ssl/certs/... as a system-trust-store fallback;
                // the per-session env vars cover the Node / Codex /
                // curl clients that bypass the system store.
                Some(allocate_mitm_proxy_addr())
            }
            MitmActivationDecision::NotConfigured => {
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    "SC17: image trust store is missing the MITM CA marker; \
                     skipping MITM proxy injection. The recorder will run \
                     PTY-only — LlmRequest AHR events will not be captured."
                );
                None
            }
            MitmActivationDecision::AuditFailed { reason } => {
                // SC29 (AF 1.3): fail closed. A baked CA exists but the
                // pinned fingerprint does not match the live trust store
                // (or an input is malformed) — activating MITM here would
                // present a CA the agent's TLS clients do not trust, or
                // worse trust a tampered CA. Stay PTY-only and surface why.
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    reason = %reason,
                    "SC29 (AF 1.3): MITM CA audit failed; failing closed and \
                     skipping MITM proxy injection (PTY-only recording)."
                );
                None
            }
        };
        let _ = default_mitm_proxy_env; // kept for the dispatcher's import set; the
        // canonical env-var construction now lives in
        // `spawn_session_mitm_proxy`.
        if trace_shim_path.is_none() {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                "SC17: command-trace shim missing at /usr/local/lib/ah-trace-shim.{{so,dylib}}; \
                 CommandExecuted AHR events will not be captured."
            );
        }

        // SC21 A2: when the trace shim is installed, allocate a
        // per-session UDS path and spawn a CommandTraceServer that
        // writes shim events to a sidecar AHR (`cmdtrace.ahr`) in the
        // same recordings dir. The shim discovers the socket via
        // `AH_CMDTRACE_SOCKET` injected through `env_vars`.
        let cmdtrace_socket_path: Option<PathBuf> = trace_shim_path.as_ref().map(|_| {
            // Use a deterministic name so a follower / forensic tool
            // can find the socket without scanning the dir.
            recordings_dir.join("cmdtrace.sock")
        });
        let sidecar_ahr_path = recordings_dir.join("cmdtrace.ahr");
        // Session-Sharing M16: a channel from the AgentHarborFS snapshot trigger to the
        // in-VM `PassthroughRecorder`. Created up-front (before both the trigger
        // and the recorder, which is spawned later on a dedicated thread) so the
        // trigger can hold the sender while the recorder consumes the receiver.
        // Each AgentHarborFS snapshot the trigger captures emits one correlated
        // terminal `RecSnapshot` into the MAIN `events.ahr`, making the in-VM
        // (M15-delegated) moment index non-empty and FS-correlated.
        let (snapshot_moment_tx, snapshot_moment_rx) =
            tokio::sync::mpsc::unbounded_channel::<RecorderSnapshotMoment>();
        // SC31: if the session is backed by an AgentHarborFS branch, build a
        // `SnapshotTrigger` over its provider + workspace so each
        // shim `FileWrite` event captures a CoW snapshot (the
        // canonical post-mutation trigger per AHR-Event-Fusion.md
        // §Design). When no AgentHarborFS session was minted, the trigger
        // is `None` and the cmdtrace stream stays AHR-only.
        let snapshot_trigger: Option<Arc<dyn SnapshotTrigger>> =
            if let Some(agentharborfs_session) =
                self.agentharborfs_sessions.read().await.get(&session_id)
            {
                let provider = agentharborfs_session.provider.clone();
                let workspace = Arc::new(PreparedWorkspace {
                    exec_path: agentharborfs_session.workspace.exec_path.clone(),
                    working_copy: agentharborfs_session.workspace.working_copy,
                    provider: agentharborfs_session.workspace.provider.clone(),
                    cleanup_token: agentharborfs_session.workspace.cleanup_token.clone(),
                });
                Some(Arc::new(AgentHarborFsSnapshotTrigger {
                    provider,
                    workspace,
                    moment_sink: Some(snapshot_moment_tx.clone()),
                }))
            } else {
                None
            };
        let cmdtrace_handle = if let Some(ref socket) = cmdtrace_socket_path {
            // Make sure no stale socket prevents binding.
            let _ = std::fs::remove_file(socket);
            env_vars.push((
                "AH_CMDTRACE_SOCKET".to_string(),
                socket.display().to_string(),
            ));
            spawn_cmdtrace_server_with_trigger(
                socket.clone(),
                sidecar_ahr_path.clone(),
                snapshot_trigger,
            )
        } else {
            None
        };

        // SC22 (closes SC21 A1): actually spawn the in-VM MITM proxy
        // when the image baked the CA + the operator opted in via
        // `AH_IN_VM_MITM_ENABLE=1`. The proxy generates a FRESH
        // per-session CA (the baked CA's private key is intentionally
        // absent from the image; see install-ah-mitm-ca.sh), writes
        // it to a session-scoped tempdir, then binds a
        // `TlsMitmProxy` on the previously-allocated address.
        //
        // The recorder's env-var injection is rewritten to point at
        // the per-session CA path so the agent's TLS clients trust
        // the listener; the baked CA stays in `/etc/ssl/certs` as a
        // fallback for tools that bypass env vars but its key is
        // unrecoverable on the image, which is the security
        // contract documented in install-ah-mitm-ca.sh.
        // RLP-AREQ5: a session served by a guest relay on the host already
        // has its `HTTPS_PROXY`; a capture proxy here would take the agent
        // around the relay.
        let mitm_enabled = std::env::var_os("AH_IN_VM_MITM_ENABLE").is_some_and(|v| v == "1")
            && !remote_llm_proxy_guest;
        let (mitm_proxy_listen, mitm_proxy_env, mitm_proxy_handle) = match (
            mitm_enabled,
            mitm_proxy_listen,
        ) {
            (true, Some(listen_addr)) => {
                match spawn_session_mitm_proxy(listen_addr, &recordings_dir, &session_id).await {
                    Ok(Some((env, handle))) => {
                        info!(
                            component = "in-vm-local-services",
                            session_id = %session_id,
                            listen_addr = %listen_addr,
                            "SC21 A1: in-VM TlsMitmProxy bound; LlmRequest AHR events will be captured"
                        );
                        // The env returned by `spawn_session_mitm_proxy`
                        // includes the per-session CA path overrides
                        // for NODE_EXTRA_CA_CERTS / CURL_CA_BUNDLE /
                        // SSL_CERT_FILE / CODEX_CA_CERTIFICATE plus the
                        // provider-base-URL set computed earlier.
                        (Some(listen_addr), Some(env), Some(handle))
                    }
                    Ok(None) => {
                        // probe_mitm_ca returned None mid-flight (race
                        // between probe + spawn). Fall back to the
                        // legacy skeleton behavior.
                        (None, None, None)
                    }
                    Err(err) => {
                        warn!(
                            component = "in-vm-local-services",
                            session_id = %session_id,
                            error = %err,
                            "SC21 A1: failed to spawn in-VM TlsMitmProxy; \
                             agent will run without LlmRequest capture"
                        );
                        (None, None, None)
                    }
                }
            }
            (false, Some(_)) => {
                debug!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    "SC17: MITM proxy probe succeeded but AH_IN_VM_MITM_ENABLE!=1; \
                     skipping proxy spawn (set the env var to opt in)."
                );
                (None, None, None)
            }
            _ => (None, None, None),
        };

        // SC21 E1+E2: if the image baked an `agent` user, wrap the
        // binary in `ah server drop-privs-exec --user agent --` so the
        // real agent process actually runs as `agent` rather than
        // inheriting the enrollment daemon's identity. Root can invoke
        // the helper directly. The production `ah-enroll` service user
        // cannot call setuid(2), so image/package sudoers grant it a
        // narrow non-interactive path to run this exact internal helper
        // as root before the helper immediately drops to `agent`.
        let (agent_program, agent_argv) = if let Some(acp_agent_cmd) = acp_agent_cmd.as_deref() {
            (
                binary.clone(),
                build_acp_client_arg_plan(
                    acp_agent_cmd,
                    delivered.prompt.as_deref(),
                    request.model,
                    request.non_interactive,
                    request.fs_snapshots,
                    &agent_home,
                )?,
            )
        } else if let Some(nodejs) = manager_harness.as_ref() {
            let launch = manager_harness_launch(
                nodejs,
                &ah_core::task_executor::resolve_manager_harness_script(),
                delivered.prompt.as_deref(),
                cwd_override.as_deref(),
                request.credential_env,
                std::env::var("AH_MANAGER_HARNESS_LLM_ENDPOINT").ok().as_deref(),
            )?;
            env_vars.extend(launch.env);
            (launch.program.display().to_string(), launch.args)
        } else {
            let agent_plan = with_system_prompt(
                build_agent_arg_plan(
                    &binary,
                    request.model,
                    delivered.prompt.as_deref(),
                    request.non_interactive,
                ),
                delivered.system_prompt.as_ref(),
            );
            if let Some(prompt) = agent_plan.stdin_prompt.as_deref() {
                let prompt_dir = agent_plan.prompt_dir.ok_or_else(|| {
                    PullRpcError::internal(format!(
                        "stdin prompt requested for '{binary}' without a prompt directory"
                    ))
                })?;
                let prompt_file =
                    write_agent_prompt_file(&agent_home, prompt_dir, prompt, drop_target.as_ref())
                        .await?;
                wrap_agent_command_with_prompt_stdin(binary.clone(), agent_plan.args, &prompt_file)
            } else {
                (binary.clone(), agent_plan.args)
            }
        };
        let had_flake_workspace =
            cwd_override.as_deref().is_some_and(|cwd| cwd.join("flake.nix").is_file());
        let nix_binary = resolve_agent_nix_binary();
        let devshell_exec = resolve_agent_devshell_exec();
        if had_flake_workspace && nix_binary.is_none() && devshell_exec.is_none() {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                cwd = ?cwd_override,
                "project workspace has flake.nix but nix is not available; launching agent without nix develop"
            );
        }
        let (agent_program, agent_argv) = maybe_wrap_agent_command_in_nix_develop(
            cwd_override.as_deref(),
            agent_program,
            agent_argv,
            |key| std::env::var(key).ok(),
            nix_binary,
            devshell_exec.clone(),
        );
        if devshell_exec.as_deref() == Some(agent_program.as_str()) {
            mark_cached_agent_devshell_active(&mut env_vars);
        }
        let native_session_agent = agent_software_from_launch_shape(&agent_program, &agent_argv)
            .or_else(|| agent_software_from_binary(&binary));
        let native_session_root = native_session_agent.and_then(|agent| {
            vm_native_session_watch_root_for_launch(
                &agent_home,
                agent,
                &agent_program,
                &agent_argv,
                &env_vars,
            )
        });
        if native_session_agent.is_none() {
            debug!(
                component = "in-vm-local-services",
                session_id = %session_id,
                request_binary = %binary,
                launch_program = %agent_program,
                "SC8: native session upload disabled because agent software could not be inferred"
            );
        }
        let (spawn_command, spawn_args) = if let Some(ref target) = drop_target {
            let (user, home, sudo_bridge) = match target {
                AgentPrivilegeWrapper::DirectDrop { user, home } => (user, home, false),
                AgentPrivilegeWrapper::SudoDrop { user, home } => (user, home, true),
            };
            // The same prefix the Cursor CLI question went through.
            let mut wrapped = session_spawn::drop_target_prefix(target, cwd_override.as_deref());
            wrapped.push(agent_program.clone());
            wrapped.extend(agent_argv);
            info!(
                component = "in-vm-local-services",
                session_id = %session_id,
                user = %user,
                home = %home.display(),
                binary = %agent_program,
                sudo_bridge = sudo_bridge,
                "SC21 E1+E2: wrapping agent spawn in drop-privs-exec"
            );
            let command = wrapped.remove(0);
            (command, wrapped)
        } else {
            (agent_program, agent_argv)
        };

        // M13 (Windows): there is no fork/exec, so the identity switch is
        // a process creation. `ah server run-as-user` obtains a primary
        // token for the resolved user by duplicating their existing logon
        // session's (no stored credential), loads their profile so agent
        // state lands in their home rather than the service account's,
        // and `CreateProcessAsUserW`s the agent with this wrapper's own
        // std handles — so the recorder's pipes, reader threads and
        // child killer are all unchanged.
        #[cfg(windows)]
        let (spawn_command, spawn_args) = match spawn_identity.resolved() {
            None => (spawn_command, spawn_args),
            Some(identity) => {
                let mut wrapped =
                    session_spawn::run_as_user_prefix(identity, cwd_override.as_deref());
                wrapped.push(spawn_command.clone());
                wrapped.extend(spawn_args);
                info!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    user = %identity.user(),
                    identity_source = %identity.source().tag(),
                    inferred = identity.source().is_inference(),
                    binary = %spawn_command,
                    "M13: wrapping agent spawn in run-as-user; the agent will NOT run as \
                     the service account"
                );
                let command = wrapped.remove(0);
                (command, wrapped)
            }
        };

        let output_buffer: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
        // Self-Hosted-Fleet M14: the session's recorder listens where the
        // attach stream this daemon serves on its fleet connection looks for
        // it, so `ah session attach` through the hub reaches the session's PTY.
        let session_socket_path = attachable_session_socket(&session_id);
        let config = PassthroughRecorderConfig {
            command: spawn_command,
            args: spawn_args,
            spawn_identity,
            env_vars,
            env_remove: withheld_env,
            // M12: an unattended launch gets the proactive non-interactive
            // defaults, so every command the agent runs in the VM inherits
            // the prompt-suppressing environment
            // (`specs/Agent-Anti-Halting.md` § "Proactive Non-Interactive
            // Defaults"). This path builds its own recorder configuration
            // rather than going through `ah agent record`, so it carries the
            // request's own answer.
            non_interactive: request.non_interactive,
            // The agent starts in its working directory. A session that drops
            // to another account is moved there by the drop-privs wrapper,
            // which this daemon's own account may not be able to enter.
            cwd: if drop_target.is_none() {
                cwd_override.clone()
            } else {
                None
            },
            session_socket_path,
            pty_cols: cols,
            pty_rows: rows,
            out_file: Some(ahr_path.clone()),
            brotli_q: 4,
            output_buffer: Some(output_buffer.clone()),
            output_buffer_max_bytes: Some(AGENT_FAILURE_OUTPUT_TAIL_BYTES),
            mitm_proxy_listen,
            mitm_proxy_env,
            trace_shim_path,
            ..Default::default()
        };
        let native_session_upload = live_uploader.as_ref().and_then(|uploader| {
            native_session_agent.zip(native_session_root).and_then(|(agent, session_root)| {
                spawn_native_session_event_uploader(NativeSessionUploadConfig {
                    session_id: session_id.clone(),
                    agent,
                    session_root,
                    expected_cwd: cwd_override.clone(),
                    uploader: uploader.clone(),
                    upload_seq: upload_seq.clone(),
                    drop_target: drop_target.clone(),
                })
            })
        });
        let live_ahr_upload = live_uploader.as_ref().map(|uploader| {
            spawn_live_ahr_file_uploader(
                session_id.clone(),
                ahr_path.clone(),
                uploader.clone(),
                upload_seq.clone(),
            )
        });

        // SC8: PassthroughRecorder is !Send (its event_fusion
        // pipeline holds Rc<RefCell<TerminalState>>), so we drive it
        // on a dedicated OS thread with its own current-thread Tokio
        // runtime — mirrors `crates/ah-cli/src/sandbox.rs` lines
        // 3666–3706. The thread runs to completion when the agent
        // exits; we await its JoinHandle here without polling the
        // recorder future on this Send-required task.
        let shutdown_guard = RecorderShutdownGuard::new(session_id.clone());
        let shutdown_state = shutdown_guard.state();
        let binary_for_thread = binary.clone();
        let session_id_for_thread = session_id.clone();
        let ahr_path_for_thread = ahr_path.clone();
        // Session-Sharing M16: hand the AgentHarborFS-snapshot → terminal-moment
        // receiver to the recorder thread so the recorder writes correlated
        // `RecSnapshot` records into the MAIN recording.
        let mut snapshot_moment_rx = Some(snapshot_moment_rx);
        let recorder_join = std::thread::spawn(move || -> Result<i32, String> {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(err) => {
                    return Err(format!("create recorder runtime: {err}"));
                }
            };
            rt.block_on(async move {
                let mut recorder = PassthroughRecorder::start(config).await.map_err(|err| {
                    format!(
                        "failed to start PassthroughRecorder for '{}': {err}",
                        binary_for_thread
                    )
                })?;
                if let Some(rx) = snapshot_moment_rx.take() {
                    recorder.set_snapshot_receiver(rx);
                }
                install_recorder_shutdown_handle(&shutdown_state, recorder.shutdown_handle());
                debug!(
                    component = "in-vm-local-services",
                    session_id = %session_id_for_thread,
                    ahr_path = %ahr_path_for_thread.display(),
                    "SC8: PassthroughRecorder started on dedicated thread"
                );
                let result = recorder.run().await.map_err(|err| {
                    format!("recorder run failed for '{binary_for_thread}': {err}")
                })?;
                Ok(result.exit_status.code.map(|c| c as i32).unwrap_or(-1))
            })
        });

        let recorder_result = match tokio::task::spawn_blocking(move || recorder_join.join()).await
        {
            Ok(Ok(Ok(code))) => Ok(code),
            Ok(Ok(Err(err))) => {
                warn!(
                    component = "in-vm-local-services",
                    agent = %binary,
                    session_id = %session_id,
                    error = %err,
                    "SC8: recorder thread reported error"
                );
                Err(PullRpcError::internal(err))
            }
            Ok(Err(panic)) => Err(PullRpcError::internal(format!(
                "recorder thread panicked: {:?}",
                panic
            ))),
            Err(err) => Err(PullRpcError::internal(format!(
                "recorder join task panicked: {err}"
            ))),
        };
        shutdown_guard.disarm();
        let exit_code = match recorder_result {
            Ok(code) => code,
            Err(err) => {
                if let Some(guard) = native_session_upload {
                    guard.stop().await;
                }
                if let Some(guard) = live_ahr_upload {
                    let _ = guard.stop().await;
                }
                if let Some(guard) = cmdtrace_handle {
                    guard.shutdown().await;
                }
                if let Some(mitm_handle) = mitm_proxy_handle {
                    mitm_handle.shutdown().await;
                }
                self.release_session_workspace_state(&session_id, "recorder error").await;
                return Err(err);
            }
        };
        info!(
            component = "in-vm-local-services",
            agent = %binary,
            session_id = %session_id,
            exit_code,
            ahr_path = %ahr_path.display(),
            "SC8: recorder finished; agent process exited"
        );
        if let Some(guard) = native_session_upload {
            guard.stop().await;
        }
        let live_uploaded_ahr_records = if let Some(guard) = live_ahr_upload {
            guard.stop().await
        } else {
            0
        };

        // SC21 A2: signal the cmdtrace server to shut down and wait
        // briefly so any in-flight shim events land in the sidecar
        // AHR before we read it for the upload step.
        if let Some(guard) = cmdtrace_handle {
            guard.shutdown().await;
        }

        // SC21 A1 (closed by SC22): tear down the per-session MITM
        // proxy. The proxy's task tracker (`MitmProxyHandle`) drains
        // in-flight connections within a 5s window so the response-
        // side `LlmRequest` event for the LAST in-flight request
        // still lands in the AHR before the binary exits — matching
        // the local `llm-api-proxy` launcher's drain semantics.
        if let Some(mitm_handle) = mitm_proxy_handle {
            mitm_handle.shutdown().await;
        }

        // SC8: stream the recorded AHR file to the host via the same
        // AhrUploader machinery the local `ah serve` daemon uses for
        // upstream AHR replication.
        let upload_summary = if let (Some(url), Some(uploader)) =
            (self.server_url.as_ref(), live_uploader.as_ref())
        {
            let last_seq = match upload_ahr_to_host_from_index(
                uploader,
                &session_id,
                &ahr_path,
                &upload_seq,
                live_uploaded_ahr_records,
            )
            .await
            {
                Ok(progress) => {
                    info!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        live_uploaded_ahr_records,
                        final_uploaded_ahr_records = progress.uploaded_records,
                        total_ahr_records = progress.total_records,
                        "SC8: completed final AHR upload sweep"
                    );
                    upload_seq.load(Ordering::SeqCst)
                }
                Err(err) => {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        error = %err,
                        "SC8: AHR upload preparation failed"
                    );
                    upload_seq.load(Ordering::SeqCst)
                }
            };
            // SC21 A2: also upload the cmdtrace sidecar AHR
            // (best-effort — missing sidecar is fine on images that don't ship
            // the shim).
            if sidecar_ahr_path.exists() {
                match upload_ahr_to_host(uploader, &session_id, &sidecar_ahr_path, &upload_seq)
                    .await
                {
                    Ok(extra) => debug!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        sidecar = %sidecar_ahr_path.display(),
                        last_seq = extra,
                        "SC21 A2: cmdtrace sidecar AHR uploaded"
                    ),
                    Err(err) => warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        sidecar = %sidecar_ahr_path.display(),
                        error = %err,
                        "SC21 A2: cmdtrace sidecar AHR upload failed"
                    ),
                }
            }
            // Block until every queued frame is acked or 30 s elapse — whichever
            // comes first — so the host has the full session in its DB by the
            // time we return.
            uploader.flush_all_for_shutdown(std::time::Duration::from_secs(30)).await;
            let final_seq = upload_seq.load(Ordering::SeqCst);
            let mut acknowledged_seq = 0;
            if final_seq > 0 {
                acknowledged_seq = uploader.acknowledged_seq(&session_id).await;
                if let Err(err) = uploader.finalize(&session_id, acknowledged_seq).await {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        enqueued_seq = final_seq,
                        acknowledged_seq,
                        error = %err,
                        "SC8: finalize POST failed"
                    );
                }
            }
            Some(format!(
                "uploaded local final AHR sequence {last_seq} to {url} session {session_id}; host acknowledged sequence {acknowledged_seq}"
            ))
        } else if let Some(error) = uploader_init_error {
            Some(error)
        } else {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                "SC8: no server_url plumbed into InVmLocalServices; recording stays VM-local only"
            );
            None
        };

        // SC8: the host now has the full session via the AHR stream
        // (PTY bytes + agent events). We deliberately leave
        // stdout/stderr empty — the captured output is available
        // through the host's session events SSE endpoint and the
        // recorded AHR. We surface a short summary line so older host
        // CLIs that print stdout still show a hint pointing at the
        // session id.
        let summary = upload_summary.unwrap_or_else(|| {
            format!(
                "recorded to VM-local AHR at {} (no upload configured)",
                ahr_path.display()
            )
        });
        let stdout = format!("[SC8 in-VM recording] {summary}\n");
        let stderr = if exit_code == 0 {
            String::new()
        } else {
            agent_failure_stderr(&binary, exit_code, &output_buffer)
        };

        let output_files = collect_agent_output_files_for_agent(
            cwd_override.as_deref(),
            request.output_files,
            drop_target.as_ref(),
        )
        .await;
        for file in &output_files {
            if let Some(error) = file.error.as_deref() {
                warn!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    path = %file.path,
                    error = %error,
                    "SC33: requested agent output file was not collected"
                );
            } else {
                debug!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    path = %file.path,
                    bytes_base64 = file.content_base64.len(),
                    "SC33: collected requested agent output file"
                );
            }
        }

        // SC31: tear down the AgentHarborFS branch handle. Dropping the
        // `InVmAgentHarborFsSession` runs the provider's cleanup path
        // (releases the per-session branch). We keep the workspace
        // through the upload window so the SC21 branch-read RPCs
        // still resolve; only the post-upload cleanup releases it.
        self.release_session_workspace_state(&session_id, "agent exit").await;

        Ok(AgentExitPayload {
            exit_code,
            stdout,
            stderr,
            output_files,
        })
    }
}

// =============================================================================
// SC9 git-diff helpers
// =============================================================================

fn git_args_for_workspace(cwd: &Path) -> Vec<String> {
    vec![
        "-c".to_string(),
        format!("safe.directory={}", cwd.display()),
        "-C".to_string(),
        cwd.display().to_string(),
    ]
}

fn git_command_parts_for_workspace(
    cwd: &Path,
    drop_target: Option<&AgentPrivilegeWrapper>,
) -> (String, Vec<String>) {
    let mut args = git_args_for_workspace(cwd);
    if let Some(target) = drop_target {
        let mut child_command = vec!["git".to_string()];
        child_command.append(&mut args);
        drop_privs_command_for(target, child_command)
    } else {
        ("git".to_string(), args)
    }
}

/// A `git` command for an inspection of `cwd`, run as the account the agent
/// runs as there ([`unix_drop_target_for`]); `Err` when that account is
/// refused.
fn git_command_for_workspace(cwd: &Path) -> Result<tokio::process::Command, String> {
    let drop_target = unix_drop_target_for(Some(cwd))?;
    let (program, args) = git_command_parts_for_workspace(cwd, drop_target.as_ref());
    let mut command = tokio::process::Command::new(program);
    command.args(args);
    Ok(command)
}

fn configure_git_inspection_process_group(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    // No process-group primitive to configure on Windows (JobObject/CTRL_BREAK
    // are used at a different layer); the caller still expects a normal
    // Command back.
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

async fn command_output_with_timeout(
    mut command: tokio::process::Command,
    label: &str,
    timeout: std::time::Duration,
) -> Result<std::process::Output, String> {
    configure_git_inspection_process_group(&mut command);
    command.kill_on_drop(true);
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());

    let child = command.spawn().map_err(|e| format!("`{label}` spawn failed: {e}"))?;
    #[cfg(unix)]
    let process_group_id = child.id().map(|pid| pid as libc::pid_t);
    #[cfg(not(unix))]
    let process_group_id = child.id();

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(err)) => Err(format!("`{label}` failed while waiting: {err}")),
        Err(_) => {
            terminate_git_inspection_process_group(process_group_id).await;
            Err(format!(
                "`{label}` timed out after {}",
                format_git_inspection_timeout(timeout)
            ))
        }
    }
}

fn format_git_inspection_timeout(timeout: std::time::Duration) -> String {
    if timeout.subsec_nanos() == 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

#[cfg(unix)]
async fn terminate_git_inspection_process_group(process_group_id: Option<libc::pid_t>) {
    let Some(pgid) = process_group_id else {
        return;
    };
    if pgid <= 0 || !git_inspection_process_group_exists(pgid) {
        return;
    }

    signal_git_inspection_process_group(pgid, libc::SIGTERM);
    wait_for_git_inspection_process_group_exit(pgid, GIT_WORKSPACE_INSPECTION_TERM_GRACE).await;

    if git_inspection_process_group_exists(pgid) {
        signal_git_inspection_process_group(pgid, libc::SIGKILL);
        wait_for_git_inspection_process_group_exit(pgid, GIT_WORKSPACE_INSPECTION_KILL_GRACE).await;
    }
}

#[cfg(not(unix))]
async fn terminate_git_inspection_process_group(_process_group_id: Option<u32>) {}

#[cfg(unix)]
async fn wait_for_git_inspection_process_group_exit(pgid: libc::pid_t, grace: std::time::Duration) {
    let deadline = tokio::time::Instant::now() + grace;
    while git_inspection_process_group_exists(pgid) {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
fn signal_git_inspection_process_group(pgid: libc::pid_t, signal: libc::c_int) {
    let target = -pgid;
    let rc = unsafe { libc::kill(target, signal) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            warn!(
                component = "in-vm-local-services",
                pgid, signal, "failed to signal timed-out git inspection process group: {err}"
            );
        }
    }
}

#[cfg(unix)]
fn git_inspection_process_group_exists(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(-pgid, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    !matches!(err.raw_os_error(), Some(code) if code == libc::ESRCH)
}

async fn run_git_workspace_output(
    cwd: &Path,
    args: &[&str],
    label: &str,
) -> Result<std::process::Output, String> {
    run_git_workspace_output_with_env(cwd, args, label, &[]).await
}

async fn run_git_workspace_output_with_env(
    cwd: &Path,
    args: &[&str],
    label: &str,
    env: &[(&str, &str)],
) -> Result<std::process::Output, String> {
    let mut command = git_command_for_workspace(cwd)?;
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command_output_with_timeout(command, label, GIT_WORKSPACE_INSPECTION_TIMEOUT).await
}

enum IntentToAddIndexScratch {
    File { _file: tempfile::NamedTempFile },
    Dir { _dir: tempfile::TempDir },
}

struct IntentToAddIndex {
    _scratch: IntentToAddIndexScratch,
    path_string: String,
}

impl IntentToAddIndex {
    async fn prepare(cwd: &Path) -> Result<Self, String> {
        let index_path = git_index_path(cwd).await?;
        if git_inspection_drops_privileges(cwd)? {
            return Self::prepare_for_dropped_git_user(cwd, &index_path).await;
        }

        let file = tempfile::Builder::new()
            .prefix("index.ah-in-vm-diff.")
            .tempfile()
            .map_err(|err| format!("create temp git diff index: {err}"))?;
        match fs::copy(&index_path, file.path()) {
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                // Extremely small repositories can have a born HEAD without
                // an on-disk index. Seed the overlay index from HEAD instead
                // of mutating the real worktree index. VM starting-point
                // checkouts can also expose a readable worktree with a
                // non-writable or non-readable `.git/index`; the monitoring
                // API should still report the filesystem delta instead of
                // failing because its scratch index lives inside `.git`.
                let (scratch, path_string) = Self::new_seed_index_scratch()?;
                let env = [("GIT_INDEX_FILE", path_string.as_str())];
                let out = run_git_workspace_output_with_env(
                    cwd,
                    &["read-tree", "HEAD"],
                    "git read-tree HEAD",
                    &env,
                )
                .await?;
                if !out.status.success() {
                    return Err(format!(
                        "`git read-tree HEAD` failed (status={:?}): {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                return Self::finish_prepare(cwd, scratch, path_string).await;
            }
            Err(err) => {
                return Err(format!(
                    "failed to copy git index '{}' to '{}': {err}",
                    index_path.display(),
                    file.path().display()
                ));
            }
        }

        let path_string = file.path().to_string_lossy().to_string();
        Self::finish_prepare(
            cwd,
            IntentToAddIndexScratch::File { _file: file },
            path_string,
        )
        .await
    }

    async fn prepare_for_dropped_git_user(cwd: &Path, index_path: &Path) -> Result<Self, String> {
        let (scratch, path, path_string) = Self::new_directory_index_scratch()?;
        match copy_git_index_for_dropped_user(index_path, &path) {
            Ok(()) => Self::finish_prepare(cwd, scratch, path_string).await,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                let env = [("GIT_INDEX_FILE", path_string.as_str())];
                let out = run_git_workspace_output_with_env(
                    cwd,
                    &["read-tree", "HEAD"],
                    "git read-tree HEAD",
                    &env,
                )
                .await?;
                if !out.status.success() {
                    return Err(format!(
                        "`git read-tree HEAD` failed (status={:?}): {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Self::finish_prepare(cwd, scratch, path_string).await
            }
            Err(err) => Err(format!(
                "failed to copy git index '{}' to '{}': {err}",
                index_path.display(),
                path.display()
            )),
        }
    }

    fn new_seed_index_scratch() -> Result<(IntentToAddIndexScratch, String), String> {
        let (scratch, _path, path_string) = Self::new_directory_index_scratch()?;
        Ok((scratch, path_string))
    }

    fn new_directory_index_scratch() -> Result<(IntentToAddIndexScratch, PathBuf, String), String> {
        let dir = tempfile::Builder::new()
            .prefix("ah-in-vm-diff-index.")
            .tempdir()
            .map_err(|err| format!("create temp git diff index directory: {err}"))?;
        allow_dropped_git_user_to_create_index(dir.path())?;
        let path = dir.path().join("index");
        let path_string = path.to_string_lossy().to_string();
        Ok((
            IntentToAddIndexScratch::Dir { _dir: dir },
            path,
            path_string,
        ))
    }

    async fn finish_prepare(
        cwd: &Path,
        scratch: IntentToAddIndexScratch,
        path_string: String,
    ) -> Result<Self, String> {
        let index = Self {
            _scratch: scratch,
            path_string,
        };
        let env = [("GIT_INDEX_FILE", index.path_str())];
        let out = run_git_workspace_output_with_env(cwd, &["add", "-N", "."], "git add -N .", &env)
            .await?;
        if !out.status.success() {
            return Err(format!(
                "`git add -N .` failed (status={:?}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(index)
    }

    fn path_str(&self) -> &str {
        &self.path_string
    }
}

fn git_inspection_drops_privileges(cwd: &Path) -> Result<bool, String> {
    Ok(unix_drop_target_for(Some(cwd))?.is_some())
}

fn copy_git_index_for_dropped_user(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::copy(source, destination)?;
    allow_dropped_git_user_to_read_index(destination)
}

fn allow_dropped_git_user_to_read_index(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o644);
        fs::set_permissions(path, permissions)?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn allow_dropped_git_user_to_create_index(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(path)
            .map_err(|err| {
                format!(
                    "stat temp git diff index directory '{}': {err}",
                    path.display()
                )
            })?
            .permissions();
        // The executor service may run as `ah-enroll` or root while the
        // git inspection command is dropped to `agent`. The directory name
        // is random and not listable by other users, but the dropped user
        // needs write+execute permission so Git can create and rename its
        // `$GIT_INDEX_FILE.lock` into place.
        permissions.set_mode(0o733);
        fs::set_permissions(path, permissions).map_err(|err| {
            format!(
                "chmod temp git diff index directory '{}' for dropped git user: {err}",
                path.display()
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

async fn git_index_path(cwd: &Path) -> Result<PathBuf, String> {
    let out = run_git_workspace_output(
        cwd,
        &["rev-parse", "--git-path", "index"],
        "git rev-parse --git-path index",
    )
    .await?;
    if !out.status.success() {
        return Err(format!(
            "`git rev-parse --git-path index` failed (status={:?}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let path = PathBuf::from(raw.trim());
    Ok(if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    })
}

async fn git_head_present(cwd: &Path) -> Result<bool, String> {
    run_git_workspace_output(
        cwd,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        "git rev-parse --verify --quiet HEAD",
    )
    .await
    .map(|out| out.status.success())
}

async fn git_worktree_present(cwd: &Path) -> Result<bool, String> {
    let out = run_git_workspace_output(
        cwd,
        &["rev-parse", "--is-inside-work-tree"],
        "git rev-parse --is-inside-work-tree",
    )
    .await?;
    if !out.status.success() {
        return Ok(false);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim() == "true")
}

/// Run `git -C <cwd> diff HEAD` and return the captured stdout.
///
/// When `HEAD` is unborn (a brand-new `git init` with no commits) we
/// fall back to `git diff` against an empty tree so a session that
/// just made its first change still produces a meaningful diff. For
/// born-HEAD repositories we run through an overlay index with
/// `git add -N .` so untracked, non-ignored files appear in monitoring
/// APIs without mutating the agent workspace's real index.
async fn run_git_diff(cwd: &Path) -> Result<String, String> {
    let head_present = git_head_present(cwd).await?;

    if head_present {
        let index = IntentToAddIndex::prepare(cwd).await?;
        let env = [("GIT_INDEX_FILE", index.path_str())];
        let out = run_git_workspace_output_with_env(cwd, &["diff", "HEAD"], "git diff HEAD", &env)
            .await?;
        if !out.status.success() {
            return Err(format!(
                "`git diff HEAD` failed (status={:?}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        // Diff every tracked-or-untracked file against the empty tree.
        // `git ls-files --others --exclude-standard` lists untracked
        // files; we add them with `--no-index` per file. For SC9's
        // single-file demo this keeps the implementation focused —
        // an `init && touch a` workflow still surfaces `a` in the diff.
        let ls = run_git_workspace_output(
            cwd,
            &["ls-files", "--others", "--exclude-standard"],
            "git ls-files --others --exclude-standard",
        )
        .await?;
        if !ls.status.success() {
            return Err(format!(
                "`git ls-files` failed (status={:?}): {}",
                ls.status,
                String::from_utf8_lossy(&ls.stderr).trim()
            ));
        }
        let untracked = String::from_utf8_lossy(&ls.stdout);
        let mut combined = String::new();
        for path in untracked.lines().filter(|l| !l.is_empty()) {
            let out = run_git_workspace_output(
                cwd,
                &["diff", "--no-index", "--", "/dev/null", path],
                &format!("git diff --no-index -- /dev/null {path}"),
            )
            .await?;
            // `git diff` exits 1 when there are differences; that's
            // expected — we only treat >1 as an actual error.
            if out.status.code().unwrap_or(0) > 1 {
                return Err(format!(
                    "`git diff --no-index -- /dev/null {path}` failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            combined.push_str(&String::from_utf8_lossy(&out.stdout));
        }
        Ok(combined)
    }
}

/// Run `git -C <cwd> diff --stat HEAD` to produce the summary line.
async fn run_git_diff_stat(cwd: &Path) -> Result<String, String> {
    if !git_head_present(cwd).await? {
        return Ok(String::new());
    }
    let index = IntentToAddIndex::prepare(cwd).await?;
    let env = [("GIT_INDEX_FILE", index.path_str())];
    let out = run_git_workspace_output_with_env(
        cwd,
        &["diff", "--stat", "HEAD"],
        "git diff --stat HEAD",
        &env,
    )
    .await?;
    if !out.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

async fn run_git_diff_path(cwd: &Path, path: &str) -> Result<String, String> {
    if git_head_present(cwd).await? {
        let index = IntentToAddIndex::prepare(cwd).await?;
        let env = [("GIT_INDEX_FILE", index.path_str())];
        let out = run_git_workspace_output_with_env(
            cwd,
            &["diff", "HEAD", "--", path],
            &format!("git diff HEAD -- {path}"),
            &env,
        )
        .await?;
        if !out.status.success() {
            return Err(format!(
                "`git diff HEAD -- {path}` failed (status={:?}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }

    if !git_worktree_present(cwd).await? {
        return Err("workspace is not a Git worktree".to_string());
    }
    if !cwd.join(path).is_file() {
        return Ok(String::new());
    }
    let out = run_git_workspace_output(
        cwd,
        &["diff", "--no-index", "--", "/dev/null", path],
        &format!("git diff --no-index -- /dev/null {path}"),
    )
    .await?;
    if out.status.code().unwrap_or(0) > 1 {
        return Err(format!(
            "`git diff --no-index -- /dev/null {path}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// SC21 A2: spawn an in-process [`CommandTraceServer`] that listens on
/// `socket_path` and writes incoming shim events to a sidecar AHR file
/// at `sidecar_ahr_path`. Returns the server's shutdown sender + task
/// JoinHandle; dropping the sender signals shutdown.
///
/// The sidecar AHR is appended to the same recordings directory as the
/// PTY AHR so the upload path can stream both files to the host. Each
/// shim `Request` is converted to a [`SessionEvent`] via the existing
/// `command_trace_bridge` helpers, then serialized to JSON and stored
/// as a `Record::AgentEvent` with `event_kind_tag` selected by the
/// shim event type:
///
///   - `Request::CommandStart` / `CommandChunk` / `CommandEnd`
///     → `EVENT_TAG_TERMINAL_COMMAND` (2)
///   - `Request::FileWrite`
///     → `EVENT_TAG_FILE_MODIFICATION` (1)
///   - `Request::Handshake`
///     → not written (protocol-level, no telemetry value)
///
/// The function is a no-op (returns `None`) when the sidecar dir or
/// AHR writer can't be created.
/// SC21 A1 (closed by SC22): handle returned by
/// [`spawn_session_mitm_proxy`]. Drop on the recorder exit path to
/// drain the proxy's per-connection tasks (so the trailing
/// `LlmRequest` event for the last in-flight request actually lands
/// in the sidecar AHR before the dispatcher returns).
pub(crate) struct MitmProxyHandle {
    accept_task: tokio::task::JoinHandle<anyhow::Result<()>>,
    tracker: tokio_util::task::TaskTracker,
    /// Per-session CA dir; deleted on shutdown.
    ca_dir: PathBuf,
}

impl MitmProxyHandle {
    /// Abort the accept loop, drain in-flight per-connection tasks
    /// (bounded by a 5s timeout so a hung TLS handshake can't pin
    /// the dispatcher), then remove the per-session CA dir.
    async fn shutdown(self) {
        self.accept_task.abort();
        self.tracker.close();
        // Bounded wait so a stuck per-connection task can't keep the
        // dispatcher around. The local llm-api-proxy CLI uses the
        // same drain budget.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.tracker.wait()).await;
        // Best-effort: scrub the per-session CA materials. The CA key
        // never left process memory in any persistent form (we only
        // wrote it to a tempfile so `TlsMitmProxy::bind` could load
        // it), but the cert lingers — remove the whole dir.
        let _ = std::fs::remove_dir_all(&self.ca_dir);
    }
}

impl Drop for MitmProxyHandle {
    fn drop(&mut self) {
        self.accept_task.abort();
        self.tracker.close();
        let _ = std::fs::remove_dir_all(&self.ca_dir);
    }
}

/// Provider hosts the in-VM capture MITM serves with only an
/// operator-configured base URL (`MISTRAL_API_BASE`, `COHERE_API_BASE`,
/// `GROQ_API_BASE` in `default_mitm_proxy_env`). No `AgentSoftware` bundles
/// them, so they are not in the shared provider host table.
const IN_VM_CAPTURE_BASE_URL_ONLY_HOSTS: &[&str] =
    &["api.mistral.ai", "api.cohere.com", "api.groq.com"];

/// The hosts the in-VM capture MITM (`spawn_session_mitm_proxy`)
/// terminates TLS for.
///
/// Derived from `ah_domain_types::remote_proxy_provider_hosts`, the shared
/// table the launcher and the remote proxy also use, so this service can no
/// longer drift from it. It used to hard-code its own list, which had
/// drifted both ways:
///
/// - It **lacked** most of the table (`chatgpt.com`, `api2.cursor.sh`, the
///   Cloud Code hosts, the Grok hosts, `opencode.ai`, ...). A CONNECT to those
///   was tunnelled uncaptured, although the agent is given this CA through
///   `NODE_EXTRA_CA_CERTS` / `SSL_CERT_FILE` / `CODEX_CA_CERTIFICATE` exactly
///   as for the hosts that were captured. Capturing them is the purpose of
///   this service, so they are added.
/// - It **had** three hosts the table does not
///   ([`IN_VM_CAPTURE_BASE_URL_ONLY_HOSTS`]). Dropping them would silently
///   stop capturing those providers, so they are kept as an explicit
///   extension rather than a second, independent list.
///
/// Forward-only hosts (OAuth and bootstrap endpoints such as `auth.x.ai`)
/// are not in the shared set and stay tunnelled, as they always were here:
/// this service never captured login exchanges.
pub(crate) fn in_vm_capture_route_hosts() -> Vec<&'static str> {
    let mut hosts = ah_domain_types::remote_proxy_provider_hosts();
    for host in IN_VM_CAPTURE_BASE_URL_ONLY_HOSTS {
        if !hosts.contains(host) {
            hosts.push(host);
        }
    }
    hosts
}

/// SC21 A1 (closed by SC22): spawn a per-session `TlsMitmProxy` bound
/// to `listen_addr` and return the env vars the recorder should
/// inject into the agent's spawn environment + a handle that tears
/// the proxy down on exit.
///
/// The function generates a FRESH CA per session (the image's baked
/// CA has no private key on disk; see install-ah-mitm-ca.sh), writes
/// it to `<recordings_dir>/mitm/ca.{pem,key}` so `TlsMitmProxy::bind`
/// can load it, and computes the per-provider env-var set via
/// `default_mitm_proxy_env`. The env-var set is augmented with
/// `NODE_EXTRA_CA_CERTS` / `CURL_CA_BUNDLE` / `SSL_CERT_FILE` /
/// `CODEX_CA_CERTIFICATE` pointing at the per-session CA so TLS
/// clients that bypass the system trust store still trust the
/// listener.
///
/// Returns `Ok(None)` when the CA materials can't be staged (e.g.
/// the recordings dir is read-only) and the caller should fall back
/// to PTY-only recording with a structured warning.
pub(crate) async fn spawn_session_mitm_proxy(
    listen_addr: SocketAddr,
    recordings_dir: &Path,
    session_id: &str,
) -> Result<Option<(HashMap<String, String>, MitmProxyHandle)>, anyhow::Error> {
    use llm_api_proxy::mitm::{
        MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir,
    };
    use tokio_util::task::TaskTracker;

    // 1. Materialise per-session CA + write it to a session-scoped
    // dir so `TlsMitmProxy::bind` can read it via path-based PEMs.
    let ca_dir = recordings_dir.join("mitm");
    if let Err(err) = std::fs::create_dir_all(&ca_dir) {
        warn!(
            component = "in-vm-local-services",
            session_id,
            dir = %ca_dir.display(),
            error = %err,
            "SC21 A1: cannot create per-session MITM CA dir; falling back to PTY-only recording"
        );
        return Ok(None);
    }
    let ca = generate_ca(&format!("ah-mitm-{session_id}"))
        .context("SC21 A1: generate per-session MITM CA")?;
    let (ca_cert_path, ca_key_path) =
        write_ca_to_dir(&ca, &ca_dir).context("SC21 A1: write CA materials to dir")?;

    // 2. Route table: every host in `in_vm_capture_route_hosts`, each
    // forwarded to its own `https://` origin. custom_backend_base_url
    // stays unset because the in-VM path is about CAPTURING traffic,
    // not synthesising responses (that's the host-side
    // `llm-api-proxy --route ... --backend ...` mode). A CONNECT to a
    // host outside the table is tunnelled untouched, as before.
    let routes: HashMap<String, MitmRoute> = in_vm_capture_route_hosts()
        .into_iter()
        .map(|host| {
            (
                host.to_string(),
                MitmRoute {
                    upstream_base_url: format!("https://{host}"),
                    custom_backend_base_url: None,
                },
            )
        })
        .collect();

    // 3. Per-connection tracker so `shutdown` can drain in-flight
    // exchanges before returning — matches the local llm-api-proxy
    // CLI's drain semantics.
    let tracker = TaskTracker::new();

    // TPWI **M20** deliverable 2. This path's whole purpose is to CAPTURE traffic,
    // so it requests the plaintext writer explicitly — and that request is now
    // judged against the session's trust class instead of being granted
    // unconditionally. Under a third-party grant the request is **refused** with the
    // typed `plaintext_writer_forbidden` error, which is exactly the
    // "a smoke/test capture preset reused under a grant MUST fail at
    // config-validation or boot" conformance requirement: this in-VM capture
    // service IS that preset.
    //
    // The trust class comes from the executor-propagated marker, whose classifier
    // errs toward the STRICTER class for anything it does not recognise — so a
    // marker whose spelling drifts refuses this service rather than enabling the
    // writer.
    //
    // Note also what is NOT here any more: the `create_dir_all`. The directory is
    // created by `PlaintextRecorder::new`, downstream of the resolved value, so the
    // refusal is before the artefact rather than beside it.
    let plaintext_artifacts = ah_config_types::monitoring::PlaintextArtifactDir::resolve(
        &ah_config_types::session_trust::SessionTrustClass::from_env(),
        &ah_config_types::monitoring::MonitoringConfig {
            profile: None,
            plaintext_artifacts: Some(true),
            record_llm_bodies: None,
            ..Default::default()
        },
        ca_dir.join("plaintext"),
        Some("the in-VM local MITM capture service"),
    )
    .map_err(|refusal| anyhow::anyhow!("SC21 A1: {refusal}"))?;

    let config = TlsMitmConfig {
        spend_gate: None,
        listen_addr,
        ca_cert_path: ca_cert_path.clone(),
        ca_key_path: ca_key_path.clone(),
        routes,
        upstream_ca_cert_path: None,
        enable_http2: true,
        capture_tx: None,
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts,
        // The in-VM capture service is a *trusted-local* capture path; it does not
        // broker provider credentials. A grant session cannot reach this line at
        // all, because the `resolve` above refuses it.
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        notification_injector: None,
        task_tracker: Some(tracker.clone()),
        collection_mode: None,
    };

    let proxy = TlsMitmProxy::bind(config).await.context("SC21 A1: bind TlsMitmProxy")?;
    let actual_listen = proxy.local_addr().context("SC21 A1: read MITM proxy local_addr")?;

    // 4. Build the provider-base-URL env-var set against the ACTUAL
    // bound port (defensively — the `allocate_mitm_proxy_addr` probe
    // could have lost its reservation between probe + bind).
    let mut env = default_mitm_proxy_env(actual_listen);
    let ca_str = ca_cert_path.display().to_string();
    env.insert("NODE_EXTRA_CA_CERTS".to_string(), ca_str.clone());
    env.insert("CURL_CA_BUNDLE".to_string(), ca_str.clone());
    env.insert("SSL_CERT_FILE".to_string(), ca_str.clone());
    env.insert("CODEX_CA_CERTIFICATE".to_string(), ca_str);

    // 5. Drive the accept loop on the dispatcher's runtime.
    let accept_task = tokio::spawn(proxy.run());

    Ok(Some((
        env,
        MitmProxyHandle {
            accept_task,
            tracker,
            ca_dir,
        },
    )))
}

/// SC31: callback invoked when the trace shim reports a completed
/// file write. Implementations capture a "post-write" snapshot of the
/// AgentHarborFS branch (closes `AHR-Event-Fusion.md` §Design "the
/// command-trace shim is the primary snapshot trigger"). The callback
/// runs on the cmdtrace server's tokio task — keep it small.
pub trait SnapshotTrigger: Send + Sync {
    /// Called once per completed write. `path` is the absolute guest
    /// path that was written; `bytes_written` is the size from the
    /// shim. Implementations decide whether to coalesce / debounce.
    fn on_file_written(&self, path: &Path, bytes_written: u64);
}

/// SC31: AgentHarborFS-backed `SnapshotTrigger` implementation. Wraps a
/// shared `AgentHarborFsProvider` + `PreparedWorkspace` so it can call
/// `provider.snapshot_now(&workspace, Some(label))` on each write
/// without re-resolving the session table.
pub struct AgentHarborFsSnapshotTrigger {
    pub provider: Arc<dyn FsSnapshotProvider>,
    pub workspace: Arc<PreparedWorkspace>,
    /// Session-Sharing M16: when set, each successful AgentHarborFS snapshot also
    /// emits a correlated terminal snapshot-moment into the in-VM
    /// `PassthroughRecorder`'s MAIN recording (`events.ahr`). This is what makes
    /// the in-VM (M15-delegated) moment index non-empty AND carries each
    /// moment's AgentHarborFS snapshot id, closing the M15 recorder-side gap. `None`
    /// keeps the SC31 snapshot-only behavior (e.g. in unit tests).
    pub moment_sink: Option<tokio::sync::mpsc::UnboundedSender<RecorderSnapshotMoment>>,
}

impl SnapshotTrigger for AgentHarborFsSnapshotTrigger {
    fn on_file_written(&self, path: &Path, bytes_written: u64) {
        let label = format!("shim-file-write:{}:{}", path.display(), bytes_written);
        match self.provider.snapshot_now(&self.workspace, Some(&label)) {
            Ok(snap) => {
                debug!(
                    component = "in-vm-local-services",
                    snapshot_id = %snap.id,
                    label = %label,
                    "SC31: AgentHarborFS snapshot captured from shim FileWrite"
                );
                // Session-Sharing M16: emit one correlated terminal moment per
                // AgentHarborFS snapshot (same gating as the SC31 snapshot itself, so
                // we do not flood the recording beyond the existing snapshot
                // cadence). The AgentHarborFS snapshot id rides on the encoded label
                // so the M13 renderer can decode the correlation.
                if let Some(sink) = self.moment_sink.as_ref() {
                    let moment_label = ah_rest_api_contract::encode_fs_snapshot_moment_label(
                        &snap.id,
                        Some(&label),
                    );
                    if let Err(err) = sink.send(RecorderSnapshotMoment {
                        label: moment_label,
                        ts_ns: None,
                    }) {
                        debug!(
                            component = "in-vm-local-services",
                            error = %err,
                            "M16: recorder snapshot-moment channel closed; \
                             terminal moment not emitted"
                        );
                    }
                }
            }
            Err(err) => {
                warn!(
                    component = "in-vm-local-services",
                    error = %err,
                    label = %label,
                    "SC31: failed to capture AgentHarborFS snapshot from shim FileWrite"
                );
            }
        }
    }
}

// Convenience wrapper currently exercised only by the in-crate tests (the
// production path uses `spawn_cmdtrace_server_with_trigger` directly).
#[allow(dead_code)]
fn spawn_cmdtrace_server(
    socket_path: PathBuf,
    sidecar_ahr_path: PathBuf,
) -> Option<CommandTraceServerGuard> {
    spawn_cmdtrace_server_with_trigger(socket_path, sidecar_ahr_path, None)
}

struct CommandTraceServerGuard {
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
    socket_path: PathBuf,
}

impl CommandTraceServerGuard {
    async fn shutdown(mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for CommandTraceServerGuard {
    fn drop(&mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// SC31: variant of `spawn_cmdtrace_server` that fires
/// `trigger.on_file_written(...)` per shim `FileWrite` event before
/// (or alongside) the sidecar-AHR append. When `trigger` is `None`
/// the function behaves identically to the SC21-A2 path.
fn spawn_cmdtrace_server_with_trigger(
    socket_path: PathBuf,
    sidecar_ahr_path: PathBuf,
    trigger: Option<Arc<dyn SnapshotTrigger>>,
) -> Option<CommandTraceServerGuard> {
    use ah_recorder::format::{
        EVENT_TAG_FILE_MODIFICATION, EVENT_TAG_TERMINAL_COMMAND, RecAgentEvent, Record,
    };
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    use std::sync::Mutex;

    // Best-effort create parent dir; on failure, skip the cmdtrace stream.
    if let Some(parent) = sidecar_ahr_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            warn!(
                component = "in-vm-local-services",
                sidecar = %sidecar_ahr_path.display(),
                error = %err,
                "SC21 A2: cannot create sidecar AHR parent dir; skipping cmdtrace server"
            );
            return None;
        }
    }
    let writer = match AhrWriter::create(&sidecar_ahr_path, WriterConfig::default()) {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(err) => {
            warn!(
                component = "in-vm-local-services",
                sidecar = %sidecar_ahr_path.display(),
                error = %err,
                "SC21 A2: cannot open sidecar AHR writer; skipping cmdtrace server"
            );
            return None;
        }
    };

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let socket_for_log = socket_path.clone();
    let socket_for_cleanup = socket_path.clone();
    let writer_for_finalize = writer.clone();
    let handler_writer = writer;
    // Per-shim event-index counter for the AHR `event_idx` field.
    let event_idx = Arc::new(std::sync::atomic::AtomicU32::new(0));
    // SC31: snapshot trigger handle (cloned per handler invocation).
    let trigger_for_handler = trigger.clone();

    let handle = tokio::spawn(async move {
        let mut server = CommandTraceServer::new(&socket_path);
        let handler = move |request: ah_command_trace_proto::Request| {
            let writer = handler_writer.clone();
            let event_idx = event_idx.clone();
            let trigger = trigger_for_handler.clone();
            async move {
                // SC31: trace-shim `FileWrite` is the canonical
                // post-mutation snapshot trigger (AHR-Event-Fusion.md
                // §Design step 4). Fire the AgentHarborFS snapshot BEFORE
                // we write the sidecar AHR so the snapshot id (when
                // captured) is available for later correlation.
                if let ah_command_trace_proto::Request::FileWrite(fw) = &request {
                    if let Some(trigger) = trigger.as_ref() {
                        let path =
                            std::path::PathBuf::from(String::from_utf8_lossy(&fw.path).to_string());
                        trigger.on_file_written(&path, fw.bytes_written);
                    }
                }
                // Identify the AHR event kind for the AgentEvent tag.
                let tag = match &request {
                    ah_command_trace_proto::Request::FileWrite(_) => EVENT_TAG_FILE_MODIFICATION,
                    ah_command_trace_proto::Request::CommandStart(_)
                    | ah_command_trace_proto::Request::CommandChunk(_)
                    | ah_command_trace_proto::Request::CommandEnd(_) => EVENT_TAG_TERMINAL_COMMAND,
                    ah_command_trace_proto::Request::Handshake(_) => {
                        return Some(ah_command_trace_proto::Response::Handshake(
                            ah_command_trace_proto::HandshakeResponse {
                                success: true,
                                error_message: None,
                            },
                        ));
                    }
                    // This recorder-side sink does not own an allowlist; the
                    // allowlist ops are handled by the ACP client's allowlist
                    // authority. Ignore them here.
                    ah_command_trace_proto::Request::AllowlistInsert(_)
                    | ah_command_trace_proto::Request::AllowlistMatchConsume(_)
                    // The exec-time veto is answered by the CommandTraceServer
                    // itself (from the session's removal policy), never by a
                    // recorder-side sink. @spec specs/Agent-Safety-Prompts.md
                    | ah_command_trace_proto::Request::ExecCheck(_)
                    | ah_command_trace_proto::Request::ReportsEnd(_)
                    | ah_command_trace_proto::Request::ExecCheckWithEnvironment(_) => {
                        return None;
                    }
                };
                if let Some(event) = convert_request_to_session_event(&request) {
                    if let Ok(payload) = serde_json::to_vec(&event) {
                        let ts_ns = ah_recorder::writer::now_ns();
                        let idx = event_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let rec = Record::AgentEvent(RecAgentEvent::new(ts_ns, idx, tag, payload));
                        if let Ok(mut w) = writer.lock() {
                            if let Err(err) = w.append_record_sync(rec) {
                                warn!(
                                    component = "in-vm-local-services",
                                    error = %err,
                                    "SC21 A2: failed to append shim event to sidecar AHR"
                                );
                            }
                        }
                    }
                }
                // Marker so the compiler accepts the unreachable async
                // typing (no return needed beyond the handshake path).
                let _: Option<SessionEvent> = None;
                None
            }
        };

        info!(
            component = "in-vm-local-services",
            socket = %socket_for_log.display(),
            "SC21 A2: CommandTraceServer listening for shim events"
        );
        if let Err(err) = server.run(handler, shutdown_rx).await {
            warn!(
                component = "in-vm-local-services",
                socket = %socket_for_log.display(),
                error = %err,
                "SC21 A2: cmdtrace server exited with error"
            );
        }

        // Best-effort finalize so the sidecar AHR's block headers are
        // valid even when the agent crashes before we drop the writer
        // cleanly. `writer_for_finalize` is a separate Arc clone
        // retained outside the handler closure (which has its own
        // clone). Dropping the handler at the end of `server.run`
        // releases its clone; this last clone gives us lock acquisition
        // for the flush.
        if let Ok(mut w) = writer_for_finalize.lock() {
            let _ = w.flush_current_block();
        };
    });

    Some(CommandTraceServerGuard {
        shutdown_tx: Some(shutdown_tx),
        handle: Some(handle),
        socket_path: socket_for_cleanup,
    })
}

/// Normalize a file path accepted by the in-VM file service.
///
/// These paths cross the host/executor Pull RPC boundary before they reach
/// this process. The host REST handlers also validate BranchFS paths, but the
/// executor service is the filesystem enforcement boundary and must reject
/// traversal even when called directly by a future dispatcher path.
fn safe_in_vm_workspace_relative_path(path: &str) -> Result<PathBuf, PullRpcError> {
    if path.is_empty() {
        return Err(PullRpcError::bad_request(
            "in-VM workspace file path must not be empty",
        ));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(PullRpcError::bad_request(format!(
            "in-VM workspace file path '{path}' must be a relative POSIX path"
        )));
    }

    let mut normalized = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PullRpcError::bad_request(format!(
                    "in-VM workspace file path '{path}' must not traverse outside the workspace"
                )));
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(PullRpcError::bad_request(
            "in-VM workspace file path must name a file",
        ));
    }

    Ok(normalized)
}

fn relative_path_for_git(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn read_regular_file_no_follow(workspace: &Path, relative_path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = open_regular_file_no_follow(workspace, relative_path)?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "in-VM workspace path is not a regular file",
        ));
    }

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(unix)]
fn open_regular_file_no_follow(
    workspace: &Path,
    relative_path: &Path,
) -> std::io::Result<fs::File> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let mut dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(workspace)?;
    let mut components = relative_path.components().peekable();

    while let Some(component) = components.next() {
        let Component::Normal(part) = component else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "in-VM workspace file path must be relative",
            ));
        };
        let name = CString::new(part.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "in-VM workspace file path contains an interior NUL byte",
            )
        })?;
        let is_leaf = components.peek().is_none();
        let flags = if is_leaf {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        let fd = unsafe {
            // SAFETY: `dir` is an open directory file descriptor and `name` is a
            // NUL-terminated component derived from a validated relative path.
            libc::openat(dir.as_raw_fd(), name.as_ptr(), flags)
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let opened = unsafe {
            // SAFETY: `fd` was returned by a successful `openat` call above and
            // is transferred exactly once into `File` ownership here.
            fs::File::from_raw_fd(fd)
        };
        if is_leaf {
            return Ok(opened);
        }
        dir = opened;
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "in-VM workspace file path must name a file",
    ))
}

#[cfg(not(unix))]
fn open_regular_file_no_follow(
    workspace: &Path,
    relative_path: &Path,
) -> std::io::Result<fs::File> {
    reject_symlinks_in_workspace_path(workspace, relative_path)?;
    fs::OpenOptions::new().read(true).open(workspace.join(relative_path))
}

const SYMLINK_TRAVERSAL_ERROR_MESSAGE: &str = "in-VM workspace file path traverses a symlink";

#[cfg(any(not(unix), test))]
fn reject_symlinks_in_workspace_path(
    workspace: &Path,
    relative_path: &Path,
) -> std::io::Result<()> {
    let mut current = workspace.to_path_buf();
    for component in relative_path.components() {
        let Component::Normal(part) = component else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "in-VM workspace file path must be relative",
            ));
        };
        current.push(part);
        let metadata = std::fs::symlink_metadata(&current)?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::other(SYMLINK_TRAVERSAL_ERROR_MESSAGE));
        }
    }
    Ok(())
}

fn is_symlink_follow_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        if err.raw_os_error() == Some(libc::ELOOP) {
            return true;
        }
    }

    err.kind() == std::io::ErrorKind::Other
        && err.to_string().contains(SYMLINK_TRAVERSAL_ERROR_MESSAGE)
}

#[cfg(not(unix))]
fn safe_in_vm_branch_write_target(cwd: &Path, rel: &Path) -> Result<PathBuf, PullRpcError> {
    let mut current = cwd.to_path_buf();
    let component_count = rel.components().count();
    for (idx, component) in rel.components().enumerate() {
        let Component::Normal(part) = component else {
            return Err(PullRpcError::bad_request(format!(
                "in-VM write_branch_file: path '{}' must be normalized before writing",
                rel.display()
            )));
        };
        current.push(part);
        let is_final = idx + 1 == component_count;

        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                let file_type = metadata.file_type();
                if file_type.is_symlink() {
                    return Err(PullRpcError::bad_request(format!(
                        "in-VM write_branch_file: path '{}' must not traverse symlinks",
                        rel.display()
                    )));
                }
                if is_final {
                    if metadata.is_dir() {
                        return Err(PullRpcError::bad_request(format!(
                            "in-VM write_branch_file: path '{}' names a directory",
                            rel.display()
                        )));
                    }
                } else if !metadata.is_dir() {
                    return Err(PullRpcError::bad_request(format!(
                        "in-VM write_branch_file: parent '{}' is not a directory",
                        current.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if !is_final {
                    match std::fs::create_dir(&current) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(err) => {
                            return Err(PullRpcError::internal(format!(
                                "create parent directory {}: {err}",
                                current.display()
                            )));
                        }
                    }
                    let metadata = std::fs::symlink_metadata(&current).map_err(|err| {
                        PullRpcError::internal(format!(
                            "inspect created parent directory {}: {err}",
                            current.display()
                        ))
                    })?;
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        return Err(PullRpcError::bad_request(format!(
                            "in-VM write_branch_file: parent '{}' is not a safe directory",
                            current.display()
                        )));
                    }
                }
            }
            Err(err) => {
                return Err(PullRpcError::internal(format!(
                    "inspect branch write target {}: {err}",
                    current.display()
                )));
            }
        }
    }

    Ok(current)
}

fn write_in_vm_branch_file_bytes(cwd: &Path, rel: &Path, bytes: &[u8]) -> Result<(), PullRpcError> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::io::Write as _;
        use std::os::fd::{AsRawFd as _, FromRawFd as _};
        use std::os::unix::ffi::OsStrExt as _;

        fn cstring_component(component: &std::ffi::OsStr) -> Result<CString, PullRpcError> {
            CString::new(component.as_bytes()).map_err(|_| {
                PullRpcError::bad_request(
                    "in-VM write_branch_file: path component contains NUL byte",
                )
            })
        }

        fn open_workspace_dir(path: &Path) -> Result<std::fs::File, PullRpcError> {
            let raw = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                PullRpcError::bad_request(
                    "in-VM write_branch_file: workspace path contains NUL byte",
                )
            })?;
            let fd = unsafe {
                libc::open(
                    raw.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                return Err(PullRpcError::internal(format!(
                    "open workspace directory {}: {err}",
                    path.display()
                )));
            }
            Ok(unsafe { std::fs::File::from_raw_fd(fd) })
        }

        fn open_child_dir(
            parent: &std::fs::File,
            name: &CString,
            display: &Path,
        ) -> Result<std::fs::File, PullRpcError> {
            let fd = unsafe {
                libc::openat(
                    parent.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                )
            };
            if fd >= 0 {
                return Ok(unsafe { std::fs::File::from_raw_fd(fd) });
            }

            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(PullRpcError::bad_request(format!(
                    "in-VM write_branch_file: parent '{}' is not a safe directory",
                    display.display()
                )));
            }

            let mkdir_status = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) };
            if mkdir_status < 0 {
                let mkdir_err = std::io::Error::last_os_error();
                if mkdir_err.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(PullRpcError::internal(format!(
                        "create parent directory {}: {mkdir_err}",
                        display.display()
                    )));
                }
            }

            let fd = unsafe {
                libc::openat(
                    parent.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                return Err(PullRpcError::bad_request(format!(
                    "in-VM write_branch_file: parent '{}' is not a safe directory: {err}",
                    display.display()
                )));
            }
            Ok(unsafe { std::fs::File::from_raw_fd(fd) })
        }

        let components = rel
            .components()
            .map(|component| match component {
                Component::Normal(part) => Ok(part.to_owned()),
                _ => Err(PullRpcError::bad_request(format!(
                    "in-VM write_branch_file: path '{}' must be normalized before writing",
                    rel.display()
                ))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let Some((file_name, parent_components)) = components.split_last() else {
            return Err(PullRpcError::bad_request(
                "in-VM write_branch_file: path must name a file",
            ));
        };

        let mut dir = open_workspace_dir(cwd)?;
        let mut display = cwd.to_path_buf();
        for component in parent_components {
            display.push(component);
            dir = open_child_dir(&dir, &cstring_component(component)?, &display)?;
        }

        let file_name = cstring_component(file_name)?;
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                file_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o644,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(code) if code == libc::ELOOP || code == libc::EISDIR || code == libc::ENOTDIR
            ) {
                return Err(PullRpcError::bad_request(format!(
                    "in-VM write_branch_file: target '{}' is not a safe file",
                    rel.display()
                )));
            }
            return Err(PullRpcError::internal(format!(
                "write file {}: {err}",
                cwd.join(rel).display()
            )));
        }

        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        file.write_all(bytes).map_err(|err| {
            PullRpcError::internal(format!("write file {}: {err}", cwd.join(rel).display()))
        })
    }

    #[cfg(not(unix))]
    {
        let path = safe_in_vm_branch_write_target(cwd, rel)?;
        std::fs::write(&path, bytes)
            .map_err(|err| PullRpcError::internal(format!("write file {}: {err}", path.display())))
    }
}

/// SC21 D3: capture stdout of an arbitrary `git -C <cwd> <args>`
/// invocation. Returns the trimmed-as-utf8 stdout on success, or a
/// detailed error string on non-zero exit / spawn failure.
async fn run_git_command(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let label = format!("git {}", args.join(" "));
    let out = run_git_workspace_output(cwd, args, &label).await?;
    if !out.status.success() {
        return Err(format!(
            "`git {args:?}` failed (status={:?}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// SC21 D3: resolve a refname (branch name, tag, SHA) to its commit
/// SHA via `git rev-parse <ref>`.
async fn run_git_rev_parse(cwd: &Path, refname: &str) -> Result<String, String> {
    let out = run_git_command(cwd, &["rev-parse", refname]).await?;
    Ok(out.trim().to_string())
}

/// SC21 D3: capture the raw bytes of `git show <sha>:<path>`. Unlike
/// `run_git_command`, we keep the stdout as raw bytes — `git show` of a
/// binary blob must round-trip byte-for-byte through the response
/// payload's base64 encoding.
async fn run_git_show(cwd: &Path, sha: &str, path: &str) -> Result<Vec<u8>, String> {
    let spec = format!("{sha}:{path}");
    let label = format!("git show {spec}");
    let out = run_git_workspace_output(cwd, &["show", &spec], &label).await?;
    if !out.status.success() {
        return Err(format!(
            "`git show {spec}` failed (status={:?}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// SC21 D3: checkout a branch, creating it if it does not exist. The
/// caller's `write_branch_file` semantics expect to land on the named
/// branch ready for an `add` + `commit`; if the branch is missing we
/// create it from current HEAD.
async fn run_git_checkout(cwd: &Path, branch_id: &str) -> Result<(), String> {
    // Try plain checkout first; on failure create the branch.
    let branch_ref = format!("refs/heads/{branch_id}");
    let rev_parse_label = format!("git rev-parse --verify --quiet {branch_ref}");
    let exists = run_git_workspace_output(
        cwd,
        &["rev-parse", "--verify", "--quiet", &branch_ref],
        &rev_parse_label,
    )
    .await
    .map(|out| out.status.success())?;
    if exists {
        let checkout_label = format!("git checkout {branch_id}");
        let out =
            run_git_workspace_output(cwd, &["checkout", "-q", branch_id], &checkout_label).await?;
        if !out.status.success() {
            return Err(format!(
                "`git checkout {branch_id}` failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    } else {
        let checkout_label = format!("git checkout -b {branch_id}");
        let out =
            run_git_workspace_output(cwd, &["checkout", "-q", "-b", branch_id], &checkout_label)
                .await?;
        if !out.status.success() {
            return Err(format!(
                "`git checkout -b {branch_id}` failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Count `diff --git` boundaries and `+` / `-` lines (excluding
/// `+++` / `---` headers) in a unified diff. Used to populate
/// [`SessionDiffPayload::files_changed`] / `lines_added` /
/// `lines_removed` without bringing in a full unified-diff parser.
fn summarize_unified_diff(diff: &str) -> (u32, u32, u32) {
    let mut files_changed = 0u32;
    let mut lines_added = 0u32;
    let mut lines_removed = 0u32;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            files_changed += 1;
        } else if line.starts_with("+++ ") || line.starts_with("--- ") {
            // header — skip
        } else if line.starts_with('+') {
            lines_added += 1;
        } else if line.starts_with('-') {
            lines_removed += 1;
        }
    }
    (files_changed, lines_added, lines_removed)
}

/// SC29 (AF 5.2): parse a unified `git diff` into per-file structured
/// entries shaped like the REST contract's `SnapshotDiffFileStat`
/// (camelCase JSON: `path`, `oldPath`, `status`, `linesAdded`,
/// `linesRemoved`, `binary`). The server forwards these opaque values
/// into `SessionDiffResponse.files` without re-parsing, so they must
/// match that struct's field names.
///
/// `status` is one of `added`, `deleted`, `renamed`, or `modified`,
/// derived from the `new file` / `deleted file` / `rename` markers and
/// the `--- /dev/null` / `+++ /dev/null` sentinels. Binary files report
/// zero added/removed lines (git emits no `+`/`-` hunks for them).
fn parse_unified_diff_files(diff: &str) -> Vec<serde_json::Value> {
    fn strip_ab(p: &str) -> String {
        p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).unwrap_or(p).to_string()
    }
    fn header_paths(header: &str) -> Option<(String, String)> {
        let rest = header.strip_prefix("diff --git ")?;
        let idx = rest.find(" b/")?;
        let a = rest[..idx].trim();
        let b = rest[idx + 1..].trim();
        Some((strip_ab(a), strip_ab(b)))
    }

    let lines: Vec<&str> = diff.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].starts_with("diff --git ") {
            i += 1;
            continue;
        }
        let (mut a_path, mut b_path) = match header_paths(lines[i]) {
            Some((a, b)) => (Some(a), Some(b)),
            None => (None, None),
        };
        i += 1;
        let (mut new_file, mut deleted, mut binary, mut rename) = (false, false, false, false);
        let (mut added, mut removed) = (0usize, 0usize);
        while i < lines.len() && !lines[i].starts_with("diff --git ") {
            let l = lines[i];
            if l.starts_with("new file mode") {
                new_file = true;
            } else if l.starts_with("deleted file mode") {
                deleted = true;
            } else if let Some(r) = l.strip_prefix("rename from ") {
                a_path = Some(r.trim().to_string());
                rename = true;
            } else if let Some(r) = l.strip_prefix("rename to ") {
                b_path = Some(r.trim().to_string());
                rename = true;
            } else if l.starts_with("Binary files ") {
                binary = true;
            } else if let Some(p) = l.strip_prefix("--- ") {
                let p = p.trim();
                if p == "/dev/null" {
                    new_file = true;
                } else {
                    a_path = Some(strip_ab(p));
                }
            } else if let Some(p) = l.strip_prefix("+++ ") {
                let p = p.trim();
                if p == "/dev/null" {
                    deleted = true;
                } else {
                    b_path = Some(strip_ab(p));
                }
            } else if l.starts_with("@@") {
                // hunk header — not a content line
            } else if l.starts_with('+') {
                added += 1;
            } else if l.starts_with('-') {
                removed += 1;
            }
            i += 1;
        }

        let status = if rename {
            "renamed"
        } else if new_file {
            "added"
        } else if deleted {
            "deleted"
        } else {
            "modified"
        };
        // Deleted files key on their former path; everything else on the
        // post-image path.
        let path = if deleted {
            a_path.clone().or_else(|| b_path.clone())
        } else {
            b_path.clone().or_else(|| a_path.clone())
        }
        .unwrap_or_default();
        let old_path = if rename {
            a_path.clone().filter(|a| Some(a.as_str()) != b_path.as_deref())
        } else {
            None
        };
        if binary {
            added = 0;
            removed = 0;
        }
        out.push(serde_json::json!({
            "path": path,
            "oldPath": old_path,
            "status": status,
            "linesAdded": added,
            "linesRemoved": removed,
            "binary": binary,
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use ah_rest_api_contract::SessionToolStatus;

    fn harness_credentials(entries: &[(&str, &str)]) -> Vec<AgentCredentialEnv> {
        entries
            .iter()
            .map(|(name, value)| AgentCredentialEnv {
                name: name.to_string(),
                value: value.to_string(),
            })
            .collect()
    }

    /// A hosted `manager-harness` task placed on this executor runs the harness
    /// against the hosted API with the credentials its command carried.
    #[test]
    #[serial_test::parallel(env)]
    fn manager_harness_launch_runs_the_harness_against_the_hosted_api() {
        let log = create_test_log("manager-harness-launch");
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("cli.js");
        std::fs::write(&script, "// harness").expect("write a stand-in harness script");
        let nodejs = ah_core::nodejs_interpreter::NodejsCommand {
            path: PathBuf::from("node"),
            env_vars: vec![("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string())],
            is_electron: true,
        };
        let credentials = harness_credentials(&[
            ("AH_SDK_TOKEN", "sdk-token"),
            ("AH_SDK_BASE_URL", "https://cell.example.test/api/v1"),
            ("AH_TASK_ID", "task-1"),
            ("AH_PARENT_SESSION_ID", "session-1"),
        ]);
        let launch = manager_harness_launch(
            &nodejs,
            &script,
            Some("Ship it"),
            Some(Path::new("/workspace/task")),
            &credentials,
            Some("http://127.0.0.1:18081"),
        )
        .expect("a complete hosted manager-harness command launches");
        std::fs::write(&log, format!("{launch:?}\n")).expect("record the launch");
        assert_eq!(launch.program, PathBuf::from("node"));
        assert_eq!(
            launch.args,
            vec![
                script.display().to_string(),
                "--task".to_string(),
                "Ship it".to_string(),
                "--workspace".to_string(),
                Path::new("/workspace/task").display().to_string(),
                "--api-url".to_string(),
                "https://cell.example.test/api/v1".to_string(),
                "--llm-endpoint".to_string(),
                "http://127.0.0.1:18081".to_string(),
                "--parent-session-id".to_string(),
                "session-1".to_string(),
            ]
        );
        assert_eq!(
            launch.env,
            vec![("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string())]
        );
    }

    /// Without its API, its token, its task or an installed script, nothing is
    /// spawned, and the refusal names what is missing.
    #[test]
    #[serial_test::parallel(env)]
    fn manager_harness_launch_refuses_an_incomplete_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("cli.js");
        std::fs::write(&script, "// harness").expect("write a stand-in harness script");
        let nodejs = ah_core::nodejs_interpreter::NodejsCommand {
            path: PathBuf::from("node"),
            env_vars: Vec::new(),
            is_electron: false,
        };
        let complete = [
            ("AH_SDK_TOKEN", "sdk-token"),
            ("AH_SDK_BASE_URL", "https://cell.example.test/api/v1"),
        ];
        let refusal = |credentials: &[(&str, &str)], prompt: Option<&str>, script: &Path| {
            manager_harness_launch(
                &nodejs,
                script,
                prompt,
                None,
                &harness_credentials(credentials),
                None,
            )
            .expect_err("an incomplete command is refused")
            .message
        };
        assert!(refusal(&complete[..1], Some("go"), &script).contains("AH_SDK_BASE_URL"));
        assert!(refusal(&complete[1..], Some("go"), &script).contains("AH_SDK_TOKEN"));
        assert!(refusal(&complete, None, &script).contains("task prompt"));
        assert!(
            refusal(&complete, Some("go"), &dir.path().join("missing.js"))
                .contains("AH_MANAGER_HARNESS_SCRIPT")
        );
    }

    fn create_test_log(test_name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ah-in-vm-local-services-{test_name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, format!("starting {test_name}\n"))
            .expect("test log should be created");
        path
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set_path(key: &'static str, value: &Path) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, previous }
        }

        fn remove(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                std::env::remove_var(key);
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            unsafe {
                if let Some(previous) = &self.previous {
                    std::env::set_var(self.key, previous);
                } else {
                    std::env::remove_var(self.key);
                }
            }
        }
    }

    #[cfg(unix)]
    fn set_file_modified_time_for_test(path: &Path, unix_seconds: i64) {
        use std::os::unix::ffi::OsStrExt as _;

        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .expect("test path should not contain interior nul bytes");
        let times = [
            libc::timeval {
                tv_sec: unix_seconds as libc::time_t,
                tv_usec: 0,
            },
            libc::timeval {
                tv_sec: unix_seconds as libc::time_t,
                tv_usec: 0,
            },
        ];
        let result = unsafe { libc::utimes(c_path.as_ptr(), times.as_ptr()) };
        assert_eq!(
            result,
            0,
            "failed to set test mtime for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }

    fn codex_message_line_for_test(role: &str, content: &str) -> String {
        serde_json::json!({
            "timestamp": "2026-07-03T10:22:25.000Z",
            "type": "message",
            "payload": {
                "role": role,
                "content": [
                    {
                        "type": "text",
                        "text": content,
                    }
                ],
            },
        })
        .to_string()
    }

    fn codex_session_meta_line_for_test(cwd: &str, timestamp: &str) -> String {
        serde_json::json!({
            "timestamp": timestamp,
            "type": "session_meta",
            "payload": {
                "id": "codex-test-session",
                "timestamp": timestamp,
                "cwd": cwd,
                "originator": "codex-tui",
            },
        })
        .to_string()
    }

    #[derive(Default)]
    struct RecordingAhrSink {
        frames: StdMutex<Vec<(String, u64, usize)>>,
    }

    impl AhrFrameEnqueuer for RecordingAhrSink {
        fn enqueue_frame(&self, session_id: &str, frame: EncodedFrame) {
            self.frames.lock().unwrap().push((
                session_id.to_string(),
                frame.seq,
                frame.record_bytes.len(),
            ));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn final_ahr_upload_skips_records_already_sent_by_live_tailer() {
        let log_path = create_test_log("final_ahr_upload_skips_live_prefix");
        let sink = RecordingAhrSink::default();
        let upload_seq = AtomicU64::new(7);
        let records = vec![
            Record::Resize(ah_recorder::format::RecResize::new(1, 120, 40)),
            Record::Data(ah_recorder::format::RecData::new(2, 0, b"live".to_vec())),
            Record::Data(ah_recorder::format::RecData::new(3, 4, b"final".to_vec())),
        ];

        let progress =
            enqueue_ahr_records_to_sink(&sink, "vm-session-live", records, &upload_seq, 2);

        assert_eq!(
            progress,
            AhrUploadProgress {
                total_records: 3,
                uploaded_records: 1,
                last_seq: 8,
            },
            "final sweep should report only records beyond the live-uploaded prefix; log={}",
            log_path.display()
        );
        assert_eq!(
            upload_seq.load(Ordering::SeqCst),
            8,
            "final sweep should allocate exactly one new sequence; log={}",
            log_path.display()
        );
        let frames = sink.frames.lock().unwrap();
        assert_eq!(
            frames.len(),
            1,
            "only the unuploaded tail record should be enqueued; log={}",
            log_path.display()
        );
        assert_eq!(frames[0].0, "vm-session-live");
        assert_eq!(frames[0].1, 8);
        assert!(
            frames[0].2 > 0,
            "encoded AHR frame must not be empty; log={}",
            log_path.display()
        );
    }

    /// SC8: the recorder pipeline is too heavy to spin up in a fast
    /// unit test (it allocates a PTY, opens a brotli AHR writer, and
    /// expects a real agent binary on PATH). The previous SC7 unit
    /// tests covered the raw-spawn path; SC8's replacement is covered
    /// at the integration level by the live-VM SC8 demo documented in
    /// `docs/contributors/how-to-run-codex-in-the-agent-harbor-vm.md`.
    ///
    /// Pure-function helpers are still unit-testable.
    #[test]
    #[serial_test::parallel(env)]
    fn resolves_agent_binary_basename() {
        let resolved = resolve_agent_binary("codex");
        // Either /usr/local/bin/codex (when present in the sandbox)
        // or just "codex" (CI / macOS dev box).
        assert!(resolved.ends_with("codex"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_native_session_watch_root_uses_actual_agent_home() {
        let root = vm_native_session_watch_root(Path::new("/home/agent"), AgentSoftware::Claude)
            .expect("Claude should have a VM native session root");

        assert_eq!(root, PathBuf::from("/home/agent/.claude/projects"));
        assert!(
            !root.to_string_lossy().contains(".agent-harbor/agents"),
            "in-VM direct launches must watch the HOME the agent actually writes"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_native_session_watch_root_supports_grok_managed_home() {
        let log_path = create_test_log("vm_native_session_watch_root_supports_grok_managed_home");
        let root = vm_native_session_watch_root(Path::new("/home/agent"), AgentSoftware::Grok)
            .expect("Grok should have a VM native session root");
        std::fs::write(&log_path, format!("root={}\n", root.display()))
            .expect("write Grok root test log");
        assert_eq!(
            root,
            PathBuf::from("/home/agent/.grok/sessions"),
            "Grok guest upload must inspect its production native root; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn vm_copilot_monitoring_uses_real_roots_and_exact_events_file() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = create_test_log("vm_copilot_monitoring_roots-and-file-filter");
        let home = tempfile::tempdir().expect("temp guest home");
        let ah_home = tempfile::tempdir().expect("temp guest AH_HOME");
        let explicit_home = tempfile::tempdir().expect("temp explicit COPILOT_HOME");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let managed = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::Copilot,
            "/work/agent-harbor/target/debug/ah",
            &["copilot".to_string(), "--no-record".to_string()],
            &[],
        )
        .expect("managed Copilot launch should have a session root");
        let explicit = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::Copilot,
            "copilot",
            &[],
            &[(
                "COPILOT_HOME".to_string(),
                explicit_home.path().display().to_string(),
            )],
        )
        .expect("raw Copilot launch should honor COPILOT_HOME");
        let session_id = "40000000-0000-4000-8000-000000000001";
        let events = explicit.join(session_id).join("events.jsonl");
        let workspace = events.with_file_name("workspace.yaml");
        let other_jsonl = events.with_file_name("checkpoint.jsonl");
        std::fs::write(
            &log_path,
            format!(
                "managed={}\nexplicit={}\nevents={}\nworkspace={}\nother_jsonl={}\n",
                managed.display(),
                explicit.display(),
                events.display(),
                workspace.display(),
                other_jsonl.display()
            ),
        )
        .expect("write Copilot VM monitoring log");

        assert_eq!(
            agent_software_from_binary("/usr/local/bin/copilot"),
            Some(AgentSoftware::Copilot),
            "raw Copilot binary was not classified; log={}",
            log_path.display()
        );
        assert_eq!(
            managed,
            ah_home.path().join("agents/copilot/.copilot/session-state"),
            "managed Copilot root diverged from its launcher home; log={}",
            log_path.display()
        );
        assert_eq!(
            explicit,
            explicit_home.path().join("session-state"),
            "COPILOT_HOME did not take precedence; log={}",
            log_path.display()
        );
        assert!(
            is_vm_native_session_file(&events, AgentSoftware::Copilot)
                && !is_vm_native_session_file(&workspace, AgentSoftware::Copilot)
                && !is_vm_native_session_file(&other_jsonl, AgentSoftware::Copilot),
            "VM Copilot discovery accepted a non-events.jsonl path; log={}",
            log_path.display()
        );
        assert!(
            native_session_watcher(AgentSoftware::Copilot, events, None).is_some(),
            "VM Copilot path did not instantiate the production watcher; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn vm_native_session_watch_root_supports_antigravity_managed_and_explicit_homes() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = create_test_log(
            "vm_native_session_watch_root_supports_antigravity_managed_and_explicit_homes",
        );
        let home = tempfile::tempdir().expect("temp guest home");
        let ah_home = tempfile::tempdir().expect("temp guest AH_HOME");
        let gemini_dir = tempfile::tempdir().expect("temp explicit GEMINI_DIR");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());

        let managed = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::AntiGravity,
            "/work/agent-harbor/target/debug/ah",
            &[
                "agy".to_string(),
                "--no-record".to_string(),
                "review".to_string(),
            ],
            &[],
        )
        .expect("managed AntiGravity launch should have a native session root");
        let explicit = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::AntiGravity,
            "agy",
            &["--print".to_string(), "review".to_string()],
            &[(
                "GEMINI_DIR".to_string(),
                gemini_dir.path().display().to_string(),
            )],
        )
        .expect("explicit AntiGravity launch should have a native session root");
        std::fs::write(
            &log_path,
            format!(
                "managed={}\nexplicit={}\n",
                managed.display(),
                explicit.display()
            ),
        )
        .expect("write AntiGravity root test log");

        assert_eq!(
            managed,
            ah_home.path().join("agents/agy/.gemini/antigravity-cli/brain"),
            "managed AntiGravity guest upload must inspect its projected home; log={}",
            log_path.display()
        );
        assert_eq!(
            explicit,
            gemini_dir.path().join("antigravity-cli/brain"),
            "raw AntiGravity guest upload must honor GEMINI_DIR; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_antigravity_discovery_requires_workspace_history_proof() {
        let log_path = create_test_log("vm_antigravity_discovery_requires_workspace_history_proof");
        let temp = tempfile::tempdir().expect("temp AntiGravity discovery fixture");
        let workspace = temp.path().join("workspace");
        let foreign_workspace = temp.path().join("foreign");
        std::fs::create_dir(&workspace).expect("create expected workspace");
        std::fs::create_dir(&foreign_workspace).expect("create foreign workspace");
        let state = temp.path().join("home/.gemini/antigravity-cli");
        let brain = state.join("brain");
        let transcript = brain
            .join("550e8400-e29b-41d4-a716-446655440000")
            .join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(transcript.parent().expect("transcript parent"))
            .expect("create transcript directory");

        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(1);
        let transcript_at = std::time::SystemTime::now();
        let history_at = transcript_at + std::time::Duration::from_millis(500);
        let prompt = "prove this VM session";
        let transcript_line = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": chrono::DateTime::<chrono::Utc>::from(transcript_at).to_rfc3339(),
            "content": format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>"),
        });
        std::fs::write(&transcript, format!("{transcript_line}\n"))
            .expect("write transcript fixture");
        let history_timestamp = history_at
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("history timestamp after epoch")
            .as_millis() as u64;
        let history_line = serde_json::json!({
            "display": prompt,
            "timestamp": history_timestamp,
            "workspace": workspace.display().to_string(),
        });
        std::fs::write(state.join("history.jsonl"), format!("{history_line}\n"))
            .expect("write history fixture");

        let proven = find_vm_native_session_files(
            &brain,
            AgentSoftware::AntiGravity,
            Some(&workspace),
            Some(cutoff),
            |_| false,
        )
        .expect("scan proven AntiGravity transcript");
        let foreign = find_vm_native_session_files(
            &brain,
            AgentSoftware::AntiGravity,
            Some(&foreign_workspace),
            Some(cutoff),
            |_| false,
        )
        .expect("scan foreign AntiGravity transcript");
        std::fs::write(
            &log_path,
            format!("proven={}\nforeign={}\n", proven.len(), foreign.len()),
        )
        .expect("write AntiGravity discovery log");

        assert_eq!(
            proven.len(),
            1,
            "proven transcript missing; log={}",
            log_path.display()
        );
        assert!(
            proven[0].ownership_proven,
            "production guest discovery did not retain ownership proof; log={}",
            log_path.display()
        );
        assert!(
            native_session_watcher(
                AgentSoftware::AntiGravity,
                proven[0].path.clone(),
                proven[0].session_id.clone(),
            )
            .is_some(),
            "proven AntiGravity transcript did not instantiate its watcher; log={}",
            log_path.display()
        );
        assert!(
            foreign.is_empty(),
            "foreign-workspace AntiGravity transcript was accepted; log={}",
            log_path.display()
        );
    }

    /// A synthetic guest AntiGravity conversation with ownership proof (the
    /// prompt is in `history.jsonl` for `workspace`). `files` lists the
    /// transcripts to write, each with the same two steps (prompt, model
    /// response): the full one carries [`VM_AGY_FULL_MARKER`] in the response,
    /// the lossy one elides it as `agy` does.
    struct VmAgyConversation {
        _temp: tempfile::TempDir,
        brain: PathBuf,
        workspace: PathBuf,
        logs: PathBuf,
        cutoff: std::time::SystemTime,
    }

    const VM_AGY_FULL_MARKER: &str = "complete-tool-output-only-in-the-full-transcript";

    fn write_vm_agy_conversation(files: &[&str]) -> VmAgyConversation {
        use ah_agents::agy_session::source::{TRANSCRIPT_FILE_NAME, TRANSCRIPT_FULL_FILE_NAME};

        let temp = tempfile::tempdir().expect("temp AntiGravity guest fixture");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).expect("create expected workspace");
        let state = temp.path().join("home/.gemini/antigravity-cli");
        let brain = state.join("brain");
        let logs = brain
            .join("3f2b8c1e-7d4a-4e9b-8c2d-1a5f6e7b8c9d")
            .join(".system_generated/logs");
        std::fs::create_dir_all(&logs).expect("create logs directory");

        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(1);
        let transcript_at = std::time::SystemTime::now();
        let prompt = "synthetic guest prompt";
        let created_at = chrono::DateTime::<chrono::Utc>::from(transcript_at).to_rfc3339();
        let user_step = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": created_at,
            "content": format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>"),
        });
        for file in files {
            let mut response = serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": created_at,
                "content": VM_AGY_FULL_MARKER,
            });
            match *file {
                TRANSCRIPT_FULL_FILE_NAME => {}
                TRANSCRIPT_FILE_NAME => {
                    response["content"] = serde_json::json!("complete-tool…");
                    response["truncated_fields"] = serde_json::json!(["content"]);
                }
                other => panic!("unexpected transcript fixture name {other}"),
            }
            std::fs::write(logs.join(file), format!("{user_step}\n{response}\n"))
                .expect("write transcript fixture");
        }
        let history_timestamp = (transcript_at + std::time::Duration::from_millis(500))
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("history timestamp after epoch")
            .as_millis() as u64;
        let history_line = serde_json::json!({
            "display": prompt,
            "timestamp": history_timestamp,
            "workspace": workspace.display().to_string(),
        });
        std::fs::write(state.join("history.jsonl"), format!("{history_line}\n"))
            .expect("write history fixture");
        VmAgyConversation {
            _temp: temp,
            brain,
            workspace,
            logs,
            cutoff,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_antigravity_session_file_accepts_both_transcripts_in_the_brain_layout() {
        let log_path = create_test_log(
            "vm_antigravity_session_file_accepts_both_transcripts_in_the_brain_layout",
        );
        let logs = Path::new("/home/agent/.gemini/antigravity-cli/brain/c1/.system_generated/logs");
        let accepted = [
            logs.join("transcript_full.jsonl"),
            logs.join("transcript.jsonl"),
        ];
        let rejected = [
            logs.join("chunks.jsonl"),
            logs.join("transcript_full.json"),
            PathBuf::from("/home/agent/.gemini/antigravity-cli/brain/c1/transcript_full.jsonl"),
            PathBuf::from("/home/agent/notes/.system_generated/logs/transcript_full.jsonl"),
        ];
        std::fs::write(
            &log_path,
            format!("accepted={accepted:?}\nrejected={rejected:?}\n"),
        )
        .expect("write AntiGravity file classification log");
        for path in &accepted {
            assert!(
                is_vm_native_session_file(path, AgentSoftware::AntiGravity),
                "guest discovery must accept {}; log={}",
                path.display(),
                log_path.display()
            );
        }
        for path in &rejected {
            assert!(
                !is_vm_native_session_file(path, AgentSoftware::AntiGravity),
                "guest discovery must reject {}; log={}",
                path.display(),
                log_path.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_antigravity_discovery_prefers_full_transcript_and_falls_back_to_lossy() {
        use ah_agents::agy_session::source::{TRANSCRIPT_FILE_NAME, TRANSCRIPT_FULL_FILE_NAME};

        let log_path = create_test_log(
            "vm_antigravity_discovery_prefers_full_transcript_and_falls_back_to_lossy",
        );
        let scan = |fixture: &VmAgyConversation, pinned: Option<&Path>| {
            find_vm_native_session_files(
                &fixture.brain,
                AgentSoftware::AntiGravity,
                Some(&fixture.workspace),
                Some(fixture.cutoff),
                |path| pinned == Some(path),
            )
            .expect("scan guest AntiGravity conversation")
            .into_iter()
            .map(|candidate| {
                assert!(candidate.ownership_proven, "ownership proof lost");
                candidate.path
            })
            .collect::<Vec<_>>()
        };

        let both = write_vm_agy_conversation(&[TRANSCRIPT_FILE_NAME, TRANSCRIPT_FULL_FILE_NAME]);
        let both_found = scan(&both, None);
        let lossy_only = write_vm_agy_conversation(&[TRANSCRIPT_FILE_NAME]);
        let lossy_found = scan(&lossy_only, None);
        let full_only = write_vm_agy_conversation(&[TRANSCRIPT_FULL_FILE_NAME]);
        let full_found = scan(&full_only, None);
        let pinned_lossy = both.logs.join(TRANSCRIPT_FILE_NAME);
        let pinned_found = scan(&both, Some(&pinned_lossy));
        std::fs::write(
            &log_path,
            format!(
                "both={both_found:?}\nlossy_only={lossy_found:?}\nfull_only={full_found:?}\n\
                 pinned_lossy={pinned_found:?}\n"
            ),
        )
        .expect("write AntiGravity preference log");

        assert_eq!(
            both_found,
            vec![both.logs.join(TRANSCRIPT_FULL_FILE_NAME)],
            "a conversation with both transcripts must be uploaded once, from the full one; log={}",
            log_path.display()
        );
        assert_eq!(
            lossy_found,
            vec![lossy_only.logs.join(TRANSCRIPT_FILE_NAME)],
            "the lossy transcript is the fallback when the full one is absent; log={}",
            log_path.display()
        );
        assert_eq!(
            full_found,
            vec![full_only.logs.join(TRANSCRIPT_FULL_FILE_NAME)],
            "a full-only conversation must be discovered; log={}",
            log_path.display()
        );
        assert_eq!(
            pinned_found,
            vec![pinned_lossy],
            "a transcript already being uploaded must not be switched to its sibling; log={}",
            log_path.display()
        );
    }

    /// The snapshot replay (the final sweep) uploads one conversation once:
    /// the events come from the full transcript only, or from the pinned
    /// lossy one when the live phase already forwarded it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_antigravity_snapshot_replay_uploads_one_transcript_per_conversation() {
        use ah_agents::agy_session::source::{TRANSCRIPT_FILE_NAME, TRANSCRIPT_FULL_FILE_NAME};
        use ah_agents::session_watchers::SessionEntryType;

        let log_path = create_test_log(
            "vm_antigravity_snapshot_replay_uploads_one_transcript_per_conversation",
        );
        let fixture = write_vm_agy_conversation(&[TRANSCRIPT_FILE_NAME, TRANSCRIPT_FULL_FILE_NAME]);
        let full = fixture.logs.join(TRANSCRIPT_FULL_FILE_NAME);
        let lossy = fixture.logs.join(TRANSCRIPT_FILE_NAME);
        let replay = |pinned: Vec<PathBuf>| {
            let fixture = &fixture;
            async move {
                collect_native_session_event_lines_once(
                    AgentSoftware::AntiGravity,
                    &fixture.brain,
                    Arc::new(AsyncMutex::new(HashSet::new())),
                    Some(fixture.cutoff),
                    Some(&fixture.workspace),
                    |path| pinned.iter().any(|pinned| pinned == path),
                )
                .await
                .expect("replay guest AntiGravity conversation")
            }
        };
        let unpinned = replay(Vec::new()).await;
        let pinned = replay(vec![lossy.clone()]).await;
        let messages = |lines: &[NativeSessionEventLine]| {
            lines
                .iter()
                .filter_map(|line| match &line.event.entry_type {
                    SessionEntryType::UserMessage { content, .. }
                    | SessionEntryType::AgentMessage { content, .. } => {
                        Some((line.path.clone(), content.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let unpinned_messages = messages(&unpinned);
        let pinned_messages = messages(&pinned);
        std::fs::write(
            &log_path,
            format!("unpinned={unpinned_messages:?}\npinned={pinned_messages:?}\n"),
        )
        .expect("write AntiGravity replay log");

        assert!(
            !unpinned.is_empty() && unpinned.iter().all(|line| line.path == full),
            "replay must read only the full transcript; log={}",
            log_path.display()
        );
        assert_eq!(
            unpinned_messages.len(),
            2,
            "the prompt and the response must each be uploaded exactly once; log={}",
            log_path.display()
        );
        assert_eq!(
            unpinned_messages
                .iter()
                .filter(|(_, content)| content.contains(VM_AGY_FULL_MARKER))
                .count(),
            1,
            "the uploaded response must carry the full transcript's content once; log={}",
            log_path.display()
        );
        assert!(
            !pinned.is_empty() && pinned.iter().all(|line| line.path == lossy),
            "a replay after a live lossy upload must stay on the lossy file; log={}",
            log_path.display()
        );
        assert_eq!(
            pinned_messages.len(),
            2,
            "the pinned replay must upload each step exactly once; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_snapshot_command_forwards_pinned_paths() {
        let log_path = create_test_log("native_session_snapshot_command_forwards_pinned_paths");
        // The second path looks like a flag: it must still round-trip as a
        // pinned path rather than switch the reader into follow mode.
        let pinned = [
            PathBuf::from(
                "/home/agent/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript.jsonl",
            ),
            PathBuf::from("--follow"),
        ];
        let command = native_session_events_child_command(
            AgentSoftware::AntiGravity,
            Path::new("/home/agent/.gemini/antigravity-cli/brain"),
            NativeSessionEventsMode::Snapshot { pinned: &pinned },
            None,
            None,
        );
        std::fs::write(&log_path, format!("command={command:?}\n"))
            .expect("write snapshot command log");
        assert!(
            !command.iter().any(|arg| arg == "--follow")
                && command.contains(&format!("--pinned-path={}", pinned[0].display())),
            "snapshot reader must receive the live phase's pinned transcript; log={}",
            log_path.display()
        );

        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: NativeSessionEventsArgs,
        }
        let parsed = <Wrapper as clap::Parser>::try_parse_from(
            std::iter::once("native-session-events".to_string())
                .chain(command.iter().skip_while(|arg| *arg != "--agent").cloned()),
        )
        .expect("snapshot command parses as NativeSessionEventsArgs");
        assert_eq!(
            parsed.args.pinned_paths,
            pinned.to_vec(),
            "pinned paths must round-trip through the reader CLI; log={}",
            log_path.display()
        );
        assert!(
            !parsed.args.follow,
            "a pinned path must never parse as the follow flag; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn vm_native_session_watch_root_for_ah_codex_uses_managed_codex_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path =
            create_test_log("vm_native_session_watch_root_for_ah_codex_uses_managed_home");
        let home = tempfile::tempdir().expect("temp home");
        let ah_home = tempfile::tempdir().expect("temp AH_HOME");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let args = vec![
            "codex".to_string(),
            "--no-record".to_string(),
            "--no-sandbox".to_string(),
            "--working-copy".to_string(),
            "in-place".to_string(),
            "fix tests".to_string(),
        ];

        let root = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::Codex,
            "/work/agent-harbor/target/debug/ah",
            &args,
            &[],
        )
        .expect("Codex direct launcher should have a native session root");

        assert_eq!(
            root,
            ah_home.path().join("agents/codex/.codex/sessions"),
            "`ah codex` with default isolated home must watch the CODEX_HOME used by the child; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn vm_native_session_watch_root_for_raw_codex_honors_codex_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path =
            create_test_log("vm_native_session_watch_root_for_raw_codex_honors_codex_home");
        let home = tempfile::tempdir().expect("temp home");
        let codex_home = tempfile::tempdir().expect("temp CODEX_HOME");
        let _ah_home = EnvVarGuard::remove("AH_HOME");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let env_vars = vec![(
            "CODEX_HOME".to_string(),
            codex_home.path().display().to_string(),
        )];

        let root = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::Codex,
            "codex",
            &["exec".to_string(), "-".to_string()],
            &env_vars,
        )
        .expect("raw Codex should have a native session root");

        assert_eq!(
            root,
            codex_home.path().join("sessions"),
            "raw Codex launches must still honor explicit CODEX_HOME; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn vm_native_session_watch_root_for_ah_codex_host_mode_honors_codex_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = create_test_log(
            "vm_native_session_watch_root_for_ah_codex_host_mode_honors_codex_home",
        );
        let home = tempfile::tempdir().expect("temp home");
        let codex_home = tempfile::tempdir().expect("temp CODEX_HOME");
        let _ah_home = EnvVarGuard::remove("AH_HOME");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let env_vars = vec![(
            "CODEX_HOME".to_string(),
            codex_home.path().display().to_string(),
        )];
        let args = vec![
            "codex".to_string(),
            "--no-record".to_string(),
            "--home-isolation".to_string(),
            "host".to_string(),
            "fix tests".to_string(),
        ];

        let root = vm_native_session_watch_root_for_launch(
            home.path(),
            AgentSoftware::Codex,
            "/work/agent-harbor/target/debug/ah",
            &args,
            &env_vars,
        )
        .expect("Codex host-home launch should have a native session root");

        assert_eq!(
            root,
            codex_home.path().join("sessions"),
            "`ah codex --home-isolation host` must not be forced into AH_HOME; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn native_session_events_command_wraps_reader_as_agent() {
        let _log = create_test_log("native-session-events-drop-privs-command");
        let session_root = Path::new("/home/agent/.claude/projects");
        let home = PathBuf::from("/home/agent");
        let (program, args) = native_session_events_command_parts(
            AgentSoftware::Claude,
            session_root,
            NativeSessionEventsMode::Follow,
            Some(&AgentPrivilegeWrapper::SudoDrop {
                user: "agent".to_string(),
                home: home.clone(),
            }),
            Some(1_700_000_123_456),
            Some(Path::new("/home/agent/agent-harbor")),
        );

        assert_eq!(program, locate_sudo_binary().display().to_string());
        assert!(
            args.starts_with(&["-n".to_string(), "-E".to_string(), "--".to_string()]),
            "native reader should use the non-interactive sudo bridge: {args:?}"
        );
        assert!(
            args.windows(6).any(|window| window
                == [
                    "server",
                    "drop-privs-exec",
                    "--user",
                    "agent",
                    "--home",
                    home.to_str().expect("utf8 home"),
                ]),
            "native reader should drop to the agent account before touching private transcripts: {args:?}"
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--log-file", INTERNAL_HELPER_LOG_FILE, "server",]),
            "drop-privs wrapper must not create root-owned log directories in the agent home: {args:?}"
        );

        let child_separator =
            args.iter().rposition(|arg| arg == "--").expect("drop-privs child separator");
        assert_eq!(
            &args[child_separator + 1..],
            &[
                locate_ah_binary().display().to_string(),
                "--log-file".to_string(),
                INTERNAL_HELPER_LOG_FILE.to_string(),
                "server".to_string(),
                "native-session-events".to_string(),
                "--agent".to_string(),
                "claude".to_string(),
                "--session-root".to_string(),
                "/home/agent/.claude/projects".to_string(),
                "--follow".to_string(),
                "--replay-cutoff-ms".to_string(),
                "1700000123456".to_string(),
                "--expected-cwd".to_string(),
                "/home/agent/agent-harbor".to_string(),
            ],
            "native session helper command should parse as the agent user"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_upload_guard_drop_aborts_worker_task_and_signals_stop() {
        let log_path =
            create_test_log("native_session_upload_guard_drop_aborts_worker_task_and_signals_stop");

        struct NotifyOnDrop(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for NotifyOnDrop {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_task = stop.clone();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let _notify = NotifyOnDrop(Some(dropped_tx));
            while !stop_for_task.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
        tokio::task::yield_now().await;

        let guard = NativeSessionUploadGuard {
            stop: stop.clone(),
            handle: Some(handle),
        };
        drop(guard);

        assert!(
            stop.load(Ordering::SeqCst),
            "dropping the guard must signal the native uploader to stop; log={}",
            log_path.display()
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "dropping the guard did not abort the native uploader task; log={}",
                    log_path.display()
                )
            })
            .expect("native uploader task should be dropped after abort");
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn native_session_upload_guard_stop_waits_for_final_replay_worker() {
        let log_path =
            create_test_log("native_session_upload_guard_stop_waits_for_final_replay_worker");

        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_task = stop.clone();
        let (started_tx, mut started_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            while !stop_for_task.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            let _ = started_tx.send(());
            tokio::time::sleep(std::time::Duration::from_secs(6)).await;
            let _ = finished_tx.send(());
        });
        tokio::task::yield_now().await;

        let guard = NativeSessionUploadGuard {
            stop: stop.clone(),
            handle: Some(handle),
        };
        let stop_task = tokio::spawn(async move {
            guard.stop().await;
        });

        let mut replay_started = false;
        for _ in 0..10 {
            tokio::time::advance(std::time::Duration::from_millis(100)).await;
            tokio::task::yield_now().await;
            match started_rx.try_recv() {
                Ok(()) => {
                    replay_started = true;
                    break;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => break,
            }
        }
        assert!(
            replay_started,
            "worker should observe graceful stop and begin final replay; log={}",
            log_path.display()
        );

        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        assert!(
            !stop_task.is_finished(),
            "graceful stop must not abandon the final native replay at the old 5s cutoff; log={}",
            log_path.display()
        );

        tokio::time::advance(std::time::Duration::from_millis(1001)).await;
        tokio::task::yield_now().await;
        finished_rx.await.unwrap_or_else(|_| {
            panic!(
                "worker should finish its final replay; log={}",
                log_path.display()
            )
        });
        stop_task.await.unwrap_or_else(|err| {
            panic!(
                "stop task should complete cleanly; log={}: {err}",
                log_path.display()
            )
        });
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn live_ahr_upload_guard_drop_aborts_worker_task_and_signals_stop() {
        let log_path =
            create_test_log("live_ahr_upload_guard_drop_aborts_worker_task_and_signals_stop");

        struct NotifyOnDrop(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for NotifyOnDrop {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_task = stop.clone();
        let uploaded_records = Arc::new(AtomicU64::new(0));
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let _notify = NotifyOnDrop(Some(dropped_tx));
            while !stop_for_task.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
        tokio::task::yield_now().await;

        let guard = LiveAhrUploadGuard {
            stop: stop.clone(),
            uploaded_records,
            handle: Some(handle),
        };
        drop(guard);

        assert!(
            stop.load(Ordering::SeqCst),
            "dropping the live AHR guard must signal the uploader to stop; log={}",
            log_path.display()
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "dropping the live AHR guard did not abort its task; log={}",
                    log_path.display()
                )
            })
            .expect("live AHR uploader task should be dropped after abort");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "linux")]
    async fn native_session_events_child_kill_on_drop_kills_os_process() {
        let log_path = create_test_log("native_session_events_child_kill_on_drop_kills_os_process");
        let child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; sleep 30"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|err| {
                panic!(
                    "failed to spawn kill_on_drop probe child; log={}: {err}",
                    log_path.display()
                )
            });
        let pid = child.id().expect("spawned child should have pid") as libc::pid_t;

        drop(child);

        for _ in 0..20 {
            let mut status = 0;
            let wait_result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if wait_result == pid || wait_result == -1 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        panic!(
            "kill_on_drop(true) did not terminate and reap child pid {pid}; log={}",
            log_path.display()
        );
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn native_session_root_waits_past_slow_first_agent_write() {
        let log_path = create_test_log("native_session_root_waits_past_slow_first_agent_write");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let session_root = workspace.path().join(".claude").join("projects");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_wait = stop.clone();
        let root_for_wait = session_root.clone();

        let wait = tokio::spawn(async move {
            wait_for_native_session_root(
                "slow-native-session",
                AgentSoftware::Claude,
                &root_for_wait,
                &stop_for_wait,
            )
            .await
        });

        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        std::fs::create_dir_all(&session_root).unwrap_or_else(|err| {
            panic!(
                "failed to create delayed native session root {}; log={}: {err}",
                session_root.display(),
                log_path.display()
            )
        });
        tokio::time::advance(NATIVE_SESSION_ROOT_POLL_INTERVAL).await;

        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), wait)
                .await
                .expect("native session root wait should finish; log captured at test path")
                .expect("native session root wait task should not panic"),
            "native session root wait must survive slow first agent writes; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_final_replay_uploads_existing_unseen_entries() {
        use ah_agents::session_watchers::SessionEntryType;

        let log_path =
            create_test_log("native_session_final_replay_uploads_existing_unseen_entries");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let project_dir = workspace
            .path()
            .join(".claude")
            .join("projects")
            .join("-home-agent-agent-harbor");
        std::fs::create_dir_all(&project_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create Claude project dir {}; log={}: {err}",
                project_dir.display(),
                log_path.display()
            )
        });
        let session_path = project_dir.join("session.jsonl");
        let first = ah_agents::ClaudeSessionEntry::user_message(
            "review the session".to_string(),
            "claude-session".to_string(),
            "/home/agent/agent-harbor".to_string(),
            "1.0.0".to_string(),
            None,
            None,
        );
        let second = ah_agents::ClaudeSessionEntry::assistant_message(
            "confirmed issue".to_string(),
            "claude-session".to_string(),
            "/home/agent/agent-harbor".to_string(),
            "1.0.0".to_string(),
            None,
            Some(first.uuid.clone()),
            Some("claude-test".to_string()),
        );
        let first_line = serde_json::to_string(&first).expect("serialize first Claude entry");
        let second_line = serde_json::to_string(&second).expect("serialize second Claude entry");
        let second_offset = first_line.len() as u64 + 1;
        std::fs::write(&session_path, format!("{first_line}\n{second_line}\n")).unwrap_or_else(
            |err| {
                panic!(
                    "failed to write Claude JSONL {}; log={}: {err}",
                    session_path.display(),
                    log_path.display()
                )
            },
        );

        let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
        seen_events.lock().await.insert((session_path.clone(), 0, 0));

        let events = collect_unseen_native_session_file_events(
            AgentSoftware::Claude,
            &session_path,
            None,
            seen_events,
        )
        .await
        .unwrap_or_else(|err| {
            panic!("final replay should collect JSONL entries; log={log_path:?}: {err}")
        });

        assert_eq!(
            events.len(),
            1,
            "final replay should skip already-seen offsets and recover the unseen line; log={}",
            log_path.display()
        );
        assert_eq!(events[0].file_offset, second_offset);
        match &events[0].entry_type {
            SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(content, "confirmed issue");
            }
            other => panic!(
                "expected replayed assistant message, got {other:?}; log={}",
                log_path.display()
            ),
        }
    }

    /// FSA2 round A2: the final replay delivers a record that Claude Code's
    /// causal gate still holds when the replay stops the watcher.
    ///
    /// The transcript's last record names a `parentUuid` the file does not
    /// hold (the root of a resumed, forked or compacted chain, or a sub-agent
    /// transcript's first record), so the live gate holds it for
    /// `CAUSAL_HOLD_LIMIT` of wall-clock time and only `stop` releases it
    /// sooner. Tokio's clock is paused: the replay's drain deadline (tokio
    /// time) passes as soon as the runtime is idle, while the gate's hold (the
    /// system clock) does not expire during the test. That is the slow host,
    /// made deterministic. A replay that waits for the hold to expire fails
    /// every time; one that stops the watcher at the end of its input and
    /// drains the channel until it closes keeps the record.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn native_session_final_replay_delivers_records_released_at_stop() {
        use ah_agents::session_watchers::SessionEntryType;

        let log_path = create_test_log("native_session_final_replay_delivers_released_records");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let session_path = workspace.path().join("session.jsonl");
        let record = |uuid: &str, parent: Option<&str>, content: &str| {
            serde_json::json!({
                "parentUuid": parent,
                "isSidechain": false,
                "userType": "external",
                "cwd": "/home/agent/agent-harbor",
                "sessionId": "00000000-0000-4000-8000-000000000001",
                "version": "test",
                "type": "user",
                "message": { "role": "user", "content": content },
                "uuid": uuid,
                "timestamp": "2026-10-21T00:00:00.000Z",
            })
            .to_string()
                + "\n"
        };
        std::fs::write(
            &session_path,
            format!(
                "{}{}",
                record("00000000-0000-4000-8000-0000000000a1", None, "REPLAY_ROOT"),
                // The parent is in another file: the gate holds this record.
                record(
                    "00000000-0000-4000-8000-0000000000a2",
                    Some("00000000-0000-4000-8000-0000000000ff"),
                    "REPLAY_UNDER_MISSING_PARENT"
                ),
            ),
        )
        .expect("write held-record Claude transcript");

        let events = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            collect_unseen_native_session_file_events(
                AgentSoftware::Claude,
                &session_path,
                None,
                Arc::new(AsyncMutex::new(HashSet::new())),
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("final replay hung; log={}", log_path.display()))
        .unwrap_or_else(|err| {
            panic!(
                "final replay failed on a record held at stop; log={}: {err}",
                log_path.display()
            )
        });
        std::fs::write(&log_path, format!("events={events:?}\n")).expect("write replay log");

        let contents = events
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => Some(content.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            contents,
            ["REPLAY_ROOT", "REPLAY_UNDER_MISSING_PARENT"],
            "final replay lost or reordered the record released at stop; log={}",
            log_path.display()
        );
    }

    /// FSA2 round C2: a native record can yield several events (a Claude
    /// Code assistant record with two calls, a user record with two
    /// results), all at the record's offset. The replay delivers each of
    /// them once: it tells a record's events apart by their place in the
    /// record, not only by the record's offset, and a second replay over the
    /// same seen set delivers nothing again.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_replay_delivers_every_event_of_a_multi_block_record() {
        use ah_agents::session_watchers::SessionEntryType;

        let log_path = create_test_log("native_session_replay_multi_block_record");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let session_path = workspace.path().join("session.jsonl");
        let record = |kind: &str, uuid: &str, parent: Option<&str>, content| {
            serde_json::json!({
                "parentUuid": parent,
                "isSidechain": false,
                "cwd": "/home/agent/agent-harbor",
                "sessionId": "00000000-0000-4000-8000-0000000000c2",
                "version": "test",
                "type": kind,
                "message": { "role": kind, "content": content },
                "uuid": uuid,
                "timestamp": "2026-10-22T00:00:00.000Z",
            })
            .to_string()
                + "\n"
        };
        std::fs::write(
            &session_path,
            [
                record(
                    "user",
                    "c2-prompt",
                    None,
                    serde_json::json!("Compare them."),
                ),
                record(
                    "assistant",
                    "c2-calls",
                    Some("c2-prompt"),
                    serde_json::json!([
                        {"type": "tool_use", "id": "toolu_c2_a", "name": "Read", "input": {}},
                        {"type": "tool_use", "id": "toolu_c2_b", "name": "Read", "input": {}},
                    ]),
                ),
                record(
                    "user",
                    "c2-results",
                    Some("c2-calls"),
                    serde_json::json!([
                        {"type": "tool_result", "tool_use_id": "toolu_c2_a", "content": "alpha"},
                        {"type": "tool_result", "tool_use_id": "toolu_c2_b", "content": "beta"},
                    ]),
                ),
            ]
            .concat(),
        )
        .expect("write multi-block Claude transcript");
        let seen: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));

        let events = collect_unseen_native_session_file_events(
            AgentSoftware::Claude,
            &session_path,
            None,
            seen.clone(),
        )
        .await
        .unwrap_or_else(|err| panic!("replay failed; log={}: {err}", log_path.display()));
        let again = collect_unseen_native_session_file_events(
            AgentSoftware::Claude,
            &session_path,
            None,
            seen,
        )
        .await
        .unwrap_or_else(|err| panic!("second replay failed; log={}: {err}", log_path.display()));
        std::fs::write(&log_path, format!("events={events:?}\nagain={again:?}\n"))
            .expect("write replay log");

        let delivered = events
            .iter()
            .map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => format!("user:{content}"),
                SessionEntryType::ToolUse { tool_id, .. } => {
                    format!("call:{}", tool_id.as_deref().unwrap_or_default())
                }
                SessionEntryType::ToolResult {
                    tool_id, content, ..
                } => {
                    format!("result:{tool_id}:{content}")
                }
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            delivered,
            [
                "user:Compare them.",
                "call:toolu_c2_a",
                "call:toolu_c2_b",
                "result:toolu_c2_a:alpha",
                "result:toolu_c2_b:beta",
            ],
            "the replay lost an event that shares its record's offset; log={}",
            log_path.display()
        );
        assert!(
            again.is_empty(),
            "a second replay delivered an event again; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_replay_skips_stale_codex_rollouts_before_upload_cutoff() {
        use ah_agents::session_watchers::SessionEntryType;

        let log_path = create_test_log(
            "native_session_replay_skips_stale_codex_rollouts_before_upload_cutoff",
        );
        let workspace = tempfile::tempdir().expect("temp workspace");
        let sessions_root = workspace.path().join(".codex").join("sessions");
        let day_dir = sessions_root.join("2026").join("07").join("03");
        std::fs::create_dir_all(&day_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create Codex session dir {}; log={}: {err}",
                day_dir.display(),
                log_path.display()
            )
        });

        let stale_path = day_dir.join("rollout-2026-07-03T09-00-00-stale.jsonl");
        let fresh_path = day_dir.join("rollout-2026-07-03T10-22-25-fresh.jsonl");
        let expected_cwd = workspace.path().join("agent-harbor");
        std::fs::create_dir_all(&expected_cwd).unwrap_or_else(|err| {
            panic!(
                "failed to create expected workspace {}; log={}: {err}",
                expected_cwd.display(),
                log_path.display()
            )
        });
        std::fs::write(
            &stale_path,
            format!(
                "{}\n{}\n",
                codex_session_meta_line_for_test(
                    &expected_cwd.display().to_string(),
                    "2026-07-03T10:00:00.000Z"
                ),
                codex_message_line_for_test("assistant", "Completed iteration 1.12 stale")
            ),
        )
        .unwrap_or_else(|err| {
            panic!(
                "failed to write stale Codex rollout {}; log={}: {err}",
                stale_path.display(),
                log_path.display()
            )
        });
        std::fs::write(
            &fresh_path,
            format!(
                "{}\n{}\n",
                codex_session_meta_line_for_test(
                    &expected_cwd.display().to_string(),
                    "2026-07-03T10:22:24.000Z"
                ),
                codex_message_line_for_test("assistant", "Curated-Backlog Iteration 1.14 fresh")
            ),
        )
        .unwrap_or_else(|err| {
            panic!(
                "failed to write fresh Codex rollout {}; log={}: {err}",
                fresh_path.display(),
                log_path.display()
            )
        });

        let replay_cutoff =
            native_session_timestamp_from_rfc3339("2026-07-03T10:20:00.000Z").unwrap();
        let after_cutoff_secs = native_session_timestamp_from_rfc3339("2026-07-03T10:30:00.000Z")
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        set_file_modified_time_for_test(&stale_path, after_cutoff_secs);
        set_file_modified_time_for_test(&fresh_path, after_cutoff_secs);

        let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
        let lines = collect_native_session_event_lines_once(
            AgentSoftware::Codex,
            &sessions_root,
            seen_events,
            Some(replay_cutoff),
            Some(&expected_cwd),
            |_| false,
        )
        .await
        .unwrap_or_else(|err| {
            panic!("native replay should parse Codex rollout files; log={log_path:?}: {err}")
        });

        let messages: Vec<_> = lines
            .iter()
            .filter_map(|line| match &line.event.entry_type {
                SessionEntryType::AgentMessage { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            vec!["Curated-Backlog Iteration 1.14 fresh"],
            "native replay must not inject stale Codex rollout content into a new session; log={}",
            log_path.display()
        );
        assert!(
            lines.iter().all(|line| line.path == fresh_path),
            "all replayed events should come from the fresh rollout; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_replay_pins_matching_opencode_sqlite_session() {
        let log_path = create_test_log("native_session_replay_pins_opencode_sqlite_session");
        let temp = tempfile::tempdir().expect("create OpenCode replay root");
        let workspace = temp.path().join("workspace");
        let foreign_workspace = temp.path().join("foreign-workspace");
        std::fs::create_dir_all(&workspace).expect("create OpenCode target workspace");
        std::fs::create_dir_all(&foreign_workspace).expect("create OpenCode foreign workspace");
        let database = temp.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&database).expect("create OpenCode replay database");
        conn.execute_batch(
            "CREATE TABLE session (\
                id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL\
             );\
             CREATE TABLE message (\
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL, \
                time_created INTEGER NOT NULL\
             );\
             CREATE TABLE part (\
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, message_id TEXT NOT NULL, \
                data TEXT NOT NULL, time_created INTEGER NOT NULL\
             );",
        )
        .expect("create OpenCode replay schema");
        let replay_cutoff = std::time::SystemTime::now();
        let created_ms = chrono::Utc::now().timestamp_millis() + 30_000;
        for (session_id, directory, updated, sentinel) in [
            ("ses_target", &workspace, 10_i64, "TARGET_SQLITE_SENTINEL"),
            (
                "ses_foreign",
                &foreign_workspace,
                100_i64,
                "FOREIGN_SQLITE_SENTINEL",
            ),
        ] {
            let message_id = format!("msg_{session_id}");
            let part_id = format!("prt_{session_id}");
            conn.execute(
                "INSERT INTO session (id, directory, time_created, time_updated) \
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    session_id,
                    directory.display().to_string(),
                    created_ms,
                    updated
                ],
            )
            .expect("insert OpenCode replay session");
            conn.execute(
                "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    message_id,
                    session_id,
                    serde_json::json!({"role": "user"}).to_string(),
                    created_ms
                ],
            )
            .expect("insert OpenCode replay message");
            conn.execute(
                "INSERT INTO part (id, session_id, message_id, data, time_created) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    part_id,
                    session_id,
                    message_id,
                    serde_json::json!({
                        "id": part_id,
                        "type": "text",
                        "text": sentinel
                    })
                    .to_string(),
                    created_ms
                ],
            )
            .expect("insert OpenCode replay part");
        }
        drop(conn);

        let lines = collect_native_session_event_lines_once(
            AgentSoftware::Opencode,
            temp.path(),
            Arc::new(AsyncMutex::new(HashSet::new())),
            Some(replay_cutoff),
            Some(&workspace),
            |_| false,
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "OpenCode replay failed; log={}: {error}",
                log_path.display()
            )
        });
        let raw = lines
            .iter()
            .filter_map(|line| line.event.raw_json.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&log_path, format!("events={}\n{raw}\n", lines.len()))
            .expect("write OpenCode replay log");
        assert!(
            raw.contains("TARGET_SQLITE_SENTINEL"),
            "guest replay lost the launch-owned OpenCode session; log={}",
            log_path.display()
        );
        assert!(
            !raw.contains("FOREIGN_SQLITE_SENTINEL"),
            "guest replay switched to the newer foreign OpenCode session; log={}",
            log_path.display()
        );
    }

    #[derive(Debug)]
    struct DelayedReplayWatcher {
        path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        delay: std::time::Duration,
    }

    #[async_trait::async_trait]
    impl ah_agents::session_watchers::SessionFileWatcher for DelayedReplayWatcher {
        fn agent_type(&self) -> ah_core::observed_events::AgentType {
            ah_core::observed_events::AgentType::Grok
        }

        fn session_path(&self) -> &Path {
            &self.path
        }

        async fn start(
            &mut self,
            start_from_end: bool,
        ) -> ah_agents::session_watchers::SessionWatcherResult<
            tokio::sync::mpsc::Receiver<ah_agents::session_watchers::SessionFileEvent>,
        > {
            assert!(
                !start_from_end,
                "replay regression must read existing events"
            );
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let delay = self.delay;
            let offset = self.offset.clone();
            let running = self.running.clone();
            let file_len = std::fs::metadata(&self.path)?.len();
            running.store(true, Ordering::SeqCst);
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let event = ah_agents::session_watchers::SessionFileEvent::new(
                    "delayed-replay-event".to_string(),
                    ah_agents::session_watchers::SessionEntryType::AgentMessage {
                        content: "DELAYED_REPLAY_SENTINEL".to_string(),
                        is_thinking: false,
                    },
                    0,
                    ah_core::observed_events::AgentType::Grok,
                );
                if tx.send(event).await.is_ok() {
                    offset.store(file_len, Ordering::SeqCst);
                }
                running.store(false, Ordering::SeqCst);
            });
            Ok(rx)
        }

        async fn stop(&mut self) -> ah_agents::session_watchers::SessionWatcherResult<()> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn is_running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }

        fn current_offset(&self) -> u64 {
            self.offset.load(Ordering::SeqCst)
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_replay_waits_until_delayed_watcher_is_caught_up() {
        let log_path = create_test_log("native_session_replay_waits_for_caught_up");
        let temp = tempfile::tempdir().expect("create delayed replay fixture");
        let session_path = temp.path().join("chat_history.jsonl");
        std::fs::write(&session_path, "queued native event\n")
            .expect("write delayed replay source");
        let delay = std::time::Duration::from_millis(350);
        let mut watcher = DelayedReplayWatcher {
            path: session_path.clone(),
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            delay,
        };
        let started_at = tokio::time::Instant::now();

        let events = collect_unseen_native_session_events_from_watcher(
            &mut watcher,
            &session_path,
            Arc::new(AsyncMutex::new(HashSet::new())),
            false,
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "delayed replay collection failed; log={}: {error}",
                log_path.display()
            )
        });
        let elapsed = started_at.elapsed();
        std::fs::write(
            &log_path,
            format!("elapsed={elapsed:?} events={events:?}\n"),
        )
        .expect("write delayed replay log");

        assert!(
            elapsed >= delay,
            "collector returned before the delayed scan completed; log={}",
            log_path.display()
        );
        assert_eq!(
            events.len(),
            1,
            "collector lost an event delivered after the former idle boundary; log={}",
            log_path.display()
        );
        match &events[0].entry_type {
            ah_agents::session_watchers::SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(
                    content,
                    "DELAYED_REPLAY_SENTINEL",
                    "collector returned the wrong delayed event; log={}",
                    log_path.display()
                );
            }
            other => panic!(
                "collector returned {other:?} instead of the delayed event; log={}",
                log_path.display()
            ),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_replay_accepts_grok_uuid_v7_and_rejects_unproven_path() {
        let log_path = create_test_log("native_session_replay_filters_grok_session_identity");
        let temp = tempfile::tempdir().expect("create Grok replay root");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create Grok replay workspace");
        let cutoff = std::time::SystemTime::now();
        let encoded_cwd = workspace.display().to_string().replace('/', "%2F");
        let valid = temp
            .path()
            .join(&encoded_cwd)
            .join(uuid::Uuid::now_v7().to_string())
            .join("chat_history.jsonl");
        let invalid = temp
            .path()
            .join(encoded_cwd)
            .join("unproven-session-id")
            .join("chat_history.jsonl");
        std::fs::create_dir_all(valid.parent().expect("valid Grok parent"))
            .expect("create valid Grok session directory");
        std::fs::create_dir_all(invalid.parent().expect("invalid Grok parent"))
            .expect("create invalid Grok session directory");
        std::fs::write(
            &valid,
            "{\"type\":\"assistant\",\"content\":\"TARGET_GROK_SENTINEL\"}\n",
        )
        .expect("write valid Grok history");
        std::fs::write(
            &invalid,
            "{\"type\":\"assistant\",\"content\":\"FOREIGN_GROK_SENTINEL\"}\n",
        )
        .expect("write invalid Grok history");
        let old_mtime = cutoff
            .duration_since(std::time::UNIX_EPOCH)
            .expect("Grok cutoff after Unix epoch")
            .as_secs()
            .saturating_sub(60) as i64;
        set_file_modified_time_for_test(&valid, old_mtime);
        set_file_modified_time_for_test(&invalid, old_mtime);

        let candidates = find_vm_native_session_files(
            temp.path(),
            AgentSoftware::Grok,
            Some(&workspace),
            Some(cutoff),
            |_| false,
        )
        .unwrap_or_else(|error| {
            panic!(
                "bounded Grok discovery failed unexpectedly; log={}: {error}",
                log_path.display()
            )
        });
        assert_eq!(
            candidates.len(),
            1,
            "Grok discovery must select only the UUIDv7-attributed source; candidates={candidates:?}; log={}",
            log_path.display()
        );
        assert_eq!(candidates[0].path, valid);
        assert!(
            candidates[0].ownership_proven,
            "scoped Grok discovery must preserve its ownership proof; log={}",
            log_path.display()
        );
        assert_eq!(
            native_session_replay_start_offset(&valid, Some(cutoff), true),
            0,
            "proven same-session history must survive stale filesystem mtime; log={}",
            log_path.display()
        );
        assert_eq!(
            native_session_replay_start_offset(&valid, Some(cutoff), false),
            std::fs::metadata(&valid).expect("stat Grok replay fixture").len(),
            "unproven replay must retain the pre-cutoff filesystem baseline; log={}",
            log_path.display()
        );

        let lines = collect_native_session_event_lines_once(
            AgentSoftware::Grok,
            temp.path(),
            Arc::new(AsyncMutex::new(HashSet::new())),
            Some(cutoff),
            Some(&workspace),
            |_| false,
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "Grok guest replay failed; log={}: {error}",
                log_path.display()
            )
        });
        let rendered = format!("{lines:?}");
        let mut over_depth = temp.path().join("over-depth");
        std::fs::create_dir(&over_depth).expect("create over-depth replay fixture");
        for index in 0..=NATIVE_SESSION_SCAN_DEPTH_LIMIT {
            over_depth.push(format!("level-{index}"));
            std::fs::create_dir(&over_depth).expect("extend over-depth replay fixture");
        }
        let depth_error = find_vm_native_session_files(
            temp.path(),
            AgentSoftware::Grok,
            Some(&workspace),
            Some(cutoff),
            |_| false,
        )
        .expect_err("over-depth guest native tree must fail closed");
        std::fs::write(
            &log_path,
            format!("candidates={candidates:?}\nevents={rendered}\ndepth_error={depth_error}\n"),
        )
        .expect("write Grok replay log");
        assert!(
            rendered.contains("TARGET_GROK_SENTINEL"),
            "guest replay lost the UUIDv7-attributed Grok session; log={}",
            log_path.display()
        );
        assert!(
            !rendered.contains("FOREIGN_GROK_SENTINEL"),
            "guest replay accepted a Grok path without launch-time proof; log={}",
            log_path.display()
        );
        assert!(
            depth_error.contains("maximum scan depth"),
            "guest replay returned the wrong resource-bound error; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_replay_filters_codex_rollouts_by_expected_cwd() {
        use ah_agents::session_watchers::SessionEntryType;

        let log_path =
            create_test_log("native_session_replay_filters_codex_rollouts_by_expected_cwd");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let sessions_root = workspace.path().join(".codex").join("sessions");
        let day_dir = sessions_root.join("2026").join("07").join("03");
        std::fs::create_dir_all(&day_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create Codex session dir {}; log={}: {err}",
                day_dir.display(),
                log_path.display()
            )
        });

        let expected_workspace = workspace.path().join("agent-harbor");
        let other_workspace = workspace.path().join("other-agent-harbor");
        std::fs::create_dir_all(&expected_workspace).unwrap_or_else(|err| {
            panic!(
                "failed to create expected workspace {}; log={}: {err}",
                expected_workspace.display(),
                log_path.display()
            )
        });
        std::fs::create_dir_all(&other_workspace).unwrap_or_else(|err| {
            panic!(
                "failed to create other workspace {}; log={}: {err}",
                other_workspace.display(),
                log_path.display()
            )
        });

        let expected_path = day_dir.join("rollout-2026-07-03T10-00-00-expected.jsonl");
        let other_path = day_dir.join("rollout-2026-07-03T10-00-01-other.jsonl");
        std::fs::write(
            &expected_path,
            format!(
                "{}\n{}\n",
                codex_session_meta_line_for_test(
                    &expected_workspace.display().to_string(),
                    "2026-07-03T10:22:24.000Z"
                ),
                codex_message_line_for_test("assistant", "Curated-Backlog Iteration 1.16 expected"),
            ),
        )
        .unwrap_or_else(|err| {
            panic!(
                "failed to write expected Codex rollout {}; log={}: {err}",
                expected_path.display(),
                log_path.display()
            )
        });
        std::fs::write(
            &other_path,
            format!(
                "{}\n{}\n",
                codex_session_meta_line_for_test(
                    &other_workspace.display().to_string(),
                    "2026-07-03T10:22:25.000Z"
                ),
                codex_message_line_for_test("assistant", "Curated-Backlog Iteration 1.15 stale"),
            ),
        )
        .unwrap_or_else(|err| {
            panic!(
                "failed to write other Codex rollout {}; log={}: {err}",
                other_path.display(),
                log_path.display()
            )
        });

        let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
        let replay_cutoff =
            native_session_timestamp_from_rfc3339("2026-07-03T10:20:00.000Z").unwrap();
        let lines = collect_native_session_event_lines_once(
            AgentSoftware::Codex,
            &sessions_root,
            seen_events,
            Some(replay_cutoff),
            Some(&expected_workspace),
            |_| false,
        )
        .await
        .unwrap_or_else(|err| {
            panic!("native replay should parse Codex rollout files; log={log_path:?}: {err}")
        });

        let messages: Vec<_> = lines
            .iter()
            .filter_map(|line| match &line.event.entry_type {
                SessionEntryType::AgentMessage { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            vec!["Curated-Backlog Iteration 1.16 expected"],
            "native replay must not attach a new session to another workspace's Codex rollout; log={}",
            log_path.display()
        );
        assert!(
            lines.iter().all(|line| line.path == expected_path),
            "all replayed events should come from the cwd-matched rollout; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn native_session_event_snapshot_lines_include_path_and_event() {
        use ah_agents::session_watchers::SessionEntryType;

        let log_path =
            create_test_log("native_session_event_snapshot_lines_include_path_and_event");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let project_dir = workspace
            .path()
            .join(".claude")
            .join("projects")
            .join("-home-agent-agent-harbor");
        std::fs::create_dir_all(&project_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create Claude project dir {}; log={}: {err}",
                project_dir.display(),
                log_path.display()
            )
        });
        let session_path = project_dir.join("session.jsonl");
        let entry = ah_agents::ClaudeSessionEntry::assistant_message(
            "native helper event".to_string(),
            "claude-session".to_string(),
            "/home/agent/agent-harbor".to_string(),
            "1.0.0".to_string(),
            None,
            None,
            Some("claude-test".to_string()),
        );
        std::fs::write(
            &session_path,
            format!(
                "{}\n",
                serde_json::to_string(&entry).expect("serialize entry")
            ),
        )
        .unwrap_or_else(|err| {
            panic!(
                "failed to write Claude JSONL {}; log={}: {err}",
                session_path.display(),
                log_path.display()
            )
        });

        let seen_events: NativeSessionSeenSet = Arc::new(AsyncMutex::new(HashSet::new()));
        let lines = collect_native_session_event_lines_once(
            AgentSoftware::Claude,
            &workspace.path().join(".claude").join("projects"),
            seen_events,
            None,
            None,
            |_| false,
        )
        .await
        .unwrap_or_else(|err| {
            panic!("native helper snapshot should collect JSONL entries; log={log_path:?}: {err}")
        });

        assert_eq!(
            lines.len(),
            1,
            "snapshot helper should emit one event line; log={}",
            log_path.display()
        );
        assert_eq!(lines[0].path, session_path);
        match &lines[0].event.entry_type {
            SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(content, "native helper event");
            }
            other => panic!(
                "expected helper line to contain assistant message, got {other:?}; log={}",
                log_path.display()
            ),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_file_event_encodes_reconstructable_ahr_payload() {
        use ah_agents::session_watchers::{SessionEntryType, SessionFileEvent};
        use ah_core::observed_events::AgentType;

        let event = SessionFileEvent::new(
            "tool-event".to_string(),
            SessionEntryType::ToolUse {
                tool_name: "Bash".to_string(),
                tool_id: Some("toolu-123".to_string()),
                args: serde_json::json!({"command": "cargo test"}),
            },
            0,
            AgentType::ClaudeCode,
        );

        let record = native_session_file_event_to_ahr_record(&event, 42)
            .expect("native event should encode as AHR")
            .expect("tool event should be uploaded");

        let Record::AgentEvent(agent_event) = record else {
            panic!("native session events must be encoded as AHR AgentEvent records");
        };
        assert_eq!(agent_event.event_idx, 42);
        assert_eq!(agent_event.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);

        let decoded: RestSessionEvent =
            serde_json::from_slice(&agent_event.payload).expect("decode REST session event");
        match decoded {
            RestSessionEvent::ToolUse(tool) => {
                assert_eq!(String::from_utf8(tool.tool_name).unwrap(), "Bash");
                assert_eq!(
                    String::from_utf8(tool.tool_execution_id).unwrap(),
                    "toolu-123"
                );
                assert_eq!(tool.status, SessionToolStatus::Started);
            }
            other => panic!("expected ToolUse event, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_tool_result_payload_is_bounded_before_ahr_upload() {
        use ah_agents::session_watchers::{SessionEntryType, SessionFileEvent};
        use ah_core::observed_events::AgentType;

        let hidden_tail = "SECRET_AFTER_NATIVE_SESSION_CAP";
        let content = format!(
            "{}{}",
            "x".repeat(ah_agents::NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS + 4096),
            hidden_tail
        );
        let event = SessionFileEvent::new(
            "large-tool-result".to_string(),
            SessionEntryType::ToolResult {
                tool_id: "shell:call-large".to_string(),
                content: content.clone(),
                is_error: false,
            },
            0,
            AgentType::ClaudeCode,
        );

        let record = native_session_file_event_to_ahr_record(&event, 7)
            .expect("native event should encode as AHR")
            .expect("tool result should be uploaded");

        let Record::AgentEvent(agent_event) = record else {
            panic!("native session events must be encoded as AHR AgentEvent records");
        };
        assert_eq!(agent_event.event_idx, 7);
        assert_eq!(agent_event.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);

        let decoded: RestSessionEvent =
            serde_json::from_slice(&agent_event.payload).expect("decode REST session event");
        let RestSessionEvent::ToolResult(tool_result) = decoded else {
            panic!("expected ToolResult event");
        };
        let output =
            String::from_utf8(tool_result.tool_output).expect("tool output should remain utf8");
        assert!(
            output.len() < content.len(),
            "large native tool outputs must be capped before enqueue"
        );
        assert!(
            output.contains("truncated native session tool output"),
            "truncated output should make the loss explicit"
        );
        assert!(
            !output.contains(hidden_tail),
            "bounded recording payload must not include content past the cap"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_vm_upload_correlates_antigravity_tool_identity() {
        use ah_agents::session_watchers::{SessionEntryType, SessionFileEvent};
        use ah_core::observed_events::AgentType;

        let log_path =
            create_test_log("native_session_vm_upload_correlates_antigravity_tool_identity");
        let tool_id = "agy:11:0";
        let tool_use = SessionFileEvent::new(
            "antigravity-use".to_owned(),
            SessionEntryType::ToolUse {
                tool_name: "run_command".to_owned(),
                tool_id: Some(tool_id.to_owned()),
                args: serde_json::json!({"CommandLine": "curl https://example.invalid"}),
            },
            0,
            AgentType::AntiGravity,
        );
        let tool_result = SessionFileEvent::new(
            "antigravity-result".to_owned(),
            SessionEntryType::ToolResult {
                tool_id: tool_id.to_owned(),
                content: "NETWORK_BLOCKED".to_owned(),
                is_error: false,
            },
            1,
            AgentType::AntiGravity,
        );
        let mut projector = ah_agents::NativeSessionApiProjector::default();
        let use_record =
            native_session_file_event_to_ahr_record_with_projector(&tool_use, 1, &mut projector)
                .expect("encode AntiGravity tool use")
                .expect("tool use should produce a record");
        let result_record =
            native_session_file_event_to_ahr_record_with_projector(&tool_result, 2, &mut projector)
                .expect("encode AntiGravity tool result")
                .expect("tool result should produce a record");

        let decode = |record: Record| {
            let Record::AgentEvent(event) = record else {
                panic!(
                    "native projection must produce AgentEvent; log={}",
                    log_path.display()
                );
            };
            serde_json::from_slice::<RestSessionEvent>(&event.payload)
                .expect("decode projected REST event")
        };
        let RestSessionEvent::ToolUse(projected_use) = decode(use_record) else {
            panic!(
                "first projection was not ToolUse; log={}",
                log_path.display()
            );
        };
        let RestSessionEvent::ToolResult(projected_result) = decode(result_record) else {
            panic!(
                "second projection was not ToolResult; log={}",
                log_path.display()
            );
        };
        let use_name = String::from_utf8(projected_use.tool_name).expect("UTF-8 tool name");
        let use_id =
            String::from_utf8(projected_use.tool_execution_id).expect("UTF-8 execution ID");
        let result_name =
            String::from_utf8(projected_result.tool_name).expect("UTF-8 result tool name");
        let result_id = String::from_utf8(projected_result.tool_execution_id)
            .expect("UTF-8 result execution ID");
        std::fs::write(
            &log_path,
            format!("use={use_name}:{use_id}\nresult={result_name}:{result_id}\n"),
        )
        .expect("write VM projection test log");

        assert_eq!(use_name, "run_command", "log={}", log_path.display());
        assert_eq!(result_name, use_name, "log={}", log_path.display());
        assert_eq!(use_id, tool_id, "log={}", log_path.display());
        assert_eq!(result_id, use_id, "log={}", log_path.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_file_metadata_is_not_uploaded_as_rest_events() {
        use ah_agents::session_watchers::{SessionEntryType, SessionFileEvent};
        use ah_core::observed_events::AgentType;

        let unknown_event = SessionFileEvent::new(
            "unknown-event".to_string(),
            SessionEntryType::Unknown {
                description: "Unknown entry type: last-prompt".to_string(),
            },
            0,
            AgentType::ClaudeCode,
        );
        assert!(
            native_session_file_event_to_rest_event(&unknown_event).is_none(),
            "Claude metadata rows should not be uploaded as visible REST log events"
        );
        assert!(
            native_session_file_event_to_ahr_record(&unknown_event, 42)
                .expect("metadata conversion should not be an encoding error")
                .is_none(),
            "metadata rows should not allocate an AHR AgentEvent"
        );

        let empty_agent_event = SessionFileEvent::new(
            "empty-agent-event".to_string(),
            SessionEntryType::AgentMessage {
                content: "\n\t ".to_string(),
                is_thinking: false,
            },
            1,
            AgentType::ClaudeCode,
        );
        assert!(
            native_session_file_event_to_rest_event(&empty_agent_event).is_none(),
            "empty assistant block rows should not render as blank activity cards"
        );
    }

    /// A prompt snapshot as the server records one (Enabled-Practices EP2):
    /// the system text on `delivery`, and a task fragment.
    fn ep2_snapshot(delivery: &str) -> String {
        const SYSTEM: &str = "# EP2 base\n\nEP2-SYSTEM-TEXT";
        serde_json::json!({
            "format": ah_prompt_assembly::snapshot::PROMPT_SNAPSHOT_FORMAT,
            "role": "implementation",
            "tier": "lite",
            "delivery": delivery,
            "system_text": SYSTEM,
            "system_sha256": ah_prompt_assembly::sha256_hex(SYSTEM),
            "task_text": "EP2-TASK-FRAGMENT",
            "base_reference": "ah-lib://AH-lite-system-prompt.md",
            "role_reference": "ah-lib://roles/implementation/lite-prompt.md",
        })
        .to_string()
    }

    /// An executor delivers a server-assembled prompt as a local launcher's
    /// `--prompt-snapshot` does: Claude Code gets the system text on its own
    /// channel (`--append-system-prompt`, ahead of every other argument) and
    /// the task fragment in front of its first user turn, which it reads from
    /// standard input; an external ACP agent, which has no channel, gets the
    /// system text and the task fragment in front of its first turn.
    ///
    /// @tag enabled-practices
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_delivers_the_prompt_snapshot_unchanged() {
        let log_path = create_test_log("execute-agent-delivers-the-prompt-snapshot");
        let snapshot = ep2_snapshot("append");

        let claude = deliver_prompt_snapshot(
            Some(&snapshot),
            Some(AgentSoftware::Claude),
            Some("Implement it."),
        )
        .unwrap_or_else(|err| panic!("delivery refused: {err:?}; log={}", log_path.display()));
        let plan = with_system_prompt(
            build_agent_arg_plan("claude", None, claude.prompt.as_deref(), true),
            claude.system_prompt.as_ref(),
        );
        std::fs::write(
            &log_path,
            format!("claude={claude:?}\nargs={:?}\n", plan.args),
        )
        .expect("write the delivery test log");
        assert_eq!(
            &plan.args[..3],
            [
                "--append-system-prompt",
                "# EP2 base\n\nEP2-SYSTEM-TEXT",
                "--print"
            ],
            "log={}",
            log_path.display()
        );
        assert_eq!(
            plan.stdin_prompt.as_deref(),
            Some("EP2-TASK-FRAGMENT\n\nImplement it."),
            "log={}",
            log_path.display()
        );

        let replace = deliver_prompt_snapshot(
            Some(&ep2_snapshot("replace")),
            Some(AgentSoftware::Claude),
            Some("Implement it."),
        )
        .expect("a replace delivery");
        assert_eq!(
            replace.system_prompt,
            Some(("# EP2 base\n\nEP2-SYSTEM-TEXT".to_string(), false))
        );

        let acp = deliver_prompt_snapshot(
            Some(&snapshot),
            Some(AgentSoftware::Acp),
            Some("Implement it."),
        )
        .expect("an ACP delivery");
        assert_eq!(acp.system_prompt, None, "log={}", log_path.display());
        let args = build_acp_client_arg_plan(
            "claude-agent-acp",
            acp.prompt.as_deref(),
            None,
            true,
            None,
            Path::new("/home/agent"),
        )
        .expect("the ACP bridge argv");
        let prompt = args.iter().find_map(|arg| arg.strip_prefix("--prompt=")).expect("--prompt=");
        assert_eq!(
            prompt,
            "# EP2 base\n\nEP2-SYSTEM-TEXT\n\nEP2-TASK-FRAGMENT\n\nImplement it.",
            "log={}",
            log_path.display()
        );

        let none = deliver_prompt_snapshot(None, None, Some("Implement it."))
            .expect("no snapshot is delivered as given");
        assert_eq!(none.system_prompt, None);
        assert_eq!(none.prompt.as_deref(), Some("Implement it."));
    }

    /// A snapshot the executor cannot verify or deliver refuses the run with
    /// `prompt_snapshot_refused` rather than start the agent without its
    /// instructions: a system text that does not match its hash, an agent
    /// whose channel is unknown, and a run with no first user turn to carry
    /// the task fragment.
    ///
    /// @tag enabled-practices
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_refuses_a_prompt_snapshot_it_cannot_deliver() {
        let log_path = create_test_log("execute-agent-refuses-a-prompt-snapshot");
        let snapshot = ep2_snapshot("append");
        let tampered = snapshot.replace("EP2-SYSTEM-TEXT", "EP2-TAMPERED");
        let cases = [
            (
                "tampered",
                tampered.as_str(),
                Some(AgentSoftware::Claude),
                Some("go"),
            ),
            ("unknown agent", snapshot.as_str(), None, Some("go")),
            (
                "no first turn",
                snapshot.as_str(),
                Some(AgentSoftware::Claude),
                None,
            ),
        ];
        for (case, json, agent, prompt) in cases {
            let error = deliver_prompt_snapshot(Some(json), agent, prompt)
                .expect_err("an undeliverable snapshot is refused");
            std::fs::write(&log_path, format!("{case}: {error:?}\n"))
                .expect("write the refusal test log");
            assert_eq!(
                error.code,
                ah_executor_control_proto::PROMPT_SNAPSHOT_REFUSED_CODE,
                "{case}; log={}",
                log_path.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_codex_disables_inner_sandbox() {
        let plan = build_agent_arg_plan("codex", None, Some("hello"), true);
        assert_eq!(
            plan.args,
            vec![
                "exec",
                "--dangerously-bypass-approvals-and-sandbox",
                "-c",
                "shell_environment_policy.inherit=all",
                "-"
            ]
        );
        assert_eq!(plan.stdin_prompt.as_deref(), Some("hello"));
        assert_eq!(plan.prompt_dir, Some(".codex/agent-harbor-prompts"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_codex_with_model() {
        let plan = build_agent_arg_plan("/usr/local/bin/codex", Some("gpt-5"), Some("hi"), true);
        assert_eq!(
            plan.args,
            vec![
                "exec",
                "--dangerously-bypass-approvals-and-sandbox",
                "-c",
                "shell_environment_policy.inherit=all",
                "--model",
                "gpt-5",
                "-"
            ]
        );
        assert_eq!(plan.stdin_prompt.as_deref(), Some("hi"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_claude_non_interactive_uses_print_and_stdin_prompt() {
        let plan = build_agent_arg_plan("claude", None, Some("hello"), true);
        assert_eq!(
            plan.args,
            vec!["--print", "--permission-mode", "bypassPermissions"]
        );
        assert_eq!(plan.stdin_prompt.as_deref(), Some("hello"));
        assert_eq!(plan.prompt_dir, Some(".claude/agent-harbor-prompts"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_gemini_non_interactive_uses_stdin_prompt() {
        let plan = build_agent_arg_plan("gemini", Some("gemini-2.5-pro"), Some("hello"), true);
        assert_eq!(
            plan.args,
            vec!["--model".to_string(), "gemini-2.5-pro".to_string()]
        );
        assert_eq!(plan.stdin_prompt.as_deref(), Some("hello"));
        assert_eq!(plan.prompt_dir, Some(".gemini/agent-harbor-prompts"));
    }

    /// The in-VM ACP bridge command passes the prompt on as text: `ah tui
    /// acp-client` reads it as its prompt whatever it says, and the model
    /// and output options stay as built. Read by the real `ah` parser.
    #[test]
    #[serial_test::parallel(env)]
    fn the_acp_bridge_command_takes_the_prompt_as_text() {
        use clap::CommandFactory as _;
        for prompt in [
            "--",
            "--no-sandbox",
            "--model=x",
            "-p",
            "-x",
            "review the diff",
        ] {
            let args = build_acp_client_arg_plan(
                "mock-agent",
                Some(prompt),
                Some("mock-acp"),
                true,
                None,
                Path::new("/home/agent"),
            )
            .expect("the ACP bridge argv");
            let mut argv = vec!["ah".to_string()];
            argv.extend(args.iter().cloned());
            let parse_argv = argv.clone();
            let mut matches = crate::on_ah_main_stack(move || {
                crate::Cli::command().try_get_matches_from(parse_argv)
            })
            .unwrap_or_else(|error| panic!("prompt {prompt:?} is refused: {error}\nargv={argv:?}"));
            let (_, mut tui) = matches.remove_subcommand().expect("tui");
            let (name, client) = tui.remove_subcommand().expect("acp-client");
            assert_eq!(name, "acp-client", "argv={argv:?}");
            assert_eq!(
                client.get_one::<String>("prompt").map(String::as_str),
                Some(prompt),
                "prompt {prompt:?} must arrive as the prompt; argv={argv:?}"
            );
            assert_eq!(
                client.get_one::<String>("model").map(String::as_str),
                Some("mock-acp"),
                "argv={argv:?}"
            );
            assert!(client.get_flag("non_interactive"), "argv={argv:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_acp_client_arg_plan_runs_acp_command_through_bridge() {
        let log_path = create_test_log("build-acp-client-arg-plan");
        let session_home = PathBuf::from("/home/agent");

        let args = build_acp_client_arg_plan(
            "mock-agent --scenario '/workspace/fixtures/security review.yaml'",
            Some("review the diff"),
            Some("mock-acp"),
            true,
            Some("agentharborfs"),
            &session_home,
        )
        .unwrap_or_else(|err| {
            panic!(
                "ACP bridge argv should build; err={err:?}; diagnostic log: {}",
                log_path.display()
            )
        });

        assert_eq!(
            args,
            vec![
                "tui",
                "acp-client",
                "--acp-agent-cmd",
                "mock-agent --scenario '/workspace/fixtures/security review.yaml'",
                "--session-home",
                "/home/agent",
                "--prompt=review the diff",
                "--model",
                "mock-acp",
                "--non-interactive",
                "--output-format",
                "basic-text",
                "--fs-snapshots",
                "agentharborfs",
            ],
            "in-VM ACP sessions must invoke the ACP client bridge, not the ACP server directly; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn acp_agent_cmd_is_rejected_for_non_acp_agent_requests() {
        let log_path = create_test_log("acp-agent-cmd-non-acp-rejected");
        let request = ExecuteAgentRequest {
            session_id: Some("session-acp-guard"),
            agent: "claude",
            prompt: None,
            cwd: None,
            model: None,
            acp_agent_cmd: Some("mock-agent --scenario /tmp/test.yaml"),
            non_interactive: true,
            fs_snapshots: None,
            credential_files: &[],
            credential_env: &[],
            output_files: &[],
            prompt_snapshot: None,
            session_deadline_unix: None,
        };

        let err = acp_agent_cmd_for_request(&request)
            .expect_err("non-ACP launches must reject acp_agent_cmd");
        assert_eq!(
            err.code,
            "bad_request",
            "diagnostic log: {}",
            log_path.display()
        );
        assert!(
            err.message.contains("only valid for agent='acp'"),
            "unexpected error message: {}; diagnostic log: {}",
            err.message,
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_non_interactive_launch_env_trusts_workspace() {
        let mut env = vec![
            (
                "GEMINI_CLI_TRUST_WORKSPACE".to_string(),
                "false".to_string(),
            ),
            ("OTHER".to_string(), "kept".to_string()),
        ];

        apply_agent_launch_env_overrides(&mut env, "/usr/local/bin/gemini", true);

        assert_eq!(
            env.iter().filter(|(key, _)| key == "GEMINI_CLI_TRUST_WORKSPACE").count(),
            1,
            "trust override must replace any inherited value instead of duplicating it"
        );
        assert!(
            env.iter()
                .any(|(key, value)| key == "GEMINI_CLI_TRUST_WORKSPACE" && value == "true"),
            "headless in-VM Gemini must trust the automation workspace"
        );
        assert!(
            env.iter().any(|(key, value)| key == "OTHER" && value == "kept"),
            "launch-specific env overrides must preserve unrelated env"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launch_env_overrides_leave_interactive_and_other_agents_unchanged() {
        let mut interactive = Vec::new();
        apply_agent_launch_env_overrides(&mut interactive, "gemini", false);
        assert!(
            interactive.is_empty(),
            "interactive Gemini should still use the CLI's normal trust prompt"
        );

        let mut claude = Vec::new();
        apply_agent_launch_env_overrides(&mut claude, "claude", true);
        assert!(
            claude.is_empty(),
            "Gemini-specific trust env must not leak to other agents"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_other_dash_prefixed_prompt_inserts_sentinel() {
        let plan = build_agent_arg_plan("goose", None, Some("-not-a-flag"), true);
        assert_eq!(plan.args, vec!["--", "-not-a-flag"]);
        assert_eq!(plan.stdin_prompt, None);
    }

    /// A non-interactive OpenCode session runs its prompt with `opencode run`,
    /// never as OpenCode's top-level positional, which is the TUI's project
    /// directory (`opencode [project]` in the `--help` of the 1.18.31 release
    /// the AWS session image bakes in). `--model` is an option of `run`, so it
    /// follows the subcommand. The prompt travels on standard input: `run`
    /// reads its stdin to the end when it is not a terminal and, with no
    /// message argument, takes it verbatim as the message. So a prompt that
    /// starts with `-` can never be read as an option, and the prompt stays out
    /// of argv, as it does for Codex, Claude Code and Gemini.
    ///
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_opencode_non_interactive_runs_the_prompt_on_stdin() {
        for binary in ["opencode", "/usr/local/bin/opencode"] {
            let plan = build_agent_arg_plan(binary, Some("openai/gpt-4o"), Some("hello"), true);
            assert_eq!(
                plan.args,
                vec!["run", "--model", "openai/gpt-4o"],
                "{binary}"
            );
            assert_eq!(plan.stdin_prompt.as_deref(), Some("hello"), "{binary}");
            assert_eq!(
                plan.prompt_dir,
                Some(".local/state/opencode/agent-harbor-prompts"),
                "{binary}"
            );
        }

        let plan = build_agent_arg_plan("opencode", None, Some("--help me fix it"), true);
        assert_eq!(plan.args, vec!["run"]);
        assert_eq!(plan.stdin_prompt.as_deref(), Some("--help me fix it"));
    }

    /// An interactive OpenCode session starts the TUI with the prompt as the
    /// value of its `--prompt` option, never as the positional project
    /// directory. The `--prompt=<value>` form keeps a prompt that starts with
    /// `-` from being parsed as an option.
    ///
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn build_agent_args_opencode_interactive_passes_the_prompt_as_an_option() {
        let plan = build_agent_arg_plan("opencode", Some("openai/gpt-4o"), Some("-x hello"), false);
        assert_eq!(
            plan.args,
            vec!["--model", "openai/gpt-4o", "--prompt=-x hello"]
        );
        assert_eq!(plan.stdin_prompt, None);
        assert_eq!(plan.prompt_dir, None);

        let plan = build_agent_arg_plan("opencode", None, None, false);
        assert!(plan.args.is_empty(), "{:?}", plan.args);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wrap_agent_command_with_prompt_stdin_keeps_prompt_out_of_argv() {
        let (program, args) = wrap_agent_command_with_prompt_stdin(
            "claude".to_string(),
            vec![
                "--print".to_string(),
                "--permission-mode".to_string(),
                "bypassPermissions".to_string(),
            ],
            Path::new("/home/agent/.claude/agent-harbor-prompts/prompt-1"),
        );
        assert_eq!(program, "/bin/sh");
        assert!(args.iter().any(|arg| arg == "claude"));
        assert!(args.iter().any(|arg| arg == "--print"));
        assert!(
            !args.iter().any(|arg| arg.contains("secret prompt")),
            "prompt bodies must not be embedded in argv"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn read_regular_file_no_follow_reads_workspace_regular_file() {
        let log_path = create_test_log("read_regular_file_no_follow_reads_workspace_regular_file");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let rel = PathBuf::from("src/lib.rs");
        std::fs::create_dir_all(workspace.path().join("src")).expect("create src dir");
        std::fs::write(workspace.path().join(&rel), "hello\n").expect("write test file");

        let bytes = read_regular_file_no_follow(workspace.path(), &rel).unwrap_or_else(|err| {
            panic!(
                "regular file read failed; log={}: {err}",
                log_path.display()
            )
        });

        assert_eq!(
            bytes,
            b"hello\n",
            "regular workspace file content should round-trip; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn read_workspace_file_helper_payload_reads_regular_file() {
        let log_path = create_test_log("read_workspace_file_helper_payload_reads_regular_file");
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(workspace.path().join("src")).expect("create src dir");
        std::fs::write(workspace.path().join("src/lib.rs"), "hello\n").expect("write file");

        let payload = read_workspace_file_helper_payload(workspace.path(), "src/lib.rs");

        assert!(
            payload.error.is_none(),
            "regular file should read without helper error; log={}: {:?}",
            log_path.display(),
            payload.error
        );
        assert_eq!(payload.path, "src/lib.rs");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload.content_base64)
                .expect("decode helper payload"),
            b"hello\n",
            "regular file bytes should round-trip; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn read_regular_file_no_follow_rejects_leaf_symlink() {
        let log_path = create_test_log("read_regular_file_no_follow_rejects_leaf_symlink");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::write(outside.path().join("secret.txt"), "secret\n").expect("write target");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            workspace.path().join("link.txt"),
        )
        .expect("create symlink");

        let err = read_regular_file_no_follow(workspace.path(), Path::new("link.txt"))
            .expect_err("leaf symlink must not be followed");

        assert!(
            is_symlink_follow_error(&err),
            "expected ELOOP for leaf symlink, got {err}; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn read_workspace_file_helper_payload_rejects_leaf_symlink() {
        let log_path = create_test_log("read_workspace_file_helper_payload_rejects_symlink");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::write(outside.path().join("secret.txt"), "secret\n").expect("write target");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            workspace.path().join("link.txt"),
        )
        .expect("create symlink");

        let payload = read_workspace_file_helper_payload(workspace.path(), "link.txt");
        let error = payload.error.expect("leaf symlink should be reported as a helper error");

        assert_eq!(error.kind, "symlink", "log={}", log_path.display());
        assert!(
            payload.content_base64.is_empty(),
            "symlink payload must not include bytes; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn reject_symlinks_in_workspace_path_blocks_leaf_symlink_on_portable_helper() {
        let log_path =
            create_test_log("reject_symlinks_in_workspace_path_blocks_leaf_symlink_on_portable");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::write(outside.path().join("secret.txt"), b"victim-secret\n")
            .expect("write victim secret");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            workspace.path().join("evil.txt"),
        )
        .expect("create leaf symlink");

        let err = reject_symlinks_in_workspace_path(workspace.path(), Path::new("evil.txt"))
            .expect_err("portable helper must reject a workspace symlink leaf");

        assert!(
            is_symlink_follow_error(&err),
            "portable symlink rejection must classify as a symlink-follow error; log={}: {err}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn reject_symlinks_in_workspace_path_blocks_intermediate_symlink_on_portable_helper() {
        let log_path = create_test_log(
            "reject_symlinks_in_workspace_path_blocks_intermediate_symlink_on_portable",
        );
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::create_dir_all(outside.path().join("hidden")).expect("create hidden dir");
        std::fs::write(outside.path().join("hidden/secret.txt"), b"victim-secret\n")
            .expect("write victim secret");
        std::os::unix::fs::symlink(
            outside.path().join("hidden"),
            workspace.path().join("inner"),
        )
        .expect("create intermediate symlink");

        let err =
            reject_symlinks_in_workspace_path(workspace.path(), Path::new("inner/secret.txt"))
                .expect_err("portable helper must reject an intermediate workspace symlink");

        assert!(
            is_symlink_follow_error(&err),
            "intermediate symlink rejection must classify as a symlink-follow error; log={}: {err}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reject_symlinks_in_workspace_path_accepts_plain_relative_file_for_portable_helper() {
        let log_path =
            create_test_log("reject_symlinks_in_workspace_path_accepts_plain_relative_file");
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(workspace.path().join("src")).expect("create src");
        std::fs::write(workspace.path().join("src/lib.rs"), b"// hello\n")
            .expect("write target file");

        reject_symlinks_in_workspace_path(workspace.path(), Path::new("src/lib.rs"))
            .unwrap_or_else(|err| {
                panic!(
                    "regular relative path must be accepted; log={}: {err}",
                    log_path.display()
                )
            });
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reject_symlinks_in_workspace_path_rejects_traversal_components_on_portable_helper() {
        let log_path =
            create_test_log("reject_symlinks_in_workspace_path_rejects_traversal_components");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let err = reject_symlinks_in_workspace_path(workspace.path(), Path::new("../escape.txt"))
            .expect_err("path with .. component must be rejected");

        assert_eq!(
            err.kind(),
            std::io::ErrorKind::InvalidInput,
            "traversal components must fail validation; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nix_develop_wrapper_uses_project_shell_for_flake_workspace() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::write(workspace.path().join("flake.nix"), "{}").expect("write flake marker");

        let (program, args) = maybe_wrap_agent_command_in_nix_develop(
            Some(workspace.path()),
            "/bin/sh".to_string(),
            vec!["-c".to_string(), "echo ready".to_string()],
            |key| match key {
                "AH_NIX_DEVSHELL" => Some("lean".to_string()),
                _ => None,
            },
            Some("/bin/nix".to_string()),
            None,
        );

        assert_eq!(program, "/bin/nix");
        assert_eq!(
            args,
            vec![
                "develop".to_string(),
                format!("path:{}#lean", workspace.path().display()),
                "--accept-flake-config".to_string(),
                "--command".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo ready".to_string(),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nix_develop_wrapper_prefers_cached_devshell_exec() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::write(workspace.path().join("flake.nix"), "{}").expect("write flake marker");

        let (program, args) = maybe_wrap_agent_command_in_nix_develop(
            Some(workspace.path()),
            "/bin/sh".to_string(),
            vec!["-c".to_string(), "echo ready".to_string()],
            |key| match key {
                "AH_NIX_DEVSHELL" => Some("lean".to_string()),
                _ => None,
            },
            Some("/bin/nix".to_string()),
            Some("/usr/local/bin/ah-agent-devshell-exec".to_string()),
        );

        assert_eq!(program, "/usr/local/bin/ah-agent-devshell-exec");
        assert_eq!(
            args,
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo ready".to_string()
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_agent_detection_sees_agent_inside_cached_devshell_prompt_wrapper() {
        let _log = create_test_log(
            "native_session_agent_detection_sees_agent_inside_cached_devshell_prompt_wrapper",
        );
        let prompt_file = PathBuf::from("/home/agent/.claude/agent-harbor-prompts/test.prompt");
        let (program, args) = wrap_agent_command_with_prompt_stdin(
            "claude".to_string(),
            vec![
                "--print".to_string(),
                "--permission-mode".to_string(),
                "bypassPermissions".to_string(),
            ],
            &prompt_file,
        );
        let (program, args) = maybe_wrap_agent_command_in_nix_develop(
            Some(Path::new("/home/agent/agent-harbor")),
            program,
            args,
            |key| match key {
                "AH_AGENT_NIX_DEVELOP" => Some("always".to_string()),
                _ => None,
            },
            None,
            Some("/usr/local/bin/ah-agent-devshell-exec".to_string()),
        );

        assert_eq!(program, "/usr/local/bin/ah-agent-devshell-exec");
        assert_eq!(
            agent_software_from_launch_shape(&program, &args),
            Some(AgentSoftware::Claude),
            "native AHR upload must still recognize Claude after stdin and devshell wrappers"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_session_agent_detection_sees_gemini_inside_cached_devshell_prompt_wrapper() {
        let _log = create_test_log(
            "native_session_agent_detection_sees_gemini_inside_cached_devshell_prompt_wrapper",
        );
        let prompt_file = PathBuf::from("/home/agent/.gemini/agent-harbor-prompts/test.prompt");
        let (program, args) = wrap_agent_command_with_prompt_stdin(
            "gemini".to_string(),
            vec!["--model".to_string(), "gemini-2.5-pro".to_string()],
            &prompt_file,
        );
        let (program, args) = maybe_wrap_agent_command_in_nix_develop(
            Some(Path::new("/home/agent/agent-harbor")),
            program,
            args,
            |key| match key {
                "AH_AGENT_NIX_DEVELOP" => Some("always".to_string()),
                _ => None,
            },
            None,
            Some("/usr/local/bin/ah-agent-devshell-exec".to_string()),
        );

        assert_eq!(program, "/usr/local/bin/ah-agent-devshell-exec");
        assert!(
            !args.iter().any(|arg| arg.contains("secret prompt")),
            "prompt bodies must not be embedded in argv"
        );
        assert_eq!(
            agent_software_from_launch_shape(&program, &args),
            Some(AgentSoftware::Gemini),
            "native AHR upload must still recognize Gemini after stdin and devshell wrappers"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cached_devshell_env_marks_shell_active_for_nested_just() {
        let mut env = vec![
            ("PATH".to_string(), "/usr/local/bin:/usr/bin".to_string()),
            ("IN_NIX_SHELL".to_string(), "stale".to_string()),
            ("AH_DEV_MODE".to_string(), "0".to_string()),
        ];

        mark_cached_agent_devshell_active(&mut env);

        assert_eq!(
            env.iter()
                .filter(|(key, _)| key == "IN_NIX_SHELL")
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            vec!["cached-ah-agent-devshell"],
            "cached devshell launches must make scripts/nix-env.sh skip a second nix develop"
        );
        assert_eq!(
            env.iter()
                .filter(|(key, _)| key == "AH_DEV_MODE")
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            vec!["1"],
            "cached devshell launches should keep dev-mode daemon paths active"
        );
        assert!(
            env.iter()
                .any(|(key, value)| key == "PATH" && value == "/usr/local/bin:/usr/bin"),
            "marking the cached devshell must not discard unrelated environment"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_runtime_path_includes_nixos_bash_locations_before_existing_path() {
        let path = agent_runtime_path_env(Some("/custom/bin:/usr/bin"));

        assert!(
            path.starts_with("/usr/local/bin:/home/agent/.nix-profile/bin"),
            "runtime PATH should prefer image-owned launch directories; got {path}"
        );
        assert!(
            path.split(':').any(|entry| entry == "/run/current-system/sw/bin"),
            "runtime PATH must include the NixOS system profile so /usr/bin/env bash works; got {path}"
        );
        assert!(
            path.split(':').any(|entry| entry == "/bin"),
            "runtime PATH must include FHS shell locations for devcontainers; got {path}"
        );
        assert!(
            path.ends_with("/custom/bin"),
            "existing PATH entries should be retained after trusted launch dirs; got {path}"
        );
        assert_eq!(
            path.split(':').filter(|entry| *entry == "/usr/bin").count(),
            1,
            "existing PATH entries already present in the default runtime PATH must not be duplicated; got {path}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nix_develop_wrapper_respects_disable_flag() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::write(workspace.path().join("flake.nix"), "{}").expect("write flake marker");

        let (program, args) = maybe_wrap_agent_command_in_nix_develop(
            Some(workspace.path()),
            "codex".to_string(),
            vec!["exec".to_string()],
            |key| match key {
                "AH_AGENT_NIX_DEVELOP" => Some("never".to_string()),
                "AH_NIX_DEVSHELL" => Some("lean".to_string()),
                _ => None,
            },
            Some("/bin/nix".to_string()),
            Some("/usr/local/bin/ah-agent-devshell-exec".to_string()),
        );

        assert_eq!(program, "codex");
        assert_eq!(args, vec!["exec".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nix_develop_wrapper_always_uses_cached_shell_without_flake_marker() {
        let workspace = tempfile::tempdir().expect("temp workspace");

        let (program, args) = maybe_wrap_agent_command_in_nix_develop(
            Some(workspace.path()),
            "/bin/sh".to_string(),
            vec!["-c".to_string(), "codex --version".to_string()],
            |key| match key {
                "AH_AGENT_NIX_DEVELOP" => Some("always".to_string()),
                "AH_AGENT_NIX_DEVSHELL" => Some("ci".to_string()),
                _ => None,
            },
            None,
            Some("/usr/local/bin/ah-agent-devshell-exec".to_string()),
        );

        assert_eq!(program, "/usr/local/bin/ah-agent-devshell-exec");
        assert_eq!(
            args,
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "codex --version".to_string()
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn execute_agent_nonzero_exit_returns_captured_pty_tail() {
        let _env = crate::test_env::EnvSnapshot::take();
        // A session given no working directory gets a scratch workspace under
        // the user's Agent Harbor data directory: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let log_path = create_test_log("execute-agent-nonzero-pty-tail");
        let script_dir = tempfile::tempdir().expect("temp dir should be created");
        let script = script_dir.path().join("failing-agent.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'remote failure diagnostic\\n' >&2\nexit 7\n",
        )
        .expect("failing agent script should be written");

        let svc = InVmLocalServices::new();
        let script_arg = script.display().to_string();
        let req = ExecuteAgentRequest {
            session_id: Some("execute-agent-nonzero-pty-tail"),
            agent: "sh",
            prompt: Some(&script_arg),
            cwd: None,
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: &[],
            credential_env: &[],
            output_files: &[],
            prompt_snapshot: None,
            session_deadline_unix: None,
        };

        let result = svc.execute_agent(req).await.expect("execute_agent should complete");
        std::fs::write(&log_path, format!("{result:?}\n")).expect("test log should be updated");

        assert_eq!(
            result.exit_code,
            7,
            "diagnostic log: {}",
            log_path.display()
        );
        assert!(
            result.stderr.contains("remote failure diagnostic"),
            "stderr should include the captured PTY tail; result={result:?}; diagnostic log: {}",
            log_path.display()
        );
    }

    /// An `ExecuteAgent` whose `cwd` is one of the daemon's own directories,
    /// a link to one, or a directory outside the roots this executor serves
    /// is refused before anything is prepared or spawned in it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn execute_agent_refuses_a_cwd_the_executor_does_not_serve() {
        let log_path = create_test_log("execute-agent-refuses-unserved-cwd");
        let outer = tempfile::tempdir().expect("outer");
        let base = dunce::canonicalize(outer.path()).expect("canonical outer");
        let served = base.join("served");
        let daemon = served.join("daemon-state");
        let unserved = base.join("unserved");
        for dir in [&daemon, &unserved, &served.join("workspace")] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        let link = served.join("link-to-daemon-state");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&daemon, &link).expect("link");
        #[cfg(windows)]
        {
            use ah_process_output::ReliableOutput;
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&daemon)
                .reliable_output()
                .expect("run mklink");
            assert!(made.status.success(), "mklink /J failed");
        }
        let marker = base.join("agent-ran");
        let script = base.join("agent.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh
touch '{}'
",
                marker.display()
            ),
        )
        .expect("agent script");
        let script_arg = script.display().to_string();
        let policy = crate::server::executor_workspace::WorkspaceRootPolicy::new(
            [served.clone()],
            [daemon.clone()],
        );
        let svc = InVmLocalServices::new().with_workspace_state(Arc::new(
            crate::server::executor_workspace::ExecutorWorkspaceState::new(policy),
        ));
        for cwd in [&daemon, &link, &unserved] {
            let cwd_text = cwd.display().to_string();
            let req = ExecuteAgentRequest {
                session_id: Some("execute-agent-refuses-unserved-cwd"),
                agent: "sh",
                prompt: Some(&script_arg),
                cwd: Some(&cwd_text),
                model: None,
                acp_agent_cmd: None,
                non_interactive: true,
                fs_snapshots: None,
                credential_files: &[],
                credential_env: &[],
                output_files: &[],
                prompt_snapshot: None,
                session_deadline_unix: None,
            };
            let refused = svc.execute_agent(req).await.expect_err("an unserved cwd is refused");
            std::fs::write(
                &log_path,
                format!(
                    "{cwd_text}: {refused:?}
"
                ),
            )
            .expect("test log should be updated");
            assert_eq!(
                refused.code,
                "path_refused",
                "{cwd_text}: {refused:?}; diagnostic log: {}",
                log_path.display()
            );
        }
        assert!(
            !marker.exists(),
            "an agent ran; diagnostic log: {}",
            log_path.display()
        );
    }

    /// An `ExecuteAgent` runs its agent without the proxy that masks, so it is
    /// refused before anything starts while the executor's own settings or those
    /// of the checkout have secret shielding on. The answer names no path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn execute_agent_is_refused_while_secret_shielding_is_on() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter();
        std::env::remove_var(config_core::shield_refusal::MODE_VARIABLE);
        let dir = tempfile::tempdir().expect("temp dir");
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(checkout.join(".git")).expect("checkout");
        std::fs::create_dir_all(checkout.join(".agents")).expect("settings");
        let marker = dir.path().join("agent-ran");
        let script = dir.path().join("agent.sh");
        std::fs::write(&script, format!("touch '{}'\n", marker.display())).expect("script");
        let script_arg = script.display().to_string();
        let cwd = checkout.display().to_string();
        let run = || async {
            let svc = InVmLocalServices::new();
            svc.execute_agent(ExecuteAgentRequest {
                session_id: Some("execute-agent-shielding"),
                agent: "sh",
                prompt: Some(&script_arg),
                cwd: Some(&cwd),
                model: None,
                acp_agent_cmd: None,
                non_interactive: true,
                fs_snapshots: None,
                credential_files: &[],
                credential_env: &[],
                output_files: &[],
                prompt_snapshot: None,
                session_deadline_unix: None,
            })
            .await
        };
        for mode in ["on", "strict"] {
            let settings = format!("[secret-shielding]\nmode = \"{mode}\"\n");
            std::fs::write(checkout.join(".agents/config.toml"), settings).expect("settings");
            let refused = run().await.expect_err("nothing masks here");
            let text = format!("{refused:?}");
            assert!(text.contains("secret shielding"), "{mode}: {text}");
            assert!(!text.contains(&cwd), "{mode}: a path: {text}");
            assert!(!marker.exists(), "{mode}: the agent ran");
        }
        // The control: without the shield the same request runs the agent.
        std::fs::remove_file(checkout.join(".agents/config.toml")).expect("remove");
        let ran = run().await;
        assert!(marker.exists(), "the agent did not run: {ran:?}");
    }

    /// A repository whose `.agents/config.toml` names the account the
    /// executor daemon runs as for `agent-session-user` gets its
    /// `ExecuteAgent` refused, with the defined error, before an agent runs:
    /// as that account the agent could read the daemon's SVID key by absolute
    /// path (`specs/Executor-Enrollment.md` §2.3.3).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn execute_agent_refuses_a_session_user_that_is_the_daemons_own_account() {
        let log_path = create_test_log("execute-agent-refuses-daemon-account");
        let outer = tempfile::tempdir().expect("outer");
        let base = dunce::canonicalize(outer.path()).expect("canonical outer");
        let workspace = base.join("workspace");
        std::fs::create_dir_all(workspace.join(".agents")).expect("workspace");
        #[cfg(unix)]
        let account = nix::unistd::User::from_uid(nix::unistd::geteuid())
            .ok()
            .flatten()
            .map(|user| user.name)
            .expect("the current account has a passwd entry");
        #[cfg(windows)]
        let account = std::env::var("USERNAME").expect("USERNAME");
        std::fs::write(
            workspace.join(".agents").join("config.toml"),
            format!("agent-session-user = \"{account}\"\n"),
        )
        .expect("repository configuration");
        let marker = base.join("agent-ran");
        let script = base.join("agent.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .expect("agent script");
        let script_arg = script.display().to_string();
        let cwd = workspace.display().to_string();
        let svc = InVmLocalServices::new();
        let req = ExecuteAgentRequest {
            session_id: Some("execute-agent-refuses-daemon-account"),
            agent: "sh",
            prompt: Some(&script_arg),
            cwd: Some(&cwd),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: &[],
            credential_env: &[],
            output_files: &[],
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        let refused = svc
            .execute_agent(req)
            .await
            .expect_err("the daemon's own account is refused as the session account");
        std::fs::write(&log_path, format!("{account}: {refused:?}\n"))
            .expect("test log should be updated");
        if account != "root" {
            assert_eq!(
                refused.code,
                ah_executor_control_proto::SESSION_IDENTITY_REFUSED_CODE,
                "{refused:?}; diagnostic log: {}",
                log_path.display()
            );
        }
        assert!(
            !marker.exists(),
            "an agent ran as the daemon's own account; diagnostic log: {}",
            log_path.display()
        );
    }

    /// An executor daemon that is a service (root or `ah-enroll`; here, a user
    /// daemon made to report one) on a host with no `agent` account, no
    /// `agent-session-user`, and a workspace the daemon itself owns has no
    /// session identity but its own. It refuses the `ExecuteAgent`, with the
    /// defined error, and nothing runs (`specs/Executor-Enrollment.md` §2.3.3):
    /// it used to run the agent as itself.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn execute_agent_refuses_when_only_the_daemons_own_identity_resolves() {
        let log_path = create_test_log("execute-agent-refuses-without-a-session-identity");
        #[cfg(unix)]
        if session_identity::unix_account_named(session_identity::BUILT_IN_SESSION_ACCOUNT)
            .is_some()
        {
            std::fs::write(
                &log_path,
                "skipped: this host has the built-in session account, so a service daemon \
                 switches to it\n",
            )
            .expect("test log should be updated");
            return;
        }
        let outer = tempfile::tempdir().expect("outer");
        let base = dunce::canonicalize(outer.path()).expect("canonical outer");
        let workspace = base.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let marker = base.join("agent-ran");
        let script = base.join("agent.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .expect("agent script");
        let script_arg = script.display().to_string();
        let cwd = workspace.display().to_string();
        let request = || ExecuteAgentRequest {
            session_id: Some("execute-agent-refuses-without-a-session-identity"),
            agent: "sh",
            prompt: Some(&script_arg),
            cwd: Some(&cwd),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: &[],
            credential_env: &[],
            output_files: &[],
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        let svc = InVmLocalServices::new();
        let refused = {
            let _service = session_identity::service_daemon_for_test();
            svc.execute_agent(request())
                .await
                .expect_err("a service daemon with no session identity refuses the agent")
        };
        std::fs::write(&log_path, format!("{refused:?}\n")).expect("test log should be updated");
        assert_eq!(
            refused.code,
            ah_executor_control_proto::SESSION_IDENTITY_REFUSED_CODE,
            "{refused:?}; diagnostic log: {}",
            log_path.display()
        );
        // The workspace's owner is the daemon's own account (or, for a root
        // daemon, root): what the lower sources name is refused, never run as.
        assert!(
            refused.message.contains("refusing to run an agent session as"),
            "{refused:?}; diagnostic log: {}",
            log_path.display()
        );
        assert!(
            !marker.exists(),
            "an agent ran as the daemon's own account; diagnostic log: {}",
            log_path.display()
        );
    }

    fn account(name: &str, home: &str) -> session_identity::UnixAccount {
        session_identity::UnixAccount {
            name: name.to_string(),
            home: PathBuf::from(home),
            is_superuser: false,
        }
    }

    /// Root drops to the session account itself; `ah-enroll` goes through the
    /// `sudo` bridge; a user's own daemon cannot switch at all. The account is
    /// whichever one the decision named: the built-in `agent` or a configured
    /// one alike.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_privilege_wrapper_follows_the_daemons_account() {
        use session_identity::UnixDaemonAccount;
        for (name, home) in [("agent", "/home/agent"), ("alice", "/home/alice")] {
            assert_eq!(
                agent_privilege_wrapper_for(UnixDaemonAccount::Superuser, &account(name, home)),
                Some(AgentPrivilegeWrapper::DirectDrop {
                    user: name.to_string(),
                    home: PathBuf::from(home),
                })
            );
            assert_eq!(
                agent_privilege_wrapper_for(
                    UnixDaemonAccount::ServiceAccount,
                    &account(name, home)
                ),
                Some(AgentPrivilegeWrapper::SudoDrop {
                    user: name.to_string(),
                    home: PathBuf::from(home),
                })
            );
            assert_eq!(
                agent_privilege_wrapper_for(UnixDaemonAccount::User, &account(name, home)),
                None
            );
        }
    }

    /// K2a: the session-root probe asks about the session account with
    /// exactly that account's view: a root daemon lists its `sudo` rules with
    /// `-U`, the `ah-enroll` service runs `sudo -n -l` as the account through
    /// the drop-privs bridge, a user's own daemon (which is the account) runs
    /// it directly, and the `doas` check always runs as the account.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_session_root_probe_asks_as_the_session_account() {
        let report = |wrapper| SessionAccountForReport {
            account: "agent".to_string(),
            superuser: false,
            wrapper,
        };
        let direct = || {
            Some(AgentPrivilegeWrapper::DirectDrop {
                user: "agent".to_string(),
                home: PathBuf::from("/home/agent"),
            })
        };
        let bridged = Some(AgentPrivilegeWrapper::SudoDrop {
            user: "agent".to_string(),
            home: PathBuf::from("/home/agent"),
        });
        let tail = |args: &[String], want: &[&str]| {
            args.len() >= want.len() && args[args.len() - want.len()..] == *want
        };

        let (program, args) = report(direct()).sudo_listing_argv("/usr/bin/sudo");
        assert_eq!(program, "/usr/bin/sudo");
        assert_eq!(args, ["-n", "-l", "-U", "agent"]);

        let (_, args) = report(bridged.clone()).sudo_listing_argv("/usr/bin/sudo");
        assert!(
            args.iter().any(|arg| arg == "drop-privs-exec")
                && tail(&args, &["/usr/bin/sudo", "-n", "-l"]),
            "{args:?}"
        );

        let (program, args) = report(None).sudo_listing_argv("/usr/bin/sudo");
        assert_eq!(program, "/usr/bin/sudo");
        assert_eq!(args, ["-n", "-l"]);

        let doas =
            || ["/usr/bin/doas", "-C", "/etc/doas.conf", "true"].map(str::to_string).to_vec();
        for wrapper in [direct(), bridged] {
            let (_, args) = report(wrapper).as_account(doas());
            assert!(
                args.iter().any(|arg| arg == "drop-privs-exec")
                    && tail(&args, &["/usr/bin/doas", "-C", "/etc/doas.conf", "true"]),
                "{args:?}"
            );
        }
        let (program, args) = report(None).as_account(doas());
        assert_eq!(program, "/usr/bin/doas");
        assert_eq!(args, ["-C", "/etc/doas.conf", "true"]);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn sudo_ah_binary_selection_prefers_project_override() {
        let _log = create_test_log("sudo-ah-binary-selection");
        let dir = tempfile::TempDir::new().expect("temp dir should be created");
        let local = dir.path().join("usr-local-bin-ah");
        let packaged = dir.path().join("bin-ah");
        std::fs::write(&local, b"local").expect("local candidate should be written");
        std::fs::write(&packaged, b"packaged").expect("packaged candidate should be written");

        let local = local.to_string_lossy().into_owned();
        let packaged = packaged.to_string_lossy().into_owned();
        let missing = dir.path().join("missing").to_string_lossy().into_owned();
        let candidates = [local.as_str(), packaged.as_str(), missing.as_str()];

        assert_eq!(
            select_sudo_ah_binary(&candidates),
            Some(PathBuf::from(local.as_str()))
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn sudo_binary_selection_prefers_nixos_setuid_wrapper() {
        let _log = create_test_log("sudo-binary-selection");
        let dir = tempfile::TempDir::new().expect("temp dir should be created");
        let nixos_wrapper = dir.path().join("run-wrappers-bin-sudo");
        let packaged = dir.path().join("usr-bin-sudo");
        std::fs::write(&nixos_wrapper, b"wrapper").expect("wrapper candidate should be written");
        std::fs::write(&packaged, b"packaged").expect("packaged candidate should be written");

        let nixos_wrapper = nixos_wrapper.to_string_lossy().into_owned();
        let packaged = packaged.to_string_lossy().into_owned();
        let missing = dir.path().join("missing").to_string_lossy().into_owned();
        let candidates = [nixos_wrapper.as_str(), packaged.as_str(), missing.as_str()];

        assert_eq!(
            select_sudo_binary(&candidates),
            Some(PathBuf::from(nixos_wrapper.as_str()))
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn sudo_drop_privs_command_uses_resolved_sudo_path() {
        let _log = create_test_log("sudo-drop-privs-command");
        let home = PathBuf::from("/home/agent");
        let (program, args) = drop_privs_command_for(
            &AgentPrivilegeWrapper::SudoDrop {
                user: "agent".to_string(),
                home,
            },
            vec!["/bin/true".to_string()],
        );

        let sudo_path = locate_sudo_binary().display().to_string();
        assert_eq!(program, sudo_path);
        if select_sudo_binary(SUDO_BINARY_CANDIDATES).is_some() {
            assert_ne!(
                program, "sudo",
                "sudo bridge must not rely on systemd PATH lookup when an absolute sudo candidate exists"
            );
        }
        assert!(
            args.starts_with(&["-n".to_string(), "-E".to_string(), "--".to_string()]),
            "sudo bridge should preserve the non-interactive SETENV invocation"
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--log-file", INTERNAL_HELPER_LOG_FILE, "server",]),
            "sudoers-authorized bridge must suppress root-side logging before drop-privs: {args:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn drop_privs_exec_command_args_include_logged_cwd_variant() {
        let _log = create_test_log("drop-privs-command-args-cwd");
        let home = PathBuf::from("/home/agent");
        let cwd = PathBuf::from("/home/agent/agent-harbor");

        let args = drop_privs_exec_command_args(
            "/usr/local/bin/ah".to_string(),
            "agent",
            &home,
            Some(&cwd),
        );

        assert_eq!(
            args,
            vec![
                "/usr/local/bin/ah".to_string(),
                "--log-file".to_string(),
                INTERNAL_HELPER_LOG_FILE.to_string(),
                "server".to_string(),
                "drop-privs-exec".to_string(),
                "--user".to_string(),
                "agent".to_string(),
                "--home".to_string(),
                "/home/agent".to_string(),
                "--cwd".to_string(),
                "/home/agent/agent-harbor".to_string(),
                "--".to_string(),
            ],
            "agent spawns with cwd must match the narrow logged sudoers bridge"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn credential_relative_path_validation_rejects_home_escape() {
        let _log = create_test_log("credential-relative-path-validation");
        assert_eq!(
            validate_credential_relative_path(".codex/auth.json").unwrap(),
            PathBuf::from(".codex/auth.json")
        );
        for path in ["", "/etc/passwd", "../auth.json", ".codex/../../auth.json"] {
            assert!(
                validate_credential_relative_path(path).is_err(),
                "path should be rejected: {path}"
            );
        }
    }

    /// RLP-AREQ5 (decision Q65): a guest-relay session's trust variables
    /// name payload files under the agent's home, and the session is marked
    /// so no in-guest capture proxy takes the agent around the relay.
    #[test]
    #[serial_test::parallel(env)]
    fn scoped_credential_env_expands_the_agent_home_and_marks_guest_sessions() {
        let _log = create_test_log("scoped-credential-env-guest-relay");
        let entry = |name: &str, value: &str| AgentCredentialEnv {
            name: name.to_string(),
            value: value.to_string(),
        };
        let env = scoped_credential_env(
            &[
                entry(
                    "NODE_EXTRA_CA_CERTS",
                    "${AH_AGENT_HOME}/.agent-harbor/remote-llm-proxy/remote-proxy-ca.pem",
                ),
                entry("ANTHROPIC_API_KEY", "ah-proxy-managed"),
                entry("UNTOUCHED", "a${AH_AGENT_HOME}"),
                entry(" ", "dropped"),
            ],
            Path::new("/home/agent"),
        );
        assert_eq!(
            env,
            vec![
                (
                    "NODE_EXTRA_CA_CERTS".to_string(),
                    "/home/agent/.agent-harbor/remote-llm-proxy/remote-proxy-ca.pem".to_string()
                ),
                (
                    "ANTHROPIC_API_KEY".to_string(),
                    "ah-proxy-managed".to_string()
                ),
                ("UNTOUCHED".to_string(), "a${AH_AGENT_HOME}".to_string()),
            ]
        );
        assert!(!is_remote_llm_proxy_guest_session(&env));
        let marked = scoped_credential_env(
            &[entry("AH_REMOTE_LLM_PROXY_GUEST", "1")],
            Path::new("/home/agent"),
        );
        assert!(is_remote_llm_proxy_guest_session(&marked));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn install_remote_credential_files_writes_under_agent_home() {
        let _log = create_test_log("install-remote-credential-files");
        let home = tempfile::TempDir::new().expect("temp HOME should be created");
        let files = vec![AgentCredentialFile {
            relative_path: ".codex/auth.json".to_string(),
            contents_utf8: "{\"token\":\"secret\"}".to_string(),
        }];

        install_remote_credential_files(&files, home.path(), None)
            .await
            .expect("credential file should install");

        let installed = home.path().join(".codex/auth.json");
        assert_eq!(
            tokio::fs::read_to_string(&installed)
                .await
                .expect("credential file should be readable"),
            "{\"token\":\"secret\"}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = tokio::fs::metadata(&installed)
                .await
                .expect("credential metadata should be readable")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// EX4/D6: the in-container Extra-delivery hook decodes a real
    /// `AH_EXTRAS_BUNDLE_BASE64` bundle (built by the SAME translator +
    /// materialize the launcher uses) and materializes each home-relative
    /// skill/MCP artifact into the agent HOME — genuinely exercising the
    /// remote-materialize function against a temp "remote" HOME (no mocks).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn install_remote_extras_bundle_materializes_delivered_extra_under_home() {
        use crate::agent::extensions_launch::{ExtensionStore, resolve_launch_extras};
        use crate::agent::extensions_remote::{build_remote_extras_bundle, encode_bundle};
        use ah_domain_types::AgentSoftware;
        use ah_extensions::RevocationList;
        use config_core::Scope;

        let _log = create_test_log("install-remote-extras-bundle");

        // A real on-disk store with one skill+MCP Extra.
        let store_dir = tempfile::TempDir::new().expect("store dir");
        let extra_dir = store_dir.path().join("acme");
        std::fs::create_dir_all(extra_dir.join("skills")).unwrap();
        std::fs::write(
            extra_dir.join("extra.toml"),
            "name = \"acme\"\nversion = \"1.0.0\"\ndescription = \"remote fixture\"\n\n\
             [[skills]]\npath = \"skills/acme.md\"\n\n\
             [[mcp_servers]]\nname = \"acme-mcp\"\ntype = \"http\"\nurl = \"https://example.test/mcp\"\n",
        )
        .unwrap();
        std::fs::write(
            extra_dir.join("skills/acme.md"),
            "---\nname: acme\ndescription: remote skill\n---\n# body\n",
        )
        .unwrap();

        struct OneStore(std::path::PathBuf);
        impl ExtensionStore for OneStore {
            fn extra_dir(&self, name: &str) -> Option<std::path::PathBuf> {
                (name == "acme").then(|| self.0.join("acme"))
            }
        }
        let store = OneStore(store_dir.path().to_path_buf());
        let per_scope = vec![(Scope::User, vec!["acme".to_string()])];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();

        let caps = AgentSoftware::Claude.extra_translation_capability();
        let bundle =
            build_remote_extras_bundle(&resolved, AgentSoftware::Claude, caps.verified_version)
                .unwrap()
                .expect("skill+MCP Extra yields a bundle");
        let bundle_env = encode_bundle(&bundle);

        let home = tempfile::TempDir::new().expect("temp HOME");
        let written = install_remote_extras_bundle(&bundle_env, home.path(), None)
            .await
            .expect("bundle should materialize under the agent HOME");
        assert!(written >= 2, "skill + MCP artifacts written: {written}");

        let skill = home.path().join(".claude/skills/acme/SKILL.md");
        let mcp = home.path().join(".mcp.json");
        assert!(skill.is_file(), "skill at {}", skill.display());
        assert!(mcp.is_file(), "MCP config at {}", mcp.display());
        assert!(
            tokio::fs::read_to_string(&mcp).await.unwrap().contains("acme-mcp"),
            "delivered MCP server materialized in the agent HOME"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pick_recordings_dir_falls_back_to_tmp() {
        let dir = pick_recordings_dir("test-session-sc8");
        assert!(dir.exists());
        assert!(
            dir.to_string_lossy().contains("test-session-sc8"),
            "dir = {}",
            dir.display()
        );
    }

    /// Session-Sharing M16 (part A): when an AgentHarborFS filesystem snapshot is
    /// captured, `AgentHarborFsSnapshotTrigger::on_file_written` emits a correlated
    /// terminal snapshot-moment to the recorder's channel, with the AgentHarborFS
    /// snapshot id encoded in the moment label. This is the trigger→recorder
    /// wiring that (together with the recorder's channel handling) makes the
    /// in-VM moment index non-empty and FS-correlated.
    #[test]
    #[serial_test::parallel(env)]
    fn agentharborfs_snapshot_trigger_emits_correlated_terminal_moment() {
        use ah_fs_snapshots_traits::{Result as FsResult, SnapshotRef};

        // Minimal provider stub: only `snapshot_now` is meaningful; it returns a
        // known snapshot id that must ride onto the correlated terminal moment.
        struct StubProvider;
        impl FsSnapshotProvider for StubProvider {
            fn kind(&self) -> SnapshotProviderKind {
                SnapshotProviderKind::AgentHarborFs
            }
            fn detect_capabilities(
                &self,
                _repo: &Path,
            ) -> ah_fs_snapshots_traits::ProviderCapabilities {
                unimplemented!()
            }
            fn prepare_writable_workspace(
                &self,
                _repo: &Path,
                _mode: WorkingCopyMode,
            ) -> FsResult<PreparedWorkspace> {
                unimplemented!()
            }
            fn snapshot_now(
                &self,
                _ws: &PreparedWorkspace,
                label: Option<&str>,
            ) -> FsResult<SnapshotRef> {
                Ok(SnapshotRef {
                    id: "agentharborfs-snap-777".to_string(),
                    label: label.map(|s| s.to_string()),
                    provider: SnapshotProviderKind::AgentHarborFs,
                    meta: std::collections::HashMap::new(),
                })
            }
            fn mount_readonly(&self, _snap: &SnapshotRef) -> FsResult<PathBuf> {
                unimplemented!()
            }
            fn branch_from_snapshot(
                &self,
                _snap: &SnapshotRef,
                _mode: WorkingCopyMode,
            ) -> FsResult<PreparedWorkspace> {
                unimplemented!()
            }
            fn list_snapshots(
                &self,
                _directory: &Path,
            ) -> FsResult<Vec<ah_fs_snapshots_traits::SnapshotInfo>> {
                unimplemented!()
            }
            fn cleanup(&self, _token: &str) -> FsResult<()> {
                unimplemented!()
            }
            fn release_cleanup_ownership(&self, _token: &str) -> FsResult<()> {
                unimplemented!()
            }
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<RecorderSnapshotMoment>();
        let trigger = AgentHarborFsSnapshotTrigger {
            provider: Arc::new(StubProvider),
            workspace: Arc::new(PreparedWorkspace {
                exec_path: PathBuf::from("/workspace"),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "tok".to_string(),
            }),
            moment_sink: Some(tx),
        };

        trigger.on_file_written(Path::new("/workspace/out.txt"), 12);

        let moment = rx.try_recv().expect("trigger emitted a terminal snapshot-moment");
        let (fs_id, human) = ah_rest_api_contract::decode_fs_snapshot_moment_label(&moment.label);
        assert_eq!(
            fs_id.as_deref(),
            Some("agentharborfs-snap-777"),
            "the AgentHarborFS snapshot id is encoded into the correlated moment label"
        );
        assert!(
            human.is_some_and(|h| h.contains("/workspace/out.txt")),
            "the human-readable file-write label is preserved"
        );
    }

    /// Session-Sharing M15 executor-side render (end-to-end, real production
    /// path). This drives the SAME `pull_rpc_dispatcher::dispatch` entry the
    /// enrollment QUIC channel calls on delegation, against the REAL
    /// [`InVmLocalServices`] impl, backed by a REAL on-disk recording in the
    /// exact in-VM layout the recorder writes (`events.ahr` under
    /// `pick_recordings_dir(session_id)`, PTY `Data` + `Resize` records, no
    /// `Snapshot` records — see the module's crux note).
    ///
    /// It asserts the executor renders REAL content from its recording:
    /// - history returns the recording's real `Data` bytes at real offsets;
    /// - seek renders a real terminal grid (real rendered cells) matching a
    ///   local `TerminalState` replay oracle — NOT a stub echo, NOT empty.
    ///
    /// Session-Sharing M16 (part A): the in-VM `PassthroughRecorder` now emits a
    /// terminal `RecSnapshot` correlated with each AgentHarborFS filesystem snapshot,
    /// so the moment index for an in-VM session is NON-empty and each moment
    /// carries its AgentHarborFS snapshot id — closing the M15 recorder-side gap. This
    /// test writes the recording exactly as the recorder now does (a correlated
    /// `RecSnapshot`, fs id encoded in the label) and asserts the delegated
    /// moment-index RPC returns the correlated moment.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn m15_dispatch_renders_recording_rpcs_from_in_vm_events_ahr() {
        use crate::server::pull_rpc_dispatcher::dispatch;
        use ah_executor_control_proto::{PullRpcRequest, PullRpcResponse};
        use ah_recorder::format::{RecData, RecResize, RecSnapshot, Record};
        use ah_recorder::writer::{AhrWriter, WriterConfig};
        use ah_recorder::{InMemoryLineIndex, TerminalState};
        use ah_rest_api_contract::{
            RecordingHistoryQuery, RecordingHistoryResponse, RecordingMomentIndexResponse,
            RecordingSeekRequest, RecordingSeekResponse,
        };

        // Unique, safe session id so parallel/repeat runs never collide under
        // the shared recordings root.
        let session_id = format!(
            "m15-e2e-render-{}-{}",
            std::process::id(),
            ah_recorder::writer::now_ns()
        );

        // Build a REAL recording in the in-VM layout: the exact file the in-VM
        // recorder writes, at the exact path the production method reads.
        let recordings_dir = pick_recordings_dir(&session_id);
        let ahr_path = recordings_dir.join("events.ahr");
        let chunks: Vec<(u64, &[u8])> = vec![
            (0, b"line one\r\n"),    // cumulative 10
            (10, b"line two\r\n"),   // cumulative 20
            (20, b"line three\r\n"), // cumulative 32
        ];
        {
            let mut writer =
                AhrWriter::create(&ahr_path, WriterConfig::default()).expect("create events.ahr");
            writer
                .append_record(Record::Resize(RecResize::new(1, 80, 24)))
                .expect("write resize");
            let mut ts = 2u64;
            for (off, bytes) in &chunks {
                writer
                    .append_record(Record::Data(RecData::new(ts, *off, bytes.to_vec())))
                    .expect("write data");
                ts += 1;
            }
            // Session-Sharing M16 (part A): a correlated terminal snapshot-moment
            // anchored at the end of the stream (byte 32), fs id encoded in the
            // label — exactly what the in-VM recorder now writes when an AgentHarborFS
            // snapshot fires.
            let moment_label = ah_rest_api_contract::encode_fs_snapshot_moment_label(
                "agentharborfs-snap-xyz",
                None,
            );
            writer
                .append_record(Record::Snapshot(RecSnapshot::new_without_events(
                    99,
                    1,
                    32,
                    moment_label,
                )))
                .expect("write correlated snapshot");
            writer.finalize().expect("finalize events.ahr");
        }

        let services = InVmLocalServices::new();

        // ---- history: real Data bytes, real offsets, chronological order ----
        let history_resp = dispatch(
            &services,
            PullRpcRequest::GetRecordingHistory {
                session_id: session_id.clone(),
                query_json: serde_json::to_string(&RecordingHistoryQuery::default()).unwrap(),
            },
        )
        .await;
        let history_payload = match history_resp {
            PullRpcResponse::RecordingHistory(p) => p,
            other => panic!("expected RecordingHistory, got {other:?}"),
        };
        assert_eq!(history_payload.session_id, session_id);
        let history: RecordingHistoryResponse =
            serde_json::from_str(&history_payload.body_json).expect("decode history body");
        assert_eq!(history.from_byte, 0);
        assert_eq!(
            history.to_byte, 32,
            "total PTY bytes read from the real file"
        );
        let kinds: Vec<&str> = history.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["resize", "data", "data", "data"],
            "the executor returned the recording's real event stream"
        );
        let data_offsets: Vec<Option<u64>> = history
            .events
            .iter()
            .filter(|e| e.kind == "data")
            .map(|e| e.start_byte_off)
            .collect();
        assert_eq!(data_offsets, vec![Some(0), Some(10), Some(20)]);
        // The payload of the middle Data record must be the real bytes.
        let second_data = history.events.iter().find(|e| e.start_byte_off == Some(10)).unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(second_data.data_base64.as_ref().expect("data payload"))
            .expect("decode base64");
        assert_eq!(
            decoded, b"line two\r\n",
            "real Data bytes rendered from disk"
        );

        // ---- seek by byte anchor: real rendered grid matching a local oracle ----
        let seek_request = RecordingSeekRequest {
            anchor_byte: Some(10),
            include_grid: Some(true),
            ..Default::default()
        };
        let seek_resp = dispatch(
            &services,
            PullRpcRequest::RecordingSeek {
                session_id: session_id.clone(),
                request_json: serde_json::to_string(&seek_request).unwrap(),
            },
        )
        .await;
        let seek_payload = match seek_resp {
            PullRpcResponse::RecordingSeek(p) => p,
            other => panic!("expected RecordingSeek, got {other:?}"),
        };
        let seek: RecordingSeekResponse =
            serde_json::from_str(&seek_payload.body_json).expect("decode seek body");
        assert_eq!(seek.cols, 80);
        assert_eq!(seek.rows, 24);
        let grid = seek.grid.as_ref().expect("grid requested");

        // Local oracle: replay Data up to (exclusive of) byte offset 10 through
        // the public TerminalState API — exactly the leader's local render.
        let oracle_grid: Vec<String> = {
            let mut terminal =
                TerminalState::new_with_scrollback(24, 80, ah_recorder::LIVE_SCROLLBACK_LINES);
            for (off, bytes) in &chunks {
                if *off >= 10 {
                    break;
                }
                terminal.process_data(bytes);
            }
            let total = terminal.total_output_lines_in_memory();
            (0..total).map(|line| terminal.line_content(InMemoryLineIndex(line))).collect()
        };
        assert_eq!(
            grid, &oracle_grid,
            "executor-rendered grid must match a local TerminalState replay"
        );
        let joined = grid.join("\n");
        assert!(joined.contains("line one"), "grid: {joined:?}");
        assert!(
            !joined.contains("line two") && !joined.contains("line three"),
            "seek at byte 10 must not include later content: {joined:?}"
        );

        // ---- moment index: real byte accounting; empty moments is the known
        //      in-VM recorder gap (Snapshot records are never written), NOT a
        //      success criterion. ----
        let moments_resp = dispatch(
            &services,
            PullRpcRequest::GetRecordingMoments {
                session_id: session_id.clone(),
            },
        )
        .await;
        let moments_payload = match moments_resp {
            PullRpcResponse::RecordingMoments(p) => p,
            other => panic!("expected RecordingMoments, got {other:?}"),
        };
        let moments: RecordingMomentIndexResponse =
            serde_json::from_str(&moments_payload.body_json).expect("decode moments body");
        assert_eq!(
            moments.total_bytes, 32,
            "real byte count read from the file"
        );
        assert_eq!(moments.initial_cols, 80);
        assert_eq!(moments.initial_rows, 24);
        // Session-Sharing M16 (part A): the in-VM moment index is now NON-empty
        // and each moment carries its correlated AgentHarborFS snapshot id — the M15
        // recorder-side gap is closed.
        assert_eq!(
            moments.moments.len(),
            1,
            "the in-VM recorder now emits a correlated terminal snapshot-moment"
        );
        let moment = &moments.moments[0];
        assert_eq!(moment.anchor_byte, 32, "moment anchored at the PTY tail");
        assert_eq!(
            moment.fs_snapshot_id.as_deref(),
            Some("agentharborfs-snap-xyz"),
            "the moment carries its correlated AgentHarborFS snapshot id"
        );

        // A session with no on-disk recording maps to not_found, not a fake
        // empty answer.
        let missing = dispatch(
            &services,
            PullRpcRequest::GetRecordingMoments {
                session_id: "m15-e2e-does-not-exist".to_string(),
            },
        )
        .await;
        match missing {
            PullRpcResponse::Error(e) => assert_eq!(e.code, "not_found"),
            other => panic!("missing recording must be not_found, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&recordings_dir);
    }

    /// Regression test for a defense-in-depth gap in the in-VM recorder path:
    /// `pick_recordings_dir` used to `PathBuf::join` the session_id verbatim,
    /// so a caller that reached the pull-RPC boundary with an unsafe
    /// session_id (e.g. `../../etc/systemd/system`) could get the daemon to
    /// create directories outside `/var/lib/ah/recordings` and later read /
    /// append to files at those paths. The same class of bug on the host
    /// ah-daemon side was fixed in faddf6c75.
    ///
    /// The fix redirects unsafe ids to `__invalid_session_id__` so the
    /// resulting path stays under the recordings root even if a caller
    /// bypasses the RPC boundary guard.
    #[test]
    #[serial_test::parallel(env)]
    fn pick_recordings_dir_blocks_session_id_traversal_attack() {
        let log_path = create_test_log("pick-recordings-dir-traversal");
        let write_log = |line: &str| {
            let _ = std::fs::write(&log_path, format!("{line}\n"));
        };
        write_log("running attack scenarios");

        // Attack shape 1: parent-dir traversal — must NOT escape recordings root.
        let attack_traversal = "../../../tmp/ah-review-security-injection-attack";
        let dir = pick_recordings_dir(attack_traversal);
        let dir_str = dir.to_string_lossy();
        assert!(
            !dir_str.contains(".."),
            "traversal component leaked into recordings dir: {}",
            dir.display()
        );
        assert!(
            dir_str.contains(INVALID_SESSION_ID_PLACEHOLDER),
            "expected placeholder {} in {}",
            INVALID_SESSION_ID_PLACEHOLDER,
            dir.display()
        );
        assert!(
            !dir_str.contains("ah-review-security-injection-attack"),
            "attacker-supplied leaf name leaked into recordings dir: {}",
            dir.display()
        );

        // Attack shape 2: absolute path — must NOT be treated as an anchor.
        let attack_abs = "/etc/systemd/system";
        let dir_abs = pick_recordings_dir(attack_abs);
        let dir_abs_str = dir_abs.to_string_lossy();
        assert!(
            !dir_abs_str.starts_with("/etc"),
            "absolute session_id anchored the recordings dir at {}",
            dir_abs.display()
        );
        assert!(
            dir_abs_str.contains(INVALID_SESSION_ID_PLACEHOLDER),
            "expected placeholder {} in {}",
            INVALID_SESSION_ID_PLACEHOLDER,
            dir_abs.display()
        );

        // Attack shape 3: embedded separator — must be refused too.
        let attack_slash = "foo/bar";
        let dir_slash = pick_recordings_dir(attack_slash);
        let dir_slash_str = dir_slash.to_string_lossy();
        assert!(
            dir_slash_str.contains(INVALID_SESSION_ID_PLACEHOLDER),
            "expected placeholder for embedded-separator id: {}",
            dir_slash.display()
        );

        // Golden path: a normal UUID-shaped session_id still resolves to a
        // real per-session directory.
        let ok = pick_recordings_dir("11111111-1111-1111-1111-111111111111");
        assert!(
            ok.to_string_lossy().contains("11111111-1111-1111-1111-111111111111"),
            "good session_id was mistakenly redirected to placeholder: {}",
            ok.display()
        );

        write_log("all attack scenarios rejected");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn is_safe_session_id_component_rejects_traversal_shapes() {
        // Traversal / escape shapes.
        assert!(!is_safe_session_id_component(""));
        assert!(!is_safe_session_id_component("."));
        assert!(!is_safe_session_id_component(".."));
        assert!(!is_safe_session_id_component("../escape"));
        assert!(!is_safe_session_id_component("../../etc/passwd"));
        assert!(!is_safe_session_id_component("/abs"));
        assert!(!is_safe_session_id_component("\\abs"));
        assert!(!is_safe_session_id_component("a/b"));
        assert!(!is_safe_session_id_component("a\\b"));
        assert!(!is_safe_session_id_component("with\0null"));

        // Legitimate shapes seen in production.
        assert!(is_safe_session_id_component(
            "11111111-1111-1111-1111-111111111111"
        ));
        assert!(is_safe_session_id_component("mux:tmux-window:0"));
        assert!(is_safe_session_id_component("session_with_underscores"));
        assert!(is_safe_session_id_component("with-dash.and.dot"));
    }

    /// SC17: `allocate_mitm_proxy_addr` always returns a 127.0.0.1
    /// address with a non-zero port (an OS-assigned ephemeral port).
    /// We bind-then-drop, so the same port may legitimately be reused
    /// later — the test just confirms the allocator returns something
    /// usable instead of the `127.0.0.1:0` placeholder.
    #[test]
    #[serial_test::parallel(env)]
    fn allocate_mitm_proxy_addr_returns_loopback_with_assigned_port() {
        let addr = allocate_mitm_proxy_addr();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_ne!(addr.port(), 0, "expected an OS-assigned port");
    }

    /// SC17: `probe_trace_shim` is best-effort. On a dev machine
    /// without the image bake it returns `None`; on a baked image it
    /// returns the canonical path. Test asserts the negative case
    /// doesn't panic.
    #[test]
    #[serial_test::parallel(env)]
    fn probe_trace_shim_does_not_panic() {
        let _ = probe_trace_shim();
    }

    /// SC17: `probe_mitm_ca` is best-effort. On a dev box with no
    /// `/usr/local/share/ah-mitm/ca.pem` it returns `NotConfigured`; on
    /// a baked image it audits the trust store. Only a panic is a bug.
    #[test]
    #[serial_test::parallel(env)]
    fn probe_mitm_ca_does_not_panic() {
        let decision = probe_mitm_ca();
        if let MitmActivationDecision::Activate { ca_cert } = decision {
            assert!(ca_cert.starts_with("/usr/local/share/ah-mitm"));
        }
    }

    // SC29 (AF 1.3): `audit_mitm_ca` failure modes. A synthetic
    // "certificate" is any base64-wrapped byte blob — the audit hashes
    // the decoded DER, so a real X.509 is unnecessary to exercise the
    // fingerprint-match contract.
    fn pem_block(der: &[u8]) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn audit_mitm_ca_activates_when_trust_store_holds_pinned_ca() {
        let dir = tempfile::tempdir().unwrap();
        let der = b"synthetic-ah-mitm-ca-der-bytes";
        let ca_pem = dir.path().join("ca.pem");
        let marker = dir.path().join("ca.fingerprint");
        let bundle = dir.path().join("ca-certificates.crt");
        std::fs::write(&ca_pem, pem_block(der)).unwrap();
        std::fs::write(&marker, sha256_hex(der)).unwrap();
        // Bundle holds an unrelated CA plus the pinned one.
        std::fs::write(
            &bundle,
            format!("{}{}", pem_block(b"some-other-system-ca"), pem_block(der)),
        )
        .unwrap();

        assert_eq!(
            audit_mitm_ca(&ca_pem, &marker, &bundle),
            MitmActivationDecision::Activate {
                ca_cert: ca_pem.clone()
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn audit_mitm_ca_not_configured_when_no_ca_baked() {
        let dir = tempfile::tempdir().unwrap();
        let ca_pem = dir.path().join("ca.pem"); // absent
        let marker = dir.path().join("ca.fingerprint");
        let bundle = dir.path().join("ca-certificates.crt");
        assert_eq!(
            audit_mitm_ca(&ca_pem, &marker, &bundle),
            MitmActivationDecision::NotConfigured
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn audit_mitm_ca_fails_closed_on_missing_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let der = b"der";
        let ca_pem = dir.path().join("ca.pem");
        let marker = dir.path().join("ca.fingerprint"); // absent
        let bundle = dir.path().join("ca-certificates.crt");
        std::fs::write(&ca_pem, pem_block(der)).unwrap();
        std::fs::write(&bundle, pem_block(der)).unwrap();
        assert!(matches!(
            audit_mitm_ca(&ca_pem, &marker, &bundle),
            MitmActivationDecision::AuditFailed { .. }
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn audit_mitm_ca_fails_closed_on_missing_system_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let der = b"der";
        let ca_pem = dir.path().join("ca.pem");
        let marker = dir.path().join("ca.fingerprint");
        let bundle = dir.path().join("ca-certificates.crt"); // absent
        std::fs::write(&ca_pem, pem_block(der)).unwrap();
        std::fs::write(&marker, sha256_hex(der)).unwrap();
        assert!(matches!(
            audit_mitm_ca(&ca_pem, &marker, &bundle),
            MitmActivationDecision::AuditFailed { .. }
        ));
    }

    // SC29 (AF 5.2): unified-diff → per-file structured entries.
    #[test]
    #[serial_test::parallel(env)]
    fn parse_unified_diff_files_classifies_add_modify_delete_rename_binary() {
        let diff = "\
diff --git a/added.txt b/added.txt
new file mode 100644
index 0000000..e69de29
--- /dev/null
+++ b/added.txt
@@ -0,0 +1,2 @@
+line one
+line two
diff --git a/mod.rs b/mod.rs
index 111..222 100644
--- a/mod.rs
+++ b/mod.rs
@@ -1,3 +1,3 @@
 ctx
-old line
+new line
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 333..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,1 +0,0 @@
-was here
diff --git a/old/name.rs b/new/name.rs
similarity index 92%
rename from old/name.rs
rename to new/name.rs
index 444..555 100644
--- a/old/name.rs
+++ b/new/name.rs
@@ -1 +1 @@
-a
+b
diff --git a/logo.png b/logo.png
index 666..777 100644
Binary files a/logo.png and b/logo.png differ
";
        let files = parse_unified_diff_files(diff);
        assert_eq!(files.len(), 5, "five files in the diff");

        let by_path = |p: &str| files.iter().find(|f| f["path"] == p).unwrap().clone();

        let added = by_path("added.txt");
        assert_eq!(added["status"], "added");
        assert_eq!(added["linesAdded"], 2);
        assert_eq!(added["linesRemoved"], 0);
        assert_eq!(added["binary"], false);

        let modified = by_path("mod.rs");
        assert_eq!(modified["status"], "modified");
        assert_eq!(modified["linesAdded"], 1);
        assert_eq!(modified["linesRemoved"], 1);

        let deleted = by_path("gone.txt");
        assert_eq!(deleted["status"], "deleted");
        assert_eq!(deleted["linesRemoved"], 1);

        let renamed = by_path("new/name.rs");
        assert_eq!(renamed["status"], "renamed");
        assert_eq!(renamed["oldPath"], "old/name.rs");

        let binary = by_path("logo.png");
        assert_eq!(binary["binary"], true);
        assert_eq!(binary["linesAdded"], 0);
        assert_eq!(binary["linesRemoved"], 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_unified_diff_files_empty_for_empty_diff() {
        assert!(parse_unified_diff_files("").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn audit_mitm_ca_fails_closed_on_fingerprint_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let ca_pem = dir.path().join("ca.pem");
        let marker = dir.path().join("ca.fingerprint");
        let bundle = dir.path().join("ca-certificates.crt");
        std::fs::write(&ca_pem, pem_block(b"the-real-ca")).unwrap();
        // Marker pins the real CA's fingerprint…
        std::fs::write(&marker, sha256_hex(b"the-real-ca")).unwrap();
        // …but the trust store only holds a DIFFERENT (tampered) cert.
        std::fs::write(&bundle, pem_block(b"a-tampered-substitute-ca")).unwrap();
        assert!(matches!(
            audit_mitm_ca(&ca_pem, &marker, &bundle),
            MitmActivationDecision::AuditFailed { .. }
        ));
    }

    /// SC17: the env var helper integrates with the recorder's
    /// `default_mitm_proxy_env`: passing the allocator's output
    /// through that helper produces a localhost-pointing provider env
    /// map.
    #[test]
    #[serial_test::parallel(env)]
    fn allocate_addr_feeds_recorder_proxy_env_helper() {
        let addr = allocate_mitm_proxy_addr();
        let env = ah_recorder::passthrough_recorder::default_mitm_proxy_env(addr);
        let openai = env.get("OPENAI_API_BASE").expect("OPENAI_API_BASE present");
        assert!(
            openai.starts_with(&format!("http://{}/v1", addr)),
            "expected localhost upstream, got {openai}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn summarize_unified_diff_counts_files_and_line_deltas() {
        let diff = "\
diff --git a/x b/x
--- a/x
+++ b/x
@@ -1 +1 @@
-old
+new
diff --git a/y b/y
--- a/y
+++ b/y
@@ -0,0 +1,2 @@
+hello
+world
";
        let (files, added, removed) = summarize_unified_diff(diff);
        assert_eq!(files, 2);
        // `+new`, `+hello`, `+world` = 3 added; `-old` = 1 removed.
        assert_eq!(added, 3);
        assert_eq!(removed, 1);
    }

    /// SC9 contract: `get_session_diff` shells out to `git diff`
    /// against the working directory recorded by `execute_agent`. We
    /// stand up a tempdir, `git init` it, make an initial commit, and
    /// then modify the file. The returned payload's `diff` must
    /// mention both the path and the new content; `files_changed`
    /// must be 1.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_diff_reports_changes_against_session_cwd() {
        // Skip the test when git isn't on PATH — the in-VM image ships
        // git, but dev sandboxes may not.
        if std::process::Command::new("git")
            .arg("--version")
            .reliable_output()
            .map(|out| !out.status.success())
            .unwrap_or(true)
        {
            debug!(
                "skipping get_session_diff_reports_changes_against_session_cwd: git not available on PATH"
            );
            return;
        }

        let tmp = tempfile::tempdir().expect("create tempdir");
        let cwd = tmp.path().to_path_buf();

        // Initialize a repo with an initial commit so HEAD is born.
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .reliable_output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "sc9@test"]);
        run(&["config", "user.name", "SC9 Test"]);
        std::fs::write(cwd.join("sc9-test.txt"), "before\n").expect("seed file");
        run(&["add", "sc9-test.txt"]);
        run(&["commit", "-q", "-m", "seed"]);

        // Now modify the file — this is the change `get_session_diff`
        // must surface.
        std::fs::write(cwd.join("sc9-test.txt"), "after\n").expect("modify file");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc9-unit";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());

        let payload = services.get_session_diff(session_id).await.expect("diff ok");
        assert!(
            payload.diff.contains("sc9-test.txt"),
            "diff should mention the modified path; got:\n{}",
            payload.diff
        );
        assert!(
            payload.diff.contains("+after"),
            "diff should include the new content; got:\n{}",
            payload.diff
        );
        assert_eq!(payload.files_changed, 1, "exactly one file changed");
        assert_eq!(payload.lines_added, 1, "one line added");
        assert_eq!(payload.lines_removed, 1, "one line removed");
        assert_eq!(payload.session_id, session_id);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_diff_reports_untracked_files_without_touching_index() {
        let (_keep, cwd) = make_repo().expect("git must be available for in-VM diff tests");
        let new_rel = "tests/untracked_regression.rs";
        std::fs::create_dir_all(cwd.join("tests")).expect("create tests dir");
        std::fs::write(cwd.join(new_rel), "fn regression() {}\n").expect("write untracked file");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc9-untracked";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());

        let payload = services.get_session_diff(session_id).await.expect("diff ok");
        assert!(
            payload.diff.contains(new_rel),
            "diff should mention the untracked path; got:\n{}",
            payload.diff
        );
        assert!(
            payload.diff.contains("+fn regression() {}"),
            "diff should include untracked file content; got:\n{}",
            payload.diff
        );
        assert_eq!(payload.files_changed, 1);
        assert_eq!(payload.lines_added, 1);
        assert_eq!(payload.lines_removed, 0);
        assert_eq!(payload.files.len(), 1);
        assert_eq!(payload.files[0]["path"], new_rel);
        assert_eq!(payload.files[0]["status"], "added");

        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["status", "--porcelain", "--", new_rel])
            .reliable_output()
            .expect("git status");
        assert!(
            status.status.success(),
            "git status failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&status.stdout),
            format!("?? {new_rel}\n"),
            "session diff inspection must not leave intent-to-add state in the real index"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_diff_uses_external_index_when_git_dir_is_readonly() {
        use std::os::unix::fs::PermissionsExt;

        let _log = create_test_log("get-session-diff-readonly-git-dir");
        let (_keep, cwd) = make_repo().expect("git must be available for in-VM diff tests");
        std::fs::write(cwd.join("README.md"), "changed under readonly git dir\n")
            .expect("modify readme");

        struct ModeGuard {
            path: PathBuf,
            mode: u32,
        }
        impl Drop for ModeGuard {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(
                    &self.path,
                    std::fs::Permissions::from_mode(self.mode),
                );
            }
        }

        let git_dir = cwd.join(".git");
        let original_mode = std::fs::metadata(&git_dir).expect("stat .git").permissions().mode();
        let _guard = ModeGuard {
            path: git_dir.clone(),
            mode: original_mode,
        };
        std::fs::set_permissions(&git_dir, std::fs::Permissions::from_mode(0o555))
            .expect("make .git readonly");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc9-readonly-git-dir";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());

        let payload = services.get_session_diff(session_id).await.expect("diff ok");
        assert!(
            payload.diff.contains("README.md"),
            "diff should mention modified README.md; got:\n{}",
            payload.diff
        );
        assert!(
            payload.diff.contains("+changed under readonly git dir"),
            "diff should include modified content; got:\n{}",
            payload.diff
        );

        let leaked_index = std::fs::read_dir(&git_dir)
            .expect("read .git")
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().starts_with("index.ah-in-vm-diff."));
        assert!(
            !leaked_index,
            "session diff inspection must not create scratch index files in .git"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_diff_seeds_external_index_when_real_index_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let _log = create_test_log("get-session-diff-unreadable-real-index");
        let (_keep, cwd) = make_repo().expect("git must be available for in-VM diff tests");
        std::fs::write(cwd.join("README.md"), "changed with unreadable index\n")
            .expect("modify readme");

        struct ModeGuard {
            path: PathBuf,
            mode: u32,
        }
        impl Drop for ModeGuard {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(
                    &self.path,
                    std::fs::Permissions::from_mode(self.mode),
                );
            }
        }

        let index = cwd.join(".git/index");
        let original_mode =
            std::fs::metadata(&index).expect("stat .git/index").permissions().mode();
        let _guard = ModeGuard {
            path: index.clone(),
            mode: original_mode,
        };
        std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o000))
            .expect("make .git/index unreadable");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc9-unreadable-real-index";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());

        let payload = services.get_session_diff(session_id).await.expect("diff ok");
        assert!(
            payload.diff.contains("README.md"),
            "diff should mention modified README.md; got:\n{}",
            payload.diff
        );
        assert!(
            payload.diff.contains("+changed with unreadable index"),
            "diff should include modified content; got:\n{}",
            payload.diff
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dropped_git_user_scratch_dir_is_writable_without_listing() {
        use std::os::unix::fs::PermissionsExt;

        let _log = create_test_log("git-diff-dropped-user-scratch-dir-mode");
        let dir = tempfile::Builder::new()
            .prefix("ah-in-vm-diff-index-test.")
            .tempdir()
            .expect("create scratch dir");

        allow_dropped_git_user_to_create_index(dir.path())
            .expect("make scratch dir usable by dropped git user");

        let mode =
            std::fs::metadata(dir.path()).expect("stat scratch dir").permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o733,
            "dropped git user needs write+execute but not list access"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dropped_git_user_copied_index_is_readable_in_non_listable_scratch_dir() {
        use std::os::unix::fs::PermissionsExt;

        let _log = create_test_log("git-diff-dropped-user-copied-index-mode");
        let source_dir = tempfile::tempdir().expect("create source dir");
        let source = source_dir.path().join("index");
        std::fs::write(&source, b"DIRC test index").expect("write source index");
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600))
            .expect("make source index private");

        let scratch = tempfile::Builder::new()
            .prefix("ah-in-vm-diff-index-test.")
            .tempdir()
            .expect("create scratch dir");
        allow_dropped_git_user_to_create_index(scratch.path())
            .expect("make scratch dir usable by dropped git user");
        let destination = scratch.path().join("index");

        copy_git_index_for_dropped_user(&source, &destination)
            .expect("copy index for dropped git user");

        assert_eq!(
            std::fs::read(&destination).expect("read copied index"),
            b"DIRC test index"
        );
        let dir_mode = std::fs::metadata(scratch.path())
            .expect("stat scratch dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            dir_mode, 0o733,
            "scratch dir should remain writable/traversable but non-listable"
        );
        let file_mode =
            std::fs::metadata(&destination).expect("stat copied index").permissions().mode()
                & 0o777;
        assert_eq!(
            file_mode, 0o644,
            "dropped git user needs to read the copied index before writing index.lock"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_diff_reports_git_failure_instead_of_empty_payload() {
        let _log = create_test_log("get-session-diff-git-failure");
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("not-a-repo.txt"), "dirty\n").expect("seed file");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc9-non-git";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), tmp.path().to_path_buf());

        let err = services
            .get_session_diff(session_id)
            .await
            .expect_err("non-git workspace inspection should fail explicitly");
        assert_eq!(err.code, "internal");
        assert!(
            err.message.contains("in-VM diff failed"),
            "error should explain the failed in-VM inspection, got: {err:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn timed_git_inspection_command_kills_process_group() {
        let log = create_test_log("git-inspection-timeout-kills-process-group");
        let tmp = tempfile::tempdir().expect("tempdir");
        let marker = tmp.path().join("grandchild-survived");
        std::fs::write(&log, format!("marker={}\n", marker.display())).expect("write test log");

        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg("sh -c 'sleep 1; printf escaped > \"$1\"' child \"$1\" & wait")
            .arg("parent")
            .arg(&marker);

        let err = command_output_with_timeout(
            command,
            "timeout process group regression",
            std::time::Duration::from_millis(100),
        )
        .await
        .expect_err("sleeping process tree should time out");
        assert!(
            err.contains("timed out"),
            "timeout error should be explicit, got: {err}"
        );

        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert!(
            !marker.exists(),
            "timed-out git inspection must kill grandchildren in its process group"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn git_command_for_workspace_allows_dubious_owner_sessions() {
        let _log = create_test_log("git-command-safe-directory");
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().to_path_buf();

        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .reliable_output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "safe-directory@test"]);
        run(&["config", "user.name", "Safe Directory Test"]);
        std::fs::write(cwd.join("README.md"), "seed\n").expect("seed");
        run(&["add", "README.md"]);
        run(&["commit", "-q", "-m", "seed"]);

        let mut command = git_command_for_workspace(&cwd).expect("the session account resolves");
        let output = command
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .args(["status", "--short"])
            .output()
            .await
            .expect("run safe-directory git status");
        assert!(
            output.status.success(),
            "safe-directory git command should survive dubious-owner checks: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn git_command_for_workspace_wraps_vm_workspace_inspection_as_agent() {
        let _log = create_test_log("git-command-drop-privs-wrapper");
        let cwd = PathBuf::from("/home/agent/agent-harbor");
        let home = PathBuf::from("/home/agent");
        let (program, args) = git_command_parts_for_workspace(
            &cwd,
            Some(&AgentPrivilegeWrapper::SudoDrop {
                user: "agent".to_string(),
                home: home.clone(),
            }),
        );

        assert_eq!(program, locate_sudo_binary().display().to_string());
        assert!(
            args.starts_with(&["-n".to_string(), "-E".to_string(), "--".to_string()]),
            "sudo bridge should be non-interactive and preserve the environment: {args:?}"
        );
        assert!(
            args.windows(6).any(|window| window
                == [
                    "server",
                    "drop-privs-exec",
                    "--user",
                    "agent",
                    "--home",
                    home.to_str().expect("utf8 home"),
                ]),
            "inspection command should enter the agent account before touching the workspace: {args:?}"
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--log-file", INTERNAL_HELPER_LOG_FILE, "server",]),
            "workspace inspection wrapper must match the logged sudoers bridge: {args:?}"
        );
        let wrapper_start = args
            .iter()
            .position(|arg| arg == "drop-privs-exec")
            .expect("drop-privs command present");
        let child_separator = args[wrapper_start..]
            .iter()
            .position(|arg| arg == "--")
            .map(|offset| wrapper_start + offset)
            .expect("drop-privs command separator");
        assert_eq!(
            &args[child_separator + 1..],
            &[
                "git".to_string(),
                "-c".to_string(),
                "safe.directory=/home/agent/agent-harbor".to_string(),
                "-C".to_string(),
                "/home/agent/agent-harbor".to_string(),
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc33_collect_agent_output_files_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let _log = create_test_log("sc33-collect-output-symlink-escape");
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::write(outside.path().join("report.json"), "{}\n").expect("outside report");
        symlink(
            outside.path().join("report.json"),
            workspace.path().join("report.json"),
        )
        .expect("symlink report");

        let files =
            collect_agent_output_files(Some(workspace.path()), &["report.json".to_string()]).await;

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "report.json");
        assert!(
            files[0]
                .error
                .as_deref()
                .is_some_and(|err| err.contains("outside the agent workspace")),
            "symlink escape should be rejected: {files:?}"
        );
        assert!(files[0].content_base64.is_empty());
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn sc33_collect_output_files_drop_privs_command_keeps_cwd_in_child() {
        let _log = create_test_log("sc33-collect-output-drop-privs-command");
        let cwd = PathBuf::from("/home/agent/agent-harbor");
        let home = PathBuf::from("/home/agent");
        let (_program, args) = collect_output_files_command_parts(
            &cwd,
            &[
                "target/ah-review/report.json".to_string(),
                "target/ah-review/report.patch".to_string(),
            ],
            Some(&AgentPrivilegeWrapper::SudoDrop {
                user: "agent".to_string(),
                home: home.clone(),
            }),
        );

        let wrapper_start = args
            .iter()
            .position(|arg| arg == "drop-privs-exec")
            .expect("drop-privs command present");
        let child_separator = args[wrapper_start..]
            .iter()
            .position(|arg| arg == "--")
            .map(|offset| wrapper_start + offset)
            .expect("drop-privs command separator");
        assert!(
            !args[wrapper_start..child_separator].iter().any(|arg| arg == "--cwd"),
            "collector must not ask drop-privs-exec to chdir before dropping privileges: {args:?}"
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--log-file", INTERNAL_HELPER_LOG_FILE, "server",]),
            "drop-privs wrapper must not create root-owned log directories in the agent home: {args:?}"
        );
        assert_eq!(
            &args[child_separator + 1..],
            &[
                locate_ah_binary().display().to_string(),
                "--log-file".to_string(),
                INTERNAL_HELPER_LOG_FILE.to_string(),
                "server".to_string(),
                "collect-output-files".to_string(),
                "--cwd".to_string(),
                cwd.display().to_string(),
                "--".to_string(),
                "target/ah-review/report.json".to_string(),
                "target/ah-review/report.patch".to_string(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn session_file_read_drop_privs_command_keeps_cwd_in_child() {
        let _log = create_test_log("session-file-read-drop-privs-command");
        let cwd = PathBuf::from("/home/agent/agent-harbor");
        let home = PathBuf::from("/home/agent");
        let (program, args) = read_workspace_file_command_parts(
            &cwd,
            "crates/ah-cli/src/review.rs",
            Some(&AgentPrivilegeWrapper::SudoDrop {
                user: "agent".to_string(),
                home: home.clone(),
            }),
        );

        assert_eq!(program, locate_sudo_binary().display().to_string());
        assert!(
            args.starts_with(&["-n".to_string(), "-E".to_string(), "--".to_string()]),
            "sudo bridge should be non-interactive and preserve the environment: {args:?}"
        );
        let wrapper_start = args
            .iter()
            .position(|arg| arg == "drop-privs-exec")
            .expect("drop-privs command present");
        let child_separator = args[wrapper_start..]
            .iter()
            .position(|arg| arg == "--")
            .map(|offset| wrapper_start + offset)
            .expect("drop-privs command separator");
        assert!(
            !args[wrapper_start..child_separator].iter().any(|arg| arg == "--cwd"),
            "workspace file reader must not chdir before dropping privileges: {args:?}"
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--log-file", INTERNAL_HELPER_LOG_FILE, "server",]),
            "drop-privs wrapper must not create root-owned log directories in the agent home: {args:?}"
        );
        assert_eq!(
            &args[child_separator + 1..],
            &[
                locate_ah_binary().display().to_string(),
                "--log-file".to_string(),
                INTERNAL_HELPER_LOG_FILE.to_string(),
                "server".to_string(),
                "read-workspace-file".to_string(),
                "--cwd".to_string(),
                "/home/agent/agent-harbor".to_string(),
                "crates/ah-cli/src/review.rs".to_string(),
            ]
        );
    }

    // =========================================================================
    // SC21 Gap D3: branch + log services backed by git
    // =========================================================================

    /// Initialize a tempdir as a git repo with an initial commit on
    /// `main`. Returns the cwd path. Used by SC21 D3 unit tests.
    fn make_repo() -> Option<(tempfile::TempDir, std::path::PathBuf)> {
        if std::process::Command::new("git")
            .arg("--version")
            .reliable_output()
            .map(|out| !out.status.success())
            .unwrap_or(true)
        {
            return None;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().to_path_buf();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .reliable_output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "sc21@test"]);
        run(&["config", "user.name", "SC21 Test"]);
        std::fs::write(cwd.join("README.md"), "seed\n").expect("seed");
        run(&["add", "README.md"]);
        run(&["commit", "-q", "-m", "seed"]);
        Some((tmp, cwd))
    }

    /// Self-Hosted-Fleet M20: a session that never ran on this executor (a
    /// direct launch of the same host, or another executor's session) has no
    /// workspace here. Its diff is not found — never the diff of the default
    /// workspace, which would report another session's changes as its own.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_diff_of_a_session_that_did_not_run_here_is_not_found() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        std::fs::write(cwd.join("README.md"), "someone else's change\n").expect("modify");
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        let err = services
            .get_session_diff("a-session-launched-elsewhere")
            .await
            .expect_err("no workspace for a session that did not run here");
        assert_eq!(err.code, "not_found", "{err:?}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_list_branches_enumerates_local_heads() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        // Create an extra branch so the result is non-trivial.
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["branch", "feature-a"])
            .reliable_output()
            .expect("branch");
        let payload = services.list_branches(None).await.expect("list ok");
        let names: Vec<&str> = payload.branches.iter().map(|b| b.id.as_str()).collect();
        assert!(names.contains(&"main"), "should list 'main'; got {names:?}");
        assert!(
            names.contains(&"feature-a"),
            "should list 'feature-a'; got {names:?}"
        );
        for b in &payload.branches {
            assert_eq!(b.head_snapshot_id.len(), 40, "SHA must be 40 chars");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_branch_status_reports_head_and_dirty() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        let status = services.branch_status("main").await.expect("status ok");
        assert_eq!(status.branch_id, "main");
        assert!(!status.dirty, "clean tree must report dirty=false");
        // Now make the tree dirty.
        std::fs::write(cwd.join("README.md"), "dirty\n").expect("modify");
        let status = services.branch_status("main").await.expect("status ok");
        assert!(status.dirty, "modified tree must report dirty=true");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_read_branch_file_returns_contents_at_head() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        let payload = services.read_branch_file("main", "README.md").await.expect("read ok");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&payload.bytes_b64)
            .expect("base64");
        assert_eq!(decoded, b"seed\n");
        assert_eq!(payload.size_bytes, 5);
        assert_eq!(payload.snapshot_id.len(), 40);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_write_branch_file_commits_on_branch() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        let payload = services
            .write_branch_file("agent/work", "notes.md", b"hello\n".to_vec())
            .await
            .expect("write ok");
        assert_eq!(payload.path, "notes.md");
        assert_eq!(payload.bytes_written, 6);
        assert_eq!(payload.head_snapshot_id.len(), 40);
        // Verify the file is on disk and committed on agent/work.
        assert_eq!(
            std::fs::read(cwd.join("notes.md")).expect("read"),
            b"hello\n"
        );
        let status = services.branch_status("agent/work").await.expect("status");
        assert!(!status.dirty, "branch should be clean after commit");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_write_branch_file_rejects_parent_traversal_without_writing() {
        let Some((keep, cwd)) = make_repo() else {
            return;
        };
        let outside_path = keep.path().join("escaped.txt");
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        let err = services
            .write_branch_file("main", "../escaped.txt", b"pwned\n".to_vec())
            .await
            .expect_err("parent traversal must be rejected");

        assert!(
            !outside_path.exists(),
            "branch write must not create files outside the workspace"
        );
        assert_eq!(err.code, "bad_request");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_write_branch_file_rejects_symlink_parent_without_writing_outside() {
        let Some((keep, cwd)) = make_repo() else {
            return;
        };
        let outside_dir = keep.path().join("outside");
        std::fs::create_dir(&outside_dir).expect("outside dir");
        std::os::unix::fs::symlink(&outside_dir, cwd.join("link")).expect("symlink");

        let outside_path = outside_dir.join("escaped.txt");
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        let err = services
            .write_branch_file("main", "link/escaped.txt", b"pwned\n".to_vec())
            .await
            .expect_err("symlink parent traversal must be rejected");

        assert!(
            !outside_path.exists(),
            "branch write must not follow symlink parents outside the workspace"
        );
        assert_eq!(err.code, "bad_request");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_branch_diff_compares_against_base() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        let services = InVmLocalServices::default().with_default_cwd(cwd.clone());
        // Make a change on a new branch.
        services
            .write_branch_file("feature/new", "added.txt", b"new\n".to_vec())
            .await
            .expect("write");
        let diff = services.branch_diff("feature/new", Some("main")).await.expect("diff");
        assert!(
            diff.diff.contains("added.txt"),
            "branch diff should mention new file; got:\n{}",
            diff.diff
        );
        assert_eq!(diff.files_changed, 1);
        assert_eq!(diff.from_snapshot_id.len(), 40);
        assert_eq!(diff.to_snapshot_id.len(), 40);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_get_session_diff_path_scopes_to_one_path() {
        let Some((_keep, cwd)) = make_repo() else {
            return;
        };
        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc21-path";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());
        // Modify two files; only README.md should appear in the
        // path-scoped diff.
        std::fs::write(cwd.join("README.md"), "after\n").expect("modify readme");
        std::fs::write(cwd.join("other.txt"), "extra\n").expect("create other");
        // Stage other.txt so it shows up in `git diff HEAD`.
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["add", "other.txt"])
            .reliable_output()
            .expect("git add");
        let payload = services.get_session_diff_path(session_id, "README.md").await.expect("diff");
        assert!(
            payload.diff.contains("README.md"),
            "path-scoped diff should mention README.md"
        );
        assert!(
            !payload.diff.contains("other.txt"),
            "path-scoped diff should NOT mention other.txt"
        );
        assert_eq!(payload.session_id, session_id);
        assert_eq!(payload.path, "README.md");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_get_session_diff_path_reports_untracked_file_without_touching_index() {
        let (_keep, cwd) = make_repo().expect("git must be available for in-VM diff tests");
        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc21-untracked-path";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());
        let new_rel = "docs/new-security-test.md";
        std::fs::create_dir_all(cwd.join("docs")).expect("create docs dir");
        std::fs::write(cwd.join(new_rel), "tenant isolation regression\n")
            .expect("write untracked file");

        let payload = services.get_session_diff_path(session_id, new_rel).await.expect("diff");
        assert_eq!(payload.session_id, session_id);
        assert_eq!(payload.path, new_rel);
        assert!(
            payload.diff.contains(new_rel),
            "path-scoped diff should mention the untracked file; got:\n{}",
            payload.diff
        );
        assert!(
            payload.diff.contains("+tenant isolation regression"),
            "path-scoped diff should include untracked content; got:\n{}",
            payload.diff
        );

        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["status", "--porcelain", "--", new_rel])
            .reliable_output()
            .expect("git status");
        assert!(
            status.status.success(),
            "git status failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&status.stdout),
            format!("?? {new_rel}\n"),
            "path-scoped diff inspection must not leave intent-to-add state in the real index"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_get_session_diff_path_reports_git_failure_instead_of_empty_payload() {
        let _log = create_test_log("get-session-diff-path-git-failure");
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("README.md"), "dirty\n").expect("seed file");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc21-path-non-git";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), tmp.path().to_path_buf());

        let err = services
            .get_session_diff_path(session_id, "README.md")
            .await
            .expect_err("path diff on a non-git workspace should fail explicitly");
        assert_eq!(err.code, "internal");
        assert!(
            err.message.contains("in-VM path diff failed"),
            "error should explain the failed in-VM path inspection, got: {err:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_get_session_logs_empty_when_no_recording() {
        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc21-nope";
        let payload =
            services.get_session_logs(session_id, None, None, None).await.expect("logs ok");
        assert_eq!(payload.session_id, session_id);
        // Either an empty entries list (canonical) or a recording from
        // a previous test run that left files under /tmp. Either is
        // acceptable; we only require no panic and the right session id.
        if payload.next_since.is_none() {
            assert!(payload.entries.is_empty());
        }
    }

    // =========================================================================
    // SC21 Gap A2: command-trace shim socket plumbing → sidecar AHR file
    // =========================================================================

    /// End-to-end check: spawn the in-VM CommandTraceServer that
    /// `execute_agent` wires up, connect to its UDS as a simulated
    /// shim, send a `FileWrite` notification, then verify the
    /// sidecar `cmdtrace.ahr` contains the expected `AgentEvent`
    /// with `EVENT_TAG_FILE_MODIFICATION`. This locks in the wire
    /// contract: shim → server → AHR → host upload.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc21_cmdtrace_server_writes_file_write_to_sidecar_ahr() {
        use ah_command_trace_proto::{FileWrite, Request, encode_ssz};
        use ah_recorder::format::{EVENT_TAG_FILE_MODIFICATION, Record};
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        let tmp = tempfile::tempdir().expect("tempdir");
        let socket = tmp.path().join("cmdtrace.sock");
        let ahr = tmp.path().join("cmdtrace.ahr");
        let guard =
            super::spawn_cmdtrace_server(socket.clone(), ahr.clone()).expect("spawn server");

        // Give the listener a moment to bind. The server's accept loop
        // polls with 100 ms timeouts so the first round-trip is fast,
        // but the initial bind isn't synchronous with `spawn` returning.
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;

        // Connect as the "shim" and send a length-prefixed SSZ FileWrite.
        let mut stream = UnixStream::connect(&socket).await.expect("connect shim socket");
        let req = Request::FileWrite(FileWrite {
            command_id: 42,
            path: b"/Users/agent/agent-harbor/test.txt".to_vec(),
            bytes_written: 17,
            is_create: true,
            timestamp_ns: 1_700_000_000_000_000_000,
        });
        let body = encode_ssz(&req);
        let len = (body.len() as u32).to_le_bytes();
        stream.write_all(&len).await.expect("write len");
        stream.write_all(&body).await.expect("write body");
        stream.flush().await.expect("flush");
        // The server is fire-and-forget for non-handshake requests; let
        // the handler run before we shut down.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        drop(stream);

        // Trigger graceful shutdown + wait for the task to drop its
        // writer Arc.
        guard.shutdown().await;

        // The sidecar AHR must exist and contain one `AgentEvent` with
        // tag = EVENT_TAG_FILE_MODIFICATION.
        assert!(ahr.exists(), "cmdtrace.ahr should exist after server run");
        let mut reader = AhrReader::new(&ahr).expect("open sidecar AHR");
        let records = reader.read_all_records().expect("read records");
        let agent_events: Vec<&Record> =
            records.iter().filter(|r| matches!(r, Record::AgentEvent(_))).collect();
        assert_eq!(
            agent_events.len(),
            1,
            "exactly one AgentEvent expected in sidecar AHR; got {} records",
            records.len()
        );
        if let Record::AgentEvent(rec) = &agent_events[0] {
            assert_eq!(
                rec.event_kind_tag, EVENT_TAG_FILE_MODIFICATION,
                "shim FileWrite must map to EVENT_TAG_FILE_MODIFICATION"
            );
            // Payload is the JSON-serialized `SessionEvent::FileWrite`.
            // Lightweight check: contains the path and the bytes_written count.
            let payload_str = String::from_utf8_lossy(&rec.payload);
            assert!(
                payload_str.contains("test.txt"),
                "payload should contain the file path; got {payload_str}"
            );
            assert!(
                payload_str.contains("17") || payload_str.contains("\"bytes_written\""),
                "payload should mention bytes_written; got {payload_str}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_trace_guard_drop_aborts_server_and_removes_socket() {
        let log_path = create_test_log("command_trace_guard_drop_aborts_server_and_removes_socket");
        let tmp = tempfile::tempdir().expect("tempdir");
        let socket = tmp.path().join("cmdtrace.sock");
        let ahr = tmp.path().join("cmdtrace.ahr");
        let guard = super::spawn_cmdtrace_server(socket.clone(), ahr).expect("spawn server");

        for _ in 0..20 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            socket.exists(),
            "command-trace socket should exist before guard drop; log={}",
            log_path.display()
        );

        drop(guard);

        assert!(
            !socket.exists(),
            "dropping command-trace guard must remove socket {}; log={}",
            socket.display(),
            log_path.display()
        );
    }

    /// The in-VM capture route table is the shared provider host table plus
    /// the base-URL-only providers it always captured; nothing the old
    /// hard-coded list routed is lost, and no forward-only host is added.
    #[test]
    #[serial_test::parallel(env)]
    fn in_vm_capture_route_hosts_follow_shared_provider_table() {
        let hosts = super::in_vm_capture_route_hosts();
        let shared = ah_domain_types::remote_proxy_provider_hosts();
        assert!(!shared.is_empty());
        for host in &shared {
            assert!(hosts.contains(host), "shared host {host} must be routed");
        }
        // The pre-fix hard-coded list, every entry of which stays routed.
        for host in [
            "api.openai.com",
            "api.anthropic.com",
            "generativelanguage.googleapis.com",
            "api.mistral.ai",
            "api.cohere.com",
            "api.groq.com",
        ] {
            assert!(
                hosts.contains(&host),
                "previously routed host {host} must stay routed"
            );
        }
        assert_eq!(
            hosts.len(),
            shared.len() + super::IN_VM_CAPTURE_BASE_URL_ONLY_HOSTS.len(),
            "only the shared table and the base-URL-only providers: {hosts:?}"
        );
        let mut unique = hosts.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), hosts.len(), "no duplicates: {hosts:?}");
        for agent in ah_domain_types::AgentSoftware::all() {
            for provider_host in agent.provider_model().connect_redirect_hosts() {
                if provider_host.forward_only {
                    assert!(
                        !hosts.contains(&provider_host.host),
                        "forward-only host {} must stay tunnelled",
                        provider_host.host
                    );
                }
            }
        }
    }

    /// SC21 A1 (closed by SC22): `spawn_session_mitm_proxy` binds the
    /// listener, returns a handle, and (on shutdown) cleans up the
    /// per-session CA dir.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn spawn_session_mitm_proxy_binds_and_cleans_up() {
        let tmp = tempfile::tempdir().expect("recordings dir");
        let session_id = "spawn-mitm-smoke";
        // Use port 0 so the kernel allocates a free port for us.
        let listen_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();

        let (env, handle) = super::spawn_session_mitm_proxy(listen_addr, tmp.path(), session_id)
            .await
            .expect("proxy spawn must succeed when recordings dir is writable")
            .expect("recordings dir is writable so we should get Some");

        // The env-var set must include the provider-base-URL knobs
        // the recorder relies on plus the per-session CA path
        // overrides for non-system-trust-store clients.
        for required in [
            "OPENAI_API_BASE",
            "ANTHROPIC_API_URL",
            "NODE_EXTRA_CA_CERTS",
            "CURL_CA_BUNDLE",
            "SSL_CERT_FILE",
        ] {
            assert!(
                env.contains_key(required),
                "env var '{required}' must be set; got keys: {:?}",
                env.keys().collect::<Vec<_>>()
            );
        }
        // The CA path overrides must point at a file that exists.
        let ca_path: PathBuf = env["NODE_EXTRA_CA_CERTS"].clone().into();
        assert!(
            ca_path.exists(),
            "per-session CA cert must be on disk at {}",
            ca_path.display()
        );

        // Shutdown drains the per-connection tracker and removes the
        // session CA dir.
        let ca_dir = tmp.path().join("mitm");
        assert!(ca_dir.exists(), "CA dir should exist before shutdown");
        handle.shutdown().await;
        assert!(
            !ca_dir.exists(),
            "CA dir must be cleaned up after shutdown; still at {}",
            ca_dir.display()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn mitm_proxy_handle_drop_removes_per_session_ca_dir() {
        let tmp = tempfile::tempdir().expect("recordings dir");
        let session_id = "spawn-mitm-drop-cleanup";
        let listen_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();

        let (_env, handle) = super::spawn_session_mitm_proxy(listen_addr, tmp.path(), session_id)
            .await
            .expect("proxy spawn must succeed when recordings dir is writable")
            .expect("recordings dir is writable so we should get Some");

        let ca_dir = tmp.path().join("mitm");
        assert!(ca_dir.exists(), "CA dir should exist before handle drop");

        drop(handle);

        assert!(
            !ca_dir.exists(),
            "dropping MITM handle must remove CA dir {}; it still exists",
            ca_dir.display()
        );
    }

    // =========================================================================
    // SC31: in-VM AgentHarborFS provider wiring
    // =========================================================================

    /// `parse_agentharborfs_request` decodes the canonical
    /// `--fs-snapshots` flag values into a kind + AgentHarborFS mode tuple.
    /// Anything else (git, disable, unknown) returns `None` so the
    /// caller falls back to the SC21-D3 git path.
    #[test]
    #[serial_test::parallel(env)]
    fn sc31_parse_agentharborfs_request_recognises_canonical_values() {
        // `auto` / `agentharborfs` resolve per guest OS: interpose on
        // Linux/Windows, Auto (deferring to FSKit-or-interpose) on macOS.
        let default_mode = super::in_vm_default_agentharborfs_mode(std::env::consts::OS);
        let cases = [
            ("auto", Some(default_mode)),
            ("agentharborfs", Some(default_mode)),
            ("agentharborfs-fuse", Some(AgentHarborFsMode::Fuse)),
            (
                "agentharborfs-interpose",
                Some(AgentHarborFsMode::Interpose),
            ),
            ("agentharborfs-fskit", Some(AgentHarborFsMode::FSKit)),
            ("AgentHarborFS-Fuse", Some(AgentHarborFsMode::Fuse)), // case-insensitive
        ];
        for (raw, expected_mode) in cases {
            let parsed = super::parse_agentharborfs_request(raw);
            match expected_mode {
                Some(mode) => {
                    let (kind, got_mode) =
                        parsed.unwrap_or_else(|| panic!("expected Some for raw='{raw}'"));
                    assert_eq!(kind, SnapshotProviderKind::AgentHarborFs);
                    assert_eq!(got_mode, mode, "wrong mode for raw='{raw}'");
                }
                None => assert!(parsed.is_none(), "expected None for raw='{raw}'"),
            }
        }
        for raw in ["", "git", "disable", "zfs", "wat"] {
            assert!(
                super::parse_agentharborfs_request(raw).is_none(),
                "raw='{raw}' should not be an AgentHarborFS request"
            );
        }
    }

    /// The bare `auto` / `agentharborfs` in-VM default is OS-gated: a macOS
    /// guest defers to `AgentHarborFsMode::Auto` (so `effective_mode()` can pick
    /// FSKit, matching the host), while Linux/Windows guests take the interpose
    /// socket their VM/devcontainer bases expose at boot.
    ///
    /// Regression guard for the issue "the in-VM fs-snapshots parser hard-codes
    /// agentharborfs to interpose on a macOS guest" (2026-11-17): the mapping
    /// must not be the unconditional `Interpose` it used to be.
    #[test]
    #[serial_test::parallel(env)]
    fn sc31_in_vm_default_agentharborfs_mode_is_os_gated() {
        assert_eq!(
            super::in_vm_default_agentharborfs_mode("macos"),
            AgentHarborFsMode::Auto,
            "a macOS guest must defer to Auto/effective_mode so FSKit can win"
        );
        assert_eq!(
            super::in_vm_default_agentharborfs_mode("linux"),
            AgentHarborFsMode::Interpose,
            "a Linux guest uses the baked-in interpose socket"
        );
        assert_eq!(
            super::in_vm_default_agentharborfs_mode("windows"),
            AgentHarborFsMode::Interpose,
            "a Windows guest uses the baked-in interpose socket"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn sc31_prepend_launch_path_value_deduplicates_preload_entries() {
        let shim = Path::new("/usr/local/lib/libagentharborfs_interpose.so");
        let merged = super::prepend_launch_path_value(
            "LD_PRELOAD",
            shim,
            Some("/usr/local/lib/libtrace.so"),
        );
        assert_eq!(
            merged,
            "/usr/local/lib/libagentharborfs_interpose.so:/usr/local/lib/libtrace.so"
        );
        let deduped = super::prepend_launch_path_value("LD_PRELOAD", shim, Some(&merged));
        assert_eq!(deduped, merged);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sc31_upsert_launch_env_overwrites_existing_value() {
        let mut env = vec![
            ("AGENTHARBORFS_BRANCH_ID".to_string(), "old".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ];
        super::upsert_launch_env(&mut env, "AGENTHARBORFS_BRANCH_ID", "new".to_string());
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "AGENTHARBORFS_BRANCH_ID")
                .map(|(_, value)| value.as_str()),
            Some("new")
        );
        assert_eq!(env.len(), 2);
    }

    /// issues/2026-11-02-a-placed-agent-inherits-the-executor-daemons-ah-session-id.org:
    /// the placed agent's `AH_SESSION_ID` is its own session (set explicitly,
    /// so it wins over the withholding), the per-session variables a local
    /// launch scrubs are withheld from what it inherits, the daemon locators
    /// are not, and a request that names no session binds none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_placed_agent_is_bound_to_its_own_session_not_an_inherited_one() {
        let get = |env: &[(String, String)], key: &str| {
            env.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect::<Vec<_>>()
        };
        let mut env = vec![(
            "AH_SESSION_ID".to_string(),
            "someone-elses-session".to_string(),
        )];
        let withheld = super::bind_placed_session_identity_env(&mut env, Some("placed-session-1"));
        assert_eq!(get(&env, "AH_SESSION_ID"), ["placed-session-1"]);
        // The per-session variables, and the daemon locators a local launch
        // scrubs as well.
        for key in [
            "AH_SESSION_ID",
            crate::session_fork::ENV_SESSION_FORK_SOCKET,
            crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
            "AH_TASK_MANAGER_SOCKET",
            "AH_HOME",
            "AH_DAEMON_DB_PATH",
        ] {
            assert!(
                withheld.iter().any(|k| k == key),
                "{key} must be withheld: {withheld:?}"
            );
        }

        // A request that names no session (the VM fallback id names none).
        let mut env = Vec::new();
        let withheld = super::bind_placed_session_identity_env(&mut env, None);
        assert!(get(&env, "AH_SESSION_ID").is_empty());
        assert!(withheld.iter().any(|k| k == "AH_SESSION_ID"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_git_identity_env_sets_defaults_without_overriding_launch_env() {
        let mut env = vec![(
            "GIT_AUTHOR_NAME".to_string(),
            "Project Specific Agent".to_string(),
        )];
        super::ensure_agent_git_identity_env(&mut env);

        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "GIT_AUTHOR_NAME")
                .map(|(_, value)| value.as_str()),
            Some("Project Specific Agent")
        );
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "GIT_AUTHOR_EMAIL")
                .map(|(_, value)| value.as_str()),
            Some("agent@agent-harbor.local")
        );
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "GIT_COMMITTER_NAME")
                .map(|(_, value)| value.as_str()),
            Some("Agent Harbor Agent")
        );
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "GIT_COMMITTER_EMAIL")
                .map(|(_, value)| value.as_str()),
            Some("agent@agent-harbor.local")
        );
    }

    /// SC31 + SC21-D3: when an AgentHarborFS session is registered under a
    /// `branch_id`, `resolve_branch_cwd` returns the branch's overlay
    /// `exec_path` (so `git_diff` / `read_branch_file` etc. read the
    /// CoW upper layer) instead of falling back to `default_cwd`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc31_resolve_branch_cwd_prefers_agentharborfs_session_exec_path() {
        use ah_fs_snapshots_traits::{PreparedWorkspace, SnapshotProviderKind, WorkingCopyMode};

        let services = InVmLocalServices::default()
            .with_default_cwd(PathBuf::from("/tmp/this-is-the-fallback"));
        let overlay_path = PathBuf::from("/tmp/agentharborfs-branch-7777/overlay");
        // Insert a fake AgentHarborFS session via the public Arc-RwLock map.
        let session = InVmAgentHarborFsSession {
            provider: Arc::new(AgentHarborFsProvider::new()),
            workspace: PreparedWorkspace {
                exec_path: overlay_path.clone(),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "test-token".to_string(),
            },
        };
        services
            .agentharborfs_sessions
            .write()
            .await
            .insert("vm-session-test31".to_string(), session);
        let resolved = services
            .resolve_branch_cwd("vm-session-test31")
            .await
            .expect("resolve_branch_cwd should hit the AgentHarborFS session");
        assert_eq!(
            resolved, overlay_path,
            "SC31 must prefer the AgentHarborFS branch's exec_path over default_cwd"
        );
        // Branch id that doesn't match a session falls back to default_cwd.
        let fallback = services
            .resolve_branch_cwd("unrelated-branch")
            .await
            .expect("fallback to default_cwd");
        assert_eq!(fallback, PathBuf::from("/tmp/this-is-the-fallback"));
    }

    /// SC31 + SC9: successful and failed `execute_agent` exits must reap
    /// both pieces of per-session state. Keeping `session_workdirs` after the
    /// AgentHarborFS handle is dropped leaves stale file/diff state in a long-lived
    /// in-VM daemon.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc31_release_session_workspace_state_removes_agentharborfs_and_workdir() {
        let services = InVmLocalServices::default();
        let session_id = "vm-session-cleanup-state";
        let overlay_path = PathBuf::from("/tmp/agentharborfs-branch-cleanup/overlay");
        let session = InVmAgentHarborFsSession {
            provider: Arc::new(AgentHarborFsProvider::new()),
            workspace: PreparedWorkspace {
                exec_path: overlay_path.clone(),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "cleanup-token".to_string(),
            },
        };
        services
            .agentharborfs_sessions
            .write()
            .await
            .insert(session_id.to_string(), session);
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), overlay_path);

        services.release_session_workspace_state(session_id, "unit test").await;

        assert!(
            services.agentharborfs_sessions.read().await.get(session_id).is_none(),
            "AgentHarborFS branch handle must be removed"
        );
        assert!(
            services.session_workdirs.read().await.get(session_id).is_none(),
            "session workdir registration must be removed with the branch handle"
        );

        services
            .release_session_workspace_state(session_id, "unit test idempotency")
            .await;
    }

    /// SC31: drive a `FileWrite` event through the cmdtrace server
    /// with a `SnapshotTrigger` attached and assert the trigger was
    /// invoked exactly once (in addition to the existing sidecar AHR
    /// append). Mirrors `sc21_cmdtrace_server_writes_file_write_to_sidecar_ahr`
    /// but adds the trigger plumbing.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sc31_cmdtrace_file_write_invokes_snapshot_trigger() {
        use ah_command_trace_proto::{FileWrite, Request, encode_ssz};
        use std::sync::atomic::{AtomicU32, Ordering};
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        // Counting trigger that records every on_file_written invocation.
        struct CountingTrigger {
            count: Arc<AtomicU32>,
            last_path: Arc<std::sync::Mutex<Option<PathBuf>>>,
            last_bytes: Arc<std::sync::atomic::AtomicU64>,
        }
        impl SnapshotTrigger for CountingTrigger {
            fn on_file_written(&self, path: &Path, bytes_written: u64) {
                self.count.fetch_add(1, Ordering::Relaxed);
                *self.last_path.lock().unwrap() = Some(path.to_path_buf());
                self.last_bytes.store(bytes_written, Ordering::Relaxed);
            }
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let socket = tmp.path().join("cmdtrace.sock");
        let ahr = tmp.path().join("cmdtrace.ahr");
        let count = Arc::new(AtomicU32::new(0));
        let last_path = Arc::new(std::sync::Mutex::new(None));
        let last_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let trigger = Arc::new(CountingTrigger {
            count: count.clone(),
            last_path: last_path.clone(),
            last_bytes: last_bytes.clone(),
        });
        let guard =
            super::spawn_cmdtrace_server_with_trigger(socket.clone(), ahr.clone(), Some(trigger))
                .expect("spawn server");
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;

        let mut stream = UnixStream::connect(&socket).await.expect("connect");
        let req = Request::FileWrite(FileWrite {
            command_id: 7,
            path: b"/Users/agent/agent-harbor/sc31-write.txt".to_vec(),
            bytes_written: 42,
            is_create: true,
            timestamp_ns: 1_700_000_000_000_000_000,
        });
        let body = encode_ssz(&req);
        let len = (body.len() as u32).to_le_bytes();
        stream.write_all(&len).await.unwrap();
        stream.write_all(&body).await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        drop(stream);

        guard.shutdown().await;

        assert_eq!(
            count.load(Ordering::Relaxed),
            1,
            "SC31: SnapshotTrigger must fire once per FileWrite shim event"
        );
        assert_eq!(
            last_path.lock().unwrap().as_ref().map(|p| p.display().to_string()),
            Some("/Users/agent/agent-harbor/sc31-write.txt".to_string())
        );
        assert_eq!(last_bytes.load(Ordering::Relaxed), 42);
        // Verify the trigger does NOT eat the sidecar AHR path.
        assert!(ahr.exists(), "sidecar AHR must still be written");
    }

    /// An agent in a guest starts on an interpose branch only with the library
    /// that binds it; the other kinds of branch need none.
    #[test]
    fn a_guest_agent_on_an_interpose_branch_needs_the_library() {
        let interpose = "agentharborfs:interpose:agentharborfs-session:abc";
        let library = Some(Path::new("/lib/shim.so"));
        let workspace = Path::new("/work/project");
        let judge = |token, library, os| {
            super::refuse_unbound_guest_agent(token, library, false, workspace, os)
        };
        for os in ["linux", "macos"] {
            let error = judge(interpose, None, os).expect_err(os).to_string();
            assert!(error.contains("library was not found"), "{error}");
            assert!(judge(interpose, library, os).is_ok(), "{os}");
            assert!(judge("agentharborfs:fuse:b:/mnt", None, os).is_ok(), "{os}");
        }
        assert!(judge(interpose, None, "windows").is_ok());
    }

    #[test]
    fn a_guest_agent_started_through_sudo_is_refused_an_interpose_branch() {
        let library = Some(Path::new("/lib/shim.so"));
        let judge = |token| {
            super::refuse_unbound_guest_agent(token, library, true, Path::new("/work"), "linux")
        };
        let error = judge("agentharborfs:interpose:agentharborfs-session:abc")
            .expect_err("sudo drops the library")
            .to_string();
        assert!(error.contains("starts agents through sudo"), "{error}");
        assert!(judge("agentharborfs:fuse:b:/mnt").is_ok());
    }

    /// `prepare_agentharborfs_session` must NOT panic on a dev box without
    /// an AgentHarborFS daemon — it returns `Ok(None)` so the caller falls
    /// back. We can't drive a successful prep here because the daemon
    /// isn't running, but the no-daemon contract is what `execute_agent`
    /// relies on.
    #[test]
    #[serial_test::serial(env)]
    fn sc31_prepare_agentharborfs_session_falls_back_when_daemon_absent() {
        let _env = crate::test_env::EnvSnapshot::take();
        // The provider takes the AgentHarborFS spawn lock beside the per-user
        // mount point (`%LOCALAPPDATA%\AgentHarbor`): this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let tmp = tempfile::tempdir().expect("tempdir");
        // Force a clean env: nothing in env should make the provider
        // accidentally see a daemon. On a host where the developer
        // happens to be running an AgentHarborFS daemon, this test will
        // succeed in materialising a workspace (Ok(Some(_))) — that's
        // also acceptable, the assertion just rejects panics/errors.
        let result = super::prepare_agentharborfs_session(tmp.path(), AgentHarborFsMode::Fuse);
        match result {
            Ok(None) => {}    // expected on a dev box
            Ok(Some(_)) => {} // also fine when a daemon happens to be running
            Err(e) => panic!("prepare_agentharborfs_session must not surface an Err here: {e}"),
        }
    }
}
