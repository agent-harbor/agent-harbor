// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent launcher for multi-agent test infrastructure.
//!
//! This module provides functionality for:
//! - Detecting which ACP agents are available in the environment
//! - Spawning agents based on AgentType with appropriate configuration
//! - Managing agent-specific environment variables and config files

use crate::agent_handle::AgentHandle;
use crate::agent_types::AgentType;
use crate::config_gen;
use crate::workspace_binaries;
use ah_core::agent_paths::{GOOSE_PATH_ROOT_ENV_VAR, goose_isolated_home_env};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};

/// Minimal `config.toml` for non-interactive Grok synthetic HOME launches (M7).
const GROK_MINIMAL_CONFIG_TOML: &str = r#"[ui]
permission_mode = "always-approve"
yolo = true

[hints]
project_picker_disabled = true
"#;

pub const GROK_PROXY_DUMMY_API_KEY: &str = "agent-harbor-local-proxy-grok-dummy-key";

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::process::Command;
use tracing::{debug, info};
use wait_timeout::ChildExt;

/// Agent launcher that handles agent detection and spawning
pub struct AgentLauncher {
    /// Working directory for temporary configuration files
    working_dir: std::path::PathBuf,
}

impl AgentLauncher {
    /// Create a new agent launcher
    ///
    /// # Arguments
    /// * `working_dir` - Directory for temporary configuration files
    pub fn new(working_dir: impl AsRef<Path>) -> Self {
        Self {
            working_dir: working_dir.as_ref().to_path_buf(),
        }
    }

    /// Check if an agent binary is available in PATH
    ///
    /// # Arguments
    /// * `agent_type` - The agent type to check
    ///
    /// # Returns
    /// `true` if the agent binary is available AND not flagged as
    /// host-incompatible by the test runner's pre-flight probe, `false`
    /// otherwise.
    ///
    /// The runner script (`scripts/run-test-suite.sh`) probes each
    /// third-party agent CLI's `--version` at suite startup and exports a
    /// well-known env variable when the probe fails (e.g.
    /// `AH_TEST_OPENCODE_INCOMPATIBLE` for a SIGILL on a host without
    /// AVX2). Treating such an agent as unavailable here lets matrix
    /// tests record a tracked skip via the existing skip-tracker rather
    /// than failing or hanging when they try to spawn the broken binary.
    pub fn is_agent_available(&self, agent_type: AgentType) -> bool {
        if let Some(env_var) = host_incompatibility_env_var(agent_type) {
            if std::env::var_os(env_var).is_some_and(|v| !v.is_empty()) {
                return false;
            }
        }
        agent_type.resolve_binary().is_some()
            || agent_type
                .binary_names()
                .iter()
                .any(|name| workspace_binaries::workspace_binary_spec(name).is_some())
    }

    fn resolve_agent_binary(&self, agent_type: AgentType) -> Result<PathBuf> {
        for name in agent_type.binary_names() {
            if workspace_binaries::workspace_binary_spec(name).is_some() {
                return workspace_binaries::resolve_or_build_binary(name).with_context(|| {
                    format!("resolve workspace agent binary `{name}` for {agent_type:?}")
                });
            }
        }

        agent_type.resolve_binary().with_context(|| {
            format!(
                "Agent binary not available for {:?}; tried: {}",
                agent_type,
                agent_type.binary_names().join(", ")
            )
        })
    }

    fn configure_opencode_process_dirs(&self, cmd: &mut Command) -> Result<()> {
        let xdg_dirs = [
            ("XDG_CONFIG_HOME", self.working_dir.join(".config")),
            ("XDG_DATA_HOME", self.working_dir.join(".local/share")),
            ("XDG_STATE_HOME", self.working_dir.join(".local/state")),
        ];

        for (_, path) in &xdg_dirs {
            std::fs::create_dir_all(path)
                .with_context(|| format!("creating OpenCode XDG dir {}", path.display()))?;
        }

        // OpenCode resolves data/config/state from XDG on Unix and can fall
        // back to HOME/USERPROFILE on other platforms. Keep all of those
        // locations inside the per-test working directory so first-run SQLite
        // migrations and plugin/model caches cannot collide across tests.
        cmd.env("HOME", &self.working_dir).env("USERPROFILE", &self.working_dir);
        for (key, path) in xdg_dirs {
            cmd.env(key, path);
        }

        Ok(())
    }

    /// Keep every Goose path resolver inside this launcher's per-test root.
    ///
    /// Current Goose gives `GOOSE_PATH_ROOT` precedence over HOME and XDG, so
    /// inherited developer state must be explicitly removed as well as replacing
    /// all platform-specific home/data roots.
    fn configure_goose_process_dirs(&self, cmd: &mut Command) {
        for (key, value) in goose_isolated_home_env(&self.working_dir) {
            cmd.env(key, value);
        }
        cmd.env_remove(GOOSE_PATH_ROOT_ENV_VAR);
    }

    /// Get a list of all available agent types
    ///
    /// This checks which agent binaries are present in PATH and returns
    /// a vector of AgentType variants that can be spawned.
    ///
    /// # Returns
    /// Vector of available agent types
    pub fn detect_available_agents(&self) -> Vec<AgentType> {
        let mut available = Vec::new();

        for agent_type in [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::Grok,
            AgentType::MinimaxCode,
            AgentType::MockAgent,
            AgentType::AntiGravity,
        ] {
            if self.is_agent_available(agent_type) {
                debug!("Detected available agent: {:?}", agent_type);
                available.push(agent_type);
            } else {
                debug!("Agent not available: {:?}", agent_type);
            }
        }

        info!("Available agents: {:?}", available);
        available
    }

