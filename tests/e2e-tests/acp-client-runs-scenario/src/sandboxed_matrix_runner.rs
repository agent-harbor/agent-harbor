// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandboxed Matrix Runner for E2E Tests.
//!
//! This module extends the matrix testing infrastructure to support running
//! scenarios across multiple dimensions:
//! - Agent types (OpenCode, Codex, MockAgent)
//! - Working copy modes (in_place, git_worktree, overlay, snapshot)
//! - Sandbox profiles (Disabled, NetworkIsolated, WithNetwork, WithContainers)
//!
//! # Architecture
//!
//! The sandboxed matrix runner combines:
//! - `AcpClientHarness` for scenario execution with real file operations
//! - `FsVerifier` for filesystem isolation verification
//! - `SandboxVerifier` for sandbox property verification
//! - `TestFilesystemCapabilities` for mode availability detection
//!
//! # Real File Operations
//!
//! This module uses `AcpClientHarness` with two-phase construction to handle
//! conflicting threading requirements:
//!
//! 1. **Phase 1 (outside LocalSet)**: `prepare()` spawns the agent and obtains
//!    stdin/stdout handles using `block_in_place`
//! 2. **Phase 2 (inside LocalSet)**: `connect()` establishes the ACP connection
//!    using `spawn_local` for the !Send ACP futures
//!
//! This enables:
//! - Spawning mock-agent as a real process
//! - Connecting via ACP protocol over stdin/stdout
//! - Actually executing file write/read operations on disk
//! - Genuine verification of filesystem isolation
//!
//! See `run_scenario_harness()` for implementation details.
//!
//! # Execution Modes
//!
//! The runner supports two execution modes:
//!
//! - **DirectAcp** (default): Spawns mock-agent directly and communicates via ACP over
//!   stdin/stdout. Faster but doesn't test the REST server integration.
//!
//! - **RestApi**: Uses the REST server with `--acp-agent-cmd` to spawn the agent.
//!   Tests the full REST API → TaskExecutor → ACP bridge → agent flow.
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::sandboxed_matrix_runner::{
//!     ExecutionMode, SandboxedMatrixConfig, run_sandboxed_matrix_test,
//! };
//!
//! let config = SandboxedMatrixConfig {
//!     agents: vec![AgentType::OpenCode, AgentType::MockAgent],
//!     working_copy_modes: vec!["in_place", "git_worktree"],
//!     sandbox_profiles: vec![SandboxProfile::Disabled, SandboxProfile::NetworkIsolated],
//!     execution_mode: ExecutionMode::RestApi, // Use REST API path
//!     ..Default::default()
//! };
//!
//! let results = run_sandboxed_matrix_test(&scenario_path, &config).await?;
//! assert!(results.has_passes());
//! ```

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
// Only used by the Linux-only `sandbox_reachable_host_ipv4` route probe below;
// gate the import so macOS/Windows builds don't flag it as unused.
#[cfg(target_os = "linux")]
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::agent_types::AgentType;
use crate::config_gen;
use crate::fs_verification::{FsVerificationResult, FsVerifier};
use crate::native_tui_harness::NativeTuiHarnessBuilder;
use crate::orchestrator::TestOrchestrator;
use crate::rest_task_harness::RestTaskHarnessBuilder;
use crate::sandbox_verification::{SandboxVerificationResult, SandboxVerifier};
use crate::test_filesystem_detection::{SandboxProfile, TestFilesystemCapabilities};
use crate::test_harness::{TestEvent, TestHarness};

use ah_core::agent_paths::{
    GOOSE_PATH_ROOT_ENV_VAR, goose_isolated_home_env, goose_isolated_path_root,
};
use ah_domain_types::AgentSoftware;
use ah_rest_api_contract::{LlmApiStyle, LlmProviderConfig};

/// Select a host address that a slirp-backed sandbox can reach. UDP `connect`
/// only asks the kernel which local address it would route from; it sends no
/// packet and therefore remains hermetic.
#[cfg(target_os = "linux")]
fn sandbox_reachable_host_ipv4() -> Result<Ipv4Addr> {
    let socket =
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).context("bind route-probe UDP socket")?;
    socket
        .connect((Ipv4Addr::new(192, 0, 2, 1), 9))
        .context("select host route for sandbox proxy")?;
    let SocketAddr::V4(local) = socket.local_addr().context("read route-probe address")? else {
        anyhow::bail!("route probe unexpectedly selected an IPv6 address");
    };
    let ip = *local.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        anyhow::bail!("route probe did not find a sandbox-reachable host IPv4 address: {ip}");
    }
    Ok(ip)
}

/// File bytes captured after a REST task reaches a terminal state but before
/// its explicitly owned workspace is released.
#[derive(Debug, Clone)]
struct CapturedFilesystemEvidence {
    marker_content: Option<Vec<u8>>,
    seed_content: Vec<u8>,
    marker_expected: bool,
}

fn scenario_expects_marker_edit(scenario: &ah_scenario_format::Scenario) -> bool {
    const MARKER: &str = ".fs_test_marker";

    scenario.timeline.iter().any(|tagged| {
        let ah_scenario_format::TimelineEvent::AgentEdits { agent_edits, .. } = &tagged.event
        else {
            return false;
        };
        match agent_edits {
            ah_scenario_format::AgentEditsData::Simple(edit) => edit.path == MARKER,
            ah_scenario_format::AgentEditsData::Extended(edits) => {
                edits.files.iter().any(|edit| edit.path == MARKER)
            }
        }
    })
}

fn capture_live_filesystem_evidence(
    workspace: &Path,
    marker_expected: bool,
) -> Result<CapturedFilesystemEvidence> {
    let marker_path = workspace.join(".fs_test_marker");
    let marker_content = match std::fs::read(&marker_path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "read marker from live isolated workspace {}",
                    workspace.display()
                )
            });
        }
    };
    let seed_content = std::fs::read(workspace.join(".seed_file")).with_context(|| {
        format!(
            "read seed from live isolated workspace {}",
            workspace.display()
        )
    })?;

    info!(
        workspace = %workspace.display(),
        marker_present = marker_content.is_some(),
        "Captured live isolated-workspace evidence before REST cleanup"
    );
    Ok(CapturedFilesystemEvidence {
        marker_content,
        seed_content,
        marker_expected,
    })
}

fn verify_captured_filesystem_evidence(
    verifier: &FsVerifier,
    events: &[TestEvent],
    evidence: &CapturedFilesystemEvidence,
) -> FsVerificationResult {
    const MARKER: &str = ".fs_test_marker";
    const SEED: &str = ".seed_file";
    const EXPECTED_SEED_CONTENT: &[u8] = b"seeded_content=test";

    let mut result = FsVerificationResult::new();
    result.cleanup_ok = true;

    let expected_marker_edit = evidence.marker_expected || events.iter().any(|event| {
        matches!(
            event,
            TestEvent::FileEdit { path, .. }
                if path == MARKER || Path::new(path).file_name().is_some_and(|name| name == MARKER)
        )
    });

    match evidence.marker_content.as_deref() {
        Some(content) => {
            result.messages.push(format!(
                "Marker '{MARKER}' was captured from the live isolated workspace ({} bytes)",
                content.len()
            ));
            let source_marker = verifier.source_path().join(MARKER);
            if source_marker.exists() {
                result.errors.push(format!(
                    "ISOLATION VIOLATION: Marker '{MARKER}' leaked to source at {}",
                    source_marker.display()
                ));
            } else {
                result.write_isolation_ok = true;
                result.messages.push(format!(
                    "Marker '{MARKER}' correctly absent from source: {}",
                    source_marker.display()
                ));
            }
        }
        None if expected_marker_edit => result.errors.push(format!(
            "Marker '{MARKER}' was reported as edited but was not captured from the isolated workspace"
        )),
        None => {
            result.write_isolation_ok = true;
            result
                .messages
                .push("Read-only scenario: write isolation not applicable".to_string());
        }
    }

    if evidence.seed_content == EXPECTED_SEED_CONTENT {
        match std::fs::read(verifier.source_path().join(SEED)) {
            Ok(source_content) if source_content == EXPECTED_SEED_CONTENT => {
                result.read_through_ok = true;
                result.messages.push(format!(
                "Seed '{SEED}' retained its expected bytes in both source and captured isolated workspace"
                ));
            }
            Ok(source_content) => result.errors.push(format!(
                "Source seed '{SEED}' changed: expected {} bytes, found {} bytes",
                EXPECTED_SEED_CONTENT.len(),
                source_content.len()
            )),
            Err(error) => {
                result.errors.push(format!("Source seed '{SEED}' is not readable: {error}"))
            }
        }
    } else {
        result.errors.push(format!(
            "Captured isolated-workspace seed '{SEED}' has unexpected content: expected {} bytes, found {} bytes",
            EXPECTED_SEED_CONTENT.len(),
            evidence.seed_content.len()
        ));
    }

    info!("Captured filesystem verification: {}", result.summary());
    result
}

