// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RestTaskManager Harness Implementation (M3/M7)
//!
//! This module implements the TestHarness trait for RestTaskManager, enabling
//! unified scenario testing through the REST API + SSE event streaming infrastructure.
//!
//! # Architecture
//!
//! The RestTaskHarness uses:
//! - **REST Server**: Spawned locally with ACP support enabled
//! - **RestTaskManager**: Generic task manager wrapping REST client
//! - **Mock Agent or Real Agent**: Configurable via SpawnMode
//! - **SSE Streaming**: Event stream via `GET /api/v1/sessions/{id}/events`
//! - **Event Collection**: Subscribes to task_events_receiver() for TestEvent conversion
//!
//! # Spawn Modes (M7)
//!
//! The harness supports two spawn modes:
//!
//! - **SimulationMode**: Uses mock-agent with pre-scripted scenario files for
//!   deterministic, fast tests. This is the default mode for backwards compatibility.
//!
//! - **RealAgentMode**: Spawns real ACP agent processes (e.g., `opencode-local acp`
//!   or `mock-agent` without scenarios) for full integration testing. This mode
//!   requires longer timeouts as agent execution time is variable.
//!
//! # Key Differences from LocalTaskHarness
//!
//! Unlike LocalTaskHarness which uses Unix domain sockets:
//! - Events come via HTTP SSE (Server-Sent Events)
//! - REST server manages agent lifecycle internally
//! - Agent is specified via CreateTaskRequest.agents[].acp_stdio_launch_command
//! - Network-based communication (localhost HTTP)
//! - Events are SessionEvent → SessionEvent → TestEvent
//!
//! # Event Flow
//!
//! ```text
//! Agent (mock or real) → REST Server → SessionStore → SSE Stream → RestTaskManager
//!                                                                   → TestEvent conversion
//! ```

use crate::config_gen;
use crate::test_harness::{TestEvent, TestHarness, TestState};
use agent_client_protocol::StopReason;
use ah_config_types::sandbox::{SandboxConfig, stable_test_sandbox_config};
use ah_core::rest_task_manager::GenericRestTaskManager;
use ah_core::task_manager::TaskManager;
use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    CreateTaskRequest, LlmProviderConfig, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, WorkspaceConfig,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{
    Server,
    config::{DeploymentMode, ServerConfig},
    dependencies::DefaultServerDependencies,
    state::AppState,
};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use url::Url;

/// A change a test makes to the server's configuration before the server is
/// built ([`RestTaskHarnessBuilder::server_config`]).
pub type ServerConfigHook = Arc<dyn Fn(&mut ServerConfig) + Send + Sync>;

/// The largest file [`RestTaskHarnessBuilder::preserve_ah_home`] copies.
const PRESERVED_FILE_LIMIT: u64 = 8 * 1024 * 1024;

/// Agent spawn mode for RestTaskHarness.
///
/// This enum controls how the harness spawns agents for testing:
///
/// - `Simulation`: Uses pre-scripted scenario files for deterministic testing
/// - `RealAgent`: Spawns actual agent processes for integration testing
///
/// # Example
///
/// ```rust,ignore
/// // Fast, deterministic testing with scenarios
/// let harness = RestTaskHarnessBuilder::new(scenario_path)
///     .spawn_mode(SpawnMode::Simulation)
///     .build()
///     .await?;
///
/// // Full integration testing with real agents
/// let harness = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
///     .timeout(Duration::from_secs(120))
///     .build()
///     .await?;
/// ```
#[derive(Debug, Clone)]
pub enum SpawnMode {
    /// Simulation mode using pre-scripted scenario files.
    ///
    /// Uses `mock-agent --scenario <path>` to replay deterministic sequences.
    /// This is the default mode and is suitable for fast, reproducible tests.
    Simulation {
        /// Path to the scenario file for mock-agent
        scenario_path: PathBuf,
    },

    /// Real agent mode for full integration testing.
    ///
    /// Spawns actual ACP-compatible agents that perform real work.
    /// Requires longer timeouts as agent execution time is variable.
    RealAgent {
        /// Command to launch the agent (e.g., "opencode-local acp" or "mock-agent")
        agent_command: String,

        /// Timeout for agent execution. Should be longer than simulation mode
        /// to account for LLM response times.
        timeout: Duration,
    },
}

impl Default for SpawnMode {
    fn default() -> Self {
        // Default to a placeholder simulation mode - actual scenario path must be set
        SpawnMode::Simulation {
            scenario_path: PathBuf::new(),
        }
    }
}

impl SpawnMode {
    /// Create a simulation mode with the given scenario file.
    pub fn simulation(scenario_path: PathBuf) -> Self {
        SpawnMode::Simulation { scenario_path }
    }

    /// Create a real agent mode with the given command and timeout.
    ///
    /// # Arguments
    ///
    /// * `agent_command` - The command to launch the agent (e.g., "opencode-local acp")
    /// * `timeout` - Timeout for agent execution (recommended: 60-300 seconds)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mode = SpawnMode::real_agent("opencode-local acp", Duration::from_secs(120));
    /// ```
    pub fn real_agent(agent_command: impl Into<String>, timeout: Duration) -> Self {
        SpawnMode::RealAgent {
            agent_command: agent_command.into(),
            timeout,
        }
    }

    /// Create a real agent mode using mock-agent (for fast real-mode testing).
    ///
    /// This uses mock-agent without a scenario file, which means it will
    /// actually execute tools but with a simple echo-back response pattern.
    pub fn mock_agent_real(timeout: Duration) -> Self {
        SpawnMode::RealAgent {
            agent_command: "mock-agent".to_string(),
            timeout,
        }
    }

    /// Returns true if this is simulation mode.
    pub fn is_simulation(&self) -> bool {
        matches!(self, SpawnMode::Simulation { .. })
    }

    /// Returns true if this is real agent mode.
    pub fn is_real_agent(&self) -> bool {
        matches!(self, SpawnMode::RealAgent { .. })
    }

    /// Get the timeout for this mode.
    pub fn timeout(&self) -> Duration {
        match self {
            SpawnMode::Simulation { .. } => Duration::from_secs(30),
            SpawnMode::RealAgent { timeout, .. } => *timeout,
        }
    }
}

fn model_for_acp_launch_command(command: &AcpLaunchCommand) -> String {
    if config_gen::is_opencode_launch_command(command) {
        return config_gen::OPENCODE_TEST_MODEL_ID.to_string();
    }

    let binary_name = command.binary.file_name().and_then(|name| name.to_str()).unwrap_or("");
    if matches!(binary_name, "grok" | "grok.exe")
        && command.args.first().is_some_and(|arg| arg == "agent")
        && command.args.iter().any(|arg| arg == "stdio")
    {
        return config_gen::GROK_TEST_MODEL_ID.to_string();
    }

    "test-model".to_string()
}

/// A registered multi-participant identity: the `sub`/`x-ah-user-id` bound to a
/// scenario participant, the JWT `roles` claim, and a display name.
///
/// Used by [`RestTaskHarness::participant_client`] to mint a per-participant
/// HS256 JWT so the REAL server-side `DefaultGranteeResolver` derives each
/// participant's authority from the merged org configuration — nothing about
/// the participant is mocked.
#[derive(Clone, Debug)]
pub struct ParticipantIdentity {
    /// The JWT `sub` claim, matched against a person's `ah_user_ids` in org.toml.
    pub ah_user_id: String,
    /// The JWT `roles` claim (only consulted by the resolver when NO org.toml is
    /// present; with org.toml the person→role→grants mapping decides authority).
    pub roles: Vec<String>,
    /// The participant's display name (attribution / roster).
    pub display_name: String,
}

/// Mint an HS256 JWT the REAL tenant middleware will validate, carrying the
/// participant's `sub`, `org_id`, and `roles` claims. Mirrors the server's
/// `create_test_token` HS256 encode (`ah-rest-server/src/auth.rs`).
fn mint_participant_jwt(secret: &str, sub: &str, roles: &[String], org_id: &str) -> Result<String> {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock before unix epoch")?
        .as_secs();
    let claims = serde_json::json!({
        "sub": sub,
        "exp": now + 3600,
        "org_id": org_id,
        "project_id": serde_json::Value::Null,
        "roles": roles,
    });
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .context("encode participant JWT")
}

/// RestTaskManager harness implementation.
///
/// This harness tests scenario execution through the REST API infrastructure,
/// which normally would be used for remote task execution. For testing purposes,
/// we spawn a local REST server and connect to it via RestClient.
///
/// # Spawn Modes (M7)
///
/// The harness supports two spawn modes:
///
/// - **SimulationMode**: Uses mock-agent with pre-scripted scenario files.
///   This is the default mode for fast, deterministic testing.
///
/// - **RealAgentMode**: Spawns real ACP agent processes (e.g., `opencode-local acp`)
///   for full integration testing with longer timeouts.
pub struct RestTaskHarness {
    // Note: Manual Debug implementation below avoids exposing internal server/client details
    /// Loaded scenario (optional - only present in SimulationMode)
    /// Note: Currently unused but reserved for future scenario-based validation
    #[allow(dead_code)]
    scenario: Option<Scenario>,

    /// Spawn mode controlling how agents are launched
    spawn_mode: SpawnMode,

    /// Production agent software selected in the REST task request.
    ///
    /// ACP-backed harnesses retain [`AgentSoftware::Acp`] and carry their
    /// executable in `acp_stdio_launch_command`. Native-only agents instead
    /// select their concrete software and leave that command unset.
    agent_software: AgentSoftware,

    /// Working directory for the test (may be original source or isolated path)
    working_dir: PathBuf,

    /// Original source repository path (for git_worktree mode, tracks the source).
    /// This is where the test verifies that writes do NOT appear.
    source_path: Option<PathBuf>,

    /// Git worktree path (when using git_worktree isolation).
    /// This is where the agent actually writes files.
    worktree_path: Option<PathBuf>,

    /// Timeout for operations (from spawn_mode or explicit override)
    timeout: Duration,

    /// The prompt to send to the agent
    prompt: String,

    /// Working copy mode for filesystem isolation.
    ///
    /// Controls how the workspace is prepared for the agent:
    /// - `"in_place"`: Execute directly in the specified workspace_path (no isolation)
    /// - `"git_worktree"`: Create a git worktree for isolation
    /// - `"overlay"`: Use OverlayFS or AgentHarborFS for copy-on-write isolation
    /// - `"snapshot"`: Use filesystem snapshots (ZFS/Btrfs) for isolation
    working_copy_mode: Option<String>,

    /// Ordered filesystem snapshot providers sent through the REST workspace
    /// contract when the scenario needs an explicit native backend.
    snapshot_preference: Vec<String>,

    /// Execution-scoped environment inherited by workspace provisioning and
    /// the launched agent process.
    agent_env_overrides: Vec<(String, String)>,

    /// Sandbox configuration for security isolation.
    ///
    /// Controls the security sandbox environment in which the agent executes,
    /// including network access, filesystem isolation, container/VM support,
    /// resource limits, and path restrictions.
    sandbox_config: Option<SandboxConfig>,

    /// Git commit hash for workspace provisioning.
    ///
    /// Required by TaskExecutor for workspace provisioning. Should be the HEAD
    /// commit of the repository passed as workspace_path.
    commit_hash: Option<String>,

    /// Directory for component debug logs.
    ///
    /// When set, mock-agent logs are written to `{log_dir}/mock-agent.log`.
    log_dir: Option<PathBuf>,

    /// LLM provider configuration for agent execution.
    ///
    /// When set, the server configures the agent with the appropriate environment
    /// variables for the specified LLM provider (base URL, API key, etc.).
    llm_provider: Option<LlmProviderConfig>,

    /// See [`RestTaskHarnessBuilder::database_url`].
    database_url: Option<String>,

    /// See [`RestTaskHarnessBuilder::prepared_postgres`].
    org_context_signer: Option<ah_platform_api::security::OrgContextSigner>,

    /// Server address (host:port)
    server_addr: Option<SocketAddr>,

    /// Abort handles for background tasks (server, executor) to allow clean shutdown
    abort_handles: Vec<tokio::task::AbortHandle>,

    /// REST client pointing to server
    rest_client: Option<RestClient>,

    /// RestTaskManager instance (created when needed)
    task_manager: Option<GenericRestTaskManager<RestClient>>,

    /// Session ID from launched task
    session_id: Option<String>,

    /// Task ID from launched task
    task_id: Option<String>,

    /// Accumulated events from all prompts
    all_events: Vec<TestEvent>,

    /// Last stop reason observed
    last_stop_reason: Option<StopReason>,

    /// Per-harness Agent Harbor state root used by child agent processes.
    ///
    /// REST E2E cells run in parallel under nextest. If spawned `ah agent
    /// record` wrappers inherit the developer/worktree default state root they
    /// contend on recordings and daemon state from unrelated tests. Keeping the
    /// tempdir alive here ensures `AH_HOME` and `_AH_TEST_HOME` overrides passed
    /// through `ServerConfig.execution.agent_env_overrides` remain valid for the
    /// whole harness lifetime.
    _isolated_agent_harbor: Option<IsolatedAgentHarborEnv>,

    /// HS256 secret for JWT validation. When `Some`, the harness boots the
    /// server in `MultiTenant` deployment mode and every REST client (internal +
    /// per-participant) authenticates with a signed bearer token. `None` keeps
    /// the single-user (auth-off) path used by the pre-existing harness tests.
    jwt_secret: Option<String>,

    /// The REAL (non-default) tenant UUID the session runs in when multi-participant
    /// mode is enabled. Threaded into every participant JWT's `org_id` claim
    /// and the `x-tenant-id` header.
    org_id: Option<String>,

    /// The registered participant used for the harness's internal client
    /// (task creation, `get_session`, `stop_session`, SSE). Owner by convention.
    owner_participant_id: Option<String>,

    /// Registered participant identities (scenario id → identity), used to mint
    /// per-participant JWTs.
    participants: HashMap<String, ParticipantIdentity>,

    /// Retained `AppState` (multi-participant mode only) so the runner can read
    /// the REAL audit records written by the handlers via `AuditEventStore`.
    app_state: Option<AppState>,