    /// Spawn an agent by type
    ///
    /// This method:
    /// 1. Checks if the agent binary is available
    /// 2. Generates appropriate configuration (config files or env vars)
    /// 3. Spawns the agent process with ACP mode enabled
    /// 4. Returns an AgentHandle for managing the process
    ///
    /// # Arguments
    /// * `agent_type` - The type of agent to spawn
    /// * `proxy_port` - Port where the LLM API Proxy is listening
    /// * `session_id` - Unique session ID for this test run
    ///
    /// # Returns
    /// An `AgentHandle` for the spawned agent process
    pub async fn spawn_agent(
        &self,
        agent_type: AgentType,
        proxy_port: u16,
        session_id: &str,
    ) -> Result<AgentHandle> {
        // Check if agent is available
        if !self.is_agent_available(agent_type) {
            anyhow::bail!(
                "Agent binary not available: {} (type: {:?})",
                agent_type.binary_name(),
                agent_type
            );
        }

        info!(
            "Spawning agent: {:?} (binary: {})",
            agent_type,
            agent_type.binary_name()
        );

        // Spawn based on agent type
        match agent_type {
            AgentType::OpenCode => self.spawn_opencode_agent(proxy_port, session_id).await,
            AgentType::Codex => self.spawn_codex_agent(proxy_port, session_id).await,
            AgentType::ClaudeCode => self.spawn_claude_code_agent(proxy_port, session_id).await,
            AgentType::Goose => self.spawn_goose_agent(proxy_port, session_id).await,
            AgentType::Grok => self.spawn_grok_agent(proxy_port, session_id).await,
            AgentType::MinimaxCode => self.spawn_minimax_code_agent(proxy_port).await,
            AgentType::Gemini => anyhow::bail!(
                "Gemini is only driven through its native TUI in this harness (RA-Gemini), \
                 not the ACP launcher"
            ),
            AgentType::Qwen => anyhow::bail!(
                "Qwen is only driven through its native TUI in this harness (RA-Qwen), \
                 not the ACP launcher"
            ),
            AgentType::Copilot => anyhow::bail!(
                "Copilot is only driven through its native TUI in this harness (RA-Copilot), \
                 not the ACP launcher"
            ),
            AgentType::Amp => anyhow::bail!(
                "Amp is only driven through its native TUI in this harness (RA-Amp), \
                 not the ACP launcher"
            ),
            AgentType::Cursor => anyhow::bail!(
                "Cursor is only driven through its native TUI in this harness (RA-Cursor), \
                 not the ACP launcher"
            ),
            AgentType::AntiGravity => self.spawn_antigravity_agent(proxy_port, session_id).await,
            AgentType::Zcode => anyhow::bail!(
                "ZCode has no ACP (the `acp` command was removed upstream); it is only driven \
                 through its native TUI in this harness"
            ),
            AgentType::MockAgent => {
                anyhow::bail!(
                    "MockAgent requires scenario path. Use spawn_mock_agent() instead of spawn_agent()"
                )
            }
        }
    }