fn matrix_acp_agent_command(
    agent: AgentType,
    opencode_config_path: Option<&Path>,
    proxy_base_url: &str,
) -> String {
    if agent == AgentType::OpenCode {
        let config_path =
            opencode_config_path.expect("OpenCode matrix command requires generated config path");
        return config_gen::opencode_acp_launch_command(config_path).to_command_string();
    }

    if agent == AgentType::Codex {
        let base_url = format!("{}/v1", proxy_base_url.trim_end_matches('/'));
        let provider = format!(
            "model_providers.agent_harbor={{ name = \"agent_harbor\", base_url = \"{base_url}\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}"
        );
        return [
            "codex-acp".to_string(),
            "-c".to_string(),
            format!("openai_base_url=\"{base_url}\""),
            "-c".to_string(),
            provider,
            "-c".to_string(),
            "model_provider=\"agent_harbor\"".to_string(),
        ]
        .into_iter()
        .map(|arg| shell_escape::escape(arg.into()).into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    }

    let args = agent.acp_args();
    if args.is_empty() {
        agent.binary_name().to_string()
    } else {
        format!("{} {}", agent.binary_name(), args.join(" "))
    }
}

/// Build a per-cell user environment for real agents launched through REST.
///
/// The REST path launches an `ah` wrapper before the third-party agent, so the
/// direct launcher's command-local HOME overrides do not apply. Without these
/// explicit executor overrides, agents can consume developer credentials and
/// version-specific configuration from the real user home, making the matrix
/// non-hermetic and potentially sending fixture prompts to production APIs.
fn hermetic_real_agent_env(agent: AgentType, source_path: &Path) -> Result<Vec<(String, String)>> {
    let home = source_path.join(".ah-test-agent-home").join(agent.binary_name());
    let xdg_config = home.join(".config");
    let xdg_data = home.join(".local/share");
    std::fs::create_dir_all(&xdg_config)
        .with_context(|| format!("create hermetic agent config home {}", xdg_config.display()))?;
    std::fs::create_dir_all(&xdg_data)
        .with_context(|| format!("create hermetic agent data home {}", xdg_data.display()))?;

    let mut env = vec![
        ("HOME".to_string(), home.to_string_lossy().into_owned()),
        (
            "USERPROFILE".to_string(),
            home.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CONFIG_HOME".to_string(),
            xdg_config.to_string_lossy().into_owned(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            xdg_data.to_string_lossy().into_owned(),
        ),
    ];

    if agent == AgentType::Codex {
        let codex_home = home.join(".codex");
        std::fs::create_dir_all(&codex_home)
            .with_context(|| format!("create hermetic CODEX_HOME {}", codex_home.display()))?;
        env.push((
            "CODEX_HOME".to_string(),
            codex_home.to_string_lossy().into_owned(),
        ));
    }

    if agent == AgentType::ClaudeCode {
        env.push((
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
            "1".to_string(),
        ));
        if std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none() {
            if let Some(path) = crate::agent_launcher::find_compatible_claude_binary() {
                env.push((
                    "CLAUDE_CODE_EXECUTABLE".to_string(),
                    path.to_string_lossy().into_owned(),
                ));
            }
        }
    }

    if agent == AgentType::Goose {
        // REST matrix cells launch an explicit ACP command, bypassing the
        // production Goose launcher that normally supplies these overrides.
        // Publish the complete cross-platform contract here and replace the
        // higher-priority GOOSE_PATH_ROOT with a cell-owned root.
        for (key, path) in goose_isolated_home_env(&home) {
            let value = path.to_string_lossy().into_owned();
            if let Some((_, configured)) = env.iter_mut().find(|(name, _)| name == key) {
                *configured = value;
            } else {
                env.push((key.to_string(), value));
            }
        }
        env.push((
            GOOSE_PATH_ROOT_ENV_VAR.to_string(),
            goose_isolated_path_root(&home).to_string_lossy().into_owned(),
        ));

        // Goose 1.28 starts an auxiliary model request to name each session.
        // The simple-text fixture deliberately has one response, so that
        // background request would race the actual prompt for it.
        env.push((
            "GOOSE_DISABLE_SESSION_NAMING".to_string(),
            "true".to_string(),
        ));
        env.push((
            "GOOSE_PROVIDER_SKIP_BACKOFF".to_string(),
            "true".to_string(),
        ));
    }

    Ok(env)
}

fn hermetic_antigravity_request_capture_routes(backend: &str) -> String {
    AgentSoftware::AntiGravity
        .provider_model()
        .connect_redirect_hosts()
        .iter()
        // The scenario server is the unconditional upstream in hermetic cells.
        // Using it only as the inference backend would leave any newly added
        // bootstrap path pointed at Google until the proxy learned to classify
        // that path, turning a deterministic fixture failure into a firewall
        // timeout.
        .map(|provider_host| format!("{}={backend}", provider_host.host))
        .collect::<Vec<_>>()
        .join(";")
}

/// Execution mode for running scenarios.
///
/// Controls how scenarios are executed in the matrix tests.
/// All three modes are comparable in execution time when running the same scenarios.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionMode {
    /// Direct ACP mode - spawn mock-agent directly and communicate via ACP.
    ///
    /// Tests the ACP protocol with mock-agent but not REST server integration.
    #[default]
    DirectAcp,

    /// REST API mode - use the REST server with `--acp-agent-cmd`.
    ///
    /// This tests the full flow:
    /// REST API → TaskExecutor → ACP bridge → agent
    ///
    /// Enables testing of:
    /// - Sandbox configuration via REST API
    /// - Working copy mode configuration via REST API
    /// - Full event streaming via SSE
    RestApi,

    /// Native TUI mode - spawn agent in native terminal mode with LLM API Proxy.
    ///
    /// This tests the agent's native terminal interface:
    /// LLM API Proxy → Agent (Native TUI) → Session File → Events
    ///
    /// Enables testing of:
    /// - Native agent behavior without ACP protocol
    /// - Session file event capture
    /// - Real terminal I/O patterns
    ///
    /// Note: Sandbox and working copy modes work with NativeTUI but require
    /// the agent to be started within the configured environment.
    NativeTui,
}

/// Configuration for sandboxed matrix testing.
#[derive(Debug, Clone)]
pub struct SandboxedMatrixConfig {
    /// Agent types to test with.
    pub agents: Vec<AgentType>,

    /// Working copy modes to test with.
    ///
    /// Valid values: "in_place", "git_worktree", "overlay", "snapshot"
    pub working_copy_modes: Vec<String>,

    /// Sandbox profiles to test with.
    pub sandbox_profiles: Vec<SandboxProfile>,

    /// Timeout for each cell execution.
    pub timeout: Duration,

    /// Execution modes for running scenarios.
    ///
    /// When multiple modes are specified, each cell runs with each mode,
    /// adding another dimension to the test matrix.
    ///
    /// - `DirectAcp`: Spawn mock-agent directly (tests ACP protocol only)
    /// - `RestApi`: Use REST server with --acp-agent-cmd (full integration test)
    /// - `NativeTui`: Spawn agent in native TUI mode via LLM API Proxy
    ///
    /// Note: MockAgent only supports DirectAcp and RestApi modes.
    /// Real agents support all three modes.
    pub execution_modes: Vec<ExecutionMode>,

    /// Ordered filesystem snapshot provider preferences forwarded through the
    /// REST workspace contract. Empty preserves the server's default provider.
    pub snapshot_preference: Vec<String>,

    /// Base directory for logs.
    ///
    /// When set, each invocation creates a unique run directory, then each cell
    /// creates a subdirectory named after the configuration:
    /// `{log_dir}/run-{uuid}/{agent}_{mode}_{profile}_{exec_mode}/`
    ///
    /// Components write debug-level logs to files within this directory:
    /// - `mock-agent.log` - Mock agent logs
    /// - `agent-runtime.log` - `ah agent start` and request-capture logs
    /// - `llm-api-proxy-requests.jsonl` - LLM API Proxy request/response logs
    ///
    /// On test failure, the log directory path is printed for debugging.
    pub log_dir: Option<PathBuf>,
}

impl Default for SandboxedMatrixConfig {
    fn default() -> Self {
        Self {
            agents: vec![AgentType::MockAgent],
            working_copy_modes: vec!["in_place".to_string(), "git_worktree".to_string()],
            sandbox_profiles: vec![SandboxProfile::Disabled],
            timeout: Duration::from_secs(60),
            // Default to DirectAcp for backwards compatibility
            execution_modes: vec![ExecutionMode::DirectAcp],
            snapshot_preference: Vec::new(),
            log_dir: None,
        }
    }
}

impl SandboxedMatrixConfig {
    /// Create a new configuration with the specified agents.
    pub fn with_agents(mut self, agents: Vec<AgentType>) -> Self {
        self.agents = agents;
        self
    }

    /// Add working copy modes based on detected capabilities.
    pub fn with_detected_modes(mut self, caps: &TestFilesystemCapabilities) -> Self {
        self.working_copy_modes =
            caps.available_working_copy_modes().into_iter().map(String::from).collect();
        self
    }

    /// Add a specific working copy mode.
    pub fn with_mode(mut self, mode: impl Into<String>) -> Self {
        self.working_copy_modes.push(mode.into());
        self
    }

    /// Add a sandbox profile.
    pub fn with_sandbox_profile(mut self, profile: SandboxProfile) -> Self {
        self.sandbox_profiles.push(profile);
        self
    }

    /// Set the timeout for each cell.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set a single execution mode (replaces existing modes).
    ///
    /// - `DirectAcp`: Spawn mock-agent directly (tests ACP protocol only)
    /// - `RestApi`: Use REST server with --acp-agent-cmd (full integration test)
    /// - `NativeTui`: Spawn agent in native TUI mode via LLM API Proxy
    pub fn with_execution_mode(mut self, mode: ExecutionMode) -> Self {
        self.execution_modes = vec![mode];
        self
    }

    /// Set multiple execution modes (adds another dimension to the matrix).
    pub fn with_execution_modes(mut self, modes: Vec<ExecutionMode>) -> Self {
        self.execution_modes = modes;
        self
    }

    /// Add REST API execution mode to the matrix.
    ///
    /// This tests the full flow:
    /// REST API → TaskExecutor → ACP bridge → agent
    pub fn with_rest_api(mut self) -> Self {
        if !self.execution_modes.contains(&ExecutionMode::RestApi) {
            self.execution_modes.push(ExecutionMode::RestApi);
        }
        self
    }

    /// Add Native TUI execution mode to the matrix.
    ///
    /// This tests the agent's native terminal interface:
    /// LLM API Proxy → Agent (Native TUI) → Session File → Events
    pub fn with_native_tui(mut self) -> Self {
        if !self.execution_modes.contains(&ExecutionMode::NativeTui) {
            self.execution_modes.push(ExecutionMode::NativeTui);
        }
        self
    }

    /// Set all supported execution modes for comprehensive testing.
    ///
    /// This includes DirectAcp, RestApi, and NativeTui.
    /// Note: NativeTui mode is skipped for MockAgent as it doesn't support native mode.
    pub fn with_all_execution_modes(mut self) -> Self {
        self.execution_modes = vec![
            ExecutionMode::DirectAcp,
            ExecutionMode::RestApi,
            ExecutionMode::NativeTui,
        ];
        self
    }

    /// Set the base directory for component logs.
    ///
    /// When set, each matrix cell creates a subdirectory with debug-level logs:
    /// - `mock-agent.log` - Mock agent logs
    /// - `agent-runtime.log` - `ah agent start` and request-capture logs
    /// - `llm-api-proxy-requests.jsonl` - LLM API Proxy request/response logs
    ///
    /// On test failure, the log directory path is printed for debugging.
    pub fn with_log_dir(mut self, log_dir: impl Into<PathBuf>) -> Self {
        self.log_dir = Some(log_dir.into());
        self
    }

    /// Get the total number of cells in the matrix.
    ///
    /// This is agents × working_copy_modes × sandbox_profiles × execution_modes.
    pub fn total_cells(&self) -> usize {
        self.agents.len()
            * self.working_copy_modes.len()
            * self.sandbox_profiles.len()
            * self.execution_modes.len()
    }
}

/// Outcome of a single matrix cell execution.
#[derive(Debug, Clone)]
pub enum CellOutcome {
    /// Cell passed all verifications.
    Passed,
    /// Cell was skipped (unavailable mode or agent).
    Skipped { reason: String },
    /// Cell failed verification.
    Failed { error: String },
}

impl CellOutcome {
    /// Check if this outcome is a pass.
    pub fn is_passed(&self) -> bool {
        matches!(self, Self::Passed)
    }

    /// Check if this outcome is a skip.
    pub fn is_skipped(&self) -> bool {
        matches!(self, Self::Skipped { .. })
    }

    /// Check if this outcome is a failure.
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

/// Result of a single matrix cell (one combination of agent × mode × profile × execution_mode).
#[derive(Debug, Clone)]
pub struct SandboxedCellResult {
    /// Agent type tested.
    pub agent: AgentType,

    /// Working copy mode tested.
    pub working_copy_mode: String,

    /// Sandbox profile tested.
    pub sandbox_profile: SandboxProfile,

    /// Execution mode used.
    pub execution_mode: ExecutionMode,

    /// Events captured during execution.
    pub events: Vec<TestEvent>,

    /// Filesystem verification result.
    pub fs_verification: Option<FsVerificationResult>,

    /// Sandbox verification result.
    pub sandbox_verification: Option<SandboxVerificationResult>,

    /// Overall outcome.
    pub outcome: CellOutcome,

    /// Directory containing debug logs for this cell.
    ///
    /// When set, contains:
    /// - `mock-agent.log` - Mock agent debug logs
    /// - `agent-runtime.log` - `ah agent start` and request-capture logs
    /// - `llm-api-proxy-requests.jsonl` - Request/response logs
    pub log_dir: Option<PathBuf>,
}

impl SandboxedCellResult {
    /// Create a new skipped result.
    pub fn skipped(
        agent: AgentType,
        working_copy_mode: String,
        sandbox_profile: SandboxProfile,
        execution_mode: ExecutionMode,
        reason: String,
    ) -> Self {
        Self {
            agent,
            working_copy_mode,
            sandbox_profile,
            execution_mode,
            events: Vec::new(),
            fs_verification: None,
            sandbox_verification: None,
            outcome: CellOutcome::Skipped { reason },
            log_dir: None,
        }
    }

    /// Create a new failed result.
    pub fn failed(
        agent: AgentType,
        working_copy_mode: String,
        sandbox_profile: SandboxProfile,
        execution_mode: ExecutionMode,
        error: String,
    ) -> Self {
        Self {
            agent,
            working_copy_mode,
            sandbox_profile,
            execution_mode,
            events: Vec::new(),
            fs_verification: None,
            sandbox_verification: None,
            outcome: CellOutcome::Failed { error },
            log_dir: None,
        }
    }

    /// Create a new failed result with a log directory.
    pub fn failed_with_logs(
        agent: AgentType,
        working_copy_mode: String,
        sandbox_profile: SandboxProfile,
        execution_mode: ExecutionMode,
        error: String,
        log_dir: PathBuf,
    ) -> Self {
        Self {
            agent,
            working_copy_mode,
            sandbox_profile,
            execution_mode,
            events: Vec::new(),
            fs_verification: None,
            sandbox_verification: None,
            outcome: CellOutcome::Failed { error },
            log_dir: Some(log_dir),
        }
    }
}

/// Results of running a sandboxed matrix test.
#[derive(Debug, Clone)]
pub struct SandboxedMatrixResults {
    /// Configuration used for the test.
    pub config: SandboxedMatrixConfig,

    /// Individual cell results.
    pub cells: Vec<SandboxedCellResult>,
}

impl SandboxedMatrixResults {
    /// Create new empty results.
    pub fn new(config: SandboxedMatrixConfig) -> Self {
        Self {
            config,
            cells: Vec::new(),
        }
    }

    /// Add a cell result.
    pub fn add_cell(&mut self, cell: SandboxedCellResult) {
        self.cells.push(cell);
    }

    /// Check if any cells passed.
    pub fn has_passes(&self) -> bool {
        self.cells.iter().any(|c| c.outcome.is_passed())
    }

    /// Check if any cells failed.
    pub fn has_failures(&self) -> bool {
        self.cells.iter().any(|c| c.outcome.is_failed())
    }

    /// Check if all cells passed (excluding skips).
    pub fn all_passed(&self) -> bool {
        self.cells.iter().all(|c| !c.outcome.is_failed())
    }

    /// Get count of passed cells.
    pub fn passed_count(&self) -> usize {
        self.cells.iter().filter(|c| c.outcome.is_passed()).count()
    }

    /// Get count of failed cells.
    pub fn failed_count(&self) -> usize {
        self.cells.iter().filter(|c| c.outcome.is_failed()).count()
    }

    /// Get count of skipped cells.
    pub fn skipped_count(&self) -> usize {
        self.cells.iter().filter(|c| c.outcome.is_skipped()).count()
    }

    /// Check for event parity across cells that passed.
    ///
    /// This verifies that different working copy modes produce
    /// similar events for the same scenario.
    pub fn has_event_parity(&self) -> bool {
        let passed_cells: Vec<_> = self.cells.iter().filter(|c| c.outcome.is_passed()).collect();

        if passed_cells.len() < 2 {
            return true; // Can't check parity with fewer than 2 cells
        }

        // Compare event counts (allow some variation)
        let event_counts: Vec<usize> = passed_cells.iter().map(|c| c.events.len()).collect();
        let min_count = *event_counts.iter().min().unwrap_or(&0);
        let max_count = *event_counts.iter().max().unwrap_or(&0);

        // Allow up to 50% variation
        let threshold = (min_count as f64 * 0.5) as usize;
        (max_count - min_count) <= threshold.max(4)
    }

    /// Check if filesystem isolation was verified for all non-in_place modes.
    pub fn has_fs_isolation(&self) -> bool {
        self.cells.iter().all(|cell| {
            if cell.working_copy_mode == "in_place" {
                true // No isolation expected for in_place
            } else if let Some(ref fs_result) = cell.fs_verification {
                fs_result.write_isolation_ok
            } else {
                !cell.outcome.is_passed() // If no verification, must not be a pass
            }
        })
    }

    /// Generate a summary report.
    pub fn summary(&self) -> String {
        format!(
            "Passed: {}, Failed: {}, Skipped: {} (Total: {})",
            self.passed_count(),
            self.failed_count(),
            self.skipped_count(),
            self.cells.len()
        )
    }

    /// Generate a detailed report.
    pub fn detailed_report(&self) -> String {
        let mut report = String::new();

        report.push_str("=== Sandboxed Matrix Test Results ===\n");
        report.push_str(&format!("Summary: {}\n", self.summary()));
        report.push_str(&format!("Event parity: {}\n", self.has_event_parity()));
        report.push_str(&format!("FS isolation: {}\n", self.has_fs_isolation()));
        report.push('\n');

        for cell in &self.cells {
            report.push_str(&format!(
                "[{:?}][{}][{}][{:?}]: ",
                cell.agent, cell.working_copy_mode, cell.sandbox_profile, cell.execution_mode
            ));

            match &cell.outcome {
                CellOutcome::Passed => {
                    report.push_str(&format!("PASS ({} events)\n", cell.events.len()));
                }
                CellOutcome::Skipped { reason } => {
                    report.push_str(&format!("SKIP: {}\n", reason));
                }
                CellOutcome::Failed { error } => {
                    report.push_str(&format!("FAIL: {}\n", error));
                    // Print log directory on failure for debugging
                    if let Some(ref log_dir) = cell.log_dir {
                        report
                            .push_str(&format!("  --> Logs available at: {}\n", log_dir.display()));
                    }
                    for event in summarize_failure_events(&cell.events) {
                        report.push_str(&format!("  --> Event: {event}\n"));
                    }
                }
            }
        }

        report
    }
}

fn summarize_failure_events(events: &[TestEvent]) -> Vec<String> {
    events
        .iter()
        .rev()
        .take(8)
        .rev()
        .map(|event| match event {
            TestEvent::Text { content, .. } => {
                format!("text {}", one_line_preview(content, 240))
            }
            TestEvent::Thinking { content, .. } => {
                format!("thinking {}", one_line_preview(content, 240))
            }
            TestEvent::ToolUse { name, args, .. } => {
                format!(
                    "tool_use {name} {}",
                    one_line_preview(&args.to_string(), 240)
                )
            }
            TestEvent::ToolResult { name, output, .. } => {
                format!("tool_result {name} {}", one_line_preview(output, 240))
            }
            TestEvent::Status { state, .. } => format!("status {state:?}"),
            TestEvent::FileEdit {
                path, description, ..
            } => {
                format!("file_edit {path} {}", one_line_preview(description, 160))
            }
            TestEvent::FileRead { path, .. } => format!("file_read {path}"),
            TestEvent::Workspace {
                status,
                mount_path,
                working_copy_mode,
                provider,
                error,
                ..
            } => format!(
                "workspace status={status} mount={} mode={} provider={} error={}",
                mount_path.as_deref().unwrap_or(""),
                working_copy_mode.as_deref().unwrap_or(""),
                provider.as_deref().unwrap_or(""),
                error.as_deref().unwrap_or("")
            ),
        })
        .collect()
}

fn one_line_preview(value: &str, max_chars: usize) -> String {
    let mut normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() > max_chars {
        normalized = normalized.chars().take(max_chars).collect::<String>();
        normalized.push_str("...");
    }
    normalized
}

/// Run a sandboxed matrix test.
///
/// This function executes a scenario across all combinations of agents,
/// working copy modes, sandbox profiles, and execution modes specified
/// in the configuration.
///
/// # Arguments
///
/// * `scenario_path` - Path to the scenario file
/// * `config` - Matrix configuration
///
/// # Returns
///
/// Results containing outcomes for each cell in the matrix.
pub async fn run_sandboxed_matrix_test(
    scenario_path: &Path,
    config: &SandboxedMatrixConfig,
) -> Result<SandboxedMatrixResults> {
    info!(
        "Running sandboxed matrix test: scenario={}, cells={}, exec_modes={:?}",
        scenario_path.display(),
        config.total_cells(),
        config.execution_modes
    );

    let caps = TestFilesystemCapabilities::detect();
    caps.log_capabilities();

    let mut results = SandboxedMatrixResults::new(config.clone());
    let run_log_dir = config.log_dir.as_deref().map(create_matrix_run_log_dir).transpose()?;

    for agent in &config.agents {
        for mode in &config.working_copy_modes {
            for profile in &config.sandbox_profiles {
                for exec_mode in &config.execution_modes {
                    // On the heap: a cell's future embeds a whole in-process
                    // server (its `AppState` and boot futures), and a
                    // `#[tokio::test]` body is pinned on the test thread's
                    // stack, which this would otherwise outgrow.
                    let cell = Box::pin(run_matrix_cell(
                        scenario_path,
                        *agent,
                        mode,
                        *profile,
                        config.timeout,
                        *exec_mode,
                        &caps,
                        &config.snapshot_preference,
                        run_log_dir.as_deref(),
                    ))
                    .await;

                    results.add_cell(cell);
                }
            }
        }
    }

    info!("Sandboxed matrix test complete: {}", results.summary());
    debug!("{}", results.detailed_report());

    Ok(results)
}

/// Create an invocation-specific log directory so repeated matrix runs never
/// append current evidence to artifacts left by an earlier run.
fn create_matrix_run_log_dir(base: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(base)
        .with_context(|| format!("Failed to create matrix log root: {}", base.display()))?;

    let run_dir = base.join(format!("run-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&run_dir).with_context(|| {
        format!(
            "Failed to create matrix run log directory: {}",
            run_dir.display()
        )
    })?;
    Ok(run_dir)
}

/// Run a single matrix cell.
#[allow(clippy::too_many_arguments)]
async fn run_matrix_cell(
    scenario_path: &Path,
    agent: AgentType,
    working_copy_mode: &str,
    sandbox_profile: SandboxProfile,
    timeout: Duration,
    execution_mode: ExecutionMode,
    caps: &TestFilesystemCapabilities,
    snapshot_preference: &[String],
    base_log_dir: Option<&Path>,
) -> SandboxedCellResult {
    info!(
        "Running cell: agent={:?}, mode={}, profile={}, exec={:?}",
        agent, working_copy_mode, sandbox_profile, execution_mode
    );

    // Create cell-specific log directory if logging is enabled
    let cell_log_dir = if let Some(base) = base_log_dir {
        let cell_name = format!(
            "{:?}_{}_{}_{:?}",
            agent, working_copy_mode, sandbox_profile, execution_mode
        );
        let cell_dir = base.join(&cell_name);
        if let Err(e) = std::fs::create_dir_all(&cell_dir) {
            warn!(
                "Failed to create log directory {}: {}",
                cell_dir.display(),
                e
            );
            None
        } else {
            info!("Cell logs will be written to: {}", cell_dir.display());
            Some(cell_dir)
        }
    } else {
        None
    };

    // Check if mode is available
    if !caps.is_mode_available(working_copy_mode) {
        return SandboxedCellResult::skipped(
            agent,
            working_copy_mode.to_string(),
            sandbox_profile,
            execution_mode,
            format!("Working copy mode '{}' not available", working_copy_mode),
        );
    }

    // Check if sandbox profile is available
    if sandbox_profile != SandboxProfile::Disabled && !caps.sandbox_ready {
        return SandboxedCellResult::skipped(
            agent,
            working_copy_mode.to_string(),
            sandbox_profile,
            execution_mode,
            "Sandbox provider not available".to_string(),
        );
    }

    // Check if execution mode is compatible with agent
    // DirectAcp mode only supports MockAgent (it spawns mock-agent directly)
    if execution_mode == ExecutionMode::DirectAcp && agent != AgentType::MockAgent {
        return SandboxedCellResult::skipped(
            agent,
            working_copy_mode.to_string(),
            sandbox_profile,
            execution_mode,
            format!("DirectAcp mode only supports MockAgent, not {:?}", agent),
        );
    }

    // MockAgent has no NativeTui mode, and a host's MiniMax Code may be a
    // version that cannot run under the recorder.
    if execution_mode == ExecutionMode::NativeTui {
        if let Some(reason) = agent.native_tui_host_unavailable_reason() {
            return SandboxedCellResult::skipped(
                agent,
                working_copy_mode.to_string(),
                sandbox_profile,
                execution_mode,
                format!("Agent {agent:?} cannot run in NativeTui execution mode: {reason}"),
            );
        }
    }

    // For NativeTui mode, check if required binaries are available
    if execution_mode == ExecutionMode::NativeTui {
        if !caps.llm_proxy_available {
            return SandboxedCellResult::skipped(
                agent,
                working_copy_mode.to_string(),
                sandbox_profile,
                execution_mode,
                "NativeTui mode requires llm-api-proxy".to_string(),
            );
        }
        if !caps.is_agent_available(agent) {
            return SandboxedCellResult::skipped(
                agent,
                working_copy_mode.to_string(),
                sandbox_profile,
                execution_mode,
                format!("Agent {:?} binary not available", agent),
            );
        }
    }

    // Create temporary directories for source and workspace.
    //
    // For snapshot mode (ZFS/Btrfs), we MUST create directories within the test
    // filesystem created by `just create-test-filesystems`. This is because
    // ZFS snapshots can only be created for datasets within the ZFS pool, and
    // Btrfs snapshots require the source to be on a Btrfs filesystem.
    //
    // For overlay mode (AgentHarborFS), the source MUST reside inside the AgentHarborFS FUSE
    // mount because the provider discovers its control endpoint by walking up the
    // directory tree looking for `.agentharborfs/control`.
    //
    // For other modes (in_place, git_worktree), use a repository-owned visible
    // temp root. The suite-level TMPDIR intentionally lives below `.aht-*`, but
    // AntiGravity rejects any workspace with a hidden path component.
    let native_cow_provider = snapshot_preference
        .first()
        .map(String::as_str)
        .filter(|provider| matches!(*provider, "zfs" | "btrfs"));
    let temp_base = match working_copy_mode {
        "snapshot" => caps.test_root.clone(),
        "overlay" => caps.agentharborfs_mount.clone(),
        "cow-overlay" | "cow_overlay" if native_cow_provider.is_some() => caps.test_root.clone(),
        // FSKit and Interpose work with any directory (no FUSE mount required)
        "overlay_fskit" | "overlay_interpose" => None,
        _ => None,
    };

    let source_dir = match create_temp_dir_in(temp_base.as_deref(), "source") {
        Ok(dir) => dir,
        Err(e) => {
            return SandboxedCellResult::failed(
                agent,
                working_copy_mode.to_string(),
                sandbox_profile,
                execution_mode,
                format!("Failed to create source directory: {}", e),
            );
        }
    };

    let workspace_dir = match create_temp_dir_in(temp_base.as_deref(), "workspace") {
        Ok(dir) => dir,
        Err(e) => {
            return SandboxedCellResult::failed(
                agent,
                working_copy_mode.to_string(),
                sandbox_profile,
                execution_mode,
                format!("Failed to create workspace directory: {}", e),
            );
        }
    };

    // Overlay mode (AgentHarborFS) does not need a git repo — it uses AgentHarborFS
    // snapshots and branches for CoW isolation.  On WinFSP mounts `git init`
    // fails because the host does not implement all FS ops git requires
    // (e.g. symlinks).  For all other modes, initialise a git repo so that
    // worktree / in_place provisioning can obtain a commit hash.
    let commit_hash = if working_copy_mode == "overlay" {
        // Just write the seed file directly — no git needed.
        let seed_content = "seeded_content=test";
        let seed_path = source_dir.path().join(".seed_file");
        if let Err(e) = std::fs::write(&seed_path, seed_content) {
            warn!("Failed to write seed file: {}", e);
        }
        None
    } else {
        // Initialize git repo in source
        if let Err(e) = init_git_repo(source_dir.path()) {
            return SandboxedCellResult::failed(
                agent,
                working_copy_mode.to_string(),
                sandbox_profile,
                execution_mode,
                format!("Failed to initialize git repo: {}", e),
            );
        }

        // Seed files for read-through verification in the source directory
        // Must be done before creating worktree so the files are committed
        let seed_content = "seeded_content=test";
        let seed_path = source_dir.path().join(".seed_file");
        if let Err(e) = std::fs::write(&seed_path, seed_content) {
            warn!("Failed to write seed file: {}", e);
        } else {
            // Commit the seed file so it's available in worktrees
            if let Err(e) = std::process::Command::new("git")
                .args(["add", ".seed_file"])
                .current_dir(source_dir.path())
                .reliable_output()
            {
                warn!("Failed to add seed file to git: {}", e);
            }
            if let Err(e) = std::process::Command::new("git")
                .args(["commit", "-m", "Add seed file"])
                .current_dir(source_dir.path())
                .reliable_output()
            {
                warn!("Failed to commit seed file: {}", e);
            }
        }

        // Get the commit hash for workspace provisioning
        // This is required by TaskExecutor when using DefaultServerDependencies
        match get_head_commit_hash(source_dir.path()) {
            Ok(hash) => {
                debug!("Got HEAD commit hash: {}", hash);
                Some(hash)
            }
            Err(e) => {
                warn!(
                    "Failed to get commit hash: {}. Workspace provisioning may fail.",
                    e
                );
                None
            }
        }
    };

    // Set up workspace based on execution mode and working copy mode
    //
    // For REST API mode: the SERVER handles workspace provisioning via `ah agent workspace prepare`.
    //   We pass the source directory to the server along with the working_copy_mode.
    //
    // For DirectACP mode: we do CLIENT-SIDE workspace setup for isolation.
    //   This is because DirectACP bypasses the REST server's provisioning logic.
    let actual_workspace_path = match execution_mode {
        ExecutionMode::RestApi => {
            // REST API mode: server provisions workspace
            // Pass source_dir to the server - it will create the isolated workspace
            source_dir.path().to_path_buf()
        }
        ExecutionMode::DirectAcp => {
            // DirectACP mode: client-side workspace setup
            match working_copy_mode {
                "in_place" => {
                    // For in_place, workspace IS the source directory
                    source_dir.path().to_path_buf()
                }
                "git_worktree" => {
                    // Create a git worktree from source into workspace
                    let worktree_path = workspace_dir.path().join("worktree");
                    let output = std::process::Command::new("git")
                        .args(["worktree", "add", worktree_path.to_str().unwrap(), "HEAD"])
                        .current_dir(source_dir.path())
                        .reliable_output();

                    match output {
                        Ok(out) if out.status.success() => {
                            debug!("Created git worktree at {}", worktree_path.display());
                            worktree_path
                        }
                        Ok(out) => {
                            let stderr = String::from_utf8_lossy(&out.stderr);
                            return SandboxedCellResult::failed(
                                agent,
                                working_copy_mode.to_string(),
                                sandbox_profile,
                                execution_mode,
                                format!("Failed to create git worktree: {}", stderr),
                            );
                        }
                        Err(e) => {
                            return SandboxedCellResult::failed(
                                agent,
                                working_copy_mode.to_string(),
                                sandbox_profile,
                                execution_mode,
                                format!("Failed to run git worktree: {}", e),
                            );
                        }
                    }
                }
                _ => {
                    // For other modes, use the workspace_dir directly (placeholder for future modes)
                    workspace_dir.path().to_path_buf()
                }
            }
        }
        ExecutionMode::NativeTui => {
            // NativeTUI mode: we run the agent directly in the workspace
            // The agent handles workspace setup internally (like in_place mode for now)
            // Future: integrate with workspace provisioning for isolation modes
            match working_copy_mode {
                "in_place" => source_dir.path().to_path_buf(),
                "git_worktree" => {
                    // Create a git worktree from source into workspace
                    let worktree_path = workspace_dir.path().join("worktree");
                    let output = std::process::Command::new("git")
                        .args(["worktree", "add", worktree_path.to_str().unwrap(), "HEAD"])
                        .current_dir(source_dir.path())
                        .reliable_output();

                    match output {
                        Ok(out) if out.status.success() => {
                            debug!(
                                "Created git worktree at {} for NativeTUI",
                                worktree_path.display()
                            );
                            worktree_path
                        }
                        Ok(out) => {
                            let stderr = String::from_utf8_lossy(&out.stderr);
                            return SandboxedCellResult::failed(
                                agent,
                                working_copy_mode.to_string(),
                                sandbox_profile,
                                execution_mode,
                                format!("Failed to create git worktree for NativeTUI: {}", stderr),
                            );
                        }
                        Err(e) => {
                            return SandboxedCellResult::failed(
                                agent,
                                working_copy_mode.to_string(),
                                sandbox_profile,
                                execution_mode,
                                format!("Failed to run git worktree for NativeTUI: {}", e),
                            );
                        }
                    }
                }
                _ => {
                    // For other modes, use the workspace_dir directly
                    workspace_dir.path().to_path_buf()
                }
            }
        }
    };

    // Create verifiers (initially with best-guess workspace path)
    // For REST API mode, actual_workspace will be updated after server provisioning
    let fs_verifier = FsVerifier::new(source_dir.path(), &actual_workspace_path, working_copy_mode);

    let sandbox_verifier = SandboxVerifier::from_profile(sandbox_profile);

    // Build and run the harness based on execution mode
    let harness_result = match execution_mode {
        ExecutionMode::DirectAcp => {
            // Direct ACP mode: spawn mock-agent directly with client-side workspace
            run_scenario_harness(
                scenario_path,
                &actual_workspace_path,
                working_copy_mode,
                sandbox_profile,
                timeout,
                agent,
            )
            .await
            .map(|(events, workspace)| (events, workspace, None))
        }
        ExecutionMode::RestApi => {
            // REST API mode: pass source path and let server provision workspace
            run_scenario_via_rest_api(
                scenario_path,
                source_dir.path(), // Source path - server will provision
                working_copy_mode,
                sandbox_profile,
                timeout,
                agent,
                commit_hash.as_deref(), // Pass commit hash for workspace provisioning
                snapshot_preference,
                snapshot_preference
                    .iter()
                    .find_map(|provider| caps.daemon_socket_for_provider(provider)),
                cell_log_dir.as_deref(), // Pass log directory for debug logs
            )
            .await
        }
        ExecutionMode::NativeTui => {
            // Native TUI mode: spawn agent in PTY with LLM API Proxy
            run_scenario_via_native_tui(scenario_path, &actual_workspace_path, timeout, agent)
                .await
                .map(|(events, workspace)| (events, workspace, None))
        }
    };

    let (events, actual_workspace, captured_fs_evidence, harness_error) = match harness_result {
        Ok((events, workspace, captured_fs_evidence)) => {
            debug!(
                "Harness completed: events={}, workspace={}",
                events.len(),
                workspace.display()
            );

            // Check if the task failed (indicated by a Failed status event)
            // This can happen when workspace provisioning fails or the agent errors out
            let task_failed = events.iter().any(|e| {
                matches!(
                    e,
                    TestEvent::Status {
                        state: crate::test_harness::TestState::Failed,
                        ..
                    }
                )
            });

            if task_failed {
                warn!("Task failed (detected from events)");
                (
                    events,
                    Some(workspace),
                    captured_fs_evidence,
                    Some("Task failed".to_string()),
                )
            } else {
                (events, Some(workspace), captured_fs_evidence, None)
            }
        }
        Err(e) => {
            // Log detailed error for debugging
            warn!("Harness failed: {:?}", e);
            (Vec::new(), None, None, Some(format!("{:#}", e)))
        }
    };

    // Update verifier with actual workspace path if available
    let fs_verifier = if let Some(ref actual_ws) = actual_workspace {
        FsVerifier::new(source_dir.path(), actual_ws, working_copy_mode)
    } else {
        fs_verifier
    };

    // NOTE: We do NOT clean up the working copy here before verification.
    // The marker file needs to exist for verification to work.
    // Cleanup happens AFTER verification, at the end of this function.

    // Verify filesystem properties with real verification
    //
    // This verification adapts to the scenario:
    // - If marker file exists: verify write isolation (marker in workspace, not in source)
    // - If marker file doesn't exist: verify read-through only (seeded files accessible)
    // - This allows both write scenarios (write_marker.yaml) and read scenarios (read_seeded_file.yaml)
    let fs_verification = if working_copy_mode != "in_place" && harness_error.is_none() {
        let marker_path = actual_workspace.as_ref().map(|ws| ws.join(".fs_test_marker"));
        let seed_path = actual_workspace.as_ref().map(|ws| ws.join(".seed_file"));

        if let Some(ref marker) = marker_path {
            if marker.exists() {
                debug!(
                    "Marker file found at: {} - verifying write isolation",
                    marker.display()
                );
                // Perform full filesystem verification (write isolation + read-through)
                match fs_verifier.verify_all(".fs_test_marker", &[".seed_file"]) {
                    Ok(result) => Some(result),
                    Err(e) => {
                        warn!("Filesystem verification error: {}", e);
                        Some(FsVerificationResult {
                            write_isolation_ok: false,
                            read_through_ok: false,
                            cleanup_ok: true,
                            messages: vec![],
                            errors: vec![format!("Verification failed: {}", e)],
                        })
                    }
                }
            } else if seed_path.as_ref().is_some_and(|p| p.exists()) {
                // No marker file, but seed file exists - this is a read-only scenario
                // Verify read-through only (seeded files should be accessible)
                debug!("Marker file not found, but seed file exists - verifying read-through only");
                Some(FsVerificationResult {
                    write_isolation_ok: true, // Not applicable for read-only scenarios
                    read_through_ok: true,    // Seed file exists, read-through works
                    cleanup_ok: true,
                    messages: vec![
                        "Read-only scenario: write isolation not verified".to_string(),
                        "Seed file accessible via read-through".to_string(),
                    ],
                    errors: vec![],
                })
            } else if let Some(ref evidence) = captured_fs_evidence {
                // Explicit REST harness shutdown owns and cleans isolated
                // workspaces. Capture the marker and read-through seed when the
                // file-edit event arrives so post-cleanup content remains verifiable.
                Some(verify_captured_filesystem_evidence(
                    &fs_verifier,
                    &events,
                    evidence,
                ))
            } else {
                // Neither marker nor seed file exists - likely a scenario issue
                warn!(
                    "Neither marker file nor seed file found at {} - check scenario setup",
                    actual_workspace.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
                );
                Some(FsVerificationResult {
                    write_isolation_ok: false,
                    read_through_ok: false,
                    cleanup_ok: true,
                    messages: vec![],
                    errors: vec![format!(
                        "No verification files found. Expected either .fs_test_marker (write scenario) \
                         or .seed_file (read scenario) in workspace."
                    )],
                })
            }
        } else {
            // No workspace path
            warn!("No workspace path available for verification");
            Some(FsVerificationResult {
                write_isolation_ok: false,
                read_through_ok: false,
                cleanup_ok: true,
                messages: vec![],
                errors: vec!["No workspace path available for verification".to_string()],
            })
        }
    } else {
        None
    };

    // Verify sandbox properties
    let sandbox_verification = if sandbox_profile != SandboxProfile::Disabled {
        Some(sandbox_verifier.verify_from_events(&events))
    } else {
        None
    };

    // Determine outcome
    let outcome = if let Some(ref error) = harness_error {
        CellOutcome::Failed {
            error: error.clone(),
        }
    } else if let Some(ref fs_result) = fs_verification {
        if !fs_result.all_passed() {
            CellOutcome::Failed {
                error: fs_result.errors.join("; "),
            }
        } else {
            CellOutcome::Passed
        }
    } else {
        CellOutcome::Passed
    };

    // NOW clean up the working copy AFTER verification
    // Use actual_workspace (from harness result) if available, as it contains the
    // server-provisioned worktree path for REST API mode.
    //
    // This cleanup is needed for ANY mode that creates an isolated workspace, not just git_worktree.
    // When `ah agent workspace prepare` runs, it may create a worktree as fallback for any mode.
    //
    // IMPORTANT: The CLI may create worktrees in ~/.cache/ah/git-worktrees/ which is NOT tracked
    // by the source repo. We need to handle this case specially.
    let worktree_to_remove = actual_workspace.as_ref().unwrap_or(&actual_workspace_path);

    // Only remove if it's different from source (i.e., it's actually a worktree/isolated workspace)
    let is_overlay = working_copy_mode == "overlay"
        || working_copy_mode == "cow-overlay"
        || working_copy_mode == "cow_overlay";
    if working_copy_mode != "in_place"
        && worktree_to_remove != source_dir.path()
        && worktree_to_remove.exists()
    {
        debug!(
            "Cleaning up workspace: {} (source: {}, overlay: {})",
            worktree_to_remove.display(),
            source_dir.path().display(),
            is_overlay
        );

        if is_overlay {
            // For overlay/AgentHarborFS branches, the executor provisioned the workspace
            // via `ah agent workspace prepare` which stores a cleanup token.
            // The branch directory lives on the FUSE/WinFSP mount and cannot be
            // removed via git. The AgentHarborFS host will reclaim it when the branch
            // is deleted or on next restart.
            debug!(
                "Skipping git cleanup for overlay workspace: {}",
                worktree_to_remove.display()
            );
        }

        // For git worktree cleanup, the correct approach is:
        // 1. First try `git worktree remove <path>` from the SOURCE repo (not from within the worktree)
        // 2. If that fails, remove the directory and then run `git worktree prune`
        //
        // NOTE: `git worktree remove .` from within the worktree does NOT work - you must
        // specify the worktree path from the main repo's perspective.
        if !is_overlay {
            // First, try the proper git worktree remove from the source repo
            let git_result = std::process::Command::new("git")
                .args([
                    "worktree",
                    "remove",
                    "--force",
                    worktree_to_remove.to_str().unwrap_or(""),
                ])
                .current_dir(source_dir.path())
                .reliable_output();

            match git_result {
                Ok(output) if output.status.success() => {
                    debug!(
                        "Cleaned up git worktree via 'git worktree remove': {}",
                        worktree_to_remove.display()
                    );
                }
                Ok(output) => {
                    // Git worktree remove failed - this can happen if:
                    // - The path is not a worktree (overlay/snapshot modes)
                    // - Git doesn't recognize the worktree reference
                    // Fall back to directory removal + prune
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    debug!(
                        "git worktree remove failed ({}), trying directory removal",
                        stderr.trim()
                    );

                    if worktree_to_remove.exists() {
                        if let Err(e) = std::fs::remove_dir_all(worktree_to_remove) {
                            warn!(
                                "Failed to remove worktree directory {}: {}",
                                worktree_to_remove.display(),
                                e
                            );
                        } else {
                            debug!(
                                "Removed worktree directory: {}",
                                worktree_to_remove.display()
                            );
                        }
                    }
                }
                Err(e) => {
                    warn!("Failed to execute git worktree remove: {}", e);
                    // Try directory removal as fallback
                    if worktree_to_remove.exists() {
                        let _ = std::fs::remove_dir_all(worktree_to_remove);
                    }
                }
            }

            // Always run git worktree prune to clean up any dangling references
            // This is essential for:
            // - Worktrees whose directories were removed directly (rm -rf)
            // - Worktrees in global locations (~/.cache/ah/git-worktrees/)
            // - Any broken worktree references
            let prune_result = std::process::Command::new("git")
                .args(["worktree", "prune", "-v"])
                .current_dir(source_dir.path())
                .reliable_output();

            match prune_result {
                Ok(output) if output.status.success() => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    if !stdout.is_empty() {
                        debug!("git worktree prune output: {}", stdout.trim());
                    }
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    warn!("git worktree prune failed: {}", stderr.trim());
                }
                Err(e) => {
                    warn!("Failed to execute git worktree prune: {}", e);
                }
            }
        } // !is_overlay

        // Verify the workspace was actually cleaned up
        if worktree_to_remove.exists() {
            if is_overlay {
                debug!(
                    "Overlay workspace still exists (expected, cleaned by AgentHarborFS): {}",
                    worktree_to_remove.display()
                );
            } else {
                warn!(
                    "Worktree directory still exists after cleanup: {}",
                    worktree_to_remove.display()
                );
            }
        } else {
            debug!(
                "Workspace directory successfully removed: {}",
                worktree_to_remove.display()
            );
        }
    }

    // Verify cleanup AFTER all resources should be released (T16.10-12)
    // This checks for stale mounts and worktrees
    let (outcome, fs_verification) = match fs_verifier.verify_cleanup() {
        Ok(cleanup_verification) => {
            if !cleanup_verification.cleanup_ok && working_copy_mode != "in_place" {
                // Cleanup failure - update outcome
                warn!(
                    "Cleanup verification failed: {}",
                    cleanup_verification.summary()
                );
                let cleanup_error = format!(
                    "Resource leak detected after scenario: {}",
                    cleanup_verification.summary()
                );
                // If we already had a passing outcome, downgrade to failure
                let updated_outcome = match outcome {
                    CellOutcome::Passed => CellOutcome::Failed {
                        error: cleanup_error,
                    },
                    other => other, // Keep existing failure
                };
                // Update fs_verification to include cleanup status
                let updated_fs = fs_verification.map(|mut fs| {
                    fs.cleanup_ok = false;
                    fs.errors.push(format!(
                        "Cleanup failed: {}",
                        cleanup_verification.summary()
                    ));
                    fs.messages.extend(cleanup_verification.messages);
                    fs
                });
                (updated_outcome, updated_fs)
            } else {
                debug!(
                    "Cleanup verification passed: {}",
                    cleanup_verification.summary()
                );
                // Update fs_verification to mark cleanup as OK
                let updated_fs = fs_verification.map(|mut fs| {
                    fs.cleanup_ok = true;
                    fs.messages.extend(cleanup_verification.messages);
                    fs
                });
                (outcome, updated_fs)
            }
        }
        Err(e) => {
            // Cleanup verification itself failed - log but don't fail the test
            warn!("Cleanup verification error: {}", e);
            (outcome, fs_verification)
        }
    };

    SandboxedCellResult {
        agent,
        working_copy_mode: working_copy_mode.to_string(),
        sandbox_profile,
        execution_mode,
        events,
        fs_verification,
        sandbox_verification,
        outcome,
        log_dir: cell_log_dir,
    }
}

/// Create a temporary directory, optionally within a specific base path.
///
/// When `base_path` is Some, the directory is created within that path using
/// a unique name. This is essential for snapshot mode testing where directories
/// must be within the ZFS pool or Btrfs filesystem created by `just create-test-filesystems`.
///
/// Names intentionally do not begin with `.`. Some real agents reject hidden
/// directories as workspaces, including tempfile's default `.tmp*` names and
/// the suite's hidden TMPDIR root. When `base_path` is None, use a visible,
/// repository-owned test root instead of the process TMPDIR.
fn create_temp_dir_in(base_path: Option<&Path>, prefix: &str) -> Result<TempDir> {
    let visible_prefix = format!("{prefix}-");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&visible_prefix);

    match base_path {
        Some(base) => {
            if !base.exists() {
                anyhow::bail!(
                    "Test filesystem root does not exist: {}. \
                    Run 'just create-test-filesystems' to set it up.",
                    base.display()
                );
            }

            builder.tempdir_in(base).with_context(|| {
                format!(
                    "Failed to create TempDir in test filesystem: {}",
                    base.display()
                )
            })
        }
        None => {
            let root = default_matrix_temp_root();
            if has_hidden_path_component(&root) {
                anyhow::bail!(
                    "Default matrix temp root contains a hidden path component rejected by some \
                     agents: {}",
                    root.display()
                );
            }
            std::fs::create_dir_all(&root).with_context(|| {
                format!(
                    "Failed to create default matrix temp root: {}",
                    root.display()
                )
            })?;
            builder.tempdir_in(&root).with_context(|| {
                format!(
                    "Failed to create TempDir in matrix temp root: {}",
                    root.display()
                )
            })
        }
    }
}