    /// Explicit test-only structured-delivery backend. Production-path tests
    /// leave this unset and use the executor's real subscriber registry.
    task_controller_override: Option<Arc<dyn ah_rest_server::dependencies::TaskController>>,

    /// The model the session runs, instead of the default (`test-model`, or
    /// the LLM provider's model). The cache-warmth estimate identifies a
    /// surface by the model, so a test of it names a real one.
    model_override: Option<String>,

    /// The server's injectable cache-warmth clock
    /// (`ah_rest_server::cache_warmth`), installed before the server starts.
    warmth_clock: Option<Arc<dyn ah_rest_server::cache_warmth::WarmthClock>>,
    /// See [`RestTaskHarnessBuilder::server_config`].
    server_config_hook: Option<ServerConfigHook>,
    /// See [`RestTaskHarnessBuilder::preserve_ah_home`].
    preserve_ah_home: bool,

    /// The session's provisioned workspace mount path, captured from
    /// `get_session` after task creation (the resolver's org.toml root).
    mount_path: Option<PathBuf>,
}

struct IsolatedAgentHarborEnv {
    _root: TempDir,
    /// AntiGravity rejects any workspace URI with dot-prefixed components.
    /// Keep its provider cache in a real visible temp path, outside nextest's
    /// intentionally hidden per-run TMPDIR, and retain ownership for cleanup.
    antigravity_workspace_cache: TempDir,
    fake_home: PathBuf,
    ah_home: PathBuf,
    daemon_pid_file: PathBuf,
    daemon_control_sock: PathBuf,
    daemon_db_path: PathBuf,
    socket_dir: PathBuf,
}

impl IsolatedAgentHarborEnv {
    fn new() -> Result<Self> {
        let root = tempfile::Builder::new()
            .prefix("ah-rest-task-harness-")
            .tempdir()
            .context("create isolated Agent Harbor state root")?;
        #[cfg(unix)]
        let visible_temp_parent = PathBuf::from("/tmp");
        #[cfg(windows)]
        let visible_temp_parent = std::env::temp_dir();
        let antigravity_workspace_cache = tempfile::Builder::new()
            .prefix("ah-antigravity-workspaces-")
            .tempdir_in(&visible_temp_parent)
            .with_context(|| {
                format!(
                    "create visible AntiGravity workspace cache under {}",
                    visible_temp_parent.display()
                )
            })?;
        let fake_home = root.path().join(".test-home");
        let ah_home = root.path().join(".test-ah-state");
        let daemon_pid_file = ah_home.join("server.pid");
        let daemon_control_sock = root.path().join("agentharbor").join("daemon.sock");
        let daemon_db_path = ah_home.join("daemon.sqlite");
        let socket_dir = root.path().join("sockets");
        std::fs::create_dir_all(&fake_home).context("create isolated test home")?;
        std::fs::create_dir_all(&ah_home).context("create isolated AH_HOME")?;
        std::fs::create_dir_all(&socket_dir).context("create isolated AH_SOCKET_DIR")?;
        if let Some(parent) = daemon_control_sock.parent() {
            std::fs::create_dir_all(parent).context("create isolated daemon socket directory")?;
        }
        Ok(Self {
            _root: root,
            antigravity_workspace_cache,
            fake_home,
            ah_home,
            daemon_pid_file,
            daemon_control_sock,
            daemon_db_path,
            socket_dir,
        })
    }

    fn env_overrides(&self) -> Vec<(String, String)> {
        vec![
            (
                "_AH_TEST_HOME".to_string(),
                self.fake_home.to_string_lossy().into_owned(),
            ),
            (
                "AH_HOME".to_string(),
                self.ah_home.to_string_lossy().into_owned(),
            ),
            (
                "AH_DAEMON_PID_FILE".to_string(),
                self.daemon_pid_file.to_string_lossy().into_owned(),
            ),
            (
                "AH_DAEMON_CONTROL_SOCK".to_string(),
                self.daemon_control_sock.to_string_lossy().into_owned(),
            ),
            (
                "AH_DAEMON_DB_PATH".to_string(),
                self.daemon_db_path.to_string_lossy().into_owned(),
            ),
            (
                "AH_SOCKET_DIR".to_string(),
                self.socket_dir.to_string_lossy().into_owned(),
            ),
            (
                "AH_ANTIGRAVITY_WORKSPACE_CACHE_HOME".to_string(),
                self.antigravity_workspace_cache.path().to_string_lossy().into_owned(),
            ),
        ]
    }

    fn recordings_dir(&self) -> PathBuf {
        self.ah_home.join("recordings")
    }

    fn antigravity_log_path(&self, session_id: Option<&str>) -> PathBuf {
        let session_id = session_id
            .and_then(|value| uuid::Uuid::parse_str(value.trim()).ok())
            .filter(|id| id.get_version() == Some(uuid::Version::Random));
        let file_name = session_id
            .map(|id| format!("agy-{id}.log"))
            .unwrap_or_else(|| "agy.log".to_owned());
        self.ah_home.join("agents/agy/.gemini/antigravity-cli").join(file_name)
    }

    fn antigravity_state_dir(&self) -> PathBuf {
        self.ah_home.join("agents/agy/.gemini/antigravity-cli")
    }

    fn antigravity_gemini_dir(&self) -> PathBuf {
        self.ah_home.join("agents/agy/.gemini")
    }
}

impl Drop for IsolatedAgentHarborEnv {
    fn drop(&mut self) {
        // `ah`'s auto-daemonization path will spawn a background `ah daemon
        // serve --daemon-child` under the harness's tempdir-scoped AH_HOME
        // (writing its PID to the explicitly isolated PID file). The test
        // runner exports AH_DAEMON_PID_FILE, AH_DAEMON_CONTROL_SOCK, and
        // AH_SOCKET_DIR; those variables take precedence over AH_HOME and must
        // all be shadowed per harness. Otherwise sequential matrix cells leak
        // daemons that retain the test output pipe and prevent nextest from
        // observing process completion.
        let Ok(raw) = std::fs::read_to_string(&self.daemon_pid_file) else {
            return;
        };
        let Some(pid_str) = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
            .map(|p| p.to_string())
        else {
            return;
        };
        let _ = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(&pid_str)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let _ = std::process::Command::new("kill")
            .arg("-KILL")
            .arg(&pid_str)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

impl std::fmt::Debug for RestTaskHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestTaskHarness")
            .field("spawn_mode", &self.spawn_mode)
            .field("working_dir", &self.working_dir)
            .field("source_path", &self.source_path)
            .field("worktree_path", &self.worktree_path)
            .field("timeout", &self.timeout)
            .field("prompt", &self.prompt)
            .field("working_copy_mode", &self.working_copy_mode)
            .field("snapshot_preference", &self.snapshot_preference)
            .field("sandbox_config", &self.sandbox_config)
            .field("session_id", &self.session_id)
            .field("server_addr", &self.server_addr)
            .field("all_events_count", &self.all_events.len())
            .finish_non_exhaustive()
    }
}

impl RestTaskHarness {
    async fn persist_rest_event_history(&self) -> Result<Option<PathBuf>> {
        let (Some(rest_client), Some(log_dir), Some(session_id)) = (
            self.rest_client.as_ref(),
            self.log_dir.as_ref(),
            self.session_id.as_deref(),
        ) else {
            return Ok(None);
        };

        let history = rest_client
            .get_session_events_history(session_id, Some(200))
            .await
            .with_context(|| format!("load REST event history for session {session_id}"))?;
        std::fs::create_dir_all(log_dir)
            .with_context(|| format!("create REST harness log directory {}", log_dir.display()))?;
        let destination = log_dir.join(format!("rest-event-history-{session_id}.json"));
        let payload = serde_json::to_vec_pretty(&history)
            .context("serialize REST event history diagnostic")?;
        std::fs::write(&destination, payload)
            .with_context(|| format!("preserve REST event history as {}", destination.display()))?;
        Ok(Some(destination))
    }