    /// Spawn a mock agent with a scenario file
    ///
    /// Unlike production agents, MockAgent doesn't need the LLM API Proxy
    /// because it replays scenarios directly from the scenario file.
    ///
    /// # Arguments
    /// * `scenario_path` - Path to the scenario file or directory
    /// * `session_id` - Unique session ID for this test run (for logging)
    ///
    /// # Returns
    /// An `AgentHandle` for the spawned mock agent process
    pub async fn spawn_mock_agent(
        &self,
        scenario_path: &Path,
        session_id: &str,
    ) -> Result<AgentHandle> {
        // Check if mock-agent is available
        if !self.is_agent_available(AgentType::MockAgent) {
            anyhow::bail!(
                "Mock agent binary not available: {} (type: {:?})",
                AgentType::MockAgent.binary_name(),
                AgentType::MockAgent
            );
        }

        info!(
            "Spawning mock agent with scenario: {}",
            scenario_path.display()
        );

        // Build command with scenario path
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::MockAgent)?);
        cmd.arg("--scenario").arg(scenario_path);

        // Set working directory
        cmd.current_dir(&self.working_dir);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path (for logging reference)
        let config_path = self.working_dir.join(format!("mock-agent-{}.log", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn OpenCode agent with custom configuration
    ///
    /// OpenCode requires a configuration file (opencode.jsonc) that points
    /// to the proxy. This is generated using the config_gen module.
    async fn spawn_opencode_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        // Generate OpenCode configuration
        let api_style = AgentType::OpenCode.preferred_api_style();
        let config_options = config_gen::ConfigOptions::new()
            .with_proxy_port(proxy_port)
            .with_session_id(session_id)
            .with_api_style(api_style);

        let config_path =
            config_gen::generate_opencode_config_with_options(&self.working_dir, &config_options)
                .context("Failed to generate OpenCode config")?;

        debug!("Generated OpenCode config at: {}", config_path.display());

        // Build command with config environment variable
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::OpenCode)?);
        cmd.arg("acp").arg("--print-logs");
        // `PWD` alongside the cwd: OpenCode resolves a session directory from
        // `$PWD` as well as from `process.cwd()`, so an inherited `PWD` opens the
        // session against the test runner's own checkout. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &self.working_dir);
        self.configure_opencode_process_dirs(&mut cmd)?;
        for (key, value) in config_gen::opencode_test_env(&config_path) {
            cmd.env(key, value);
        }

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Codex agent with environment variables
    ///
    /// Codex uses environment variables for configuration:
    /// - CODEX_API_KEY: Set to provide API key authentication (bypasses OAuth)
    /// - OPENAI_BASE_URL: Set to the proxy URL to override the default endpoint
    /// - HOME: Set to working directory to avoid using cached auth tokens
    ///
    /// Note: Codex's `load_auth()` function in codex-core checks CODEX_API_KEY
    /// (not OPENAI_API_KEY) from environment variables for API key mode.
    /// OPENAI_BASE_URL is read in model_provider_info.rs to override the endpoint.
    /// See: vendor/codex-acp and vendor/codex for implementation details.
    async fn spawn_codex_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        let base_url = format!("http://localhost:{}/v1", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Codex with OPENAI_BASE_URL={}, CODEX_API_KEY={}, HOME={}",
            base_url,
            api_key,
            self.working_dir.display()
        );

        // Build command with environment variables
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::Codex)?);

        // codex-acp launches directly in ACP mode (no subcommand needed)
        // Add any args from acp_args()
        for arg in AgentType::Codex.acp_args() {
            cmd.arg(arg);
        }

        cmd.arg("-c");
        cmd.arg(format!("openai_base_url=\"{}\"", base_url));
        cmd.arg("-c");
        cmd.arg(format!(
            "model_providers.agent_harbor={{ name = \"agent_harbor\", base_url = \"{}\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
            base_url
        ));
        cmd.arg("-c");
        cmd.arg("model_provider=\"agent_harbor\"");

        // Set environment variables
        // - CODEX_API_KEY: Enables API key mode (checked by load_auth() in codex-core)
        // - OPENAI_BASE_URL: Overrides OpenAI endpoint to point to our proxy
        // - HOME / USERPROFILE / CODEX_HOME: Isolate Codex's config + auth +
        //   rollout state in the per-test working directory. Codex resolves
        //   `~/.codex` from `HOME` on Unix but from `USERPROFILE` on Windows,
        //   and honors `CODEX_HOME` directly on every platform. Setting all
        //   three keeps the agent hermetic regardless of platform.
        //
        // CODEX_HOME must already exist on disk: codex-core's config loader
        // hard-errors ("CODEX_HOME points to ... but that path does not
        // exist") rather than creating it. The per-test working dir is a
        // fresh TempDir, so `.codex` is absent until we create it here.
        let codex_home = self.working_dir.join(".codex");
        std::fs::create_dir_all(&codex_home)
            .with_context(|| format!("creating CODEX_HOME at {}", codex_home.display()))?;
        cmd.env("OPENAI_BASE_URL", &base_url)
            .env("OPENAI_API_BASE", &base_url)
            .env("CODEX_API_BASE", &base_url)
            .env("OPENAI_API_KEY", &api_key)
            .env("CODEX_API_KEY", &api_key)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir)
            .env("CODEX_HOME", &codex_home);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path (not used for Codex, but required by AgentHandle)
        let config_path = self.working_dir.join(format!("codex-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Claude Code agent with environment variables
    ///
    /// Claude Code uses environment variables for configuration:
    /// - ANTHROPIC_API_KEY: Set to the session ID for tracking
    /// - ANTHROPIC_BASE_URL: Set to the proxy URL (without /v1 suffix)
    async fn spawn_claude_code_agent(
        &self,
        proxy_port: u16,
        session_id: &str,
    ) -> Result<AgentHandle> {
        // Anthropic API does not use /v1 suffix
        let base_url = format!("http://localhost:{}", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Claude Code with ANTHROPIC_BASE_URL={}, ANTHROPIC_API_KEY={}",
            base_url, api_key
        );

        // Build command with environment variables
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::ClaudeCode)?);

        // claude-agent-acp launches directly in ACP mode (no subcommand needed)
        // Add any args from acp_args()
        for arg in AgentType::ClaudeCode.acp_args() {
            cmd.arg(arg);
        }

        // Set environment variables
        cmd.env("ANTHROPIC_BASE_URL", &base_url)
            .env("ANTHROPIC_API_KEY", &api_key)
            // claude-code's startup makes a slow blocking call to the
            // statsig/telemetry endpoint (api.anthropic.com is not reachable
            // through our test proxy). Without this kill switch, every matrix
            // run waits ~120s for that request to time out before responding
            // to the first prompt. The other long-form ACP tests in this
            // package already set it.
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            // Give each Claude invocation its own HOME so per-session state
            // files under ~/.claude/ don't contend across matrix runs. When
            // matrix_simple_text runs OpenCode → Codex → ClaudeCode, the
            // previous agents leave Node module caches and the like in the
            // user's home; on subsequent claude-code startups the SDK then
            // races those file-system layouts against its own lock files,
            // and the first prompt response takes ~120 s instead of ~2 s.
            // matrix_thinking only runs ClaudeCode + MockAgent and has no
            // such contention, which is why it passes uninstrumented.
            //
            // Claude Code resolves `~/.claude` from `HOME` on Unix but from
            // `USERPROFILE` on Windows, so both must point at the per-test
            // working directory for state isolation to actually hold.
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir);

        // Defensive override for the Nix dev-shell's claude-agent-acp wrapper.
        // nixpkgs's wrapper tries to inject CLAUDE_CODE_EXECUTABLE via
        // `wrapProgram --prefix VAR VALUE`, but the two-arg `--prefix` form
        // silently drops the value, leaving the env var unset. The Node SDK
        // then falls back to the package-bundled native `claude` binary whose
        // `.interp` points at the generic-Linux `/lib64/ld-linux-x86-64.so.2`
        // — on NixOS that's a stub-ld which refuses to run dynamically-linked
        // executables, so claude exits 127 the moment it's spawned and
        // claude-agent-acp explodes with EPIPE during the first ProcessTransport
        // write. Also, the SDK inside claude-agent-acp 0.26.0+ waits for a
        // `system/session_state_changed: idle` event after each prompt response.
        // That event was added to the claude CLI in version 2.1.119; older
        // binaries never emit it, so the prompt RPC hangs until the 120s test
        // watchdog kills the run. Pick a recent enough claude here so the
        // matrix tests don't depend on whatever happens to be earliest on
        // `which claude`'s PATH in a stale dev shell.
        if std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none() {
            if let Some(claude_path) = find_compatible_claude_binary() {
                cmd.env("CLAUDE_CODE_EXECUTABLE", claude_path);
            }
        }

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path (not used for Claude Code, but required by AgentHandle)
        let config_path = self.working_dir.join(format!("claude-code-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Goose agent with configuration
    ///
    /// Goose uses specific environment variables for OpenAI provider configuration:
    /// - OPENAI_HOST: The base URL for the API (e.g., "http://localhost:12345")
    /// - OPENAI_API_KEY: The API key for authentication
    ///
    /// Note: Goose uses OPENAI_HOST (not OPENAI_BASE_URL) for the host URL.
    /// The path defaults to "v1/chat/completions" via OPENAI_BASE_PATH.
    /// See: vendor/goose/crates/goose/src/providers/openai.rs lines 72-77
    async fn spawn_goose_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        // Goose uses OPENAI_HOST for the host URL (without /v1 suffix)
        // The path is set via OPENAI_BASE_PATH which defaults to "v1/chat/completions"
        let host = format!("http://localhost:{}", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Goose with GOOSE_PROVIDER=openai, GOOSE_MODEL=gpt-4o, OPENAI_HOST={}, OPENAI_API_KEY={}",
            host, api_key
        );

        // Build command
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::Goose)?);

        // Goose uses 'goose acp' subcommand
        for arg in AgentType::Goose.acp_args() {
            cmd.arg(arg);
        }

        // Set environment variables for Goose's OpenAI provider
        // GOOSE_PROVIDER: Provider selection (required by goose-acp)
        // GOOSE_MODEL: Model selection (required by goose-acp)
        // OPENAI_HOST: Base URL for the API (Goose-specific, not OPENAI_BASE_URL)
        // OPENAI_API_KEY: API key for authentication
        // See: vendor/goose/crates/goose/src/providers/openai.rs for config keys
        cmd.env("GOOSE_PROVIDER", "openai")
            .env("GOOSE_MODEL", "gpt-4o")
            .env("OPENAI_HOST", &host)
            .env("OPENAI_API_KEY", &api_key);
        self.configure_goose_process_dirs(&mut cmd);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path
        let config_path = self.working_dir.join(format!("goose-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Grok Build CLI agent with synthetic GROK_HOME and proxy configuration.
    ///
    /// Grok uses environment variables and CLI flags for LLM API Proxy routing:
    /// - `GROK_CLI_CHAT_PROXY_BASE_URL`: Proxy base URL (e.g. `http://localhost:PORT/v1`)
    /// - `--cli-chat-proxy-base-url`: Same override on the `grok agent` parent command
    /// - `GROK_HOME`: Isolated config/auth/session directory under the per-test working dir
    ///
    /// Local proxy launches intentionally do not copy the user's real
    /// `~/.grok/auth.json`. They seed non-empty dummy xAI API-key env vars so
    /// Grok selects API-key auth non-interactively while all LLM traffic is
    /// routed to the local `llm-api-proxy`.
    /// Spawn MiniMax Code's ACP server (`mcode acp`) through the production
    /// adapter ([`ah_agents::minimax_code::MinimaxCodeAgent`]), so the matrix
    /// drives the launch Agent Harbor itself performs: a synthetic data dir
    /// (`HOME`, `MINIMAX_DATA_DIR`) under the workspace's `.minimax-home/`,
    /// whose `config.yaml` routes an `agent-harbor` anthropic-messages custom
    /// provider to the proxy, with `permissionMode: bypassPermissions`.
    async fn spawn_minimax_code_agent(&self, proxy_port: u16) -> Result<AgentHandle> {
        use ah_agents::minimax_code::{MinimaxCodeAgent, MinimaxCodeLaunchMode};

        let home = self.working_dir.join(".minimax-home");
        std::fs::create_dir_all(&home)
            .with_context(|| format!("creating the MiniMax Code home {}", home.display()))?;
        let binary = self.resolve_agent_binary(AgentType::MinimaxCode)?;
        let base_url = format!("http://localhost:{proxy_port}");
        debug!(
            "Spawning MiniMax Code ACP against {} with its data dir under {}",
            base_url,
            home.display()
        );
        let config = ah_agents::AgentLaunchConfig::new(&home)
            .working_dir(&self.working_dir)
            .api_server(base_url)
            .unrestricted(true)
            .interactive(true);
        let mut cmd = MinimaxCodeAgent::with_binary(binary.to_string_lossy())
            .prepare_launch_mode(config, MinimaxCodeLaunchMode::Acp)
            .await
            .map_err(|e| anyhow::anyhow!("preparing the MiniMax Code ACP launch: {e}"))?;
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // The adapter writes config.yaml itself; the handle only needs a
        // path to report.
        let config_path = home.join(ah_agents::minimax_code::CONFIG_FILE);
        AgentHandle::spawn(cmd, config_path).await
    }

    async fn spawn_grok_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        let proxy_base_url = format!("http://localhost:{}/v1", proxy_port);

        debug!(
            "Spawning Grok with GROK_CLI_CHAT_PROXY_BASE_URL={}, GROK_HOME under {}",
            proxy_base_url,
            self.working_dir.display()
        );

        let grok_home = self.working_dir.join(".grok");
        std::fs::create_dir_all(&grok_home)
            .with_context(|| format!("creating GROK_HOME at {}", grok_home.display()))?;

        let config_path = grok_home.join("config.toml");
        if !config_path.exists() {
            std::fs::write(&config_path, GROK_MINIMAL_CONFIG_TOML).with_context(|| {
                format!(
                    "writing Grok automation config at {}",
                    config_path.display()
                )
            })?;
        }

        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::Grok)?);

        // `grok agent` flags must precede the `stdio` subcommand.
        cmd.arg("agent")
            .arg("--no-leader")
            .arg("--always-approve")
            .arg("--cli-chat-proxy-base-url")
            .arg(&proxy_base_url)
            .arg("--xai-api-base-url")
            .arg(&proxy_base_url)
            .arg("stdio")
            .env("GROK_CLI_CHAT_PROXY_BASE_URL", &proxy_base_url)
            .env("GROK_HOME", &grok_home)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir);
        // `PWD` alongside the cwd — grok-cli is a Node CLI and can resolve its
        // project root from `$PWD`. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &self.working_dir);
        set_grok_local_proxy_auth_env(&mut cmd);

        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        let placeholder_config = self.working_dir.join(format!("grok-{}.env", session_id));

        AgentHandle::spawn(cmd, placeholder_config).await
    }

    /// Spawn an agent in resume mode with a session file.
    ///
    /// This method spawns an agent configured to resume from a pre-existing session
    /// file. The agent will load the session file and continue from where it left off.
    ///
    /// # Arguments
    /// * `agent_type` - The type of agent to spawn
    /// * `proxy_port` - Port where the LLM API Proxy is listening
    /// * `session_id` - Unique session ID for this test run
    /// * `session_file_path` - Path to the session file to resume from
    ///
    /// # Returns
    /// An `AgentHandle` for the spawned agent process
    ///
    /// # Resume Mode by Agent Type
    ///
    /// - **Claude Code**: Uses native binary `claude` with `--resume-from <path>` flag
    /// - **Codex**: Uses `codex-acp` with `--rollout-file <path>` flag
    /// - **Goose**: Uses session file via environment variable
    /// - **OpenCode**: Uses session file via config
    pub async fn spawn_agent_in_resume_mode(
        &self,
        agent_type: AgentType,
        proxy_port: u16,
        session_id: &str,
        session_file_path: &Path,
    ) -> Result<AgentHandle> {
        // Check if agent is available
        if !self.is_agent_available(agent_type) {
            anyhow::bail!(
                "Agent binary not available: {} (type: {:?})",
                agent_type.binary_name(),
                agent_type
            );
        }

        info!(
            "Spawning agent {:?} in resume mode with session file: {}",
            agent_type,
            session_file_path.display()
        );

        // Spawn based on agent type with resume configuration
        match agent_type {
            AgentType::OpenCode => {
                self.spawn_opencode_agent_resume(proxy_port, session_id, session_file_path)
                    .await
            }
            AgentType::Codex => {
                self.spawn_codex_agent_resume(proxy_port, session_id, session_file_path).await
            }
            AgentType::ClaudeCode => {
                self.spawn_claude_code_agent_resume(proxy_port, session_id, session_file_path)
                    .await
            }
            AgentType::Goose => {
                self.spawn_goose_agent_resume(proxy_port, session_id, session_file_path).await
            }
            AgentType::Grok => {
                self.spawn_grok_agent_resume(proxy_port, session_id, session_file_path).await
            }
            AgentType::MinimaxCode => {
                anyhow::bail!(
                    "MiniMax Code resume from a session file arrives with its session writer \
                     (MiniMax Code campaign M10)"
                )
            }
            AgentType::Gemini => {
                anyhow::bail!("Gemini is native-TUI only in this harness; no ACP resume")
            }
            AgentType::Qwen => {
                anyhow::bail!("Qwen is native-TUI only in this harness; no ACP resume")
            }
            AgentType::Copilot => {
                anyhow::bail!("Copilot is native-TUI only in this harness; no ACP resume")
            }
            AgentType::Amp => {
                anyhow::bail!("Amp is native-TUI only in this harness; no ACP resume")
            }
            AgentType::Cursor => {
                anyhow::bail!("Cursor is native-TUI only in this harness; no ACP resume")
            }
            AgentType::AntiGravity => {
                anyhow::bail!(
                    "AntiGravity resume mode is not yet implemented in test launcher (M10)"
                )
            }
            AgentType::Zcode => {
                anyhow::bail!("ZCode is native-TUI only in this harness; no ACP resume")
            }
            AgentType::MockAgent => {
                anyhow::bail!("MockAgent does not support resume mode")
            }
        }
    }

    /// Spawn OpenCode agent in resume mode with a session file.
    async fn spawn_opencode_agent_resume(
        &self,
        proxy_port: u16,
        session_id: &str,
        session_file_path: &Path,
    ) -> Result<AgentHandle> {
        // Generate OpenCode configuration with session file
        let api_style = AgentType::OpenCode.preferred_api_style();
        let config_options = config_gen::ConfigOptions::new()
            .with_proxy_port(proxy_port)
            .with_session_id(session_id)
            .with_api_style(api_style);

        let config_path =
            config_gen::generate_opencode_config_with_options(&self.working_dir, &config_options)
                .context("Failed to generate OpenCode config")?;

        debug!(
            "Generated OpenCode config at: {} with session file: {}",
            config_path.display(),
            session_file_path.display()
        );

        // Build command with config environment variable
        // OpenCode session file is passed via OPENCODE_SESSION_FILE env var
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::OpenCode)?);
        cmd.arg("acp")
            .arg("--print-logs")
            .env("OPENCODE_SESSION_FILE", session_file_path);
        // `PWD` alongside the cwd: OpenCode resolves a session directory from
        // `$PWD` as well as from `process.cwd()`, so an inherited `PWD` opens the
        // session against the test runner's own checkout. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &self.working_dir);
        self.configure_opencode_process_dirs(&mut cmd)?;
        for (key, value) in config_gen::opencode_test_env(&config_path) {
            cmd.env(key, value);
        }

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Codex agent in resume mode with a rollout file.
    ///
    /// Codex uses rollout files (.rollout.jsonl) for session history.
    /// The `codex-acp` wrapper supports `--rollout-file <path>` for resume.
    async fn spawn_codex_agent_resume(
        &self,
        proxy_port: u16,
        session_id: &str,
        session_file_path: &Path,
    ) -> Result<AgentHandle> {
        let base_url = format!("http://localhost:{}/v1", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Codex in resume mode with OPENAI_BASE_URL={}, rollout_file={}",
            base_url,
            session_file_path.display()
        );

        // Build command with environment variables and rollout file
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::Codex)?);

        // Add ACP args
        for arg in AgentType::Codex.acp_args() {
            cmd.arg(arg);
        }

        cmd.arg("-c");
        cmd.arg(format!("openai_base_url=\"{}\"", base_url));
        cmd.arg("-c");
        cmd.arg(format!(
            "model_providers.agent_harbor={{ name = \"agent_harbor\", base_url = \"{}\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
            base_url
        ));
        cmd.arg("-c");
        cmd.arg("model_provider=\"agent_harbor\"");

        // Add rollout file argument for resume mode
        cmd.arg("--rollout-file").arg(session_file_path);

        // Set environment variables. HOME / USERPROFILE / CODEX_HOME isolate
        // Codex state in the per-test directory across all platforms (Codex
        // resolves `~/.codex` from `USERPROFILE` on Windows, `HOME` on Unix).
        // CODEX_HOME must exist before launch — codex-core's config loader
        // errors out instead of creating it.
        let codex_home = self.working_dir.join(".codex");
        std::fs::create_dir_all(&codex_home)
            .with_context(|| format!("creating CODEX_HOME at {}", codex_home.display()))?;
        cmd.env("OPENAI_BASE_URL", &base_url)
            .env("OPENAI_API_BASE", &base_url)
            .env("CODEX_API_BASE", &base_url)
            .env("OPENAI_API_KEY", &api_key)
            .env("CODEX_API_KEY", &api_key)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir)
            .env("CODEX_HOME", &codex_home);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path
        let config_path = self.working_dir.join(format!("codex-resume-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Claude Code agent in resume mode with a session file.
    ///
    /// Claude Code native binary uses `--resume-from <path>` to load session.
    /// The claude-agent-acp wrapper also supports resume via session file placement.
    async fn spawn_claude_code_agent_resume(
        &self,
        proxy_port: u16,
        session_id: &str,
        session_file_path: &Path,
    ) -> Result<AgentHandle> {
        let base_url = format!("http://localhost:{}", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Claude Code in resume mode with ANTHROPIC_BASE_URL={}, session_file={}",
            base_url,
            session_file_path.display()
        );

        // Build command with environment variables
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::ClaudeCode)?);

        // Add ACP args
        for arg in AgentType::ClaudeCode.acp_args() {
            cmd.arg(arg);
        }

        // Add resume flag with session file path
        cmd.arg("--resume-from").arg(session_file_path);

        // Set environment variables. HOME / USERPROFILE isolate Claude's
        // `~/.claude` state in the per-test directory (Claude resolves it
        // from `USERPROFILE` on Windows, `HOME` on Unix).
        cmd.env("ANTHROPIC_BASE_URL", &base_url)
            .env("ANTHROPIC_API_KEY", &api_key)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path
        let config_path = self.working_dir.join(format!("claude-code-resume-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Goose agent in resume mode with a session file.
    ///
    /// Goose uses session files via GOOSE_SESSION_FILE environment variable.
    async fn spawn_goose_agent_resume(
        &self,
        proxy_port: u16,
        session_id: &str,
        session_file_path: &Path,
    ) -> Result<AgentHandle> {
        let host = format!("http://localhost:{}", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Goose in resume mode with OPENAI_HOST={}, session_file={}",
            host,
            session_file_path.display()
        );

        // Build command
        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::Goose)?);

        // Goose uses 'goose acp' subcommand
        for arg in AgentType::Goose.acp_args() {
            cmd.arg(arg);
        }

        // Set provider/session variables, then enforce the complete isolated
        // platform directory set below.
        cmd.env("GOOSE_PROVIDER", "openai")
            .env("GOOSE_MODEL", "gpt-4o")
            .env("OPENAI_HOST", &host)
            .env("OPENAI_API_KEY", &api_key)
            .env("GOOSE_SESSION_FILE", session_file_path);
        self.configure_goose_process_dirs(&mut cmd);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path
        let config_path = self.working_dir.join(format!("goose-resume-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }
    /// Spawn Grok Build CLI in ACP resume mode.
    ///
    /// Grok resumes by UUID and discovers the session under
    /// `$GROK_HOME/sessions/<url-encoded-cwd>/<session-uuid>/chat_history.jsonl`.
    /// The test harness accepts a generated `chat_history.jsonl` path, copies it
    /// into that layout when needed, creates required companion files, and then
    /// launches `grok --resume <uuid> agent ... stdio`.
    async fn spawn_grok_agent_resume(
        &self,
        proxy_port: u16,
        session_id: &str,
        session_file_path: &Path,
    ) -> Result<AgentHandle> {
        let proxy_base_url = format!("http://localhost:{}/v1", proxy_port);
        let prepared =
            self.prepare_grok_resume_home(session_id, session_file_path, &proxy_base_url)?;

        debug!(
            "Spawning Grok in resume mode with GROK_HOME={}, session_id={}, chat_history={}",
            prepared.grok_home.display(),
            prepared.resume_session_id,
            prepared.chat_history_path.display()
        );

        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::Grok)?);
        cmd.arg("--resume")
            .arg(&prepared.resume_session_id)
            .arg("agent")
            .arg("--no-leader")
            .arg("--always-approve")
            .arg("--cli-chat-proxy-base-url")
            .arg(&proxy_base_url)
            .arg("--xai-api-base-url")
            .arg(&proxy_base_url)
            .arg("stdio")
            .env("GROK_CLI_CHAT_PROXY_BASE_URL", &proxy_base_url)
            .env("GROK_HOME", &prepared.grok_home)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir);
        // `PWD` alongside the cwd — grok-cli is a Node CLI and can resolve its
        // project root from `$PWD`. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &self.working_dir);
        set_grok_local_proxy_auth_env(&mut cmd);

        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        let config_path =
            self.working_dir.join(format!("grok-resume-{}.env", prepared.resume_session_id));
        AgentHandle::spawn(cmd, config_path).await
    }

    fn prepare_grok_resume_home(
        &self,
        session_id: &str,
        session_file_path: &Path,
        proxy_base_url: &str,
    ) -> Result<GrokResumeHome> {
        let resume_session_id = grok_resume_session_id(session_id, session_file_path)?;
        let grok_home = self.working_dir.join(".grok");
        std::fs::create_dir_all(&grok_home)
            .with_context(|| format!("creating GROK_HOME at {}", grok_home.display()))?;

        let config_path = grok_home.join("config.toml");
        if !config_path.exists() {
            std::fs::write(&config_path, GROK_MINIMAL_CONFIG_TOML).with_context(|| {
                format!(
                    "writing Grok automation config at {}",
                    config_path.display()
                )
            })?;
        }

        let session_dir = grok_home
            .join("sessions")
            .join(url_encode_absolute_path(&self.working_dir))
            .join(&resume_session_id);
        std::fs::create_dir_all(&session_dir)
            .with_context(|| format!("creating Grok session dir {}", session_dir.display()))?;

        let chat_history_path = session_dir.join("chat_history.jsonl");
        if session_file_path != chat_history_path {
            std::fs::copy(session_file_path, &chat_history_path).with_context(|| {
                format!(
                    "copying Grok chat_history from {} to {}",
                    session_file_path.display(),
                    chat_history_path.display()
                )
            })?;
        }

        ensure_grok_resume_companion_files(
            &session_dir,
            &resume_session_id,
            &self.working_dir,
            proxy_base_url,
        )?;

        Ok(GrokResumeHome {
            grok_home,
            resume_session_id,
            chat_history_path,
        })
    }
}

