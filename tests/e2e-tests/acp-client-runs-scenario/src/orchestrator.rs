// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test orchestrator for managing proxy and agent process lifecycles.
//!
//! This module provides `TestOrchestrator` which manages the full test lifecycle:
//! 1. Spawn LLM API Proxy in test-server mode
//! 2. Spawn OpenCode agent with custom configuration
//! 3. Establish ACP connection over stdin/stdout
//! 4. Clean up processes on test completion
//!
//! # Example
//!
//! ```no_run
//! use acp_client_runs_scenario::orchestrator::TestOrchestrator;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let mut orchestrator = TestOrchestrator::new();
//!
//! // Spawn proxy with scenario
//! let proxy = orchestrator.spawn_proxy(
//!     PathBuf::from("tests/scenarios/basic/simple_text.yaml"),
//!     18081,
//! ).await?;
//!
//! // Spawn agent pointing to proxy
//! let agent = orchestrator.spawn_agent(18081).await?;
//!
//! // Connect ACP client to agent
//! let connection = orchestrator.connect_acp(&agent).await?;
//!
//! // Run tests...
//!
//! // Cleanup
//! orchestrator.cleanup().await?;
//! # Ok(())
//! # }
//! ```

use crate::agent_handle::AgentHandle;
use crate::agent_launcher::AgentLauncher;
use crate::agent_types::AgentType;
use crate::config_gen;
use crate::proxy_handle::{PORT_DISCOVERY_TIMEOUT, ProxyHandle};
use crate::workspace_binaries;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, info, warn};

fn resolve_llm_api_proxy_bin() -> Result<PathBuf> {
    if let Ok(bin) = std::env::var("LLM_API_PROXY_BIN") {
        return Ok(PathBuf::from(bin));
    }

    workspace_binaries::resolve_or_build_binary("llm-api-proxy")
}

fn proxy_agent_version(agent_type: AgentType, pinned_version: Option<&str>) -> Option<String> {
    pinned_version
        .filter(|version| !version.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| agent_type.detect_agent_version())
}

/// Default timeout for spawning processes (30 seconds)
const DEFAULT_SPAWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Default timeout for health checks (5 seconds)
const DEFAULT_HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Optional compatibility and persistence settings for a proxy test process.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProxySpawnDiagnostics<'a> {
    /// Request/response JSONL emitted by `llm-api-proxy`.
    pub request_log: Option<&'a Path>,
    /// Exact version of the production agent binary under test.
    pub pinned_agent_version: Option<&'a str>,
    /// Combined proxy command/stdout/stderr/lifecycle log.
    pub process_log: Option<&'a Path>,
}

/// Test orchestrator that manages proxy and agent process lifecycles
pub struct TestOrchestrator {
    /// Active proxy processes
    proxies: Vec<ProxyHandle>,

    /// Active agent processes
    agents: Vec<AgentHandle>,

    /// Timeout for spawning processes
    spawn_timeout: Duration,

    /// Timeout for health checks
    health_check_timeout: Duration,

    /// Working directory for temporary files (configs, logs)
    working_dir: PathBuf,

    /// When set, the proxy is launched with `--notification-socket` so it
    /// broadcasts its expected tool-use events. The REST server consumes them
    /// through the proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion
    /// M4). Off by default so unrelated tests are unaffected.
    enable_notification_socket: bool,

    /// Address passed to the proxy's `--host` flag. Loopback is the safe
    /// default; sandbox matrix tests opt into a wildcard bind so slirp can
    /// reach the hermetic proxy through a host non-loopback address.
    proxy_bind_host: String,
}

impl TestOrchestrator {
    /// Create a new test orchestrator with default settings
    pub fn new() -> Self {
        Self {
            proxies: Vec::new(),
            agents: Vec::new(),
            spawn_timeout: DEFAULT_SPAWN_TIMEOUT,
            health_check_timeout: DEFAULT_HEALTH_CHECK_TIMEOUT,
            working_dir: std::env::temp_dir(),
            enable_notification_socket: false,
            proxy_bind_host: "127.0.0.1".to_string(),
        }
    }