    fn persist_session_recording(&self) -> Result<Option<PathBuf>> {
        let (Some(isolated_env), Some(log_dir), Some(session_id)) = (
            self._isolated_agent_harbor.as_ref(),
            self.log_dir.as_ref(),
            self.session_id.as_deref(),
        ) else {
            return Ok(None);
        };

        let expected_name = format!("{session_id}.ahr");
        let mut pending = vec![isolated_env.recordings_dir()];
        while let Some(directory) = pending.pop() {
            let entries = match std::fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("read isolated recordings directory {}", directory.display())
                    });
                }
            };
            for entry in entries {
                let entry = entry.with_context(|| {
                    format!(
                        "read entry from recordings directory {}",
                        directory.display()
                    )
                })?;
                let file_type = entry.file_type().with_context(|| {
                    format!("read recording entry type for {}", entry.path().display())
                })?;
                if file_type.is_dir() {
                    pending.push(entry.path());
                    continue;
                }
                if entry.file_name() == std::ffi::OsStr::new(&expected_name) {
                    std::fs::create_dir_all(log_dir).with_context(|| {
                        format!("create REST harness log directory {}", log_dir.display())
                    })?;
                    let destination = log_dir.join(&expected_name);
                    std::fs::copy(entry.path(), &destination).with_context(|| {
                        format!(
                            "preserve session recording {} as {}",
                            entry.path().display(),
                            destination.display()
                        )
                    })?;
                    return Ok(Some(destination));
                }
            }
        }

        Ok(None)
    }

    /// Copy the isolated `AH_HOME` into `<log_dir>/ah-home`
    /// ([`RestTaskHarnessBuilder::preserve_ah_home`]): regular files only,
    /// each at most [`PRESERVED_FILE_LIMIT`] bytes, so a socket, a link or a
    /// large binary is never copied.
    fn persist_ah_home(&self) -> Result<Option<PathBuf>> {
        let (Some(isolated_env), Some(log_dir)) =
            (self._isolated_agent_harbor.as_ref(), self.log_dir.as_ref())
        else {
            return Ok(None);
        };
        let root = isolated_env.ah_home.clone();
        let destination_root = log_dir.join("ah-home");
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file()
                    && entry.metadata().is_ok_and(|meta| meta.len() <= PRESERVED_FILE_LIMIT)
                {
                    let relative = path.strip_prefix(&root).unwrap_or(&path);
                    let target = destination_root.join(relative);
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)
                            .with_context(|| format!("create {}", parent.display()))?;
                    }
                    // A file removed while copying is skipped, not fatal.
                    let _ = std::fs::copy(&path, &target);
                }
            }
        }
        Ok(Some(destination_root))
    }

    fn persist_antigravity_log(&self) -> Result<Option<PathBuf>> {
        let (Some(isolated_env), Some(log_dir)) =
            (self._isolated_agent_harbor.as_ref(), self.log_dir.as_ref())
        else {
            return Ok(None);
        };
        let source = isolated_env.antigravity_log_path(self.session_id.as_deref());
        if !source.is_file() {
            return Ok(None);
        }

        std::fs::create_dir_all(log_dir)
            .with_context(|| format!("create REST harness log directory {}", log_dir.display()))?;
        let destination = log_dir.join("antigravity.log");
        std::fs::copy(&source, &destination).with_context(|| {
            format!(
                "preserve AntiGravity diagnostic log {} as {}",
                source.display(),
                destination.display()
            )
        })?;
        Ok(Some(destination))
    }

    /// Preserve the bounded, text-based native records used by the recorder's
    /// AntiGravity ownership proof. The task-scoped home is deleted during
    /// harness teardown; without these files a failed watcher can only be
    /// diagnosed by rerunning the complete production cell.
    fn persist_antigravity_native_sessions(&self) -> Result<Vec<PathBuf>> {
        let (Some(isolated_env), Some(log_dir)) =
            (self._isolated_agent_harbor.as_ref(), self.log_dir.as_ref())
        else {
            return Ok(Vec::new());
        };
        let state_dir = isolated_env.antigravity_state_dir();
        let gemini_dir = isolated_env.antigravity_gemini_dir();
        let destination_root = log_dir.join("antigravity-native");
        let mut preserved = Vec::new();

        let history = state_dir.join("history.jsonl");
        if history.symlink_metadata().is_ok_and(|metadata| metadata.file_type().is_file()) {
            std::fs::create_dir_all(&destination_root).with_context(|| {
                format!(
                    "create AntiGravity native log directory {}",
                    destination_root.display()
                )
            })?;
            let destination = destination_root.join("history.jsonl");
            std::fs::copy(&history, &destination).with_context(|| {
                format!(
                    "preserve AntiGravity history {} as {}",
                    history.display(),
                    destination.display()
                )
            })?;
            preserved.push(destination);
        }

        let conversation_metadata = state_dir.join("cache/conversation_metadata.json");
        if conversation_metadata
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_file())
        {
            std::fs::create_dir_all(&destination_root).with_context(|| {
                format!(
                    "create AntiGravity native log directory {}",
                    destination_root.display()
                )
            })?;
            let destination = destination_root.join("conversation_metadata.json");
            std::fs::copy(&conversation_metadata, &destination).with_context(|| {
                format!(
                    "preserve AntiGravity conversation metadata {} as {}",
                    conversation_metadata.display(),
                    destination.display()
                )
            })?;
            preserved.push(destination);
        }

        let brain_dir = state_dir.join("brain");
        let conversations = match std::fs::read_dir(&brain_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(preserved),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("read AntiGravity brain dir {}", brain_dir.display())
                });
            }
        };
        for conversation in conversations {
            let conversation = conversation.with_context(|| {
                format!(
                    "read AntiGravity conversation entry in {}",
                    brain_dir.display()
                )
            })?;
            if !conversation
                .file_type()
                .with_context(|| {
                    format!(
                        "read AntiGravity entry type for {}",
                        conversation.path().display()
                    )
                })?
                .is_dir()
            {
                continue;
            }
            let Some(conversation_id) = conversation.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if uuid::Uuid::parse_str(&conversation_id).is_err() {
                continue;
            }
            let source_logs = conversation.path().join(".system_generated/logs");
            for file_name in ["transcript.jsonl", "transcript_full.jsonl"] {
                let source = source_logs.join(file_name);
                if !source.symlink_metadata().is_ok_and(|metadata| metadata.file_type().is_file()) {
                    continue;
                }
                let destination_dir = destination_root.join(&conversation_id);
                std::fs::create_dir_all(&destination_dir).with_context(|| {
                    format!(
                        "create AntiGravity transcript log directory {}",
                        destination_dir.display()
                    )
                })?;
                let destination = destination_dir.join(file_name);
                std::fs::copy(&source, &destination).with_context(|| {
                    format!(
                        "preserve AntiGravity transcript {} as {}",
                        source.display(),
                        destination.display()
                    )
                })?;
                preserved.push(destination);
            }
        }

        let projects_dir = gemini_dir.join("config/projects");
        if let Ok(projects) = std::fs::read_dir(&projects_dir) {
            for project in projects {
                let project = project.with_context(|| {
                    format!(
                        "read AntiGravity project entry in {}",
                        projects_dir.display()
                    )
                })?;
                let file_type = project.file_type().with_context(|| {
                    format!(
                        "read AntiGravity project type for {}",
                        project.path().display()
                    )
                })?;
                if !file_type.is_file()
                    || project.path().extension() != Some(std::ffi::OsStr::new("json"))
                {
                    continue;
                }
                let destination_dir = destination_root.join("projects");
                std::fs::create_dir_all(&destination_dir)?;
                let destination = destination_dir.join(project.file_name());
                std::fs::copy(project.path(), &destination).with_context(|| {
                    format!(
                        "preserve AntiGravity project {} as {}",
                        project.path().display(),
                        destination.display()
                    )
                })?;
                preserved.push(destination);
            }
        }

        Ok(preserved)
    }

    /// Create a new RestTaskHarness for simulation mode (backwards compatible).
    ///
    /// # Arguments
    ///
    /// * `scenario` - Loaded scenario to execute
    /// * `scenario_path` - Path to the scenario file (used for mock-agent command)
    /// * `working_dir` - Working directory for the test session
    /// * `timeout` - Timeout for operations
    ///
    /// # Returns
    ///
    /// A new RestTaskHarness instance ready to execute scenarios.
    pub fn new(
        scenario: Scenario,
        scenario_path: PathBuf,
        working_dir: PathBuf,
        timeout: Duration,
    ) -> Self {
        Self {
            scenario: Some(scenario),
            spawn_mode: SpawnMode::Simulation { scenario_path },
            agent_software: AgentSoftware::Acp,
            working_dir,
            source_path: None,
            worktree_path: None,
            timeout,
            prompt: "Test scenario execution".to_string(),
            working_copy_mode: None,
            snapshot_preference: Vec::new(),
            agent_env_overrides: Vec::new(),
            sandbox_config: None,
            commit_hash: None,
            log_dir: None,
            llm_provider: None,
            database_url: None,
            org_context_signer: None,
            server_addr: None,
            abort_handles: Vec::new(),
            rest_client: None,
            task_manager: None,
            session_id: None,
            task_id: None,
            all_events: Vec::new(),
            last_stop_reason: None,
            _isolated_agent_harbor: None,
            jwt_secret: None,
            org_id: None,
            owner_participant_id: None,
            participants: HashMap::new(),
            app_state: None,
            task_controller_override: None,
            model_override: None,
            warmth_clock: None,
            server_config_hook: None,
            preserve_ah_home: false,
            mount_path: None,
        }
    }

    /// Create a new RestTaskHarness for real agent mode.
    ///
    /// # Arguments
    ///
    /// * `spawn_mode` - The spawn mode configuration (must be RealAgentMode)
    /// * `working_dir` - Working directory for the test session
    /// * `prompt` - The initial prompt to send to the agent
    ///
    /// # Returns
    ///
    /// A new RestTaskHarness instance ready to execute with real agents.
    pub fn new_real_agent(spawn_mode: SpawnMode, working_dir: PathBuf, prompt: String) -> Self {
        let timeout = spawn_mode.timeout();
        Self {
            scenario: None,
            spawn_mode,
            agent_software: AgentSoftware::Acp,
            working_dir,
            source_path: None,
            worktree_path: None,
            timeout,
            prompt,
            working_copy_mode: None,
            snapshot_preference: Vec::new(),
            agent_env_overrides: Vec::new(),
            sandbox_config: None,
            commit_hash: None,
            log_dir: None,
            llm_provider: None,
            database_url: None,
            org_context_signer: None,
            server_addr: None,
            abort_handles: Vec::new(),
            rest_client: None,
            task_manager: None,
            session_id: None,
            task_id: None,
            all_events: Vec::new(),
            last_stop_reason: None,
            _isolated_agent_harbor: None,
            jwt_secret: None,
            org_id: None,
            owner_participant_id: None,
            participants: HashMap::new(),
            app_state: None,
            task_controller_override: None,
            model_override: None,
            warmth_clock: None,
            server_config_hook: None,
            preserve_ah_home: false,
            mount_path: None,
        }
    }

    /// Get the current spawn mode.
    pub fn spawn_mode(&self) -> &SpawnMode {
        &self.spawn_mode
    }

    /// Get the timeout for this harness.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Build the ACP launch command based on the current spawn mode.
    ///
    /// If `log_dir` is set, adds logging parameters:
    /// - `--log-level debug --log-file {log_dir}/mock-agent.log`
    fn build_launch_command(&self) -> Result<AcpLaunchCommand> {
        match &self.spawn_mode {
            SpawnMode::Simulation { scenario_path } => {
                // Simulation mode: use mock-agent with scenario file.
                // Use --disable-follower to send raw commands (e.g., sh -c "curl ...")
                // instead of wrapping them with `ah show-sandbox-execution`, which is
                // meant for clients (like TUI) to display output, not for server execution.
                //
                // Construct AcpLaunchCommand directly instead of using from_command_string()
                // to avoid shell_words::split treating Windows backslashes as escape characters.
                let mut args = vec![
                    "--disable-follower".to_string(),
                    "--scenario".to_string(),
                    scenario_path.to_string_lossy().to_string(),
                ];

                // Add logging parameters if log_dir is set
                if let Some(ref log_dir) = self.log_dir {
                    let log_file = log_dir.join("mock-agent.log");
                    args.extend([
                        "--log-level".to_string(),
                        "debug".to_string(),
                        "--log-file".to_string(),
                        log_file.to_string_lossy().to_string(),
                    ]);
                }

                let mock_agent = crate::workspace_binaries::resolve_or_build_binary("mock-agent")
                    .context("resolve workspace mock-agent binary")?;
                let cmd = AcpLaunchCommand {
                    binary: mock_agent,
                    args,
                };
                info!("Simulation mode agent command: {}", cmd.to_command_string());
                Ok(cmd)
            }
            SpawnMode::RealAgent { agent_command, .. } => {
                // Real agent mode: use the configured command
                // Note: logging parameters for real agents are handled by the caller
                // (e.g., via LLM API Proxy configuration)
                info!("Real agent mode command: {}", agent_command);
                AcpLaunchCommand::from_command_string(agent_command)
                    .map_err(|e| anyhow::anyhow!("Failed to parse agent command: {}", e))
            }
        }
    }

    /// Spawn the REST server if not already running
    async fn ensure_server_started(&mut self) -> Result<()> {
        if self.server_addr.is_some() {
            // Already started
            return Ok(());
        }

        info!("Starting REST server for testing");

        // Create server config with port 0 for dynamic allocation and, unless
        // `RestTaskHarnessBuilder::database_url` named one, an
        // isolated in-memory database. `Database::open_in_memory()` gives each
        // server a unique named shared-memory cache, so the migration pool and
        // runtime pool share state within this server without leaking sessions
        // to other matrix cells or paying disk/WAL startup cost under full-suite
        // I/O pressure.
        let isolated_env = IsolatedAgentHarborEnv::new()?;
        if self.agent_software == AgentSoftware::AntiGravity {
            crate::test_credentials::write_antigravity_oauth_fixture(
                &isolated_env.ah_home.join("agents").join("agy"),
            )
            .context("seed hermetic AntiGravity OAuth fixture")?;
        }
        let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
            .context("resolve workspace ah binary")?;
        // `database_url` overrides the in-memory default when a test needs the
        // production store layer (TPWI M29 C1 runs against real PostgreSQL).
        // It is passed through verbatim; `DefaultServerDependencies::build`
        // dispatches on its scheme.
        let database_path = self.database_url.clone().unwrap_or_else(|| ":memory:".to_string());
        let mut config = ServerConfig {
            // `RestTaskHarnessBuilder::prepared_postgres` supplies the
            // production org-context authority, which is what lets
            // `DefaultServerDependencies::build` connect to the already-prepared
            // PostgreSQL schema and attach the signed tenant transaction
            // context. It is deliberately set on the otherwise-default
            // `PlatformConfig`: `platform.enabled` stays false, so this is NOT
            // the hosted plane — a hosted deployment never runs a tenant session
            // on the server's own filesystem
            // (`ah_rest_server::hosted_placement::local_execution_allowed`),
            // which is precisely what a scenario with real tools needs.
            platform: ah_rest_server::config::PlatformConfig {
                org_context_signer: self.org_context_signer.clone(),
                ..Default::default()
            },
            bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
            enable_cors: true, // Enable CORS for testing
            database_path,
            ..Default::default()
        };
        config.recordings_dir = Some(isolated_env.recordings_dir());
        config.execution.agent_env_overrides = isolated_env.env_overrides();
        config.execution.agent_env_overrides.extend(self.agent_env_overrides.clone());
        if let Some(log_dir) = &self.log_dir {
            std::fs::create_dir_all(log_dir).with_context(|| {
                format!("create REST harness log directory {}", log_dir.display())
            })?;
            config.execution.agent_env_overrides.push((
                "AH_LOG_FILE".to_string(),
                log_dir.join("agent-runtime.log").to_string_lossy().into_owned(),
            ));
        }
        config
            .execution
            .agent_env_overrides
            .push(("AH_BIN".to_string(), ah_bin.to_string_lossy().into_owned()));
        std::env::set_var("AH_BIN", &ah_bin);

        // Multi-participant mode: validate HS256 bearer tokens and run in the
        // MultiTenant deployment mode so the REAL DefaultGranteeResolver resolves
        // each participant's authority from the merged org configuration.
        // SingleUser mode (the default) forces principal=None + the default
        // tenant, which shortcuts to Owner/unrestricted — that would make every
        // RBAC assertion pass vacuously. MultiTenant + SQLite `:memory:` is an
        // explicitly supported test configuration (no RLS/hosted-plane guards
        // fire because `platform.enabled` is false).
        if let Some(secret) = &self.jwt_secret {
            config.jwt_secret = Some(secret.clone());
            config.deployment_mode = DeploymentMode::MultiTenant;
            // Its sessions run on this server's own executor.
            config.run_tasks_of_other_people = true;

            // MultiTenant mode rejects TENANT-supplied ACP stdio launch commands
            // (anti-RCE). Provision the mock-agent command the OPERATOR way: pin
            // it in server config so `create_task` injects it server-side. The
            // task request therefore leaves `acp_stdio_launch_command` unset (see
            // the request builder), and the REAL launch path still runs the
            // scripted mock-agent — the only fake in the stack.
            if self.agent_software == AgentSoftware::Acp {
                config.execution.acp_stdio_launch_command_override =
                    Some(self.build_launch_command().context("build operator launch command")?);
            }
        }

        // Use DefaultServerDependencies to exercise the production code path.
        //
        // This uses TaskExecutor for agent spawning, which:
        // - Applies sandbox configuration via CLI args (--sandbox, --network-access, etc.)
        // - Handles workspace provisioning via `ah agent start --working-copy <mode>`
        // - Supports acp_stdio_launch_command for custom agent commands (e.g., mock-agent)
        //
        // The workspace_path and working_copy_mode come from the CreateTaskRequest,
        // and the TaskExecutor uses them to provision the workspace before spawning the agent.
        if let Some(hook) = &self.server_config_hook {
            hook(&mut config);
        }
        let deps = DefaultServerDependencies::new(config.clone())
            .await
            .context("Failed to create server dependencies")?;

        // Get state + abort handles so we can cancel background tasks during cleanup
        let (mut state, mut bg_abort_handles) = deps.into_state_with_abort_handles();
        if let Some(controller) = &self.task_controller_override {
            state.task_controller = Some(controller.clone());
        }
        if let Some(clock) = &self.warmth_clock {
            state.cache_warmth.use_clock(Arc::clone(clock));
        }

        // Retain a handle to the REAL AppState in multi-participant mode so the
        // runner can read the audit records the handlers actually wrote (via
        // `AuditEventStore::list_by_session`) — the audit store is never mocked.
        // A cache-warmth test reads the server's tracker (to wait for it to
        // settle) through it as well.
        //
        // It is also retained when the caller named an explicit
        // `database_url`. A test that supplies its own database does so in
        // order to assert against it, and the only reading of that database
        // worth making is through THIS pool — the one the request path used.
        // A second connection the test opens for itself could be to a
        // different database than the server ended up on, which is exactly the
        // fact such a test is trying to establish.
        if self.jwt_secret.is_some()
            || self.warmth_clock.is_some()
            || self.database_url.is_some()
            || self.server_config_hook.is_some()
        {
            self.app_state = Some(state.clone());
        }

        // Create the server
        let server = Server::with_state(config, state).await.context("Failed to create server")?;

        // Bind to get the actual address (eliminates race condition with port 0)
        let bound_server = server.bind().await.context("Failed to bind server")?;
        let bind_addr = bound_server.local_addr();

        info!("REST server bound to {}", bind_addr);

        // Spawn server in background, keeping the abort handle for cleanup
        let server_handle = tokio::spawn(async move {
            if let Err(e) = bound_server.serve().await {
                warn!("REST server error: {}", e);
            }
        });
        bg_abort_handles.push(server_handle.abort_handle());
        self.abort_handles = bg_abort_handles;

        // Store server address
        self.server_addr = Some(bind_addr);
        self._isolated_agent_harbor = Some(isolated_env);

        // Give server a moment to fully start accepting connections
        tokio::time::sleep(Duration::from_millis(100)).await;

        Ok(())
    }

    /// Create REST client and task manager if not already created
    async fn ensure_task_manager_created(&mut self) -> Result<()> {
        if self.task_manager.is_some() {
            // Already created
            return Ok(());
        }

        // Ensure server is running
        self.ensure_server_started().await?;

        let addr = self.server_addr.context("Server address not set")?;
        let base_url = format!("http://{}", addr);

        info!("Creating REST client pointing to {}", base_url);

        // Create the internal REST client. Single-user (auth-off) by default; in
        // multi-participant mode it authenticates as the owner so the internal
        // operations (create_task, get_session, stop_session, SSE) pass the
        // MultiTenant middleware and land in the owner's tenant.
        let rest_client = RestClient::from_url(&base_url, self.internal_auth_config()?)?;

        // Create RestTaskManager
        let task_manager = GenericRestTaskManager::new(rest_client.clone());

        self.rest_client = Some(rest_client);
        self.task_manager = Some(task_manager);

        Ok(())
    }

    fn build_agent_choice(&self) -> Result<AgentChoice> {
        let acp_launch_cmd = (self.agent_software == AgentSoftware::Acp)
            .then(|| self.build_launch_command())
            .transpose()?;
        let model = self
            .model_override
            .clone()
            .or_else(|| self.llm_provider.as_ref().and_then(|provider| provider.model.clone()))
            .or_else(|| acp_launch_cmd.as_ref().map(model_for_acp_launch_command))
            .unwrap_or_else(|| "test-model".to_string());

        Ok(AgentChoice {
            agent: AgentSoftwareBuild {
                software: self.agent_software,
                version: "test".to_string(),
            },
            model,
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Test Agent".to_string()),
            // Multi-participant (MultiTenant) mode forbids tenant-supplied launch
            // commands; the server injects the operator-pinned command instead
            // (set in `ensure_server_started`). Single-user mode supplies it here.
            acp_stdio_launch_command: (self.jwt_secret.is_none())
                .then_some(acp_launch_cmd)
                .flatten(),
            tier: None,
        })
    }

    /// Ensure the task is launched
    async fn ensure_task_launched(&mut self) -> Result<()> {
        if self.session_id.is_some() {
            // Already launched
            return Ok(());
        }

        // Ensure task manager is created
        self.ensure_task_manager_created().await?;

        info!(
            "Launching task via REST API (mode: {:?})",
            if self.spawn_mode.is_simulation() {
                "Simulation"
            } else {
                "RealAgent"
            }
        );

        let agent_choice = self.build_agent_choice()?;

        // Build CreateTaskRequest
        let repo_url = Url::parse(&format!("file://{}", self.working_dir.display()))
            .context("Failed to parse working directory as URL")?;

        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: self.prompt.clone(),
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some(repo_url),
                branch: Some("main".to_string()),
                commit: self.commit_hash.clone(),
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: (!self.snapshot_preference.is_empty()).then(|| WorkspaceConfig {
                id: None,
                snapshot_preference: self.snapshot_preference.clone(),
            }),
            // Pass the working directory as workspace_path so the server can provision
            // an isolated workspace (e.g., git worktree) from this source directory.
            // Without this, workspace_config in create_session is None and no
            // provisioning occurs, causing the agent to run directly in the source dir.
            workspace_path: Some(self.working_dir.to_string_lossy().to_string()),
            working_copy_mode: self.working_copy_mode.clone(),
            sandbox: self.sandbox_config.clone(),
            secret_shielding: None,
            sudo: None,
            agents: vec![agent_choice],
            llm_provider: self.llm_provider.clone(),
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extensions: None,
            manager: None,
            labels: std::collections::HashMap::new(),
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
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        // Create task via REST API
        let rest_client = self.rest_client.as_ref().context("REST client not initialized")?;
        let response = rest_client
            .create_task(&request)
            .await
            .context("Failed to create task via REST API")?;

        if response.session_ids.is_empty() {
            anyhow::bail!("Task creation succeeded but no session IDs returned");
        }

        let session_id = response.session_ids[0].clone();
        let task_id = response.task_id.clone();
        info!("Task created successfully with session ID: {}", session_id);

        // Query the session to get the provisioned workspace path.
        // The server provisions the workspace synchronously during create_task,
        // so by the time the REST call returns, the session should have the
        // updated mount_path.
        //
        // For async provisioning modes (overlay, snapshot, git_worktree), the
        // workspace events are emitted during task creation but may not be
        // received by broadcast since we subscribe after the events are sent.
        // Instead, we query the session directly which has the definitive state.
        if let Ok(session) = rest_client.get_session(&session_id).await {
            let mount_path = &session.workspace.mount_path;
            info!(
                "Session workspace mount_path: '{}' (mode: {:?})",
                mount_path, self.working_copy_mode
            );
            if !mount_path.is_empty() {
                self.mount_path = Some(PathBuf::from(mount_path));
            }

            if !mount_path.is_empty() && mount_path != "/tmp/workspace" {
                let provisioned_path = PathBuf::from(mount_path);
                // Only treat as provisioned workspace if the path is DIFFERENT from working_dir.
                // For in_place mode, mount_path == working_dir, so we should NOT set worktree_path
                // (otherwise cleanup would try to remove the original workspace as a worktree).
                let is_provisioned = provisioned_path != self.working_dir;
                if is_provisioned && provisioned_path.exists() {
                    info!(
                        "Server provisioned workspace at: {}",
                        provisioned_path.display()
                    );
                    self.worktree_path = Some(provisioned_path);
                    // Store the source path for cleanup - the original repo is at working_dir
                    self.source_path = Some(self.working_dir.clone());
                } else if !is_provisioned {
                    debug!(
                        "in_place mode: mount_path == working_dir, no separate worktree: {}",
                        provisioned_path.display()
                    );
                } else {
                    warn!(
                        "Workspace path {} does not exist, using working_dir",
                        mount_path
                    );
                }
            } else {
                debug!(
                    "No provisioned workspace path, using working_dir: {}",
                    self.working_dir.display()
                );
            }
        } else {
            warn!("Failed to query session {}, using working_dir", session_id);
        }

        self.session_id = Some(session_id);
        self.task_id = Some(task_id);

        Ok(())
    }

    /// Collect events from the task's event stream
    async fn collect_events(&mut self) -> Result<Vec<TestEvent>> {
        let task_manager = self.task_manager.as_ref().context("Task manager not initialized")?;
        let session_id = self.session_id.as_ref().context("Session ID not set")?;

        info!("Subscribing to task events for session: {}", session_id);

        // Get the event receiver for this task (this starts SSE streaming)
        let mut rx = task_manager.task_events_receiver(session_id);

        let mut events = Vec::new();
        let timeout_duration = self.timeout;
        // Grace period to collect remaining events after terminal state.
        // Events from multiple sources (recorder, ACP session) may arrive out of order,
        // with ToolResult events arriving after Status(Completed). Under heavy
        // workspace-wide `just test-rust` parallel load the sandboxed tool's
        // result can take seconds to bubble up through the sandbox supervisor
        // and the recorder pipeline -- the previous 200 ms window dropped
        // those late results and broke assertions like
        // `test_rest_api_sandbox_network_isolated`'s
        // "Got tool outputs: []".  5 s leaves the loop fast on the happy path
        // (where there are no more events) while giving genuine late
        // arrivals room to land.
        let grace_period = Duration::from_secs(5);
        let mut terminal_seen = false;
        // A long-lived interactive agent (a real ACP agent such as opencode)
        // never reaches Completed/Failed/Cancelled on its own: when it finishes
        // a turn it goes IDLE, which the executor reports as
        // `TaskState::Paused` ("turn complete, awaiting user input"), and the
        // process stays alive ready for a follow-up prompt. Only agents that
        // EXIT — `mock-agent`, or a session the harness explicitly stops —
        // produce a terminal status. Treating idle-then-silent as a collection
        // boundary is therefore required to observe a real agent's turn at all;
        // otherwise the collection always burns the full timeout and fails
        // before the caller's assertions are ever evaluated.
        let mut turn_idle_seen = false;
        // Maximum events to collect after terminal state to prevent infinite loop
        let max_post_terminal_events = 50;
        let mut post_terminal_count = 0;

        info!("Collecting events with timeout: {:?}", timeout_duration);

        // Collect events until we hit a terminal state (plus grace period) or timeout
        loop {
            // Use shorter timeout after terminal state to drain remaining events quickly
            let current_timeout = if terminal_seen || turn_idle_seen {
                grace_period
            } else {
                timeout_duration
            };
            let event_result = tokio::time::timeout(current_timeout, rx.recv()).await;

            match event_result {
                Ok(Ok(task_event)) => {
                    debug!("Received task event: {:?}", task_event);

                    // Capture workspace path from WorkspacePrepared event
                    // This is the authoritative source for the provisioned workspace path
                    // since workspace provisioning happens asynchronously after task creation.
                    if let ah_core::task_manager::SessionEvent::WorkspacePrepared {
                        ref working_dir,
                        ..
                    } = task_event
                    {
                        info!(
                            "Received WorkspacePrepared event with path: {}",
                            working_dir.display()
                        );
                        if working_dir.exists() && working_dir != &self.working_dir {
                            self.worktree_path = Some(working_dir.clone());
                            self.source_path = Some(self.working_dir.clone());
                            info!(
                                "Updated worktree_path from WorkspacePrepared event: {}",
                                working_dir.display()
                            );
                        }
                    }

                    // Observed on the RAW event: the TestEvent mapping folds
                    // `Paused` into `TestState::Running`, so the idle signal is
                    // no longer visible after conversion.
                    let turn_went_idle = matches!(
                        task_event,
                        ah_core::task_manager::SessionEvent::Status {
                            status: ah_domain_types::TaskState::Paused,
                            ..
                        }
                    );

                    // Convert SessionEvent to TestEvent
                    if let Some(test_event) = self.convert_session_event(task_event) {
                        events.push(test_event.clone());

                        if terminal_seen {
                            post_terminal_count += 1;
                            if post_terminal_count >= max_post_terminal_events {
                                info!("Reached max post-terminal events, finishing");
                                break;
                            }
                        }

                        // Check if this is a terminal status event
                        if let TestEvent::Status { state, .. } = &test_event {
                            if state.is_terminal() {
                                info!(
                                    "Received terminal state: {:?}, collecting remaining events",
                                    state
                                );
                                terminal_seen = true;
                            }
                        }

                        // Latch the idle signal and fall back to the grace
                        // period. Every subsequent event extends it, so
                        // collection ends only after the agent has gone idle
                        // AND stopped emitting — i.e. the turn is genuinely
                        // over, not merely paused mid-stream.
                        if turn_went_idle && !terminal_seen {
                            info!(
                                "Agent turn went idle (Paused); draining remaining events \
                                 before finishing collection"
                            );
                            turn_idle_seen = true;
                        }
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    warn!("Event receiver lagged, skipped {} events", skipped);
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    info!("Event receiver closed");
                    break;
                }
                Err(_) => {
                    if terminal_seen {
                        // Grace period expired - all events collected
                        debug!("Grace period expired after terminal state, finishing");
                    } else {
                        warn!("Timeout waiting for events");
                    }
                    break;
                }
            }
        }

        info!(
            "Collected {} events (terminal_seen: {})",
            events.len(),
            terminal_seen
        );

        if let Err(error) = self.persist_rest_event_history().await {
            warn!(%error, "Failed to preserve REST event history diagnostic");
        }

        if !terminal_seen && !turn_idle_seen {
            anyhow::bail!(
                "REST task event stream ended without a terminal status after {:?} ({} events collected)",
                timeout_duration,
                events.len()
            );
        }

        Ok(events)
    }

    /// Convert a SessionEvent to a TestEvent
    ///
    /// This method reuses the same conversion logic as LocalTaskHarness since both
    /// receive SessionEvent from their respective channels (Unix socket vs SSE).
    fn convert_session_event(
        &mut self,
        event: ah_core::task_manager::SessionEvent,
    ) -> Option<TestEvent> {
        use ah_core::task_manager::SessionEvent;

        match event {
            SessionEvent::Status { status, ts } => {
                let state = match status {
                    ah_domain_types::TaskState::Draft => TestState::Pending,
                    ah_domain_types::TaskState::Queued => TestState::Pending,
                    ah_domain_types::TaskState::Provisioning => TestState::Running,
                    ah_domain_types::TaskState::Running => TestState::Running,
                    ah_domain_types::TaskState::Pausing => TestState::Running,
                    ah_domain_types::TaskState::Paused => TestState::Running,
                    ah_domain_types::TaskState::Resuming => TestState::Running,
                    ah_domain_types::TaskState::Stopping => TestState::Running,
                    ah_domain_types::TaskState::Stopped => TestState::Cancelled,
                    ah_domain_types::TaskState::Completed => TestState::Completed,
                    ah_domain_types::TaskState::Failed => TestState::Failed,
                    ah_domain_types::TaskState::Cancelled => TestState::Cancelled,
                    ah_domain_types::TaskState::Merged => TestState::Completed,
                };

                Some(TestEvent::Status { state, ts })
            }

            SessionEvent::Log {
                level: _,
                message,
                tool_execution_id: _,
                ts,
            } => {
                // Convert log messages to text events for simplicity
                Some(TestEvent::Text {
                    content: message,
                    ts,
                })
            }

            SessionEvent::Thought {
                thought,
                reasoning: _,
                ts,
            } => Some(TestEvent::Thinking {
                content: thought,
                ts,
            }),

            SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status: _,
                ts,
            } => Some(TestEvent::ToolUse {
                name: tool_name,
                args: tool_args,
                execution_id: tool_execution_id,
                ts,
            }),

            SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status: _,
                ts,
            } => Some(TestEvent::ToolResult {
                name: tool_name,
                output: tool_output,
                execution_id: tool_execution_id,
                ts,
            }),

            SessionEvent::FileEdit {
                file_path,
                lines_added: _,
                lines_removed: _,
                description,
                ts,
            } => Some(TestEvent::FileEdit {
                path: file_path,
                description: description.unwrap_or_else(|| "File edit".to_string()),
                ts,
            }),

            SessionEvent::FileRead { file_path, ts } => Some(TestEvent::FileRead {
                path: file_path,
                ts,
            }),

            // Additional SessionEvent variants that we don't map to TestEvent
            SessionEvent::UserInput { .. } => None,
            SessionEvent::SandboxCommandStarted { .. } => None,
            SessionEvent::SandboxCommandCompleted { .. } => None,
            SessionEvent::RawAcpMessage { .. } => None,
            SessionEvent::SubAgent { .. }
            | SessionEvent::Delegation { .. }
            | SessionEvent::Orchestration { .. }
            | SessionEvent::LlmRequest { .. }
            | SessionEvent::ContextFiles { .. } => None,

            // Workspace lifecycle events - convert to TestEvent::Workspace
            // The core SessionEvent has WorkspacePrepared which represents a "ready" state.
            // Also update our effective working directory to match the server-provisioned
            // workspace (e.g., git worktree or other isolated workspace).
            SessionEvent::WorkspacePrepared {
                working_dir,
                working_copy,
                provider,
                ts,
            } => {
                info!(
                    "WorkspacePrepared: updating effective working dir from {} to {}",
                    self.working_dir.display(),
                    working_dir.display()
                );
                self.working_dir = working_dir.clone();
                Some(TestEvent::Workspace {
                    status: "ready".to_string(),
                    mount_path: Some(working_dir.to_string_lossy().to_string()),
                    working_copy_mode: Some(working_copy),
                    provider: Some(provider),
                    error: None,
                    ts,
                })
            }
            // Fine-grained command trace events
            SessionEvent::CommandStart { .. } => None,
            SessionEvent::CommandChunk { .. } => None,
            SessionEvent::CommandEnd { .. } => None,
            SessionEvent::FileWrite { .. } => None,
            // Agent messages from PTY stream processing
            SessionEvent::AgentMessage {
                content,
                is_thinking,
                ts,
                ..
            } => {
                // Map AgentMessage to Thinking events in test harness
                if is_thinking {
                    Some(TestEvent::Thinking { content, ts })
                } else {
                    Some(TestEvent::Text { content, ts })
                }
            }
            // Plan and turn complete events
            SessionEvent::Plan { .. } => None,
            SessionEvent::TurnComplete { .. } => None,
            // Blocking-question timeline event (Agent-Question-Automation M7):
            // not surfaced as a TestEvent here.
            SessionEvent::AgentQuestion { .. } => None,
            // Account-affinity lifecycle events carry no scenario-visible output.
            SessionEvent::SessionAccount { .. } => None,
            // A user-set priority change is not agent activity.
            SessionEvent::PriorityChanged { .. } => None,
            // A usage record (LRC-AREQ1) is not a scenario event.
            SessionEvent::LlmUsage { .. }
            | SessionEvent::AgentSessionReport { .. }
            | SessionEvent::CostLineage { .. }
            // The published prevented-halts level (PHM-AREQ1) is derived
            // state a surface displays, not a scenario event.
            | SessionEvent::PreventedHalts { .. } => None,
        }
    }
}