#[derive(Debug, Clone)]
struct GrokResumeHome {
    grok_home: PathBuf,
    resume_session_id: String,
    chat_history_path: PathBuf,
}

fn grok_resume_session_id(session_id: &str, session_file_path: &Path) -> Result<String> {
    if session_file_path.file_name().and_then(|name| name.to_str()) == Some("chat_history.jsonl") {
        if let Some(parent_name) = session_file_path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
        {
            if uuid::Uuid::parse_str(parent_name).is_ok() {
                return Ok(parent_name.to_string());
            }
        }
    }

    uuid::Uuid::parse_str(session_id).with_context(|| {
        format!(
            "Grok resume requires a UUID session id or a chat_history.jsonl path under a UUID directory, got session_id={session_id}, path={}",
            session_file_path.display()
        )
    })?;
    Ok(session_id.to_string())
}

fn ensure_grok_resume_companion_files(
    session_dir: &Path,
    session_id: &str,
    cwd: &Path,
    proxy_base_url: &str,
) -> Result<()> {
    let updates = session_dir.join("updates.jsonl");
    if !updates.exists() {
        std::fs::write(&updates, b"").with_context(|| format!("writing {}", updates.display()))?;
    }

    let rewind = session_dir.join("rewind_points.jsonl");
    if !rewind.exists() {
        std::fs::write(&rewind, b"").with_context(|| format!("writing {}", rewind.display()))?;
    }

    let summary = session_dir.join("summary.json");
    if !summary.exists() {
        let now = chrono::Utc::now().to_rfc3339();
        let summary_json = serde_json::json!({
            "info": {
                "id": session_id,
                "cwd": cwd.to_string_lossy(),
            },
            "session_summary": "Agent Harbor Grok resume fixture",
            "created_at": now,
            "updated_at": now,
            "num_messages": 0,
            "num_chat_messages": 0,
            "current_model_id": "grok-composer-2.5-fast",
            "chat_format_version": 1,
            "llm_proxy_base_url": proxy_base_url,
        });
        std::fs::write(&summary, serde_json::to_vec_pretty(&summary_json)?)
            .with_context(|| format!("writing {}", summary.display()))?;
    }

    Ok(())
}