    /// Launch the proxy with an expected-events notification socket so a REST
    /// server configured with the proxy -> AHR tool-event bridge can mirror the
    /// proxy-observed tool calls into the AHR (Agent-Test-Matrix-Completion M4).
    ///
    /// After spawning, read the chosen socket path via
    /// [`ProxyHandle::notification_socket_path`].
    pub fn with_notification_socket(mut self) -> Self {
        self.enable_notification_socket = true;
        self
    }

    /// Select the address used by subsequently spawned LLM test proxies.
    pub fn with_proxy_bind_host(mut self, host: impl Into<String>) -> Self {
        self.proxy_bind_host = host.into();
        self
    }

    /// Set the spawn timeout
    pub fn with_spawn_timeout(mut self, timeout: Duration) -> Self {
        self.spawn_timeout = timeout;
        self
    }

    /// Set the health check timeout
    pub fn with_health_check_timeout(mut self, timeout: Duration) -> Self {
        self.health_check_timeout = timeout;
        self
    }

    /// Set the working directory for temporary files
    pub fn with_working_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.working_dir = dir.as_ref().to_path_buf();
        self
    }

    /// Spawn the LLM API Proxy in test-server mode with dynamic port allocation.
    ///
    /// This is the recommended method for tests. It uses OS-assigned port allocation
    /// to avoid race conditions when tests run in parallel. The actual port can be
    /// retrieved from the returned `ProxyHandle` via `proxy.port()`.
    ///
    /// # Arguments
    /// * `scenario_file` - Path to the scenario file for mock responses
    ///
    /// # Returns
    /// A `ProxyHandle` that manages the proxy process lifecycle
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # use std::path::PathBuf;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// let proxy = orchestrator.spawn_proxy_dynamic(
    ///     PathBuf::from("tests/scenarios/basic/simple_text.yaml"),
    /// ).await?;
    /// let port = proxy.port(); // Get the OS-assigned port
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_proxy_dynamic(
        &mut self,
        scenario_file: impl AsRef<Path>,
    ) -> Result<ProxyHandle> {
        self.spawn_proxy(scenario_file, 0).await
    }

    /// Spawn the LLM API Proxy in test-server mode.
    ///
    /// # Arguments
    /// * `scenario_file` - Path to the scenario file for mock responses
    /// * `port` - Port to bind the proxy to (use 0 for dynamic allocation)
    ///
    /// # Returns
    /// A `ProxyHandle` that manages the proxy process lifecycle
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # use std::path::PathBuf;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// // Use port 0 for dynamic allocation (recommended)
    /// let proxy = orchestrator.spawn_proxy(
    ///     PathBuf::from("tests/scenarios/basic/simple_text.yaml"),
    ///     0,
    /// ).await?;
    /// let actual_port = proxy.port();
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_proxy(
        &mut self,
        scenario_file: impl AsRef<Path>,
        port: u16,
    ) -> Result<ProxyHandle> {
        self.spawn_proxy_with_backend_style(scenario_file, port, None).await
    }

    /// Spawn the LLM API Proxy in test-server mode with optional backend style
    ///
    /// # Arguments
    /// * `scenario_file` - Path to the scenario file for mock responses
    /// * `port` - Port to bind the proxy to
    /// * `backend_style` - Optional backend API style for cross-style translation testing
    ///
    /// # Returns
    /// A `ProxyHandle` that manages the proxy process lifecycle
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # use std::path::PathBuf;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// let proxy = orchestrator.spawn_proxy_with_backend_style(
    ///     PathBuf::from("tests/scenarios/basic/simple_text.yaml"),
    ///     18081,
    ///     Some("anthropic"),
    /// ).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_proxy_with_backend_style(
        &mut self,
        scenario_file: impl AsRef<Path>,
        port: u16,
        backend_style: Option<&str>,
    ) -> Result<ProxyHandle> {
        // Default to opencode for backward compatibility
        self.spawn_proxy_for_agent(scenario_file, port, AgentType::OpenCode, backend_style)
            .await
    }

    /// Spawn the LLM API Proxy in test-server mode for a specific agent type
    ///
    /// This method allows specifying the agent type so the proxy knows what
    /// API format to expect (e.g., OpenAI Chat Completions vs Responses API).
    ///
    /// # Arguments
    /// * `scenario_file` - Path to the scenario file for mock responses
    /// * `port` - Port to bind the proxy to
    /// * `agent_type` - The type of agent that will connect to this proxy
    /// * `backend_style` - Optional backend API style for cross-style translation testing
    ///
    /// # Returns
    /// A `ProxyHandle` that manages the proxy process lifecycle
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # use acp_client_runs_scenario::agent_types::AgentType;
    /// # use std::path::PathBuf;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// let proxy = orchestrator.spawn_proxy_for_agent(
    ///     PathBuf::from("tests/scenarios/basic/simple_text.yaml"),
    ///     18081,
    ///     AgentType::Codex,
    ///     None,
    /// ).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_proxy_for_agent(
        &mut self,
        scenario_file: impl AsRef<Path>,
        port: u16,
        agent_type: AgentType,
        backend_style: Option<&str>,
    ) -> Result<ProxyHandle> {
        self.spawn_proxy_for_agent_with_options(
            scenario_file,
            port,
            agent_type,
            backend_style,
            None,
        )
        .await
    }

    /// Spawn LLM API Proxy with additional options including request logging.
    ///
    /// # Arguments
    /// * `scenario_file` - Path to the scenario YAML file
    /// * `port` - Port to listen on
    /// * `agent_type` - Type of agent to configure the proxy for
    /// * `backend_style` - Optional backend style (openai, anthropic)
    /// * `request_log` - Optional path for request/response logging
    pub async fn spawn_proxy_for_agent_with_options(
        &mut self,
        scenario_file: impl AsRef<Path>,
        port: u16,
        agent_type: AgentType,
        backend_style: Option<&str>,
        request_log: Option<&Path>,
    ) -> Result<ProxyHandle> {
        self.spawn_proxy_for_agent_with_diagnostics(
            scenario_file,
            port,
            agent_type,
            backend_style,
            ProxySpawnDiagnostics {
                request_log,
                ..ProxySpawnDiagnostics::default()
            },
        )
        .await
    }

    /// Spawn the proxy with an optional pinned agent version and persistent
    /// process log. A pinned version must match the binary selected by the
    /// production executor; PATH-based detection is only a fallback.
    pub async fn spawn_proxy_for_agent_with_diagnostics(
        &mut self,
        scenario_file: impl AsRef<Path>,
        port: u16,
        agent_type: AgentType,
        backend_style: Option<&str>,
        diagnostics: ProxySpawnDiagnostics<'_>,
    ) -> Result<ProxyHandle> {
        let scenario_file = scenario_file.as_ref();
        let request_log = diagnostics.request_log;
        let agent_type_str = agent_type.proxy_agent_type();

        info!(
            "Spawning LLM API Proxy on port {} with scenario: {} (agent_type: {}, backend_style: {:?}, request_log: {:?})",
            port,
            scenario_file.display(),
            agent_type_str,
            backend_style,
            request_log
        );

        // Verify scenario file exists
        if !scenario_file.exists() {
            anyhow::bail!("Scenario file not found: {}", scenario_file.display());
        }

        // Build the command
        let llm_api_proxy_bin =
            resolve_llm_api_proxy_bin().context("Failed to resolve llm-api-proxy binary")?;
        debug!(
            "Using llm-api-proxy binary: {}",
            llm_api_proxy_bin.display()
        );
        let mut cmd = Command::new(llm_api_proxy_bin);
        cmd.arg("test-server")
            .arg("--port")
            .arg(port.to_string())
            .arg("--host")
            .arg(&self.proxy_bind_host)
            .arg("--scenario-file")
            .arg(scenario_file)
            .arg("--agent-type")
            .arg(agent_type_str)
            .arg("--scenario-define")
            .arg(format!("workspace_root={}", self.working_dir.display()));

        // Avoid writing git-tracked fixtures during test runs. Developers can override this to
        // a stable, checked-in path (or any other location) by setting LLM_API_PROXY_AGENT_REQUESTS_DIR.
        if std::env::var_os("LLM_API_PROXY_AGENT_REQUESTS_DIR").is_none() {
            let agent_requests_dir = self.working_dir.join(format!(
                "llm-api-proxy-agent-requests-{}",
                uuid::Uuid::new_v4()
            ));
            debug!(
                "Setting LLM_API_PROXY_AGENT_REQUESTS_DIR={}",
                agent_requests_dir.display()
            );
            cmd.env("LLM_API_PROXY_AGENT_REQUESTS_DIR", agent_requests_dir);
        }

        // Detect and pass agent version (overrides User-Agent based detection
        // which is unreliable for agents like Codex that bake in "0.0.0")
        if let Some(version) = proxy_agent_version(agent_type, diagnostics.pinned_agent_version) {
            debug!("Configured proxy agent version: {}", version);
            cmd.arg("--agent-version").arg(version);
        }

        // Add backend style if specified
        if let Some(style) = backend_style {
            cmd.arg("--backend-style").arg(style);
        }

        // Add request logging if specified
        if let Some(log_path) = request_log {
            cmd.arg("--request-log").arg(log_path);
            cmd.arg("--log-body");
            cmd.arg("--log-headers");
            cmd.arg("--log-responses");
        }

        // Proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion M4):
        // when enabled, bind a notification socket the proxy broadcasts its
        // expected tool-use events on. Keep the path short (SUN_LEN) by placing
        // it in the system temp dir with a compact uuid-based name.
        let notification_socket_path = if self.enable_notification_socket {
            let socket_path = std::env::temp_dir().join(format!(
                "ah-llm-events-{}.sock",
                uuid::Uuid::new_v4().as_simple()
            ));
            cmd.arg("--notification-socket").arg(&socket_path);
            debug!(
                "Launching proxy with notification socket at {}",
                socket_path.display()
            );
            Some(socket_path)
        } else {
            None
        };

        // Keep the timeout inside the process lifecycle owner. Cancelling a
        // spawn future from here would bypass its explicit kill/reap/drain path.
        let mut proxy = ProxyHandle::spawn_with_log_timeout(
            cmd,
            port,
            scenario_file.to_path_buf(),
            diagnostics.process_log.map(Path::to_path_buf),
            self.spawn_timeout.min(PORT_DISCOVERY_TIMEOUT),
        )
        .await
        .context("Failed to spawn proxy")?;
        proxy.set_notification_socket_path(notification_socket_path);

        debug!("Proxy spawned successfully, PID: {}", proxy.pid());

        // Wait for proxy to be ready
        info!("Waiting for proxy health check...");
        let proxy = self.finish_proxy_startup(proxy).await?;

        info!("Proxy is ready");

        self.proxies.push(proxy.clone());
        Ok(proxy)
    }

    async fn finish_proxy_startup(&self, proxy: ProxyHandle) -> Result<ProxyHandle> {
        let readiness_result = match timeout(self.health_check_timeout, proxy.wait_ready()).await {
            Ok(result) => result.context("Proxy health check failed"),
            Err(error) => {
                Err(anyhow::Error::new(error).context("Timeout waiting for proxy health check"))
            }
        };
        match readiness_result {
            Ok(()) => Ok(proxy),
            Err(error) => match proxy.kill().await {
                Ok(()) => Err(error),
                Err(cleanup_error) => Err(error.context(format!(
                    "Proxy cleanup after readiness failure also failed: {cleanup_error:#}"
                ))),
            },
        }
    }

    /// Spawn OpenCode agent with configuration pointing to the proxy
    ///
    /// # Arguments
    /// * `proxy_port` - Port where the LLM API Proxy is listening
    ///
    /// # Returns
    /// An `AgentHandle` that provides stdin/stdout access for ACP
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// let agent = orchestrator.spawn_agent(18081).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_agent(&mut self, proxy_port: u16) -> Result<AgentHandle> {
        // Use default API style (OpenAI)
        self.spawn_agent_with_api_style(proxy_port, config_gen::ApiStyle::OpenAi).await
    }

    /// Spawn OpenCode agent with specific API style
    ///
    /// This method allows specifying whether to use OpenAI or Anthropic API style
    /// for the OpenCode configuration.
    ///
    /// # Arguments
    /// * `proxy_port` - Port where the LLM API Proxy is listening
    /// * `api_style` - API style to use (OpenAI or Anthropic)
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # use acp_client_runs_scenario::config_gen::ApiStyle;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// let agent = orchestrator.spawn_agent_with_api_style(18081, ApiStyle::Anthropic).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_agent_with_api_style(
        &mut self,
        proxy_port: u16,
        api_style: config_gen::ApiStyle,
    ) -> Result<AgentHandle> {
        info!("Spawning OpenCode agent with {:?} API style", api_style);

        // Generate session ID for this agent
        let session_id = uuid::Uuid::new_v4();

        // Generate opencode.jsonc configuration pointing to the proxy with specified API style
        let config_options = config_gen::ConfigOptions::new()
            .with_proxy_port(proxy_port)
            .with_session_id(session_id.to_string())
            .with_api_style(api_style);

        let config_path =
            config_gen::generate_opencode_config_with_options(&self.working_dir, &config_options)
                .context("Failed to generate OpenCode config")?;

        debug!(
            "Generated OpenCode config at: {} (API style: {:?})",
            config_path.display(),
            api_style
        );

        // Build the command. Resolve `opencode-local` to a full path because
        // `Command::new("opencode-local")` does not traverse PATHEXT on
        // Windows, so a `.cmd` shim (how the DIY toolchain ships it) would
        // not be found. `AgentType::OpenCode.resolve_binary()` uses
        // `which::which`, which honors PATHEXT on Windows and POSIX lookup
        // on unix.
        // OpenCode ACP mode uses OPENCODE_CONFIG env var to specify custom config location
        // See vendor/opencode/packages/opencode/src/flag/flag.ts
        let opencode_path = crate::agent_types::AgentType::OpenCode
            .resolve_binary()
            .ok_or_else(|| anyhow::anyhow!("opencode-local not on PATH"))?;
        let mut cmd = Command::new(opencode_path);
        cmd.arg("acp")
            .arg("--print-logs")
            // OpenCode resolves its data/config dirs from `HOME` on Unix and
            // `USERPROFILE` on Windows; set both for cross-platform isolation.
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir);
        // `PWD` alongside the cwd: OpenCode bootstraps a session directory from
        // `$PWD` as well as from `process.cwd()`. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &self.working_dir);
        for (key, value) in config_gen::opencode_test_env(&config_path) {
            cmd.env(key, value);
        }

        // Spawn with timeout
        let spawn_future = AgentHandle::spawn(cmd, config_path);
        let agent = timeout(self.spawn_timeout, spawn_future)
            .await
            .context("Timeout spawning agent")??;

        debug!("Agent spawned successfully, PID: {}", agent.pid());

        self.agents.push(agent.clone());
        Ok(agent)
    }

    /// Spawn an agent by type
    ///
    /// This method uses the AgentLauncher to spawn any supported agent type.
    /// Each agent is configured to point to the proxy with appropriate settings.
    ///
    /// # Arguments
    /// * `agent_type` - The type of agent to spawn
    /// * `proxy_port` - Port where the LLM API Proxy is listening
    ///
    /// # Returns
    /// An `AgentHandle` for the spawned agent
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # use acp_client_runs_scenario::agent_types::AgentType;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// let agent = orchestrator.spawn_agent_by_type(AgentType::Codex, 18081).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn spawn_agent_by_type(
        &mut self,
        agent_type: AgentType,
        proxy_port: u16,
    ) -> Result<AgentHandle> {
        info!("Spawning agent by type: {:?}", agent_type);

        // Generate session ID for this agent
        let session_id = uuid::Uuid::new_v4();
        let session_id_str = session_id.to_string();

        // Create agent launcher
        let launcher = AgentLauncher::new(&self.working_dir);

        // Check if agent is available
        if !launcher.is_agent_available(agent_type) {
            anyhow::bail!(
                "Agent not available: {} (type: {:?}). Make sure the binary is in PATH.",
                agent_type.binary_name(),
                agent_type
            );
        }

        // Spawn agent with timeout
        let spawn_future = launcher.spawn_agent(agent_type, proxy_port, &session_id_str);
        let agent = timeout(self.spawn_timeout, spawn_future)
            .await
            .context("Timeout spawning agent")??;

        debug!(
            "Agent {:?} spawned successfully, PID: {}",
            agent_type,
            agent.pid()
        );

        self.agents.push(agent.clone());
        Ok(agent)
    }

    /// Detect which agents are available in the environment
    ///
    /// This method checks which agent binaries are present in PATH.
    ///
    /// # Returns
    /// Vector of available agent types
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # async fn example() -> anyhow::Result<()> {
    /// let orchestrator = TestOrchestrator::new();
    /// let available = orchestrator.detect_available_agents();
    /// println!("Available agents: {:?}", available);
    /// # Ok(())
    /// # }
    /// ```
    pub fn detect_available_agents(&self) -> Vec<AgentType> {
        let launcher = AgentLauncher::new(&self.working_dir);
        launcher.detect_available_agents()
    }

    /// Establish ACP connection to the spawned agent
    ///
    /// # Arguments
    /// * `agent_handle` - Handle to the spawned agent process
    ///
    /// # Returns
    /// An `AcpConnection` that can be used to communicate with the agent via ACP
    ///
    /// # Note
    /// This method takes stdin/stdout from the agent handle and wraps them in
    /// `ClientSideConnection` from the ACP SDK for JSON-RPC 2.0 communication.
    pub async fn connect_acp(&self, agent_handle: &AgentHandle) -> Result<AcpConnection> {
        info!("Establishing ACP connection to agent");

        // Get stdin/stdout from the agent
        let stdin = agent_handle.stdin().context("Agent stdin not available")?;
        let stdout = agent_handle.stdout().context("Agent stdout not available")?;

        // Create ACP connection
        let connection = AcpConnection::new(stdin, stdout)
            .await
            .context("Failed to create ACP connection")?;

        info!("ACP connection established");
        Ok(connection)
    }

    /// Clean up all spawned processes
    ///
    /// This method kills all proxy and agent processes and waits for them to exit.
    /// It should be called in test cleanup to ensure no processes are left running.
    ///
    /// # Example
    /// ```no_run
    /// # use acp_client_runs_scenario::orchestrator::TestOrchestrator;
    /// # async fn example() -> anyhow::Result<()> {
    /// let mut orchestrator = TestOrchestrator::new();
    /// // ... spawn processes and run tests ...
    /// orchestrator.cleanup().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn cleanup(&mut self) -> Result<()> {
        info!(
            "Cleaning up orchestrator (proxies={}, agents={})",
            self.proxies.len(),
            self.agents.len()
        );

        // Kill all agents first (they depend on the proxy)
        for agent in self.agents.drain(..) {
            debug!("Killing agent PID: {}", agent.pid());
            if let Err(e) = agent.kill().await {
                warn!("Failed to kill agent PID {}: {}", agent.pid(), e);
            }
        }

        // Kill all proxies
        for proxy in self.proxies.drain(..) {
            debug!("Killing proxy PID: {}", proxy.pid());
            if let Err(e) = proxy.kill().await {
                warn!("Failed to kill proxy PID {}: {}", proxy.pid(), e);
            }
        }

        info!("Cleanup complete");
        Ok(())
    }

    /// Get the number of active proxy processes
    pub fn active_proxy_count(&self) -> usize {
        self.proxies.len()
    }

    /// Get the number of active agent processes
    pub fn active_agent_count(&self) -> usize {
        self.agents.len()
    }
}