#[async_trait(?Send)]
impl TestHarness for RestTaskHarness {
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>> {
        info!("RestTaskHarness: send_prompt({})", prompt);

        // Ensure task is launched
        self.ensure_task_launched().await?;

        // In RestTaskManager, prompts are passed via the initial CreateTaskRequest
        // or would need to be injected via POST /api/v1/sessions/{id}/prompt
        // For now, we collect events that occur after launch.
        //
        // NOTE: This is a simplified implementation. A full implementation would
        // need to handle prompt injection through the REST API's prompt endpoint.

        warn!(
            "RestTaskHarness: prompt injection not yet implemented, collecting events from initial launch"
        );

        // Collect events from the task
        let events = self.collect_events().await?;

        // Store events
        self.all_events.extend(events.clone());

        // Extract stop reason from final status if present
        if let Some(TestEvent::Status { state, .. }) = events.last() {
            self.last_stop_reason = Some(match state {
                TestState::Completed => StopReason::EndTurn,
                TestState::Failed => StopReason::EndTurn, // No Error variant in StopReason
                TestState::Cancelled => StopReason::Cancelled,
                _ => StopReason::EndTurn,
            });
        }

        Ok(events)
    }

    fn last_stop_reason(&self) -> Option<StopReason> {
        self.last_stop_reason
    }