fn url_encode_absolute_path(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    };

    absolute
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (*byte as char).to_string()
            }
            b'/' => "%2F".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

impl AgentLauncher {
    /// Spawn AntiGravity agent with configuration
    async fn spawn_antigravity_agent(
        &self,
        proxy_port: u16,
        session_id: &str,
    ) -> Result<AgentHandle> {
        let base_url = format!("http://localhost:{}/v1", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning AntiGravity with AGY_API_BASE_URL={}, AGY_API_KEY={}",
            base_url, api_key
        );

        let mut cmd = Command::new(self.resolve_agent_binary(AgentType::AntiGravity)?);

        cmd.arg("--dangerously-skip-permissions");

        for arg in AgentType::AntiGravity.acp_args() {
            cmd.arg(arg);
        }

        let agy_home = self.working_dir.join(".antigravity");
        std::fs::create_dir_all(&agy_home)
            .with_context(|| format!("creating ANTIGRAVITY_HOME at {}", agy_home.display()))?;

        // Write minimal config.toml to avoid prompts or non-automated behavior
        let config_file_path = agy_home.join("config.toml");
        std::fs::write(
            &config_file_path,
            "[ui]\npermission_mode = \"always-approve\"\n",
        )?;

        let gemini_cache_dir = self.working_dir.join(".gemini/antigravity-cli/cache");
        std::fs::create_dir_all(&gemini_cache_dir).with_context(|| {
            format!(
                "creating gemini cache dir at {}",
                gemini_cache_dir.display()
            )
        })?;

        let onboarding_json = r#"{
  "consumerOnboardingComplete": true,
  "enterpriseOnboardingComplete": false,
  "onboardingComplete": true
}"#;
        std::fs::write(gemini_cache_dir.join("onboarding.json"), onboarding_json).with_context(
            || format!("writing onboarding.json at {}", gemini_cache_dir.display()),
        )?;