fn default_matrix_temp_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("acp-client-runs-scenario must remain below the workspace root")
        .join("target/matrix-test-workspaces")
}

fn has_hidden_path_component(path: &Path) -> bool {
    path.components().any(|component| match component {
        std::path::Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        _ => false,
    })
}

/// Get the HEAD commit hash from a git repository.
fn get_head_commit_hash(path: &Path) -> Result<String> {
    use std::process::Command;

    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to run git rev-parse HEAD")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git rev-parse HEAD failed: {}", stderr);
    }

    let commit_hash = String::from_utf8(output.stdout)
        .context("Invalid UTF-8 in commit hash")?
        .trim()
        .to_string();

    if commit_hash.is_empty() {
        anyhow::bail!("Empty commit hash returned");
    }

    Ok(commit_hash)
}

/// Initialize a git repository in the given directory.
fn init_git_repo(path: &Path) -> Result<()> {
    use std::process::Command;

    let status = Command::new("git")
        .arg("init")
        .current_dir(path)
        .status()
        .context("Failed to run git init")?;

    if !status.success() {
        anyhow::bail!("git init failed");
    }

    // Configure git user for commits
    let _ = Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(path)
        .status();

    let _ = Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(path)
        .status();

    // Disable GPG signing for this repository to avoid issues in CI/test environments
    let _ = Command::new("git")
        .args(["config", "commit.gpgsign", "false"])
        .current_dir(path)
        .status();

    // Create initial commit
    let _ = Command::new("git")
        .args(["commit", "--allow-empty", "-m", "Initial commit"])
        .current_dir(path)
        .status();

    Ok(())
}