    async fn cleanup(&mut self) -> Result<()> {
        info!("RestTaskHarness: cleanup");

        self.shutdown_runtime().await?;

        // The executor normally consumes its retained cleanup token during
        // shutdown. Keep the direct Git removal only as a fallback when that
        // lifecycle left the provisioned path behind.
        if let Some(ref worktree_path) = self.worktree_path {
            if !worktree_path.exists() {
                return Ok(());
            }
            if let Some(ref source_path) = self.source_path {
                info!("Cleaning up git worktree at {:?}", worktree_path);

                // Remove the worktree using git command
                let output = std::process::Command::new("git")
                    .args(["worktree", "remove", "--force"])
                    .arg(worktree_path)
                    .current_dir(source_path)
                    .reliable_output();

                match output {
                    Ok(output) if output.status.success() => {
                        info!("Successfully removed git worktree");
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        warn!("Failed to remove git worktree: {}", stderr);
                        // Try to remove the directory manually as fallback
                        if worktree_path.exists() {
                            let _ = std::fs::remove_dir_all(worktree_path);
                        }
                    }
                    Err(e) => {
                        warn!("Failed to execute git worktree remove: {}", e);
                        // Try to remove the directory manually as fallback
                        if worktree_path.exists() {
                            let _ = std::fs::remove_dir_all(worktree_path);
                        }
                    }
                }

                // Also prune any dangling worktree references
                let _ = std::process::Command::new("git")
                    .args(["worktree", "prune"])
                    .current_dir(source_path)
                    .reliable_output();
            }
        }

        Ok(())
    }
}

impl Drop for RestTaskHarness {
    fn drop(&mut self) {
        // Safety net: abort any remaining background tasks that weren't cleaned up
        // via an explicit cleanup() call. Without this, the multi-thread tokio runtime
        // blocks forever on drop waiting for these infinite-loop tasks to finish.
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

// Additional methods for RestTaskHarness (not part of TestHarness trait)
impl RestTaskHarness {
    /// Get the source path (original repository) for git_worktree mode verification.
    ///
    /// In git_worktree mode, this returns the original repository path where
    /// writes should NOT appear. Returns None for non-isolated modes.
    pub fn source_path(&self) -> Option<&PathBuf> {
        self.source_path.as_ref()
    }

    /// Get the worktree path (isolated working directory) for git_worktree mode.
    ///
    /// In git_worktree mode, this returns the worktree path where the agent
    /// actually operates. Returns None for non-isolated modes.
    pub fn worktree_path(&self) -> Option<&PathBuf> {
        self.worktree_path.as_ref()
    }

    /// Get the effective working directory where the agent operates.
    ///
    /// For isolated modes (git_worktree), this returns the isolated path.
    /// For in_place mode, this returns the original working_dir.
    pub fn effective_working_dir(&self) -> &PathBuf {
        self.worktree_path.as_ref().unwrap_or(&self.working_dir)
    }

    /// Get the launched session id, if the REST task has been created.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Get the launched task id, if the REST task has been created.
    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }

    /// Get the REST client for the harness server, if it is still running.
    pub fn rest_client(&self) -> Option<&RestClient> {
        self.rest_client.as_ref()
    }

    /// Get the base URL of the harness REST server, if it is still running.
    pub fn base_url(&self) -> Option<String> {
        self.server_addr.map(|addr| format!("http://{addr}"))
    }

    /// Start only the production REST server used by this harness.
    ///
    /// This is intended for external integration drivers, such as the
    /// CodeTracer GUI Playwright M7 target, that need a long-lived real Agent
    /// Harbor REST endpoint and will create tasks through normal REST calls.
    pub async fn start_server_only(&mut self) -> Result<String> {
        self.ensure_server_started().await?;
        self.base_url().context("REST server did not publish a base URL after startup")
    }

    /// Stop the REST executor and agent process and release executor-owned
    /// provisioned workspaces.
    ///
    /// Matrix callers capture filesystem evidence while the workspace is live,
    /// then use this boundary to verify that task-scoped resources are reclaimed
    /// before the next cell starts.
    pub async fn shutdown_runtime(&mut self) -> Result<()> {
        let stop_result =
            if let (Some(client), Some(session_id)) = (&self.rest_client, &self.session_id) {
                client.stop_session(session_id, Some("test cleanup")).await.with_context(|| {
                    format!("failed to stop REST session {session_id} during harness cleanup")
                })
            } else {
                Ok(())
            };

        match self.persist_session_recording() {
            Ok(Some(path)) => {
                info!(path = %path.display(), "Preserved REST harness session recording")
            }
            Ok(None) => debug!("No finalized REST harness session recording was available"),
            Err(error) => {
                warn!(error = %error, "Failed to preserve REST harness session recording")
            }
        }
        match self.persist_antigravity_log() {
            Ok(Some(path)) => {
                info!(path = %path.display(), "Preserved AntiGravity diagnostic log")
            }
            Ok(None) => debug!("No AntiGravity diagnostic log was available"),
            Err(error) => {
                warn!(error = %error, "Failed to preserve AntiGravity diagnostic log")
            }
        }
        match self.persist_antigravity_native_sessions() {
            Ok(paths) if !paths.is_empty() => {
                info!(
                    count = paths.len(),
                    "Preserved AntiGravity native session diagnostics"
                )
            }
            Ok(_) => debug!("No AntiGravity native session diagnostics were available"),
            Err(error) => {
                warn!(error = %error, "Failed to preserve AntiGravity native session diagnostics")
            }
        }

        if self.preserve_ah_home {
            match self.persist_ah_home() {
                Ok(Some(path)) => info!(path = %path.display(), "Preserved the isolated AH_HOME"),
                Ok(None) => debug!("No isolated AH_HOME or log directory to preserve"),
                Err(error) => warn!(error = %error, "Failed to preserve the isolated AH_HOME"),
            }
        }

        self.task_manager = None;
        self.rest_client = None;
        self.session_id = None;
        self.task_id = None;

        for handle in self.abort_handles.drain(..) {
            handle.abort();
        }

        self.server_addr = None;
        stop_result
    }

    // ── Multi-participant (session-sharing / org-context RBAC) support ──────────

    /// Register a scenario participant's identity so [`Self::participant_client`]
    /// can mint an HS256 JWT for it. `ah_user_id` is the JWT `sub` matched against
    /// a person's `ah-user-ids` in the merged org configuration (org/team fragment).
    pub fn register_participant(
        &mut self,
        participant_id: impl Into<String>,
        ah_user_id: impl Into<String>,
        roles: Vec<String>,
        display_name: impl Into<String>,
    ) {
        self.participants.insert(
            participant_id.into(),
            ParticipantIdentity {
                ah_user_id: ah_user_id.into(),
                roles,
                display_name: display_name.into(),
            },
        );
    }

    /// Designate the registered participant whose JWT authenticates the harness's
    /// internal client (task creation, `get_session`, `stop_session`, SSE).
    pub fn set_owner_participant(&mut self, participant_id: impl Into<String>) {
        self.owner_participant_id = Some(participant_id.into());
    }

    /// The registered identity for a participant, if any.
    pub fn participant_identity(&self, participant_id: &str) -> Option<&ParticipantIdentity> {
        self.participants.get(participant_id)
    }

    /// Build the auth config for the harness's internal client. Owner-authed in
    /// multi-participant mode; auth-off (default) in single-user mode.
    fn internal_auth_config(&self) -> Result<AuthConfig> {
        match (&self.jwt_secret, &self.org_id) {
            (Some(secret), Some(tenant)) => {
                let owner_id = self.owner_participant_id.as_deref().context(
                    "multi-participant mode requires an owner participant \
                     (call register_participant + set_owner_participant before launch)",
                )?;
                let owner = self
                    .participants
                    .get(owner_id)
                    .with_context(|| format!("owner participant '{owner_id}' is not registered"))?;
                let jwt = mint_participant_jwt(secret, &owner.ah_user_id, &owner.roles, tenant)?;
                Ok(AuthConfig::with_bearer(jwt).with_tenant_id(tenant.clone()))
            }
            _ => Ok(AuthConfig::default()),
        }
    }

    /// Mint a fresh, per-participant [`RestClient`] carrying that participant's
    /// HS256 JWT (`sub`/`org_id`/`roles`) + `x-tenant-id`. One client per
    /// participant — the server derives their authority from the REAL resolver +
    /// org.toml, never from a client header.
    pub fn participant_client(&self, participant_id: &str) -> Result<RestClient> {
        let secret = self.jwt_secret.as_deref().context(
            "participant_client requires multi-participant auth (set multi_participant_auth)",
        )?;
        let tenant = self.org_id.as_deref().context("participant_client requires a org_id")?;
        let ident = self
            .participants
            .get(participant_id)
            .with_context(|| format!("unknown participant '{participant_id}'"))?;
        let base_url = self.base_url().context("REST server not started")?;
        let jwt = mint_participant_jwt(secret, &ident.ah_user_id, &ident.roles, tenant)?;
        RestClient::from_url(
            &base_url,
            AuthConfig::with_bearer(jwt).with_tenant_id(tenant.to_string()),
        )
        .context("build participant REST client")
    }

    /// Launch the task/session over REST (owner-authed in multi-participant mode)
    /// WITHOUT collecting events to a terminal state, so the session stays live
    /// for subsequent share/suggestion/approval delivery. Returns the session id.
    pub async fn launch_session(&mut self) -> Result<String> {
        self.ensure_task_launched().await?;
        self.session_id.clone().context("session id missing after launch")
    }

    /// Wait until the production executor transitions the session to `Running`.
    ///
    /// Task creation intentionally returns while the session is queued. Tests
    /// that exercise a running session must synchronize on its durable status
    /// event rather than racing the executor's polling interval.
    pub async fn wait_for_live_session(&self, session_id: &str) -> Result<()> {
        let state = self
            .app_state
            .as_ref()
            .context("wait_for_live_session requires retained AppState (multi-participant mode)")?;
        let mut events = state
            .session_store
            .subscribe_session_events(session_id)
            .await
            .with_context(|| format!("subscribe to session {session_id} lifecycle"))?;

        let current = state
            .session_store
            .get_session(session_id)
            .await
            .with_context(|| format!("read current session {session_id} status"))?
            .with_context(|| format!("session {session_id} disappeared before becoming live"))?
            .session
            .status;
        match current {
            ah_rest_api_contract::SessionStatus::Running => return Ok(()),
            ah_rest_api_contract::SessionStatus::Stopped
            | ah_rest_api_contract::SessionStatus::Completed
            | ah_rest_api_contract::SessionStatus::Failed
            | ah_rest_api_contract::SessionStatus::Cancelled => {
                anyhow::bail!("session {session_id} reached {current} before becoming live");
            }
            _ => {}
        }

        tokio::time::timeout(self.timeout, async {
            loop {
                match events.recv().await {
                    Ok(ah_rest_api_contract::SessionEvent::Status(status))
                        if status.status == ah_rest_api_contract::SessionStatus::Running =>
                    {
                        return Ok(());
                    }
                    Ok(ah_rest_api_contract::SessionEvent::Status(status))
                        if matches!(
                            status.status,
                            ah_rest_api_contract::SessionStatus::Stopped
                                | ah_rest_api_contract::SessionStatus::Completed
                                | ah_rest_api_contract::SessionStatus::Failed
                                | ah_rest_api_contract::SessionStatus::Cancelled
                        ) =>
                    {
                        anyhow::bail!(
                            "session {session_id} reached {} before becoming live",
                            status.status
                        );
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        anyhow::bail!(
                            "session {session_id} lifecycle stream closed before Running"
                        );
                    }
                }
            }
        })
        .await
        .with_context(|| format!("session {session_id} did not become live in time"))??;
        Ok(())
    }

    /// The REAL server state, retained in multi-participant mode and when a
    /// cache-warmth clock is installed; `None` otherwise.
    /// The isolated `AH_HOME` every launch of the started server uses, once
    /// the server is started: where a test stores an account the launches
    /// select (`ah_credentials::CredentialsConfig::ah_home_override`).
    pub fn ah_home(&self) -> Option<&Path> {
        self._isolated_agent_harbor.as_ref().map(|env| env.ah_home.as_path())
    }

    pub fn app_state(&self) -> Option<&AppState> {
        self.app_state.as_ref()
    }

    /// The session's provisioned workspace mount path (the resolver's org.toml
    /// root), captured from `get_session` after launch.
    pub fn mount_path(&self) -> Option<&PathBuf> {
        self.mount_path.as_ref()
    }

    /// Seed the org roster as the org/team **config fragment** (CFG4) into the
    /// retained AppState DB (multi-participant mode). The fragment is written at
    /// `(org_id, scope=org, scope_key="", fragment_name="org")` and pins the
    /// whole `org` subtree, so it is authoritative — the resolver derives every
    /// grantee's authority from this configuration, not from any workspace file.
    /// Call after the server has started (i.e. after `launch_session`), before
    /// the timeline runs.
    pub async fn seed_org_fragment(&self, document: serde_json::Value) -> Result<()> {
        let state = self
            .app_state
            .as_ref()
            .context("AppState not retained (multi-participant mode only)")?;
        let org_id = self.org_id.as_deref().context("no org_id set")?;
        ah_local_db::ConfigFragmentsStore::new(state.db.pool())
            .upsert_fragment(
                org_id,
                &ah_local_db::NewConfigFragment {
                    scope: ah_local_db::FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "org".to_string(),
                    document,
                    enforced: vec!["org".to_string()],
                    updated_by: None,
                },
            )
            .await
            .context("seed org config fragment")?;
        Ok(())
    }

    /// Assert the org roster is present as the org/team **config fragment** in
    /// the server DB (the CFG4 replacement for the former `.ah/org/org.toml`
    /// presence guard).
    ///
    /// CRITICAL guard: if the org configuration is absent the
    /// `DefaultGranteeResolver` fail-closes every authenticated grantee to a
    /// viewer, so every RBAC assertion would pass vacuously. Call after launch,
    /// before the timeline runs.
    pub async fn assert_org_config_present(&self) -> Result<()> {
        let state = self
            .app_state
            .as_ref()
            .context("AppState not retained (multi-participant mode only)")?;
        let org_id = self.org_id.as_deref().context("no org_id set")?;
        let fragment = ah_local_db::ConfigFragmentsStore::new(state.db.pool())
            .get_fragment(org_id, ah_local_db::FragmentScope::Org, "", "org")
            .await
            .context("read org config fragment")?;
        anyhow::ensure!(
            fragment.is_some(),
            "org config fragment missing for org {org_id} — the DefaultGranteeResolver \
             would fail-closed every grantee to viewer and every RBAC assertion would pass \
             vacuously; seed it (seed_org_fragment) before the timeline runs",
        );
        Ok(())
    }

    /// The tenant context for in-process store reads (multi-participant mode).
    fn tenant_context(&self) -> Result<ah_local_db::TenantContext> {
        let tid = self.org_id.as_deref().context("no org_id set")?;
        Ok(ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(tid).context("invalid tenant UUID")?,
        ))
    }