        let gemini_cli_dir = self.working_dir.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&gemini_cli_dir)
            .with_context(|| format!("creating gemini cli dir at {}", gemini_cli_dir.display()))?;

        let settings_json = format!(
            r#"{{"enableTelemetry":false,"model":"Gemini 3.5 Flash (Medium)","trustedWorkspaces":[{:?}]}}"#,
            self.working_dir.to_string_lossy()
        );
        std::fs::write(gemini_cli_dir.join("settings.json"), settings_json)
            .with_context(|| format!("writing settings.json at {}", gemini_cli_dir.display()))?;

        cmd.env("AGY_API_BASE_URL", &base_url);
        cmd.env("AGY_API_KEY", &api_key);
        cmd.env("ANTIGRAVITY_HOME", &agy_home);
        cmd.env("GEMINI_DIR", self.working_dir.join(".gemini"));
        cmd.env("HOME", &self.working_dir);
        cmd.env("USERPROFILE", &self.working_dir);
        cmd.env("AGY_NON_INTERACTIVE", "1");
        cmd.env("AGY_SKIP_ONBOARDING", "1");
        cmd.env("AGY_TELEMETRY_ENABLED", "0");
        // `PWD` alongside the cwd — `agy` is an Electron/Node application. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &self.working_dir);

        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        let placeholder_config = self.working_dir.join(format!("antigravity-{}.env", session_id));

        AgentHandle::spawn(cmd, placeholder_config).await
    }
}