impl Default for TestOrchestrator {
    fn default() -> Self {
        Self::new()
    }
}

// Ensure cleanup happens even if tests panic
impl Drop for TestOrchestrator {
    fn drop(&mut self) {
        // Note: We can't use async cleanup in Drop, so we do best-effort synchronous cleanup
        // Tests should call cleanup() explicitly before dropping
        if !self.proxies.is_empty() || !self.agents.is_empty() {
            warn!(
                "TestOrchestrator dropped with active processes (proxies={}, agents={}). \
                 Call cleanup() explicitly in tests.",
                self.proxies.len(),
                self.agents.len()
            );
        }
    }
}

/// ACP connection to an agent process
///
/// This wraps the stdin/stdout streams of the agent process with ACP protocol handling
/// using the `ClientSideConnection` from the agent-client-protocol SDK.
pub struct AcpConnection {
    // Placeholder for now - will implement full connection in next steps
    _stdin: crate::agent_handle::AgentStdin,
    _stdout: crate::agent_handle::AgentStdout,
}

impl AcpConnection {
    /// Create a new ACP connection from stdin/stdout streams
    async fn new(
        stdin: crate::agent_handle::AgentStdin,
        stdout: crate::agent_handle::AgentStdout,
    ) -> Result<Self> {
        // TODO: Wrap with ClientSideConnection from agent-client-protocol
        // For now, just store the streams
        Ok(Self {
            _stdin: stdin,
            _stdout: stdout,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn orchestrator_test_log_path(name: &str) -> PathBuf {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/acp-client-runs-scenario/orchestrator");
        std::fs::create_dir_all(&directory).expect("create orchestrator test log directory");
        directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()))
    }

    fn version_test_log(name: &str, content: &str) -> PathBuf {
        let path = orchestrator_test_log_path(name);
        let mut file = std::fs::File::create(&path).expect("create orchestrator test log");
        file.write_all(content.as_bytes()).expect("write orchestrator test log");
        path
    }

    /// Verifies new TestOrchestrator starts with zero active processes.
    #[test]
    fn test_orchestrator_creation() {
        let orchestrator = TestOrchestrator::new();
        assert_eq!(orchestrator.active_proxy_count(), 0);
        assert_eq!(orchestrator.active_agent_count(), 0);
    }

    /// Tests builder pattern for spawn/health timeouts and working dir.
    #[test]
    fn test_orchestrator_builder() {
        let orchestrator = TestOrchestrator::new()
            .with_spawn_timeout(Duration::from_secs(60))
            .with_health_check_timeout(Duration::from_secs(10))
            .with_working_dir("/tmp");

        assert_eq!(orchestrator.spawn_timeout, Duration::from_secs(60));
        assert_eq!(orchestrator.health_check_timeout, Duration::from_secs(10));
        assert_eq!(orchestrator.working_dir, PathBuf::from("/tmp"));
    }

    /// The agreement matrix launches a pinned production binary even when PATH
    /// points at another release, so the proxy must use the same explicit
    /// version when selecting compatibility fixtures.
    #[test]
    fn pinned_proxy_agent_version_takes_precedence_over_path_detection() {
        let selected = proxy_agent_version(AgentType::ClaudeCode, Some("2.1.153"));
        let log = version_test_log(
            "pinned-proxy-agent-version",
            &format!("pinned=2.1.153\nselected={selected:?}\n"),
        );
        let size = std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0);
        assert_eq!(
            selected.as_deref(),
            Some("2.1.153"),
            "explicit version did not win; full test log: {} ({size} bytes)",
            log.display()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn readiness_failure_explicitly_cleans_spawned_proxy() {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind non-HTTP readiness fixture");
        let port = listener.local_addr().expect("read fixture port").port();
        let process_log = orchestrator_test_log_path("proxy-readiness-failure");
        let mut command = Command::new("bash");
        command.arg("-c").arg(format!(
            "printf '%s\\n' '{}{}'; exec sleep 30",
            crate::proxy_handle::PORT_ANNOUNCEMENT_PREFIX,
            port,
        ));
        let proxy = ProxyHandle::spawn_with_log(
            command,
            port,
            PathBuf::from("readiness-failure-fixture.yaml"),
            Some(process_log.clone()),
        )
        .await
        .expect("spawn announced-port readiness fixture");
        let observer = proxy.clone();
        let orchestrator =
            TestOrchestrator::new().with_health_check_timeout(Duration::from_millis(100));

        let startup_result = orchestrator.finish_proxy_startup(proxy).await;
        let error = match startup_result {
            Ok(proxy) => {
                proxy.kill().await.expect("clean up unexpectedly ready proxy");
                panic!("a non-HTTP listener must not satisfy proxy readiness")
            }
            Err(error) => error,
        };
        let running_after_failure = observer.is_running().await;
        let log_content =
            std::fs::read_to_string(&process_log).expect("read proxy readiness process log");
        let size = std::fs::metadata(&process_log).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            format!("{error:#}").contains("Timeout waiting for proxy health check"),
            "readiness failure lost its timeout cause: {error:#}; log={} ({size} bytes)",
            process_log.display()
        );
        assert!(
            !running_after_failure,
            "readiness failure left the proxy child running; log={} ({size} bytes)",
            process_log.display()
        );
        assert!(
            log_content.contains("[lifecycle] exited status="),
            "explicit readiness cleanup was not recorded; log={} ({size} bytes)",
            process_log.display()
        );
    }
}