    /// Read the REAL audit records the handlers wrote for this session, via
    /// `AuditEventStore::list_by_session` against the retained `AppState` DB pool.
    /// The audit store is never mocked — these are the records the real
    /// mint/suggest/approve/downgrade handlers persisted.
    pub async fn session_audit_records(&self) -> Result<Vec<ah_local_db::AuditEventRecord>> {
        let state = self
            .app_state
            .as_ref()
            .context("AppState not retained (multi-participant mode only)")?;
        let session_id = self.session_id.as_deref().context("no session launched yet")?;
        let tenant = self.tenant_context()?;
        let store = ah_local_db::AuditEventStore::new(state.db.pool(), &tenant);
        store.list_by_session(session_id).await.context("read session audit records")
    }
}

/// Builder for RestTaskHarness
///
/// Supports both simulation mode (using scenario files) and real agent mode
/// (using actual ACP agents like `opencode-local acp`).
///
/// # Example - Simulation Mode (default)
///
/// ```rust,ignore
/// let harness = RestTaskHarnessBuilder::new(scenario_path)
///     .working_dir(temp_dir.path().to_path_buf())
///     .build()
///     .await?;
/// ```
///
/// # Example - Real Agent Mode
///
/// ```rust,ignore
/// let harness = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
///     .working_dir(temp_dir.path().to_path_buf())
///     .timeout(Duration::from_secs(120))
///     .prompt("Write hello world to test.txt")
///     .build()
///     .await?;
/// ```
pub struct RestTaskHarnessBuilder {
    /// Spawn mode configuration
    spawn_mode: SpawnMode,

    /// Agent software selected in the production task request.
    agent_software: AgentSoftware,

    /// Working directory for the test
    working_dir: Option<PathBuf>,

    /// Timeout override (if not set, uses spawn_mode default)
    timeout: Option<Duration>,

    /// Prompt to send to the agent
    prompt: Option<String>,

    /// Working copy mode for filesystem isolation.
    ///
    /// Controls how the workspace is prepared for the agent:
    /// - `"in_place"`: Execute directly in the specified workspace_path (no isolation)
    /// - `"git_worktree"`: Create a git worktree for isolation
    /// - `"overlay"`: Use OverlayFS or AgentHarborFS for copy-on-write isolation
    /// - `"snapshot"`: Use filesystem snapshots (ZFS/Btrfs) for isolation
    working_copy_mode: Option<String>,

    /// Ordered filesystem snapshot providers forwarded through
    /// `workspace.snapshotPreference`.
    snapshot_preference: Vec<String>,

    /// Execution-scoped environment forwarded through the production server
    /// configuration.
    agent_env_overrides: Vec<(String, String)>,

    /// Sandbox configuration for security isolation.
    sandbox_config: Option<SandboxConfig>,

    /// Git commit hash for workspace provisioning.
    ///
    /// Required by TaskExecutor for workspace provisioning. Should be the HEAD
    /// commit of the repository passed as workspace_path.
    commit_hash: Option<String>,

    /// Directory for component debug logs.
    ///
    /// When set, mock-agent and other components write debug-level logs to files:
    /// - `mock-agent.log` - Mock agent logs (--log-level debug --log-file)
    /// - `agent-runtime.log` - `ah agent start` and request-capture logs
    log_dir: Option<PathBuf>,

    /// LLM provider configuration for agent execution.
    ///
    /// When set, the server configures the agent with the appropriate environment
    /// variables for the specified LLM provider (base URL, API key, etc.).
    llm_provider: Option<LlmProviderConfig>,

    /// See [`RestTaskHarnessBuilder::database_url`].
    database_url: Option<String>,

    /// See [`RestTaskHarnessBuilder::prepared_postgres`].
    org_context_signer: Option<ah_platform_api::security::OrgContextSigner>,

    /// HS256 JWT secret. When set, the harness opts into multi-participant mode:
    /// the server boots in `MultiTenant` deployment mode and validates bearer
    /// tokens, so the REAL `DefaultGranteeResolver` resolves each participant's
    /// authority from the merged org configuration. Left `None` for the
    /// single-user (auth-off) path used by every pre-existing harness test.
    jwt_secret: Option<String>,

    /// The REAL (non-default) tenant UUID the session runs in (multi-participant).
    org_id: Option<String>,

    /// Explicit test-only override for the live structured-delivery backend.
    task_controller_override: Option<Arc<dyn ah_rest_server::dependencies::TaskController>>,

    /// See [`RestTaskHarnessBuilder::model`].
    model_override: Option<String>,

    /// See [`RestTaskHarnessBuilder::warmth_clock`].
    warmth_clock: Option<Arc<dyn ah_rest_server::cache_warmth::WarmthClock>>,
    /// See [`RestTaskHarnessBuilder::server_config`].
    server_config_hook: Option<ServerConfigHook>,
    /// See [`RestTaskHarnessBuilder::preserve_ah_home`].
    preserve_ah_home: bool,
}

impl RestTaskHarnessBuilder {
    /// Create a new builder for simulation mode with the scenario path.
    ///
    /// This is the default mode for backwards compatibility with existing tests.
    pub fn new(scenario_path: PathBuf) -> Self {
        Self {
            spawn_mode: SpawnMode::Simulation { scenario_path },
            agent_software: AgentSoftware::Acp,
            working_dir: None,
            timeout: None,
            prompt: None,
            working_copy_mode: None,
            snapshot_preference: Vec::new(),
            agent_env_overrides: Vec::new(),
            sandbox_config: None,
            commit_hash: None,
            log_dir: None,
            llm_provider: None,
            database_url: None,
            org_context_signer: None,
            jwt_secret: None,
            org_id: None,
            task_controller_override: None,
            model_override: None,
            warmth_clock: None,
            server_config_hook: None,
            preserve_ah_home: false,
        }
    }

    /// Create a new builder for real agent mode.
    ///
    /// # Arguments
    ///
    /// * `agent_command` - The command to launch the agent (e.g., "opencode-local acp")
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let harness = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
    ///     .timeout(Duration::from_secs(120))
    ///     .prompt("Create a file named hello.txt with 'Hello World' content")
    ///     .working_dir(temp_dir.path().to_path_buf())
    ///     .build()
    ///     .await?;
    /// ```
    pub fn new_real_agent(agent_command: impl Into<String>) -> Self {
        Self {
            spawn_mode: SpawnMode::RealAgent {
                agent_command: agent_command.into(),
                timeout: Duration::from_secs(120), // Default 2 minute timeout for real agents
            },
            agent_software: AgentSoftware::Acp,
            working_dir: None,
            timeout: None,
            prompt: None,
            working_copy_mode: None,
            snapshot_preference: Vec::new(),
            agent_env_overrides: Vec::new(),
            sandbox_config: None,
            commit_hash: None,
            log_dir: None,
            llm_provider: None,
            database_url: None,
            org_context_signer: None,
            jwt_secret: None,
            org_id: None,
            task_controller_override: None,
            model_override: None,
            warmth_clock: None,
            server_config_hook: None,
            preserve_ah_home: false,
        }
    }

    /// Create a new builder with an explicit spawn mode.
    pub fn with_spawn_mode(spawn_mode: SpawnMode) -> Self {
        Self {
            spawn_mode,
            agent_software: AgentSoftware::Acp,
            working_dir: None,
            timeout: None,
            prompt: None,
            working_copy_mode: None,
            snapshot_preference: Vec::new(),
            agent_env_overrides: Vec::new(),
            sandbox_config: None,
            commit_hash: None,
            log_dir: None,
            llm_provider: None,
            database_url: None,
            org_context_signer: None,
            jwt_secret: None,
            org_id: None,
            task_controller_override: None,
            model_override: None,
            warmth_clock: None,
            server_config_hook: None,
            preserve_ah_home: false,
        }
    }

    /// Replace only the live structured-prompt transport with an explicit test
    /// backend. Authorization, suggestion routing, persistence, and REST
    /// handlers still use the production server stack.
    pub fn task_controller(
        mut self,
        controller: Arc<dyn ah_rest_server::dependencies::TaskController>,
    ) -> Self {
        self.task_controller_override = Some(controller);
        self
    }

    /// Set the working directory.
    pub fn working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Set the timeout.
    ///
    /// This overrides the default timeout for the spawn mode.
    /// For simulation mode, default is 30 seconds.
    /// For real agent mode, default is specified in SpawnMode::RealAgent.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Select a native production agent instead of an ACP launch command.
    pub fn agent_software(mut self, agent_software: AgentSoftware) -> Self {
        self.agent_software = agent_software;
        self
    }