/// Minimum claude CLI version that emits the
/// `system/session_state_changed: idle` event required by
/// claude-agent-acp 0.26.0+'s prompt loop to return.
const MIN_CLAUDE_VERSION: (u32, u32, u32) = (2, 1, 119);

static GROK_CREDENTIALS_AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Returns true when usable credentials exist for non-interactive Grok ACP launches.
///
/// A stale `~/.grok/auth.json` is not enough: Grok 0.2.73 can parse that file
/// while still advertising no usable ACP auth method, leaving `session/new` to
/// fail with `no auth method id provided`. Treat API-key env vars as explicit
/// user-provided credentials, and otherwise ask the Grok CLI whether the cached
/// login is authenticated before matrix cells attempt a live Grok run.
pub fn grok_credentials_available() -> bool {
    *GROK_CREDENTIALS_AVAILABLE.get_or_init(grok_credentials_available_uncached)
}

fn grok_credentials_available_uncached() -> bool {
    if has_nonempty_env_var(["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"]) {
        return true;
    }

    let Some(grok_binary) = AgentType::Grok.resolve_binary() else {
        return false;
    };

    if !grok_auth_json_present() {
        return false;
    }

    grok_models_reports_authenticated(&grok_binary)
}

fn has_nonempty_env_var<const N: usize>(names: [&str; N]) -> bool {
    names.iter().any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

pub fn grok_local_proxy_auth_env() -> [(&'static str, &'static str); 2] {
    [
        ("XAI_API_KEY", GROK_PROXY_DUMMY_API_KEY),
        ("GROK_CODE_XAI_API_KEY", GROK_PROXY_DUMMY_API_KEY),
    ]
}

fn set_grok_local_proxy_auth_env(cmd: &mut Command) {
    for (key, value) in grok_local_proxy_auth_env() {
        cmd.env(key, value);
    }
}

fn grok_auth_json_present() -> bool {
    let auth_path = std::env::var_os("GROK_HOME")
        .map(PathBuf::from)
        .or_else(|| ah_core::resolve_real_user_home().map(|home| home.join(".grok")))
        .map(|home| home.join("auth.json"));

    auth_path.is_some_and(|path| path.is_file())
}

fn grok_models_reports_authenticated(grok_binary: &Path) -> bool {
    let Ok(mut child) = StdCommand::new(grok_binary)
        .arg("models")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return false;
    };

    let status = match child.wait_timeout(Duration::from_secs(10)) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        Err(_) => return false,
    };

    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut output);
    }
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut output);
    }

    status.success() && grok_models_output_is_authenticated(&output)
}

fn grok_models_output_is_authenticated(output: &str) -> bool {
    let normalized = output.to_ascii_lowercase();
    !normalized.contains("not authenticated")
        && !normalized.contains("authentication required")
        && normalized.contains("available models:")
}

/// Map an agent type to the runner-script env var that signals that the
/// host can't actually run the agent's binary (e.g. CPU instruction-set
/// mismatch detected at suite startup). Returns `None` for agents that
/// have no such probe — those keep behaving as before.
///
/// Kept in one place so [`crate::matrix_runner::ensure_matrix_results_all_passed`]
/// and per-agent test files share a single source of truth on which env
/// variable maps to which agent.
pub fn host_incompatibility_env_var(agent_type: AgentType) -> Option<&'static str> {
    match agent_type {
        AgentType::OpenCode => Some("AH_TEST_OPENCODE_INCOMPATIBLE"),
        AgentType::Grok => Some("AH_TEST_GROK_INCOMPATIBLE"),
        AgentType::AntiGravity => Some("AH_TEST_ANTIGRAVITY_INCOMPATIBLE"),
        _ => None,
    }
}

/// Env vars that explain a tracked matrix skip for an agent (host probe or
/// credential gate). Checked by [`crate::matrix_runner::ensure_matrix_results_all_passed`].
pub fn matrix_tracked_skip_env_vars(agent_type: AgentType) -> &'static [&'static str] {
    match agent_type {
        AgentType::OpenCode => &["AH_TEST_OPENCODE_INCOMPATIBLE"],
        AgentType::Grok => &["AH_TEST_GROK_INCOMPATIBLE"],
        AgentType::AntiGravity => &["AH_TEST_ANTIGRAVITY_INCOMPATIBLE"],
        _ => &[],
    }
}