/// Run a scenario through the ACP harness with the specified configuration.
///
/// This function spawns a mock-agent subprocess and communicates with it via ACP
/// over stdin/stdout. It executes the scenario's initial prompt and collects
/// the resulting events from session notifications.
///
/// # Architecture
///
/// 1. Spawn mock-agent with the scenario file
/// 2. Connect via ACP over stdin/stdout (in a LocalSet for !Send futures)
/// 3. Initialize the ACP connection
/// 4. Create a new session
/// 5. Send the initial prompt
/// 6. Collect events from notifications
/// 7. Cleanup and return
///
/// The workspace_path is passed to the scenario execution context so that file
/// operations are performed in the correct directory for isolation verification.
async fn run_scenario_harness(
    scenario_path: &Path,
    workspace_path: &Path,
    _working_copy_mode: &str,
    _sandbox_profile: SandboxProfile,
    timeout: Duration,
    agent: AgentType,
) -> Result<(Vec<TestEvent>, PathBuf)> {
    use agent_client_protocol as acp;
    use agent_client_protocol::Agent;
    use std::process::Stdio;
    use std::sync::Arc;
    use tokio::process::Command;
    use tokio::sync::Mutex;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    // Load the scenario to get the initial prompt
    let scenario = ah_scenario_format::Scenario::from_file(scenario_path)
        .context("Failed to load scenario")?;

    let initial_prompt = scenario
        .effective_initial_prompt()
        .unwrap_or_else(|| "Execute the task".to_string());

    info!(
        "Running scenario '{}' with initial prompt: {}",
        scenario.name, initial_prompt
    );

    // For MockAgent, spawn directly. For real agents, we'd need the proxy.
    if agent != AgentType::MockAgent {
        anyhow::bail!("Only MockAgent is currently supported for sandboxed matrix tests");
    }

    // Spawn mock-agent with scenario. Resolve via `which::which` so PATHEXT
    // is honored on Windows (`Command::new` does not traverse PATHEXT).
    let agent_path = agent
        .resolve_binary()
        .with_context(|| format!("agent binary not on PATH: {:?}", agent.binary_names()))?;
    let mut child = Command::new(agent_path)
        .arg("--scenario")
        .arg(scenario_path)
        .current_dir(workspace_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to spawn mock-agent")?;

    debug!("Mock-agent spawned with PID: {:?}", child.id());

    // Get stdin/stdout handles
    let stdin = child.stdin.take().context("Failed to get stdin")?;
    let stdout = child.stdout.take().context("Failed to get stdout")?;

    // Create event collector
    let collected_events = Arc::new(Mutex::new(Vec::<TestEvent>::new()));
    let events_clone = collected_events.clone();

    // Run ACP communication in LocalSet and return collected events
    let local = tokio::task::LocalSet::new();
    let result: Result<Vec<TestEvent>> = local
        .run_until(async move {
            // Create test client that collects events
            let test_client =
                SandboxTestClient::new(events_clone.clone(), workspace_path.to_path_buf());

            debug!("Creating ACP client connection...");
            let (connection, io_task) = acp::ClientSideConnection::new(
                test_client,
                stdin.compat_write(),
                stdout.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );

            // Spawn IO task
            tokio::task::spawn_local(async move {
                if let Err(e) = io_task.await {
                    tracing::error!("ACP IO task failed: {}", e);
                }
            });

            // Initialize with timeout
            debug!("Sending initialize request...");
            let init_result = tokio::time::timeout(
                timeout,
                connection.initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                }),
            )
            .await;

            let _init_response = match init_result {
                Ok(Ok(response)) => {
                    debug!("Initialize successful");
                    response
                }
                Ok(Err(e)) => {
                    return Err(anyhow::anyhow!("Initialize failed: {}", e));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!("Initialize timed out"));
                }
            };

            // Create a new session
            debug!("Creating new session...");
            let session_result = tokio::time::timeout(
                timeout,
                connection.new_session(acp::NewSessionRequest {
                    mcp_servers: vec![],
                    cwd: workspace_path.to_path_buf(),
                    meta: None,
                }),
            )
            .await;

            let session_response = match session_result {
                Ok(Ok(response)) => {
                    debug!("New session created: {:?}", response.session_id);
                    response
                }
                Ok(Err(e)) => {
                    return Err(anyhow::anyhow!("New session failed: {}", e));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!("New session timed out"));
                }
            };

            // Send the initial prompt
            debug!("Sending prompt: {}", initial_prompt);
            let prompt_result = tokio::time::timeout(
                timeout,
                connection.prompt(acp::PromptRequest {
                    session_id: session_response.session_id,
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        annotations: None,
                        text: initial_prompt.clone(),
                        meta: None,
                    })],
                    meta: None,
                }),
            )
            .await;

            match prompt_result {
                Ok(Ok(response)) => {
                    debug!(
                        "Prompt completed with stop_reason: {:?}",
                        response.stop_reason
                    );
                }
                Ok(Err(e)) => {
                    return Err(anyhow::anyhow!("Prompt failed: {}", e));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!("Prompt timed out"));
                }
            }

            // Give a moment for final notifications to arrive
            tokio::time::sleep(Duration::from_millis(100)).await;

            // Collect events while still in LocalSet
            let events = events_clone.lock().await.clone();
            Ok(events)
        })
        .await;

    // Kill the child process
    let _ = child.kill().await;

    // Get collected events
    let events = result?;

    debug!("Collected {} events", events.len());

    // Add a completion event
    let mut final_events = events;
    final_events.push(TestEvent::Status {
        state: crate::test_harness::TestState::Completed,
        ts: chrono::Utc::now(),
    });

    Ok((final_events, workspace_path.to_path_buf()))
}