    /// Set the prompt to send to the agent.
    ///
    /// For simulation mode, this is typically ignored as the scenario file
    /// defines the interaction. For real agent mode, this is the task prompt
    /// that the agent will execute.
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    /// Set the working copy mode for filesystem isolation.
    ///
    /// Controls how the workspace is prepared for the agent:
    /// - `"in_place"`: Execute directly in the specified workspace_path (no isolation)
    /// - `"git_worktree"`: Create a git worktree for isolation
    /// - `"overlay"`: Use OverlayFS or AgentHarborFS for copy-on-write isolation
    /// - `"snapshot"`: Use filesystem snapshots (ZFS/Btrfs) for isolation
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let harness = RestTaskHarnessBuilder::new(scenario_path)
    ///     .working_copy_mode("overlay")
    ///     .build()
    ///     .await?;
    /// ```
    pub fn working_copy_mode(mut self, mode: impl Into<String>) -> Self {
        self.working_copy_mode = Some(mode.into());
        self
    }

    /// Set the ordered filesystem provider preferences for this workspace.
    pub fn snapshot_preference(mut self, providers: Vec<String>) -> Self {
        self.snapshot_preference = providers;
        self
    }

    /// Add an execution-scoped environment override for the REST task.
    ///
    /// The production executor applies these values to workspace provisioning
    /// and to the subsequently launched agent. This avoids process-global
    /// environment mutation in parallel matrix tests.
    pub fn agent_env_override(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.agent_env_overrides.push((name.into(), value.into()));
        self
    }

    /// Set the sandbox configuration for security isolation.
    ///
    /// Controls the security sandbox environment in which the agent executes,
    /// including network access, filesystem isolation, container/VM support,
    /// resource limits, and path restrictions.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use ah_config_types::sandbox::stable_test_sandbox_config;
    ///
    /// let mut sandbox = stable_test_sandbox_config();
    /// sandbox.allow_network = Some(false);
    ///
    /// let harness = RestTaskHarnessBuilder::new(scenario_path)
    ///     .sandbox_config(sandbox)
    ///     .build()
    ///     .await?;
    /// ```
    pub fn sandbox_config(mut self, config: SandboxConfig) -> Self {
        self.sandbox_config = Some(config);
        self
    }

    /// Set the git commit hash for workspace provisioning.
    ///
    /// Required by TaskExecutor for workspace provisioning when using
    /// DefaultServerDependencies. Should be the HEAD commit of the
    /// repository passed as workspace_path.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let harness = RestTaskHarnessBuilder::new(scenario_path)
    ///     .commit_hash("abc123def456")
    ///     .build()
    ///     .await?;
    /// ```
    pub fn commit_hash(mut self, hash: impl Into<String>) -> Self {
        self.commit_hash = Some(hash.into());
        self
    }