fn parse_claude_version(output: &str) -> Option<(u32, u32, u32)> {
    let first = output.split_whitespace().next()?;
    let mut parts = first.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn claude_version_at_least(path: &Path, min: (u32, u32, u32)) -> bool {
    let Ok(output) = std::process::Command::new(path).arg("--version").reliable_output() else {
        return false;
    };
    let Ok(s) = std::str::from_utf8(&output.stdout) else {
        return false;
    };
    parse_claude_version(s).is_some_and(|v| v >= min)
}

/// Locate a `claude` binary recent enough for claude-agent-acp 0.26.0+'s
/// prompt loop to terminate. Prefers `which::which("claude")` if that
/// resolves to a compatible version, then scans `/nix/store` for any
/// newer `claude-code-*` derivation. Returns `None` if nothing
/// suitable is found — the caller should let claude-agent-acp's own
/// wrapper resolve the binary, even though that path is known to be
/// unreliable on NixOS (see the broken `wrapProgram --prefix` upstream).
pub(crate) fn find_compatible_claude_binary() -> Option<PathBuf> {
    if let Ok(path) = which::which("claude") {
        if claude_version_at_least(&path, MIN_CLAUDE_VERSION) {
            return Some(path);
        }
    }

    // Scan the Nix store for the newest claude-code-X.Y.Z derivation that
    // ships a working binary. The store layout is stable on NixOS and the
    // CI dev shell, so this is a reliable last-resort lookup even when
    // PATH is stale.
    let mut best: Option<((u32, u32, u32), PathBuf)> = None;
    let Ok(entries) = std::fs::read_dir("/nix/store") else {
        return None;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(version_str) = name.split("-claude-code-").nth(1) else {
            continue;
        };
        let Some(version) = parse_claude_version(version_str) else {
            continue;
        };
        if version < MIN_CLAUDE_VERSION {
            continue;
        }
        let path = entry.path().join("bin/claude");
        if !path.is_file() {
            continue;
        }
        if best.as_ref().is_none_or(|(v, _)| version > *v) {
            best = Some((version, path));
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies AgentLauncher stores working directory correctly.
    #[test]
    fn test_agent_launcher_creation() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());
        assert_eq!(launcher.working_dir, temp_dir.path());
    }

    #[tokio::test]
    async fn test_opencode_process_dirs_are_isolated_under_working_dir() {
        use std::ffi::OsStr;

        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());
        let mut cmd = Command::new("opencode-local");

        launcher.configure_opencode_process_dirs(&mut cmd).unwrap();

        let env = cmd
            .as_std()
            .get_envs()
            .map(|(key, value)| (key.to_os_string(), value.map(|v| v.to_os_string())))
            .collect::<Vec<_>>();
        let env_path = |name: &str| {
            env.iter()
                .find_map(|(key, value)| {
                    (key.as_os_str() == OsStr::new(name))
                        .then(|| PathBuf::from(value.as_ref().expect("env value")))
                })
                .expect("env var present")
        };

        assert_eq!(env_path("HOME"), temp_dir.path());
        assert_eq!(env_path("USERPROFILE"), temp_dir.path());
        assert_eq!(env_path("XDG_CONFIG_HOME"), temp_dir.path().join(".config"));
        assert_eq!(
            env_path("XDG_DATA_HOME"),
            temp_dir.path().join(".local/share")
        );
        assert_eq!(
            env_path("XDG_STATE_HOME"),
            temp_dir.path().join(".local/state")
        );

        for path in [".config", ".local/share", ".local/state"] {
            assert!(
                temp_dir.path().join(path).is_dir(),
                "missing isolated OpenCode dir {path}"
            );
        }
    }

    /// Tests detect_available_agents returns valid list without panicking.
    #[test]
    fn test_detect_available_agents() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());

        // This test will detect whatever agents are actually available
        // in the test environment
        let available = launcher.detect_available_agents();

        // We can't assert specific agents are available, but we verify
        // the method returns a valid list (even if empty)
        // No assertion needed - if we got here without panicking, it works
        let _available = available; // Suppress unused variable warning
    }

    /// Verifies is_agent_available works for all agent types without panicking.
    #[test]
    fn test_is_agent_available() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());

        // Test for each agent type
        for agent_type in [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::Grok,
            AgentType::MinimaxCode,
            AgentType::MockAgent,
            AgentType::AntiGravity,
        ] {
            let _available = launcher.is_agent_available(agent_type);
            // Don't assert - just verify the check doesn't panic
        }
    }

    #[test]
    fn test_grok_models_output_rejects_unauthenticated_cache() {
        let output =
            "You are not authenticated.\n\nDefault model: grok-build\n\nAvailable models:\n";

        assert!(
            !grok_models_output_is_authenticated(output),
            "a stale Grok auth cache must not count as usable credentials"
        );
    }

    #[test]
    fn test_grok_models_output_accepts_authenticated_model_listing() {
        let output = "Default model: grok-build\n\nAvailable models:\n- grok-build\n";

        assert!(
            grok_models_output_is_authenticated(output),
            "an authenticated Grok model listing should allow live Grok matrix cells"
        );
    }

    #[test]
    fn test_grok_local_proxy_auth_env_uses_dummy_keys_only() {
        assert_eq!(
            grok_local_proxy_auth_env(),
            [
                ("XAI_API_KEY", GROK_PROXY_DUMMY_API_KEY),
                ("GROK_CODE_XAI_API_KEY", GROK_PROXY_DUMMY_API_KEY),
            ]
        );
        assert!(!GROK_PROXY_DUMMY_API_KEY.is_empty());
        assert!(
            !GROK_PROXY_DUMMY_API_KEY.starts_with("xai-"),
            "local proxy tests must not look like they require a real xAI key"
        );
    }

    /// Verifies the repo-owned MockAgent binary is treated as available even
    /// after a package-scoped test build has not produced target/debug/mock-agent.
    #[test]
    fn test_mock_agent_available_from_workspace_binary_spec() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());

        assert!(
            launcher.is_agent_available(AgentType::MockAgent),
            "MockAgent should be available via the workspace binary resolver"
        );
    }

    #[test]
    fn test_prepare_grok_resume_home_uses_uuid_session_layout() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());
        let resume_id = uuid::Uuid::new_v4().to_string();
        let source_chat = temp_dir.path().join("source-chat-history.jsonl");
        std::fs::write(
            &source_chat,
            b"{\"type\":\"system\",\"content\":\"system\"}\n{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"continue\"}]}\n",
        )
        .expect("source chat");

        let prepared = launcher
            .prepare_grok_resume_home(&resume_id, &source_chat, "http://localhost:18080/v1")
            .expect("prepare grok resume");

        let expected_dir = temp_dir
            .path()
            .join(".grok")
            .join("sessions")
            .join(url_encode_absolute_path(temp_dir.path()))
            .join(&resume_id);
        assert_eq!(prepared.grok_home, temp_dir.path().join(".grok"));
        assert_eq!(prepared.resume_session_id, resume_id);
        assert_eq!(
            prepared.chat_history_path,
            expected_dir.join("chat_history.jsonl")
        );
        assert!(prepared.chat_history_path.is_file());
        for companion in ["updates.jsonl", "summary.json", "rewind_points.jsonl"] {
            assert!(
                expected_dir.join(companion).is_file(),
                "missing Grok resume companion file {companion}"
            );
        }
        assert!(
            !prepared
                .chat_history_path
                .to_string_lossy()
                .contains("sessions/forked/chat_history.jsonl"),
            "Grok resume must use encoded cwd and UUID session directory"
        );
    }

    #[test]
    fn test_grok_resume_session_id_rejects_non_uuid_path_resume() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("chat_history.jsonl");
        let err = grok_resume_session_id("not-a-uuid", &path).expect_err("must reject");
        assert!(
            err.to_string().contains("requires a UUID session id"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn test_grok_resume_session_id_prefers_uuid_parent_directory() {
        let temp_dir = TempDir::new().unwrap();
        let resume_id = uuid::Uuid::new_v4().to_string();
        let chat_path = temp_dir
            .path()
            .join(".grok")
            .join("sessions")
            .join("%2Fworkspace")
            .join(&resume_id)
            .join("chat_history.jsonl");
        let id = grok_resume_session_id("not-a-uuid", &chat_path).expect("parent uuid");
        assert_eq!(id, resume_id);
    }
}