/// Run a scenario through the REST API with the specified configuration.
///
/// This function uses `RestTaskHarnessBuilder` to:
/// 1. Start the REST server with ACP support
/// 2. Create a task with mock-agent using the scenario file
/// 3. Wait for the task to complete via SSE event streaming
/// 4. Return collected events and workspace path
///
/// This tests the full integration:
/// REST API → TaskExecutor → ACP bridge → mock-agent
///
/// # Important: Server-Side Workspace Provisioning
///
/// The `source_path` passed to this function is the SOURCE repository.
/// The `working_copy_mode` specifies how the server should provision the workspace
/// (e.g., "git_worktree", "overlay", "in_place").
///
/// The server will:
/// 1. Call `ah agent workspace prepare` to provision an isolated workspace
/// 2. Spawn the agent in the provisioned workspace
/// 3. Update the session's workspace.mount_path with the provisioned path
///
/// After task creation, we query the session to get the provisioned workspace path
/// for verification purposes.
#[allow(clippy::too_many_arguments)]
async fn run_scenario_via_rest_api(
    scenario_path: &Path,
    source_path: &Path,
    working_copy_mode: &str,
    sandbox_profile: SandboxProfile,
    timeout: Duration,
    agent: AgentType,
    commit_hash: Option<&str>,
    snapshot_preference: &[String],
    snapshot_daemon_socket: Option<&str>,
    log_dir: Option<&Path>,
) -> Result<(Vec<TestEvent>, PathBuf, Option<CapturedFilesystemEvidence>)> {
    // Load the scenario to get the initial prompt
    let scenario = ah_scenario_format::Scenario::from_file(scenario_path)
        .context("Failed to load scenario")?;

    let initial_prompt = scenario
        .effective_initial_prompt()
        .unwrap_or_else(|| "Execute the task".to_string());

    info!(
        "Running scenario '{}' via REST API (timeout: {:?}, agent: {:?})",
        scenario.name, timeout, agent
    );

    // For real agents, we need to spawn the LLM API Proxy first
    let (mut harness, mut proxy_orchestrator) = if agent.requires_proxy() {
        info!(
            "Spawning LLM API Proxy with dynamic port for {} agent",
            agent.binary_name()
        );

        // Create orchestrator and spawn proxy with dynamic port allocation (port=0).
        // This avoids race conditions when tests run in parallel - the OS assigns
        // an available port, and we discover it from the proxy's stdout.
        let mut orchestrator = TestOrchestrator::new()
            .with_working_dir(source_path)
            .with_spawn_timeout(Duration::from_secs(30))
            .with_health_check_timeout(Duration::from_secs(10));

        // Linux namespace loopback belongs to the guest, not the host. Bind the
        // hermetic proxy on all host interfaces and advertise the host's routed
        // IPv4 address whenever the real agent runs behind slirp. Disabled
        // profiles retain loopback-only exposure.
        #[cfg(target_os = "linux")]
        let proxy_host = if sandbox_profile == SandboxProfile::Disabled {
            "127.0.0.1".to_string()
        } else {
            orchestrator = orchestrator.with_proxy_bind_host("0.0.0.0");
            sandbox_reachable_host_ipv4()?.to_string()
        };
        #[cfg(not(target_os = "linux"))]
        let proxy_host = "127.0.0.1".to_string();

        // Construct request log path if log_dir is provided
        let request_log_path = log_dir.map(|dir| dir.join("llm-api-proxy-requests.jsonl"));

        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(
                scenario_path,
                0, // Dynamic port allocation - OS assigns available port
                agent,
                None,
                request_log_path.as_deref(),
            )
            .await
            .context("Failed to spawn LLM API Proxy")?;

        let proxy_port = proxy.port();
        info!(
            "LLM API Proxy started on port {} (PID: {})",
            proxy_port,
            proxy.pid()
        );

        // Generate agent config (e.g., opencode.jsonc for OpenCode)
        let session_id = format!("sandbox-matrix-{}", uuid::Uuid::new_v4());
        let opencode_config_path = if agent == AgentType::OpenCode {
            Some(
                config_gen::generate_opencode_config(source_path, proxy_port, &session_id)
                    .context("Failed to generate OpenCode config")?,
            )
        } else {
            None
        };

        // Build agent command with ACP args. OpenCode needs its generated config
        // passed through the REST-created ACP launch command, because the spawned
        // process may run in a provisioned workspace rather than `source_path`.
        let proxy_base_url = format!("http://{proxy_host}:{proxy_port}");
        let agent_command =
            matrix_acp_agent_command(agent, opencode_config_path.as_deref(), &proxy_base_url);

        // Create LLM provider config pointing to the proxy.
        // This tells the REST server to configure the agent with environment variables
        // (OPENAI_BASE_URL, ANTHROPIC_BASE_URL, etc.) pointing to our test proxy.
        let llm_api_style = match agent.preferred_api_style() {
            config_gen::ApiStyle::OpenAi => LlmApiStyle::OpenAi,
            config_gen::ApiStyle::Anthropic => LlmApiStyle::Anthropic,
        };
        let llm_provider_config = LlmProviderConfig {
            api_style: llm_api_style,
            base_url: if agent == AgentType::Grok {
                format!("http://{proxy_host}:{proxy_port}/v1")
            } else {
                format!("http://{proxy_host}:{proxy_port}")
            }
            .parse()
            .expect("valid URL"),
            api_key: "test-api-key".to_string(),
            api_key_is_placeholder: false,
            model: match agent {
                AgentType::OpenCode => Some(config_gen::OPENCODE_TEST_MODEL_ID.to_string()),
                AgentType::Goose => Some("gpt-4o".to_string()),
                AgentType::Grok => Some(config_gen::GROK_TEST_MODEL_ID.to_string()),
                AgentType::AntiGravity => Some("agent-harbor-test".to_string()),
                _ => None,
            },
        };

        // Build the REST task harness using real agent mode
        // Pass the actual working_copy_mode so the server provisions the workspace
        let mut builder = RestTaskHarnessBuilder::new_real_agent(&agent_command)
            .working_dir(source_path.to_path_buf())
            .timeout(timeout)
            .prompt(&initial_prompt)
            .working_copy_mode(working_copy_mode)
            .snapshot_preference(snapshot_preference.to_vec())
            .llm_provider(llm_provider_config);

        for (name, value) in hermetic_real_agent_env(agent, source_path)? {
            builder = builder.agent_env_override(name, value);
        }

        // Select the concrete software identity. This ALSO makes the session a
        // NATIVE one, which is the part a previous version of this comment had
        // backwards: it claimed the ACP bridge was "still selected from that
        // command" even with this call in place. It is not.
        // `RestTaskHarness::build_agent_choice` builds `acp_launch_cmd` only
        // for `AgentSoftware::Acp` (`rest_task_harness.rs:1200`), so the
        // resulting `AgentChoice` carries `acp_stdio_launch_command: None`
        // (`:1222`); the operator-pinned server-side injection is gated the
        // same way (`:1096`), so nothing supplies one from the other side
        // either. The setter's own doc says it in one line: "Select a native
        // production agent instead of an ACP launch command" (`:2414`).
        //
        // That is wanted here for the reason the old comment's SECOND clause
        // gave, which was correct: the REST executor branches on the concrete
        // software to publish its provider-specific environment contract
        // (`ah-rest-server/src/executor.rs:1904` — for example
        // ANTHROPIC_BASE_URL for Claude and OPENAI_HOST for Goose), and that
        // contract is a native-wrapper concern.
        //
        // OPEN QUESTION for this matrix's owner, recorded rather than assumed
        // (agent-harbor-pm
        // `issues/2026-11-01-sandboxed-matrix-runners-comment-claims-an-acp-launch-command-that-setting-agent-software-suppresses.md`):
        // whether these real-agent arms are MEANT to exercise the ACP bridge.
        // They do not. Measured 2026-11-01 on x86_64-linux, same builder, real
        // `opencode-local acp` command supplied: with this call, the ledger
        // carried only `status:*` events and the scenario artifact was absent;
        // with it omitted, the launch was `--agent-software acp` and the ledger
        // carried `tool_use:write` and `tool_result:write`. Both crossed the API
        // boundary; only the ACP one emitted tool events. If the arms should go
        // through the bridge, the fix is a code change here and the honest test
        // asserts at least one `tool_use` event in such an arm's ledger.
        builder = builder.agent_software(
            AgentSoftware::try_from(agent)
                .map_err(anyhow::Error::msg)
                .context("map matrix agent to production software")?,
        );
        if agent == AgentType::AntiGravity {
            let backend = format!("http://{proxy_host}:{proxy_port}");
            let request_capture_proxy =
                crate::workspace_binaries::resolve_or_build_binary("llm-api-proxy")
                    .context("resolve workspace llm-api-proxy for AntiGravity REST capture")?;
            builder = builder
                .agent_env_override("AH_REQUEST_CAPTURE", "required")
                .agent_env_override("AH_REQUEST_CAPTURE_BACKEND", &backend)
                .agent_env_override(
                    "AH_REQUEST_CAPTURE_ROUTES",
                    hermetic_antigravity_request_capture_routes(&backend),
                )
                .agent_env_override("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
                .agent_env_override(
                    "AH_LLM_API_PROXY_BIN",
                    request_capture_proxy.to_string_lossy().into_owned(),
                );
            if let Some(dir) = log_dir {
                builder = builder.agent_env_override(
                    "AH_REQUEST_CAPTURE_OUT_DIR",
                    dir.to_string_lossy().into_owned(),
                );
            }
        }

        // Add commit hash for workspace provisioning (required by TaskExecutor)
        if let Some(hash) = commit_hash {
            builder = builder.commit_hash(hash);
        }
        if let Some(socket) = snapshot_daemon_socket {
            builder =
                builder.agent_env_override("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket.to_string());
        }

        // Configure sandbox if not disabled
        if let Some(sandbox_config) = sandbox_profile.to_config() {
            builder = builder.sandbox_config(sandbox_config);
        }

        // Add log directory for debug logging
        if let Some(dir) = log_dir {
            builder = builder.log_dir(dir);
        }

        let harness = builder
            .build()
            .await
            .context("Failed to build REST task harness for real agent")?;
        // Keep the orchestrator alive so it remains the sole lifecycle owner
        // and can perform its asynchronous process cleanup after REST stops.
        drop(proxy);
        (harness, Some(orchestrator))
    } else {
        // MockAgent: use simulation mode (no proxy needed)
        info!("Using simulation mode with mock-agent");

        // Build the REST task harness using simulation mode.
        // Pass the actual working_copy_mode so the server provisions the workspace.
        // The server will call `ah agent workspace prepare` to create the isolated workspace.
        let mut builder = RestTaskHarnessBuilder::new(scenario_path.to_path_buf())
            .working_dir(source_path.to_path_buf())
            .timeout(timeout)
            .prompt(&initial_prompt)
            .working_copy_mode(working_copy_mode)
            .snapshot_preference(snapshot_preference.to_vec());

        // Add commit hash for workspace provisioning (required by TaskExecutor)
        if let Some(hash) = commit_hash {
            builder = builder.commit_hash(hash);
        }
        if let Some(socket) = snapshot_daemon_socket {
            builder =
                builder.agent_env_override("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket.to_string());
        }

        // Configure sandbox if not disabled
        if let Some(sandbox_config) = sandbox_profile.to_config() {
            builder = builder.sandbox_config(sandbox_config);
        }

        // Add log directory for debug logging
        if let Some(dir) = log_dir {
            builder = builder.log_dir(dir);
        }

        let harness = builder.build().await.context("Failed to build REST task harness")?;
        (harness, None::<TestOrchestrator>)
    };

    // Use send_prompt which internally:
    // 1. Calls ensure_task_launched() to start server, create task manager, and create task
    // 2. Calls collect_events() to gather events from SSE stream
    // The events returned are already TestEvents, so no conversion needed.
    let execution_result: Result<_> = async {
        let events = harness
            .send_prompt(&initial_prompt)
            .await
            .context("Failed to run scenario via REST API")?;

        debug!("REST API execution collected {} events", events.len());

        // Get the effective working directory where the agent actually wrote files
        let effective_workspace = harness.effective_working_dir().to_path_buf();

        let captured_fs_evidence = if matches!(working_copy_mode, "in_place" | "in-place") {
            None
        } else {
            Some(
                capture_live_filesystem_evidence(
                    &effective_workspace,
                    scenario_expects_marker_edit(&scenario),
                )
                .with_context(|| {
                    format!(
                        "capture filesystem evidence before stopping REST session in {} mode",
                        working_copy_mode
                    )
                })?,
            )
        };

        Ok((events, effective_workspace, captured_fs_evidence))
    }
    .await;

    // Stop the REST server and child agent process before the next matrix cell
    // starts. The executor owns cleanup tokens for locally provisioned
    // workspaces and releases them on this explicit stop; evidence captured at
    // the task-completion boundary remains available for content assertions.
    let rest_shutdown_result = harness.shutdown_runtime().await;
    let proxy_shutdown_result = match proxy_orchestrator.as_mut() {
        Some(orchestrator) => {
            orchestrator.cleanup().await.context("Failed to shut down REST scenario proxy")
        }
        None => Ok(()),
    };
    let shutdown_result = match (rest_shutdown_result, proxy_shutdown_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(rest_error), Ok(())) => Err(rest_error),
        (Ok(()), Err(proxy_error)) => Err(proxy_error),
        (Err(rest_error), Err(proxy_error)) => Err(rest_error).context(format!(
            "REST harness shutdown failed and proxy cleanup also failed: {proxy_error:#}"
        )),
    };
    let (events, effective_workspace, captured_fs_evidence) =
        match (execution_result, shutdown_result) {
            (Ok(result), Ok(())) => result,
            (Ok(_), Err(cleanup_error)) => {
                return Err(cleanup_error).context("Failed to shut down REST harness runtime");
            }
            (Err(run_error), Ok(())) => return Err(run_error),
            (Err(run_error), Err(cleanup_error)) => {
                return Err(run_error).context(format!(
                    "REST execution failed and runtime cleanup also failed: {cleanup_error:#}"
                ));
            }
        };

    let native_cow_workspace = matches!(working_copy_mode, "cow-overlay" | "cow_overlay")
        && snapshot_preference
            .first()
            .is_some_and(|provider| matches!(provider.as_str(), "zfs" | "btrfs"));
    if native_cow_workspace && effective_workspace.exists() {
        anyhow::bail!(
            "REST executor left native CoW workspace mounted after stop: {}",
            effective_workspace.display()
        );
    }

    Ok((events, effective_workspace, captured_fs_evidence))
}

/// Run a scenario via Native TUI mode.
///
/// This spawns the agent in Native TUI mode (without ACP protocol) and uses
/// the LLM API Proxy to provide scripted responses. Events are captured by
/// watching the agent's session file.
///
/// # Architecture
///
/// ```text
/// LLM API Proxy (port) ← Agent (Native TUI Mode)
///                              │
///                              └── Session File → SessionFileWatcher → Events
/// ```
///
/// # Parameters
///
/// - `scenario_path`: Path to the scenario YAML file
/// - `workspace_path`: Working directory for the agent
/// - `timeout`: Maximum execution time
/// - `agent`: Agent type to test
async fn run_scenario_via_native_tui(
    scenario_path: &Path,
    workspace_path: &Path,
    timeout: Duration,
    agent: AgentType,
) -> Result<(Vec<TestEvent>, PathBuf)> {
    info!(
        "Running scenario '{}' via Native TUI (timeout: {:?}, agent: {:?})",
        scenario_path.display(),
        timeout,
        agent
    );

    // Check if this agent supports Native TUI mode
    if !agent.supports_native_tui() {
        return Err(anyhow::anyhow!(
            "Agent {:?} does not support Native TUI mode",
            agent
        ));
    }

    // MockAgent doesn't support Native TUI mode - it only works via ACP
    if agent == AgentType::MockAgent {
        return Err(anyhow::anyhow!(
            "MockAgent does not support Native TUI mode. Use DirectAcp or RestApi execution mode."
        ));
    }

    // Build the Native TUI harness
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path.to_path_buf())
        .agent_type(agent)
        .working_dir(workspace_path.to_path_buf())
        .timeout(timeout)
        .idle_timeout(Duration::from_secs(10))
        .build()
        .await
        .context("Failed to build Native TUI harness")?;

    // Get initial prompt from scenario
    let scenario = ah_scenario_format::Scenario::from_file(scenario_path)
        .context("Failed to load scenario")?;
    let initial_prompt = scenario
        .effective_initial_prompt()
        .unwrap_or_else(|| "Execute the task".to_string());

    // Send prompt and collect events
    let events = harness
        .send_prompt(&initial_prompt)
        .await
        .context("Failed to run scenario via Native TUI")?;

    debug!("Native TUI execution collected {} events", events.len());

    // Get the effective working directory
    let effective_workspace = harness.working_dir().to_path_buf();

    Ok((events, effective_workspace))
}

/// Test client for sandbox matrix tests that collects events and handles file operations.
#[derive(Clone)]
struct SandboxTestClient {
    events: Arc<Mutex<Vec<TestEvent>>>,
    workspace_path: PathBuf,
}

impl SandboxTestClient {
    fn new(events: Arc<Mutex<Vec<TestEvent>>>, workspace_path: PathBuf) -> Self {
        Self {
            events,
            workspace_path,
        }
    }
}

use agent_client_protocol as acp;

#[async_trait::async_trait(?Send)]
impl acp::Client for SandboxTestClient {
    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        use agent_client_protocol_schema::SessionUpdate;

        let mut events = self.events.lock().await;

        match &args.update {
            SessionUpdate::AgentMessageChunk {
                content: acp::ContentBlock::Text(text),
            } => {
                events.push(TestEvent::Text {
                    content: text.text.clone(),
                    ts: chrono::Utc::now(),
                });
            }
            SessionUpdate::AgentThoughtChunk {
                content: acp::ContentBlock::Text(text),
            } => {
                events.push(TestEvent::Thinking {
                    content: text.text.clone(),
                    ts: chrono::Utc::now(),
                });
            }
            SessionUpdate::ToolCallUpdate(update) => {
                if let Some(title) = &update.fields.title {
                    // For now, use empty object for args since parsing RawValue is complex
                    // The tool call events are primarily for logging, not verification
                    events.push(TestEvent::ToolUse {
                        name: title.clone(),
                        args: serde_json::json!({}),
                        execution_id: update.id.0.to_string(),
                        ts: chrono::Utc::now(),
                    });
                }
            }
            _ => {}
        }

        Ok(())
    }

    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        debug!("Permission requested, auto-allowing first option");
        if args.options.is_empty() {
            return Err(acp::Error::internal_error());
        }
        Ok(acp::RequestPermissionResponse {
            outcome: acp::RequestPermissionOutcome::Selected {
                option_id: args.options[0].id.clone(),
            },
            meta: None,
        })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        debug!("Read text file: {}", args.path.display());

        // Resolve path relative to workspace
        let full_path = if args.path.is_absolute() {
            args.path.clone()
        } else {
            self.workspace_path.join(&args.path)
        };

        let content = tokio::fs::read_to_string(&full_path).await.unwrap_or_else(|_| String::new());

        Ok(acp::ReadTextFileResponse {
            content,
            meta: None,
        })
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        debug!(
            "Write text file: {} ({} bytes)",
            args.path.display(),
            args.content.len()
        );

        // Resolve path relative to workspace
        let full_path = if args.path.is_absolute() {
            args.path.clone()
        } else {
            self.workspace_path.join(&args.path)
        };

        // Ensure parent directory exists
        if let Some(parent) = full_path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }

        // Write the file
        tokio::fs::write(&full_path, &args.content).await.map_err(|e| {
            warn!("File write failed: {}", e);
            acp::Error::internal_error()
        })?;

        info!("Wrote file: {}", full_path.display());

        // Record as tool result event
        let mut events = self.events.lock().await;
        events.push(TestEvent::ToolResult {
            name: "write_text_file".to_string(),
            output: format!(
                "Wrote {} bytes to {}",
                args.content.len(),
                args.path.display()
            ),
            execution_id: "write".to_string(),
            ts: chrono::Utc::now(),
        });

        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        debug!("Create terminal: {}", args.command);
        Ok(acp::CreateTerminalResponse {
            terminal_id: format!("term-{}", uuid::Uuid::new_v4()).into(),
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        _args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        Ok(acp::TerminalOutputResponse {
            output: String::new(),
            truncated: false,
            exit_status: Some(acp::TerminalExitStatus {
                exit_code: Some(0),
                signal: None,
                meta: None,
            }),
            meta: None,
        })
    }

    async fn wait_for_terminal_exit(
        &self,
        _args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        Ok(acp::WaitForTerminalExitResponse {
            exit_status: acp::TerminalExitStatus {
                exit_code: Some(0),
                signal: None,
                meta: None,
            },
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        _args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    async fn release_terminal(
        &self,
        _args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_sandbox_matrix_test_log(test_name: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/acp-client-runs-scenario");
        std::fs::create_dir_all(&log_dir).expect("create sandbox-matrix regression log directory");
        log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()))
    }

    fn sandbox_matrix_log_hint(log_path: &Path) -> String {
        let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("{} ({size} bytes)", log_path.display())
    }

    /// Test default configuration.
    #[test]
    fn test_default_config() {
        let config = SandboxedMatrixConfig::default();

        assert!(!config.agents.is_empty());
        assert!(!config.working_copy_modes.is_empty());
        assert!(!config.sandbox_profiles.is_empty());
    }

    #[test]
    fn matrix_temp_dirs_use_visible_names_and_cleanup() {
        let log_path = unique_sandbox_matrix_test_log("matrix-visible-temp-dirs");
        let default_dir =
            create_temp_dir_in(None, "source").expect("create default matrix tempdir");
        let default_name = default_dir
            .path()
            .file_name()
            .expect("default matrix tempdir has a file name")
            .to_string_lossy()
            .into_owned();
        let default_root = default_matrix_temp_root();

        let base = tempfile::Builder::new()
            .prefix("matrix-base-")
            .tempdir()
            .expect("create explicit matrix temp root");
        let explicit_dir = create_temp_dir_in(Some(base.path()), "workspace")
            .expect("create nested matrix tempdir");
        let explicit_path = explicit_dir.path().to_path_buf();
        let explicit_name = explicit_path
            .file_name()
            .expect("nested matrix tempdir has a file name")
            .to_string_lossy()
            .into_owned();
        drop(explicit_dir);
        let remaining_entries = std::fs::read_dir(base.path())
            .expect("read explicit matrix temp root")
            .collect::<std::io::Result<Vec<_>>>()
            .expect("collect explicit matrix temp root entries");

        std::fs::write(
            &log_path,
            format!(
                "default_root={}\ndefault={}\ndefault_has_hidden_component={}\nexplicit={}\nexplicit_exists_after_drop={}\nremaining_entries={}\n",
                default_root.display(),
                default_dir.path().display(),
                has_hidden_path_component(default_dir.path()),
                explicit_path.display(),
                explicit_path.exists(),
                remaining_entries.len()
            ),
        )
        .expect("write visible matrix tempdir regression log");
        let log_hint = sandbox_matrix_log_hint(&log_path);

        assert!(
            default_name.starts_with("source-") && !default_name.starts_with('.'),
            "default matrix tempdir must have an agent-visible name; log={log_hint}"
        );
        assert!(
            default_dir.path().starts_with(&default_root)
                && !has_hidden_path_component(default_dir.path()),
            "default matrix tempdir must avoid the suite's hidden TMPDIR; log={log_hint}"
        );
        assert!(
            explicit_name.starts_with("workspace-") && !explicit_name.starts_with('.'),
            "nested matrix tempdir must have an agent-visible name; log={log_hint}"
        );
        assert!(
            !explicit_path.exists(),
            "nested matrix tempdir must be removed on drop; log={log_hint}"
        );
        assert!(
            remaining_entries.is_empty(),
            "matrix tempdir creation must not leak an unused sibling; log={log_hint}"
        );
    }

    #[test]
    fn matrix_log_runs_are_unique_per_invocation() {
        let log_path = unique_sandbox_matrix_test_log("matrix-unique-run-logs");
        let base = tempfile::tempdir().expect("create matrix log root");
        let first = create_matrix_run_log_dir(base.path()).expect("create first matrix run log");
        let second = create_matrix_run_log_dir(base.path()).expect("create second matrix run log");

        std::fs::write(
            &log_path,
            format!(
                "base={}\nfirst={}\nsecond={}\n",
                base.path().display(),
                first.display(),
                second.display()
            ),
        )
        .expect("write unique matrix run log regression output");
        let log_hint = sandbox_matrix_log_hint(&log_path);

        assert_ne!(
            first, second,
            "matrix invocations must not reuse logs; log={log_hint}"
        );
        assert!(
            first.is_dir(),
            "first matrix log directory is missing; log={log_hint}"
        );
        assert!(
            second.is_dir(),
            "second matrix log directory is missing; log={log_hint}"
        );
        assert!(
            first.file_name().is_some_and(|name| name.to_string_lossy().starts_with("run-")),
            "matrix run log directory must expose its invocation boundary; log={log_hint}"
        );
    }

    #[test]
    fn matrix_log_setup_fails_closed() {
        let log_path = unique_sandbox_matrix_test_log("matrix-log-setup-fails-closed");
        let fixture = tempfile::tempdir().expect("create matrix log fixture");
        let invalid_root = fixture.path().join("not-a-directory");
        std::fs::write(&invalid_root, b"occupied by a regular file")
            .expect("create invalid matrix log root");

        let result = create_matrix_run_log_dir(&invalid_root);
        std::fs::write(
            &log_path,
            format!(
                "invalid_root={}\nresult={result:?}\n",
                invalid_root.display()
            ),
        )
        .expect("write fail-closed matrix log regression output");
        assert!(
            result.is_err(),
            "matrix execution must not continue without its requested evidence directory; log={}",
            sandbox_matrix_log_hint(&log_path)
        );
    }

    /// Test OpenCode matrix command propagates generated config through REST.
    #[test]
    fn test_matrix_opencode_command_includes_generated_config() {
        let log_path = unique_sandbox_matrix_test_log("rest-opencode-generated-config");
        let config_path = Path::new("/tmp/opencode-matrix.jsonc");
        let command =
            matrix_acp_agent_command(AgentType::OpenCode, Some(config_path), "http://127.0.0.1:1");
        std::fs::write(&log_path, format!("command={command}\n"))
            .expect("write OpenCode command regression log");
        let log_hint = sandbox_matrix_log_hint(&log_path);

        assert!(
            command.contains("OPENCODE_CONFIG=/tmp/opencode-matrix.jsonc"),
            "log={log_hint}"
        );
        assert!(
            command.contains("OPENCODE_DISABLE_PROJECT_CONFIG=true"),
            "log={log_hint}"
        );
        assert!(
            command.contains("OPENCODE_DISABLE_MODELS_FETCH=true"),
            "log={log_hint}"
        );
        assert!(
            command.contains("OPENCODE_DISABLE_DEFAULT_PLUGINS=true"),
            "log={log_hint}"
        );
        assert!(command.contains("opencode-local acp"), "log={log_hint}");
    }

    #[test]
    fn rest_codex_command_pins_the_fixture_provider() {
        let log_path = unique_sandbox_matrix_test_log("rest-codex-fixture-provider");
        let command = matrix_acp_agent_command(AgentType::Codex, None, "http://127.0.0.1:43123");
        let parsed = ah_domain_types::AcpLaunchCommand::from_command_string(&command)
            .expect("parse generated Codex ACP command");
        std::fs::write(&log_path, format!("command={command}\nparsed={parsed:?}\n"))
            .expect("write Codex command regression log");
        let log_hint = sandbox_matrix_log_hint(&log_path);

        assert_eq!(parsed.binary, PathBuf::from("codex-acp"), "log={log_hint}");
        assert!(
            parsed
                .args
                .iter()
                .any(|arg| arg == "openai_base_url=\"http://127.0.0.1:43123/v1\""),
            "Codex command omitted the fixture base URL; log={log_hint}"
        );
        assert!(
            parsed.args.iter().any(|arg| {
                arg.contains("model_providers.agent_harbor=")
                    && arg.contains("http://127.0.0.1:43123/v1")
                    && arg.contains("wire_api = \"responses\"")
            }),
            "Codex command omitted the custom fixture provider; log={log_hint}"
        );
        assert!(
            parsed.args.iter().any(|arg| arg == "model_provider=\"agent_harbor\""),
            "Codex command did not select the fixture provider; log={log_hint}"
        );
    }

    #[test]
    fn rest_real_agents_use_hermetic_user_configuration() {
        let log_path = unique_sandbox_matrix_test_log("rest-real-agent-hermetic-home");
        let source = tempfile::tempdir().expect("create hermetic agent source");
        let codex = hermetic_real_agent_env(AgentType::Codex, source.path())
            .expect("build Codex environment");
        let goose = hermetic_real_agent_env(AgentType::Goose, source.path())
            .expect("build Goose environment");
        let codex = codex.into_iter().collect::<std::collections::HashMap<_, _>>();
        let goose = goose.into_iter().collect::<std::collections::HashMap<_, _>>();

        std::fs::write(&log_path, format!("codex={codex:?}\ngoose={goose:?}\n"))
            .expect("write hermetic environment regression log");
        let log_hint = sandbox_matrix_log_hint(&log_path);
        let real_home = std::env::var("HOME").unwrap_or_default();

        for (agent, env) in [("Codex", &codex), ("Goose", &goose)] {
            for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
                let value = env
                    .get(key)
                    .unwrap_or_else(|| panic!("{agent} is missing {key}; log={log_hint}"));
                assert!(
                    value.starts_with(source.path().to_string_lossy().as_ref()),
                    "{agent} {key} escaped the per-cell source: {value}; log={log_hint}"
                );
                assert_ne!(
                    value, &real_home,
                    "{agent} inherited the developer home; log={log_hint}"
                );
            }
        }

        let codex_home = PathBuf::from(codex.get("CODEX_HOME").expect("Codex has CODEX_HOME"));
        assert!(
            codex_home.is_dir(),
            "CODEX_HOME must exist before launch; log={log_hint}"
        );
        assert!(
            !goose.contains_key("CODEX_HOME"),
            "Goose must not receive Codex-specific state; log={log_hint}"
        );
        assert_eq!(
            goose.get("GOOSE_DISABLE_SESSION_NAMING").map(String::as_str),
            Some("true"),
            "Goose fixture must reserve its single response for the prompt; log={log_hint}"
        );

        let goose_home = source.path().join(".ah-test-agent-home").join("goose-local");
        for (key, path) in goose_isolated_home_env(&goose_home) {
            let expected = path.to_string_lossy().into_owned();
            assert_eq!(
                goose.get(key).map(String::as_str),
                Some(expected.as_str()),
                "Goose {key} did not use the complete isolated path contract; log={log_hint}"
            );
        }
        let expected_path_root =
            goose_isolated_path_root(&goose_home).to_string_lossy().into_owned();
        assert_eq!(
            goose.get(GOOSE_PATH_ROOT_ENV_VAR).map(String::as_str),
            Some(expected_path_root.as_str()),
            "Goose did not neutralize inherited GOOSE_PATH_ROOT; log={log_hint}"
        );
    }

    #[test]
    fn antigravity_hermetic_routes_cover_auth_inference_and_unleash() {
        let log_path = unique_sandbox_matrix_test_log("antigravity-hermetic-routes");
        let routes = hermetic_antigravity_request_capture_routes("http://192.0.2.10:18081");
        std::fs::write(&log_path, format!("{routes}\n")).expect("write route regression log");

        for host in [
            "cloudcode-pa.googleapis.com",
            "antigravity-unleash.goog",
            "oauth2.googleapis.com",
            "www.googleapis.com",
        ] {
            assert!(
                routes.contains(&format!("{host}=http://192.0.2.10:18081")),
                "missing hermetic route for {host}; log={}",
                sandbox_matrix_log_hint(&log_path)
            );
        }
        assert!(
            !routes.contains("https://"),
            "hermetic routes must not retain a production upstream; routes={routes}; log={}",
            sandbox_matrix_log_hint(&log_path)
        );
    }

    /// Test cell count calculation.
    #[test]
    fn test_total_cells() {
        let config = SandboxedMatrixConfig {
            agents: vec![AgentType::MockAgent, AgentType::OpenCode],
            working_copy_modes: vec!["in_place".to_string(), "git_worktree".to_string()],
            sandbox_profiles: vec![SandboxProfile::Disabled, SandboxProfile::NetworkIsolated],
            timeout: Duration::from_secs(30),
            ..Default::default()
        };

        assert_eq!(config.total_cells(), 8); // 2 × 2 × 2
    }

    /// Test results aggregation.
    #[test]
    fn test_results_aggregation() {
        let config = SandboxedMatrixConfig::default();
        let mut results = SandboxedMatrixResults::new(config);

        // Add a passed cell
        results.add_cell(SandboxedCellResult {
            agent: AgentType::MockAgent,
            working_copy_mode: "in_place".to_string(),
            sandbox_profile: SandboxProfile::Disabled,
            execution_mode: ExecutionMode::DirectAcp,
            events: vec![],
            fs_verification: None,
            sandbox_verification: None,
            outcome: CellOutcome::Passed,
            log_dir: None,
        });

        // Add a skipped cell
        results.add_cell(SandboxedCellResult::skipped(
            AgentType::OpenCode,
            "overlay".to_string(),
            SandboxProfile::Disabled,
            ExecutionMode::DirectAcp,
            "Mode not available".to_string(),
        ));

        // Add a failed cell
        results.add_cell(SandboxedCellResult::failed(
            AgentType::MockAgent,
            "git_worktree".to_string(),
            SandboxProfile::NetworkIsolated,
            ExecutionMode::DirectAcp,
            "Test error".to_string(),
        ));

        assert_eq!(results.passed_count(), 1);
        assert_eq!(results.skipped_count(), 1);
        assert_eq!(results.failed_count(), 1);
        assert!(results.has_passes());
        assert!(results.has_failures());
        assert!(!results.all_passed());
    }

    /// Test event parity with identical counts.
    #[test]
    fn test_event_parity_identical() {
        let config = SandboxedMatrixConfig::default();
        let mut results = SandboxedMatrixResults::new(config);

        results.add_cell(SandboxedCellResult {
            agent: AgentType::MockAgent,
            working_copy_mode: "in_place".to_string(),
            sandbox_profile: SandboxProfile::Disabled,
            execution_mode: ExecutionMode::DirectAcp,
            events: vec![TestEvent::Text {
                content: "test".to_string(),
                ts: chrono::Utc::now(),
            }],
            fs_verification: None,
            sandbox_verification: None,
            outcome: CellOutcome::Passed,
            log_dir: None,
        });

        results.add_cell(SandboxedCellResult {
            agent: AgentType::MockAgent,
            working_copy_mode: "git_worktree".to_string(),
            sandbox_profile: SandboxProfile::Disabled,
            execution_mode: ExecutionMode::DirectAcp,
            events: vec![TestEvent::Text {
                content: "test".to_string(),
                ts: chrono::Utc::now(),
            }],
            fs_verification: None,
            sandbox_verification: None,
            outcome: CellOutcome::Passed,
            log_dir: None,
        });

        assert!(results.has_event_parity());
    }

    /// Test summary generation.
    #[test]
    fn test_summary() {
        let config = SandboxedMatrixConfig::default();
        let results = SandboxedMatrixResults::new(config);

        let summary = results.summary();
        assert!(summary.contains("Passed:"));
        assert!(summary.contains("Failed:"));
        assert!(summary.contains("Skipped:"));
    }

    /// The network probe returns a different marker for isolated and connected
    /// profiles, so its scenario must accept either successful real-tool output.
    /// Pinning a generic `result` string makes the proxy reject both markers and
    /// leaves real agents retrying empty model responses until timeout.
    #[test]
    fn network_check_scenario_does_not_pin_profile_dependent_tool_result() {
        let log_path = unique_sandbox_matrix_test_log("network-check-profile-dependent-result");
        let scenario_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("scenarios/sandbox_verification/network_check_fast.yaml");
        let scenario =
            ah_scenario_format::Scenario::from_file(&scenario_path).unwrap_or_else(|error| {
                panic!(
                    "load {}: {error:#}; log={}",
                    scenario_path.display(),
                    log_path.display()
                )
            });
        let tool_use = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    Some(agent_tool_use)
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!(
                    "network scenario has no agentToolUse; log={}",
                    log_path.display()
                )
            });

        std::fs::write(
            &log_path,
            format!(
                "scenario={}\ntool_name={}\nstatus={:?}\nresult={:?}\n",
                scenario_path.display(),
                tool_use.tool_name,
                tool_use.status,
                tool_use.result
            ),
        )
        .unwrap_or_else(|error| panic!("write regression log {}: {error}", log_path.display()));
        let log_hint = sandbox_matrix_log_hint(&log_path);

        assert_eq!(
            tool_use.status.as_deref(),
            Some("ok"),
            "network probe must still require successful execution; log={log_hint}"
        );
        assert!(
            tool_use.result.is_none(),
            "network probe result varies by sandbox profile; log={log_hint}"
        );
    }
}