    /// Set the directory for component debug logs.
    ///
    /// When set, components write debug-level logs to files in this directory:
    /// - `mock-agent.log` - Mock agent logs (--log-level debug --log-file)
    /// - `agent-runtime.log` - `ah agent start` and request-capture logs
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let harness = RestTaskHarnessBuilder::new(scenario_path)
    ///     .log_dir("/tmp/test-logs")
    ///     .build()
    ///     .await?;
    /// ```
    pub fn log_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.log_dir = Some(dir.into());
        self
    }

    /// Run the session on `model` instead of the default (the LLM provider's
    /// model, else `test-model`). The cache-warmth estimate identifies a
    /// cache surface by the model, so a test of it names a real one.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model_override = Some(model.into());
        self
    }

    /// Install `clock` as the server's cache-warmth clock, so a test moves
    /// time past a cache deadline instead of waiting it out.
    /// Copy the isolated Agent Harbor home (`AH_HOME`: the recorder's state,
    /// the AHR recordings, each agent's managed home and native session
    /// files) into the log directory when the runtime shuts down. It is
    /// deleted with the harness, and a test that drives real agents through
    /// several recorders cannot otherwise be diagnosed without a rerun.
    pub fn preserve_ah_home(mut self) -> Self {
        self.preserve_ah_home = true;
        self
    }

    /// Adjust the server's configuration before the server is built: a test
    /// that needs a server feature the builder has no method for (the
    /// Manager: `manager_agent`, `manager_spawn`) sets it here. The server's
    /// `AppState` is then kept ([`RestTaskHarness::app_state`]), as the
    /// test configured the server in order to observe it.
    pub fn server_config(
        mut self,
        hook: impl Fn(&mut ServerConfig) + Send + Sync + 'static,
    ) -> Self {
        self.server_config_hook = Some(Arc::new(hook));
        self
    }

    pub fn warmth_clock(
        mut self,
        clock: Arc<dyn ah_rest_server::cache_warmth::WarmthClock>,
    ) -> Self {
        self.warmth_clock = Some(clock);
        self
    }

    /// Set LLM provider configuration for agent execution.
    ///
    /// When set, the REST server configures the agent with appropriate environment
    /// variables for the specified LLM provider (base URL, API key, etc.).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let llm_config = LlmProviderConfig {
    ///     api_style: Some("openai".to_string()),
    ///     base_url: "http://localhost:8000".to_string(),
    ///     api_key: "test-key".to_string(),
    ///     api_key_is_placeholder: false,
    ///     model: Some("gpt-4".to_string()),
    /// };
    ///
    /// let harness = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
    ///     .llm_provider(llm_config)
    ///     .build()
    ///     .await?;
    /// ```
    pub fn llm_provider(mut self, config: LlmProviderConfig) -> Self {
        self.llm_provider = Some(config);
        self
    }

    /// Run the harness's REST server against an explicit database URL instead
    /// of the default isolated SQLite `:memory:` database.
    ///
    /// The value becomes `ServerConfig::database_path` verbatim, so it takes
    /// any form that `Database::open` accepts — notably a
    /// `postgres://`/`postgresql://` URL, which routes the server's product
    /// catalogue through `recreate_and_migrate_postgres` and then serves every
    /// store from a real PostgreSQL pool
    /// (`crates/ah-local-db/src/connection.rs`, the non-SQLite branch of
    /// `Database::open`).
    ///
    /// # Why this knob exists
    ///
    /// `:memory:` is the right default for the matrix: it is fast, needs no
    /// external service and cannot leak rows between cells. But it also means
    /// that *no* harness test exercised the SQL dialect, the pool behaviour or
    /// the migration set that production actually runs on.
    ///
    /// # This is NOT the way to run a server on PostgreSQL
    ///
    /// A PostgreSQL URL passed here gives a server with **no** org-context
    /// authority, and `Database::begin_tenant_tx` fails closed on PostgreSQL
    /// without one, so every tenant-store operation is refused. That refusal is
    /// a real contract and TPWI M29 C1's third arm is its tripwire — which is
    /// the only reason this knob still accepts a PostgreSQL URL. A server meant
    /// to *serve* from PostgreSQL is configured through
    /// [`Self::prepared_postgres`].
    ///
    /// The caller owns the database's lifecycle. `Database::open` migrates the
    /// schema it finds, and drops-and-recreates a database a *retired*
    /// migration runner had migrated, so pass a database created for this one
    /// test rather than a long-lived one.
    pub fn database_url(mut self, url: impl Into<String>) -> Self {
        self.database_url = Some(url.into());
        self
    }

    /// Serve the harness's REST server from an **already-prepared PostgreSQL
    /// database** under the production organization-context authority.
    ///
    /// `serving_url` is a PostgreSQL DSN whose login is the role the server
    /// serves as, and choosing it is the caller's call rather than this
    /// builder's. The restricted request role that
    /// `ah_platform_api::test_support::prepare_request_login` provisions is what
    /// makes the platform's forced-RLS policies bind — but a harness server
    /// that runs the session ITSELF cannot serve under it, which TPWI M29 C1
    /// measured and recorded in its own module header; it passes the
    /// migration-capable identity instead, and that identity bypasses RLS. So
    /// this knob does not deliver RLS scoping on its own: a caller that needs
    /// the policies to bind must provision a restricted login and say so in its
    /// own text. `signer` is the production
    /// [`ah_platform_api::security::OrgContextSigner`], already bound to the
    /// database's security schema (`test_support::org_context_signer_for_names`).
    ///
    /// # Why the two arguments travel together
    ///
    /// Either one without the other is a configuration that cannot serve, so
    /// the builder refuses to let a caller name only one of them:
    ///
    /// - PostgreSQL without an authority: `Database::begin_tenant_tx` fails
    ///   closed (`crates/ah-local-db/src/connection.rs`), so every tenant-store
    ///   operation — including the `resolve_database_configuration` call that
    ///   `POST /api/v1/tasks` makes before writing anything — is refused.
    /// - an authority without PostgreSQL: on SQLite the signer's `establish` is
    ///   a documented no-op (`ah_platform_api::security::set_org_context`), so
    ///   it would assert nothing.
    ///
    /// Pass [`Self::database_url`] alone when the *refusal* is the subject under
    /// test.
    ///
    /// # It is the production authority, not a test double
    ///
    /// The value becomes `ServerConfig`'s
    /// `platform.org_context_signer`, which is the one field production reads
    /// `AH_ORG_CONTEXT_HMAC_KEY` into (`crates/ah-rest-server/src/main.rs`), and
    /// `DefaultServerDependencies::build` wraps it in the same
    /// `PlatformTenantTransactionContext` a hosted deployment uses. Only the key
    /// bytes and the schema name are the fixture's; the mechanism is the
    /// product's.
    ///
    /// # The caller owns the database
    ///
    /// The server connects with `Database::connect_existing_postgres` and runs
    /// no migration, so the schema — product catalog, security schema, roles and
    /// grants — must already be installed by `ah_migrate::run_migration` with
    /// `platform_names`. Pass a database created for one test: the
    /// cluster-global roles that migration creates need the symmetric teardown
    /// `ah_platform_api::test_support::HostedFixture` performs.
    pub fn prepared_postgres(
        mut self,
        serving_url: impl Into<String>,
        signer: ah_platform_api::security::OrgContextSigner,
    ) -> Self {
        self.database_url = Some(serving_url.into());
        self.org_context_signer = Some(signer);
        self
    }

    /// Enable multi-participant mode with an HS256 JWT secret + real tenant UUID.
    ///
    /// The server boots in `MultiTenant` deployment mode and validates bearer
    /// tokens, so [`RestTaskHarness::participant_client`] can mint per-participant
    /// JWTs the REAL `DefaultGranteeResolver` resolves against the workspace
    /// the merged org configuration. Leaving this unset keeps the single-user (auth-off)
    /// path unchanged.
    pub fn multi_participant_auth(
        mut self,
        jwt_secret: impl Into<String>,
        org_id: impl Into<String>,
    ) -> Self {
        self.jwt_secret = Some(jwt_secret.into());
        self.org_id = Some(org_id.into());
        self
    }

    /// Set a network-isolated sandbox profile.
    ///
    /// Convenience method that creates a sandbox configuration with network
    /// access disabled (loopback only).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let harness = RestTaskHarnessBuilder::new(scenario_path)
    ///     .sandbox_network_isolated()
    ///     .build()
    ///     .await?;
    /// ```
    pub fn sandbox_network_isolated(mut self) -> Self {
        let mut config = stable_test_sandbox_config();
        config.allow_network = Some(false);
        self.sandbox_config = Some(config);
        self
    }

    /// Set a sandbox profile that allows network access.
    ///
    /// Convenience method that creates a sandbox configuration with network
    /// access enabled via slirp4netns.
    pub fn sandbox_with_network(mut self) -> Self {
        let mut config = stable_test_sandbox_config();
        config.allow_network = Some(true);
        self.sandbox_config = Some(config);
        self
    }

    /// Set a sandbox profile that allows containers.
    ///
    /// Convenience method that creates a sandbox configuration allowing
    /// rootless containers inside the sandbox.
    pub fn sandbox_with_containers(mut self) -> Self {
        let mut config = stable_test_sandbox_config();
        config.containers = Some(true);
        self.sandbox_config = Some(config);
        self
    }

    /// Build the harness.
    ///
    /// For simulation mode, this loads the scenario file.
    /// For real agent mode, this configures the harness for real agent spawning.
    pub async fn build(self) -> Result<RestTaskHarness> {
        // Determine working directory
        let working_dir = self
            .working_dir
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        match &self.spawn_mode {
            SpawnMode::Simulation { scenario_path } => {
                // Load scenario for simulation mode
                let scenario =
                    Scenario::from_file(scenario_path).context("Failed to load scenario")?;

                let timeout = self.timeout.unwrap_or_else(|| Duration::from_secs(30));
                let prompt = self.prompt.unwrap_or_else(|| "Test scenario execution".to_string());

                Ok(RestTaskHarness {
                    scenario: Some(scenario),
                    spawn_mode: self.spawn_mode,
                    agent_software: self.agent_software,
                    working_dir,
                    source_path: None,
                    worktree_path: None,
                    timeout,
                    prompt,
                    working_copy_mode: Some(
                        self.working_copy_mode.unwrap_or_else(|| "in_place".into()),
                    ),
                    snapshot_preference: self.snapshot_preference,
                    agent_env_overrides: self.agent_env_overrides,
                    sandbox_config: self.sandbox_config,
                    commit_hash: self.commit_hash,
                    log_dir: self.log_dir,
                    llm_provider: self.llm_provider,
                    database_url: self.database_url,
                    org_context_signer: self.org_context_signer.clone(),
                    server_addr: None,
                    abort_handles: Vec::new(),
                    rest_client: None,
                    task_manager: None,
                    session_id: None,
                    task_id: None,
                    all_events: Vec::new(),
                    last_stop_reason: None,
                    _isolated_agent_harbor: None,
                    jwt_secret: self.jwt_secret.clone(),
                    org_id: self.org_id.clone(),
                    owner_participant_id: None,
                    participants: HashMap::new(),
                    app_state: None,
                    task_controller_override: self.task_controller_override,
                    model_override: self.model_override.clone(),
                    warmth_clock: self.warmth_clock.clone(),
                    server_config_hook: self.server_config_hook.clone(),
                    preserve_ah_home: self.preserve_ah_home,
                    mount_path: None,
                })
            }
            SpawnMode::RealAgent {
                timeout: mode_timeout,
                ..
            } => {
                // Real agent mode - no scenario file needed
                let timeout = self.timeout.unwrap_or(*mode_timeout);
                let prompt = self.prompt.ok_or_else(|| {
                    anyhow::anyhow!("Real agent mode requires a prompt - use .prompt() to set one")
                })?;

                Ok(RestTaskHarness {
                    scenario: None,
                    spawn_mode: self.spawn_mode,
                    agent_software: self.agent_software,
                    working_dir,
                    source_path: None,
                    worktree_path: None,
                    timeout,
                    prompt,
                    working_copy_mode: Some(
                        self.working_copy_mode.unwrap_or_else(|| "in_place".into()),
                    ),
                    snapshot_preference: self.snapshot_preference,
                    agent_env_overrides: self.agent_env_overrides,
                    sandbox_config: self.sandbox_config,
                    commit_hash: self.commit_hash,
                    log_dir: self.log_dir,
                    llm_provider: self.llm_provider,
                    database_url: self.database_url,
                    org_context_signer: self.org_context_signer.clone(),
                    server_addr: None,
                    abort_handles: Vec::new(),
                    rest_client: None,
                    task_manager: None,
                    session_id: None,
                    task_id: None,
                    all_events: Vec::new(),
                    last_stop_reason: None,
                    _isolated_agent_harbor: None,
                    jwt_secret: self.jwt_secret.clone(),
                    org_id: self.org_id.clone(),
                    owner_participant_id: None,
                    participants: HashMap::new(),
                    app_state: None,
                    task_controller_override: self.task_controller_override,
                    model_override: self.model_override.clone(),
                    warmth_clock: self.warmth_clock.clone(),
                    server_config_hook: self.server_config_hook.clone(),
                    preserve_ah_home: self.preserve_ah_home,
                    mount_path: None,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::TempDir;

    fn scenarios_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests")
            .join("scenarios")
    }

    #[test]
    fn isolated_agent_harbor_env_points_recordings_under_ah_home() -> Result<()> {
        let env = IsolatedAgentHarborEnv::new()?;
        let overrides = env.env_overrides();
        let ah_home = overrides
            .iter()
            .find_map(|(key, value)| (key == "AH_HOME").then_some(Path::new(value)))
            .context("AH_HOME override should be present")?;
        let test_home = overrides
            .iter()
            .find_map(|(key, value)| (key == "_AH_TEST_HOME").then_some(Path::new(value)))
            .context("_AH_TEST_HOME override should be present")?;

        assert!(
            ah_home.is_dir(),
            "AH_HOME should exist: {}",
            ah_home.display()
        );
        assert!(
            test_home.is_dir(),
            "_AH_TEST_HOME should exist: {}",
            test_home.display()
        );
        assert_eq!(
            overrides
                .iter()
                .find_map(|(key, value)| (key == "AH_DAEMON_PID_FILE").then_some(value.as_str())),
            Some(env.daemon_pid_file.to_str().context("UTF-8 daemon PID path")?),
            "an inherited suite-level PID file must not escape the harness namespace"
        );
        assert_eq!(
            overrides.iter().find_map(|(key, value)| {
                (key == "AH_DAEMON_CONTROL_SOCK").then_some(value.as_str())
            }),
            Some(env.daemon_control_sock.to_str().context("UTF-8 daemon control socket path")?),
            "an inherited suite-level control socket must not escape the harness namespace"
        );
        assert_eq!(
            overrides
                .iter()
                .find_map(|(key, value)| (key == "AH_DAEMON_DB_PATH").then_some(value.as_str())),
            Some(env.daemon_db_path.to_str().context("UTF-8 daemon database path")?),
            "an inherited suite-level daemon database must not escape the harness namespace"
        );
        assert_eq!(
            overrides
                .iter()
                .find_map(|(key, value)| (key == "AH_SOCKET_DIR").then_some(value.as_str())),
            Some(env.socket_dir.to_str().context("UTF-8 socket directory path")?),
            "session sockets must be scoped to the same disposable harness namespace"
        );
        assert!(env.socket_dir.is_dir());
        assert!(env.daemon_control_sock.parent().is_some_and(Path::is_dir));
        assert_eq!(env.recordings_dir(), ah_home.join("recordings"));
        Ok(())
    }

    /// Tests RestTaskHarness builder sets timeout and working directory in simulation mode.
    #[tokio::test]
    async fn test_rest_task_harness_simulation_mode() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = RestTaskHarnessBuilder::new(scenario_path)
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(10))
            .build()
            .await?;

        assert_eq!(harness.timeout(), Duration::from_secs(10));
        assert!(harness.working_dir.exists());
        assert!(harness.spawn_mode().is_simulation());

        Ok(())
    }

    /// Tests RestTaskHarness builder for real agent mode.
    #[tokio::test]
    async fn test_rest_task_harness_real_agent_mode() -> Result<()> {
        let temp_dir = TempDir::new()?;

        let harness = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(120))
            .prompt("Write hello world to test.txt")
            .build()
            .await?;

        assert_eq!(harness.timeout(), Duration::from_secs(120));
        assert!(harness.working_dir.exists());
        assert!(harness.spawn_mode().is_real_agent());
        assert_eq!(harness.prompt, "Write hello world to test.txt");

        Ok(())
    }

    #[tokio::test]
    async fn native_agent_choice_does_not_route_through_acp() -> Result<()> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("acp-client-runs-scenario")
            .join("rest-task-harness");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "native-agent-choice-does-not-route-through-acp-{}.log",
            uuid::Uuid::new_v4()
        ));
        let temp_dir = TempDir::new()?;
        let provider = LlmProviderConfig {
            api_style: ah_rest_api_contract::LlmApiStyle::OpenAi,
            base_url: "http://127.0.0.1:43123".parse()?,
            api_key: "test-api-key".to_string(),
            api_key_is_placeholder: false,
            model: Some("agent-harbor-test".to_string()),
        };
        let harness = RestTaskHarnessBuilder::new_real_agent("agy")
            .agent_software(AgentSoftware::AntiGravity)
            .working_dir(temp_dir.path().to_path_buf())
            .prompt("exercise the native REST launch path")
            .llm_provider(provider)
            .build()
            .await?;
        let choice = harness.build_agent_choice()?;
        std::fs::write(&log_path, format!("agent choice: {choice:#?}\n"))?;

        assert_eq!(
            choice.agent.software,
            AgentSoftware::AntiGravity,
            "the REST request must preserve native agent identity; log: {}",
            log_path.display()
        );
        assert_eq!(choice.model, "agent-harbor-test");
        assert!(
            choice.acp_stdio_launch_command.is_none(),
            "native-only agents must not be wrapped in the ACP bridge; log: {}",
            log_path.display()
        );

        Ok(())
    }

    #[tokio::test]
    async fn shutdown_diagnostics_preserve_isolated_session_recording() -> Result<()> {
        let workspace = TempDir::new()?;
        let log_dir = workspace.path().join("cell-logs");
        let session_id = uuid::Uuid::new_v4().to_string();
        let isolated_env = IsolatedAgentHarborEnv::new()?;
        let dated_recordings = isolated_env.recordings_dir().join("2026/08");
        std::fs::create_dir_all(&dated_recordings)?;
        let source = dated_recordings.join(format!("{session_id}.ahr"));
        std::fs::write(&source, b"synthetic-ahr-diagnostic")?;
        let antigravity_log = isolated_env.antigravity_log_path(Some(&session_id));
        std::fs::create_dir_all(
            antigravity_log.parent().context("AntiGravity log path must have a parent")?,
        )?;
        std::fs::write(&antigravity_log, b"synthetic-antigravity-diagnostic")?;
        std::fs::write(
            isolated_env.antigravity_log_path(None),
            b"stale-shared-antigravity-diagnostic",
        )?;
        let native_session_id = uuid::Uuid::new_v4().to_string();
        let native_state = isolated_env.antigravity_state_dir();
        let native_logs = native_state
            .join("brain")
            .join(&native_session_id)
            .join(".system_generated/logs");
        std::fs::create_dir_all(&native_logs)?;
        std::fs::write(
            native_state.join("history.jsonl"),
            b"{\"display\":\"preserve diagnostics\"}\n",
        )?;
        std::fs::create_dir_all(native_state.join("cache"))?;
        std::fs::write(
            native_state.join("cache/conversation_metadata.json"),
            b"{\"conversations\":{}}\n",
        )?;
        std::fs::write(
            native_logs.join("transcript.jsonl"),
            b"{\"type\":\"USER_INPUT\"}\n",
        )?;
        std::fs::write(
            native_logs.join("transcript_full.jsonl"),
            b"{\"type\":\"USER_INPUT\",\"full\":true}\n",
        )?;
        let project_id = uuid::Uuid::new_v4().to_string();
        let project_path = isolated_env
            .antigravity_gemini_dir()
            .join("config/projects")
            .join(format!("{project_id}.json"));
        std::fs::create_dir_all(project_path.parent().context("project parent")?)?;
        std::fs::write(&project_path, b"{\"projectResources\":{}}\n")?;
        let conversation_db =
            native_state.join("conversations").join(format!("{native_session_id}.db"));
        std::fs::create_dir_all(conversation_db.parent().context("conversation DB parent")?)?;
        std::fs::write(&conversation_db, b"synthetic-conversation-database")?;

        let mut harness = RestTaskHarnessBuilder::new_real_agent("agy")
            .working_dir(workspace.path().to_path_buf())
            .prompt("preserve diagnostics")
            .log_dir(&log_dir)
            .build()
            .await?;
        harness.session_id = Some(session_id.clone());
        harness._isolated_agent_harbor = Some(isolated_env);

        let preserved = harness
            .persist_session_recording()?
            .context("the finalized recording should be found")?;
        assert_eq!(preserved, log_dir.join(format!("{session_id}.ahr")));
        assert_eq!(std::fs::read(&preserved)?, b"synthetic-ahr-diagnostic");
        let preserved_antigravity = harness
            .persist_antigravity_log()?
            .context("the AntiGravity diagnostic log should be found")?;
        assert_eq!(preserved_antigravity, log_dir.join("antigravity.log"));
        assert_eq!(
            std::fs::read(&preserved_antigravity)?,
            b"synthetic-antigravity-diagnostic"
        );
        let preserved_native = harness.persist_antigravity_native_sessions()?;
        assert_eq!(preserved_native.len(), 5);
        assert_eq!(
            std::fs::read(log_dir.join("antigravity-native/history.jsonl"))?,
            b"{\"display\":\"preserve diagnostics\"}\n"
        );
        assert_eq!(
            std::fs::read(log_dir.join("antigravity-native/conversation_metadata.json"))?,
            b"{\"conversations\":{}}\n"
        );
        assert_eq!(
            std::fs::read(
                log_dir
                    .join("antigravity-native")
                    .join(&native_session_id)
                    .join("transcript.jsonl")
            )?,
            b"{\"type\":\"USER_INPUT\"}\n"
        );
        assert_eq!(
            std::fs::read(
                log_dir.join("antigravity-native/projects").join(format!("{project_id}.json"))
            )?,
            b"{\"projectResources\":{}}\n"
        );
        assert!(
            !log_dir
                .join("antigravity-native/conversations")
                .join(format!("{native_session_id}.db"))
                .exists(),
            "a live SQLite database must not be copied without an online backup"
        );

        Ok(())
    }

    #[tokio::test]
    async fn rest_harness_preserves_snapshot_daemon_override() -> Result<()> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("acp-client-runs-scenario")
            .join("rest-task-harness");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "rest-harness-preserves-snapshot-daemon-override-{}.log",
            uuid::Uuid::new_v4()
        ));
        let temp_dir = TempDir::new()?;
        let socket = "/run/agentharborfs/preflighted-zfs.sock";

        let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
            .working_dir(temp_dir.path().to_path_buf())
            .prompt("test daemon forwarding")
            .agent_env_override("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket)
            .build()
            .await?;
        std::fs::write(
            &log_path,
            format!("execution environment: {:?}\n", harness.agent_env_overrides),
        )?;

        assert_eq!(
            harness.agent_env_overrides,
            vec![(
                "AH_FS_SNAPSHOTS_DAEMON_SOCKET".to_string(),
                socket.to_string()
            )],
            "the exact preflighted socket must reach ServerConfig; log: {}",
            log_path.display()
        );

        Ok(())
    }

    /// Tests that real agent mode requires a prompt.
    #[tokio::test]
    async fn test_real_agent_mode_requires_prompt() {
        let temp_dir = TempDir::new().unwrap();

        let result = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("requires a prompt"));
    }

    /// Tests SpawnMode enum properties.
    #[test]
    fn test_spawn_mode_properties() {
        // Test simulation mode
        let sim_mode = SpawnMode::simulation(PathBuf::from("test.yaml"));
        assert!(sim_mode.is_simulation());
        assert!(!sim_mode.is_real_agent());
        assert_eq!(sim_mode.timeout(), Duration::from_secs(30));

        // Test real agent mode
        let real_mode = SpawnMode::real_agent("opencode-local acp", Duration::from_secs(120));
        assert!(!real_mode.is_simulation());
        assert!(real_mode.is_real_agent());
        assert_eq!(real_mode.timeout(), Duration::from_secs(120));

        // Test mock_agent_real
        let mock_real = SpawnMode::mock_agent_real(Duration::from_secs(60));
        assert!(mock_real.is_real_agent());
        assert_eq!(mock_real.timeout(), Duration::from_secs(60));
    }

    #[test]
    fn grok_real_agent_mode_uses_grok_model() -> Result<()> {
        let command = AcpLaunchCommand::from_command_string("grok agent stdio")
            .map_err(anyhow::Error::msg)?;

        assert_eq!(
            model_for_acp_launch_command(&command),
            config_gen::GROK_TEST_MODEL_ID,
            "Grok ACP rejects the generic test-model before making LLM proxy requests"
        );

        Ok(())
    }

    /// Tests ensure_server_started sets server_addr after startup.
    #[tokio::test]
    async fn test_rest_server_spawning() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let mut harness = RestTaskHarnessBuilder::new(scenario_path)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        // Ensure server starts
        harness.ensure_server_started().await?;

        assert!(harness.server_addr.is_some());
        info!("Server started on: {:?}", harness.server_addr);

        // Cleanup
        harness.cleanup().await?;

        Ok(())
    }
}
