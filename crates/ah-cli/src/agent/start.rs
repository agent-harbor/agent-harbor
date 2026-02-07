// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent start command implementation

use ah_agents::mcp_config::load_mcp_config_file;
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_core::agent_executor::ah_full_path;
use ah_domain_types::{
    AcpLaunchCommand, AgentOutputConfig, AgentSoftware, AgentUiStyle, OutputFormat,
};
use anyhow::Context;
use clap::Args;
use reqwest::Client;
use serde_json::json;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process as stdprocess;
use tracing::info;
use uuid;

// Import snapshot types from parent and traits
use crate::tui::FsSnapshotsType;
use ah_fs_snapshots::WorkingCopyMode;

/// Agent start command arguments
#[derive(Args, Clone)]
pub struct AgentStartArgs {
    /// Agent type to start (includes `acp` to wrap an external ACP-compliant binary)
    #[arg(long, default_value = "mock")]
    pub agent: AgentSoftware,

    /// Output format: text (default), basic-text, json, or stream-json
    ///
    /// - text: Full animated TUI with human-readable text output
    /// - basic-text: Simple stdout appending without cursor movement or animations
    /// - json: Single JSON object at completion
    /// - stream-json: Newline-delimited JSON events streamed in real-time
    #[arg(long, default_value = "text")]
    pub output_format: OutputFormat,

    /// Non-interactive mode: agent executes a single turn and exits.
    ///
    /// When enabled, the agent will not wait for follow-up prompts after
    /// completing its first turn. This is equivalent to `codex exec`,
    /// `claude -p`, `cursor-agent -p`, etc. for third-party agents.
    #[arg(long)]
    pub non_interactive: bool,

    /// Agent UI style: native (default) or ah
    ///
    /// - native: Use the agent's native TUI and output schema
    /// - ah: Use Agent Harbor's unified TUI and schema. Aliases: "agent-harbor"
    ///   When combined with agents that support ACP, this enables the Agent Activity TUI.
    #[arg(long, value_name = "native|ah", default_value = "native")]
    pub agent_ui_style: AgentUiStyle,

    /// Strict output specification mode
    ///
    /// When enabled, the agent will fail immediately if the requested output
    /// configuration is not supported by the agent. Without this flag, the
    /// system will fallback to the closest supported mode.
    #[arg(long)]
    pub strict_output_spec: bool,

    /// Custom LLM API URI for agent backend
    #[arg(long, value_name = "URI")]
    pub llm_api: Option<String>,

    /// API key for custom LLM API
    #[arg(long, value_name = "KEY")]
    pub llm_api_key: Option<String>,

    /// LLM API proxy URL to use for routing requests
    #[arg(long, value_name = "URL")]
    pub llm_api_proxy_url: Option<String>,

    /// Working copy mode
    #[arg(long, value_enum, default_value = "auto")]
    pub working_copy: WorkingCopyMode,

    /// Filesystem snapshot provider to use
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Command to launch an external ACP-compliant agent (used when --agent acp)
    /// Examples: `mock-agent --scenario path.yaml`, `opencode-local acp`
    #[arg(long = "acp-agent-cmd", value_name = "CMD", env = "AH_ACP_AGENT_CMD")]
    pub acp_agent_cmd: Option<String>,

    /// Restore workspace from filesystem snapshot (enables fast task launch)
    #[arg(long)]
    pub from_snapshot: Option<String>,

    /// Enable sandbox mode
    #[arg(long)]
    pub sandbox: bool,

    /// Sandbox type (when sandbox is enabled)
    #[arg(long, default_value = "local")]
    pub sandbox_type: String,

    /// Allow network access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_network: Option<bool>,

    /// Allow container access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_containers: Option<bool>,

    /// Allow KVM access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_kvm: Option<bool>,

    /// Enable seccomp filtering
    #[arg(long, value_parser = parse_bool)]
    pub seccomp: Option<bool>,

    /// Enable seccomp debugging
    #[arg(long, value_parser = parse_bool)]
    pub seccomp_debug: Option<bool>,

    /// Allow web search capabilities for agents that support it
    #[arg(long)]
    pub allow_web_search: bool,

    /// Model to use for the agent (can be overridden by agent-specific flags)
    #[arg(long)]
    pub model: Option<String>,

    /// Model to use specifically for Codex agent (overrides --model)
    #[arg(long)]
    pub codex_model: Option<String>,

    /// Model to use specifically for Copilot agent (overrides --model)
    #[arg(long)]
    pub copilot_model: Option<String>,

    /// Model to use specifically for Claude agent (overrides --model)
    #[arg(long)]
    pub claude_model: Option<String>,

    /// Model to use specifically for Gemini agent (overrides --model)
    #[arg(long)]
    pub gemini_model: Option<String>,

    /// Additional writable paths to bind mount
    #[arg(long)]
    pub mount_rw: Vec<PathBuf>,

    /// Paths to promote to copy-on-write overlays
    #[arg(long)]
    pub overlay: Vec<PathBuf>,

    /// Custom prompt text to pass to the agent (overrides task/session prompt)
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,

    /// Additional flags to pass to the agent (space-separated)
    #[arg(long, value_name = "FLAGS")]
    pub agent_flags: Option<String>,

    /// Path to MCP configuration file (JSON format compatible with Claude Code)
    /// Servers from this file are merged with --mcp-server flags
    #[arg(long = "mcp-config", value_name = "PATH")]
    pub mcp_config: Option<PathBuf>,

    /// Path to task manager socket for direct event forwarding
    ///
    /// When specified, ACP-compliant agents will forward SessionEvents directly
    /// to the task manager socket, enabling structured event streaming without
    /// relying on PTY output parsing. This can also be set via the
    /// AH_TASK_MANAGER_SOCKET environment variable.
    #[arg(
        long = "task-manager-socket",
        value_name = "PATH",
        env = "AH_TASK_MANAGER_SOCKET"
    )]
    pub task_manager_socket: Option<PathBuf>,

    /// Session ID for task manager socket forwarding
    ///
    /// Used when `ah agent start` is launched by `ah agent record` to correlate events.
    /// This session ID will be sent to the task manager socket for event identification.
    /// This can also be set via the AH_SESSION_ID environment variable.
    #[arg(long = "session-id", value_name = "ID", env = "AH_SESSION_ID")]
    pub session_id: Option<String>,
}

/// Parse boolean values from command line (true/false, yes/no, 1/0, y/n)
fn parse_bool(s: &str) -> Result<bool, String> {
    match s.to_lowercase().as_str() {
        "true" | "yes" | "1" | "y" => Ok(true),
        "false" | "no" | "0" | "n" => Ok(false),
        _ => Err(format!(
            "Invalid boolean value: {}. Use true/false, yes/no, 1/0, or y/n",
            s
        )),
    }
}

impl AgentStartArgs {
    /// Resolve a usable Python interpreter name.
    /// Prefer `python`, fall back to `python3`. Honor `PYTHON` if set.
    #[allow(dead_code)] // Reserved for future use
    fn resolve_python_interpreter() -> anyhow::Result<String> {
        if let Ok(py) = std::env::var("PYTHON") {
            if !py.trim().is_empty() {
                return Ok(py);
            }
        }

        for candidate in ["python", "python3"] {
            let ok = stdprocess::Command::new(candidate)
                .arg("--version")
                .stdout(stdprocess::Stdio::null())
                .stderr(stdprocess::Stdio::null())
                .status();
            if let Ok(status) = ok {
                if status.success() {
                    return Ok(candidate.to_string());
                }
            }
        }

        Err(anyhow::anyhow!(
            "No Python interpreter found. Install Python or set $PYTHON"
        ))
    }
    /// Run the agent start command
    pub async fn run(self) -> anyhow::Result<()> {
        // Convert CLI agent type to core agent type
        let agent_type: AgentSoftware = self.agent;

        tracing::info!(
            agent = ?agent_type,
            task_manager_socket = ?self.task_manager_socket,
            "AgentStartArgs::run() called"
        );

        // Validate command-line arguments
        self.validate_args()?;

        // Get the agent executor from the abstraction layer
        let agent: Box<dyn AgentExecutor> = match agent_type {
            AgentSoftware::Claude => Box::new(ah_agents::claude()),
            AgentSoftware::Codex => Box::new(ah_agents::codex()),
            AgentSoftware::Copilot => Box::new(ah_agents::copilot_cli()),
            AgentSoftware::CursorCli => Box::new(ah_agents::cursor_cli()),
            AgentSoftware::Gemini => Box::new(ah_agents::gemini()),
            AgentSoftware::Acp => Box::new(ah_agents::acp()),
            // Cloud agents should use ACP protocol via TypeScript adapters
            AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => {
                anyhow::bail!(
                    "Cloud agent {} should be launched via ACP protocol with TypeScript adapters. \
                     Use 'ah task --agent {}' instead of 'ah agent start'.",
                    agent_type.display_name(),
                    agent_type.cli_arg()
                );
            }
            // For agents not yet implemented in ah-agents, fall back to old logic
            AgentSoftware::Opencode | AgentSoftware::Qwen | AgentSoftware::Goose => {
                return self.run_legacy_agent(agent_type).await;
            }
        };

        // Check if we need to run an ACP agent with task manager socket forwarding.
        // When a task manager socket is provided, we cannot use exec() because we need
        // to forward ACP events to the socket. Instead, we spawn an AcpAgentSession.
        let is_acp_with_socket =
            agent_type == AgentSoftware::Acp && self.task_manager_socket.is_some();

        // Handle LLM API proxy configuration
        let config = if let Some(proxy_url) = &self.llm_api_proxy_url {
            let session_api_key =
                self.prepare_proxy_session(proxy_url, agent.as_ref(), agent_type).await?;
            let mut config = self.build_agent_config(agent_type)?;
            config = config.api_server(proxy_url.clone());
            config = config.api_key(session_api_key);
            config
        } else {
            self.build_agent_config(agent_type)?
        };

        // If ACP with socket forwarding, use the special path
        if is_acp_with_socket {
            tracing::info!("Using ACP socket forwarding path");
            let result = self.run_acp_with_socket_forwarding(config).await;
            if let Err(ref e) = result {
                tracing::error!("ACP socket forwarding failed: {:?}", e);
            }
            return result;
        }

        tracing::info!("Using standard exec path (no socket forwarding)");

        // Execute the agent (replace current process)
        if self.sandbox {
            #[cfg(target_os = "macos")]
            {
                use ah_macos_launcher::{MmapExecPolicy, launch_in_sandbox};

                // Prepare command to get env vars and args
                let cmd = agent.prepare_launch(config.clone()).await?;

                // Apply environment variables to current process so they propagate
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        std::env::set_var(key, val_str);
                    } else {
                        std::env::remove_var(key);
                    }
                }

                // Extract program and args
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

                // Construct full command vector (program + args)
                let mut full_cmd = vec![program];
                full_cmd.extend(args);
                let unix_socket_allow: Vec<std::path::PathBuf> = Vec::new();

                let launcher_config = crate::sandbox::configure_macos_launcher(
                    full_cmd,
                    self.allow_network.unwrap_or(false),
                    Some(&config.working_dir),
                    None,
                    &self.mount_rw,
                    MmapExecPolicy::Allow,
                    &[],
                    &[],
                    &unix_socket_allow,
                );

                // Launch in sandbox
                launch_in_sandbox(launcher_config).context("Failed to launch agent in sandbox")?;

                // This should never return on success
                unreachable!("launch_in_sandbox should replace the current process")
            }

            #[cfg(target_os = "linux")]
            {
                // Linux sandbox implementation for real agents
                use sandbox_core::ProcessConfig;

                // Validate sandbox type
                if self.sandbox_type != "local" {
                    return Err(anyhow::anyhow!(
                        "Only 'local' sandbox type is currently supported, got '{}'",
                        self.sandbox_type
                    ));
                }

                // Create sandbox configuration from CLI parameters
                #[allow(deprecated)]
                let mut sandbox = crate::sandbox::create_sandbox_from_args(
                    self.allow_network.unwrap_or(false),
                    self.allow_containers.unwrap_or(false),
                    self.allow_kvm.unwrap_or(false),
                    self.seccomp.unwrap_or(false),
                    self.seccomp_debug.unwrap_or(false),
                    &self.mount_rw,
                    &self.overlay,
                    Some(&config.working_dir),
                )?;

                // Prepare command
                let cmd = agent.prepare_launch(config.clone()).await?;
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();
                let mut full_cmd = vec![program];
                full_cmd.extend(args);

                // Extract env vars
                let mut env_vars = Vec::new();
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        env_vars.push((
                            key.to_string_lossy().to_string(),
                            val_str.to_string_lossy().to_string(),
                        ));
                    }
                }

                let allow_network = self.allow_network.unwrap_or(false);
                let process_config = ProcessConfig {
                    command: full_cmd,
                    working_dir: Some(config.working_dir.to_string_lossy().to_string()),
                    env: env_vars,
                    tmpfs_size: None,    // Use default tmpfs size for /tmp isolation
                    net_isolation: true, // Network isolation enabled by default
                    allow_internet: allow_network, // Internet access via slirp4netns if requested
                    agentfs_overlay: None, // AgentFS bind-mount not configured for agent start
                };

                sandbox = sandbox.with_process_config(process_config);

                let exec_result = sandbox.exec_process().await;

                if let Err(err) = sandbox.stop() {
                    tracing::warn!(error = %err, "Sandbox stop cleanup encountered an error");
                }

                if let Err(err) = sandbox.cleanup().await {
                    tracing::warn!(error = %err, "Sandbox filesystem cleanup encountered an error");
                }

                exec_result.context("Failed to execute agent in sandbox")?;
                Ok(())
            }

            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                tracing::warn!(
                    "Sandboxing is not supported on this platform. Running without sandbox."
                );
                agent.exec(config).await?;
                unreachable!("exec() should replace the current process")
            }
        } else {
            agent.exec(config).await?;
            unreachable!("exec() should replace the current process")
        }
    }

    /// Prepare a session with the LLM API proxy
    async fn prepare_proxy_session(
        &self,
        proxy_url: &str,
        agent: &dyn AgentExecutor,
        agent_type: AgentSoftware,
    ) -> anyhow::Result<String> {
        // Generate or use provided API key for session
        let session_api_key = self.llm_api_key.clone().unwrap_or_else(|| {
            // Generate a random API key for the session
            format!("sk-session-{}", uuid::Uuid::new_v4().simple())
        });

        // Get API key from the agent
        let api_key = agent.get_user_api_key().await?.unwrap_or_default();

        if api_key.is_empty() {
            return Err(anyhow::anyhow!(
                "No API credentials found for agent {:?}. Please ensure credentials are available.",
                agent_type
            ));
        }

        // Determine provider configuration based on agent type
        let (provider_name, base_url, model_mappings) = match agent_type {
            AgentSoftware::Codex => (
                "openai",
                "https://api.openai.com/v1",
                vec![
                    serde_json::json!({"source_pattern": "gpt-4", "provider": "openai", "model": "gpt-4o"}),
                    serde_json::json!({"source_pattern": "gpt-3.5", "provider": "openai", "model": "gpt-3.5-turbo"}),
                ],
            ),
            AgentSoftware::Claude => (
                "anthropic",
                "https://api.anthropic.com",
                vec![
                    serde_json::json!({"source_pattern": "claude", "provider": "anthropic", "model": "claude-3-5-sonnet-20241022"}),
                    serde_json::json!({"source_pattern": "haiku", "provider": "anthropic", "model": "claude-3-5-haiku-20241022"}),
                    serde_json::json!({"source_pattern": "opus", "provider": "anthropic", "model": "claude-3-opus-20240229"}),
                    serde_json::json!({"source_pattern": "sonnet", "provider": "anthropic", "model": "claude-3-5-sonnet-20241022"}),
                ],
            ),
            AgentSoftware::Copilot => (
                "github",
                "https://api.github.com",
                vec![
                    serde_json::json!({"source_pattern": "copilot", "provider": "github", "model": "claude-sonnet-4-5-20250929"}),
                ],
            ),
            AgentSoftware::Gemini => (
                "google",
                "https://generativelanguage.googleapis.com/v1beta",
                vec![
                    serde_json::json!({"source_pattern": "gemini", "provider": "google", "model": "gemini-2.5-pro"}),
                ],
            ),
            // For other agents, use OpenRouter as fallback
            _ => (
                "openrouter",
                "https://openrouter.ai/api/v1",
                vec![
                    serde_json::json!({"source_pattern": "gpt-4", "provider": "openrouter", "model": "openai/gpt-4o"}),
                ],
            ),
        };

        // Prepare session with proxy using new API format
        let client = Client::new();
        let prepare_url = format!("{}/prepare-session", proxy_url.trim_end_matches('/'));

        let request_body = json!({
            "api_key": session_api_key,
            "providers": [
                {
                    "name": provider_name,
                    "base_url": base_url,
                    "headers": {
                        "authorization": format!("Bearer {}", api_key)
                    }
                }
            ],
            "model_mappings": model_mappings,
            "default_provider": provider_name
        });

        let response = client
            .post(&prepare_url)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to prepare proxy session: {}", e))?;

        if !response.status().is_success() {
            let error_text = response.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "Proxy session preparation failed: {}",
                error_text
            ));
        }

        let response_body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to parse proxy response: {}", e))?;

        tracing::info!("Proxy session prepared successfully");
        if let Some(session_id) = response_body.get("session_id").and_then(|v| v.as_str()) {
            tracing::info!(session_id = %session_id, "Proxy session created");
        }

        Ok(session_api_key)
    }

    /// Validate command-line arguments
    fn validate_args(&self) -> anyhow::Result<()> {
        // --non-interactive requires --prompt
        if self.non_interactive && self.prompt.is_none() {
            return Err(anyhow::anyhow!(
                "The --prompt parameter is required when --non-interactive is specified.\n\
                 In non-interactive mode, the agent needs a prompt to execute.\n\
                 Use --prompt \"your task description\" or remove --non-interactive."
            ));
        }

        Ok(())
    }

    /// Build AgentLaunchConfig from command line arguments
    fn build_agent_config(&self, agent_type: AgentSoftware) -> anyhow::Result<AgentLaunchConfig> {
        let mut config = AgentLaunchConfig::new(self.build_home_dir(agent_type)?);

        // Set prompt if provided
        if let Some(prompt) = &self.prompt {
            config = config.prompt(prompt.clone());
        }

        // Set interactive mode based on --non-interactive flag
        config = config.interactive(!self.non_interactive);

        // Set API server if provided (will be overridden if using proxy)
        if let Some(api) = &self.llm_api {
            config = config.api_server(api.clone());
        }

        // Set API key if provided (will be overridden if using proxy)
        if let Some(key) = &self.llm_api_key {
            config = config.api_key(key.clone());
        }

        // Set working directory
        let cwd = self
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
        config = config.working_dir(cwd);

        // Add additional environment variables from agent_flags if they look like KEY=VALUE
        if let Some(flags) = &self.agent_flags {
            for flag in flags.split_whitespace() {
                if let Some((key, value)) = flag.split_once('=') {
                    config = config.env(key, value);
                }
            }
        }

        // Enable credential copying by default
        config = config.copy_credentials(true);

        // Set unrestricted mode when running in sandbox
        // TODO: Remove this once sandbox is properly integrated
        //if self.sandbox {
        config = config.unrestricted(true);
        //}

        // Enable web search if requested
        if self.allow_web_search {
            config = config.web_search(true);
        }

        // Propagate command-trace passthrough env (shim) if available so agent
        // launches get rewritten under the recorder automatically. When a session
        // socket is present we also inject the shim into LD_PRELOAD/DYLD so
        // exec/posix_spawn calls are transparently wrapped.
        if let Ok(session_sock) = std::env::var("AH_CMDTRACE_SESSION_SOCKET") {
            config = config
                .env("AH_CMDTRACE_SESSION_SOCKET", &session_sock)
                .env("AH_CMDTRACE_PASSTHROUGH", "1");

            if let Ok(ah_path) = ah_full_path() {
                config = config.env("AH_CMDTRACE_AH_PATH", ah_path);
            }
            if let Ok(parent_sock) = std::env::var("AH_CMDTRACE_PARENT_SOCKET") {
                config = config.env("AH_CMDTRACE_PARENT_SOCKET", parent_sock);
            }

            if let Some(shim_path) = find_command_trace_shim() {
                let preload_var = if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                };
                let merged = prepend_path_var(preload_var, &shim_path);
                config = config.env(preload_var, merged);
            } else {
                tracing::warn!(
                    "AH_CMDTRACE_SESSION_SOCKET set but command-trace shim not found; \
                     passthrough rewrite will be skipped"
                );
            }
        }
        if let Ok(ah_path) = std::env::var("AH_CMDTRACE_AH_PATH") {
            config = config.env("AH_CMDTRACE_AH_PATH", ah_path);
        }

        if let Some(cmd) = &self.acp_agent_cmd {
            let launch = AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?;
            config = config.acp_stdio_command(launch);
        }

        // Configure output settings (format, UI style, and non-interactive mode)
        let output_config = AgentOutputConfig {
            output_format: self.output_format,
            agent_ui_style: self.agent_ui_style,
            non_interactive: self.non_interactive,
        };
        config = config.output_config(output_config);

        // Set task manager socket path if provided
        if let Some(socket_path) = &self.task_manager_socket {
            config = config.task_manager_socket(socket_path.clone());
        }

        // Set model based on agent type and precedence rules
        let model = match agent_type {
            AgentSoftware::Codex => {
                // codex-model takes precedence over model
                self.codex_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "gpt-5.1-codex".to_string())
            }
            AgentSoftware::Claude => {
                // claude-model takes precedence over model
                self.claude_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "sonnet".to_string())
            }
            AgentSoftware::Copilot => {
                // copilot-model takes precedence over model
                self.copilot_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "claude-sonnet-4.5".to_string())
            }

            AgentSoftware::Gemini => {
                // gemini-model takes precedence over model
                self.gemini_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "gemini-2.5-pro".to_string())
            }
            AgentSoftware::Acp => self.model.clone().unwrap_or_default(),
            // For other agents, use the general model flag or None
            _ => self.model.clone().unwrap_or_default(),
        };

        if !model.is_empty() {
            config = config.model(model);
        }

        // Set snapshot command to use full path to ah agent fs snapshot
        if let Ok(ah_path) = ah_full_path() {
            config = config.snapshot_cmd(format!("{} agent fs snapshot", ah_path));
        }

        // Configure MCP servers
        let mut mcp_servers = Vec::new();

        if let Some(config_path) = &self.mcp_config {
            // Expand tilde in path (e.g., ~/file.json -> /home/user/file.json)
            let path_str = config_path.to_string_lossy();
            let expanded_path = if let Some(stripped) = path_str.strip_prefix("~/") {
                if let Some(home) = dirs::home_dir() {
                    home.join(stripped)
                } else {
                    return Err(anyhow::anyhow!(
                        "Cannot expand ~ in path '{}': home directory not found",
                        config_path.display()
                    ));
                }
            } else if path_str == "~" {
                if let Some(home) = dirs::home_dir() {
                    home
                } else {
                    return Err(anyhow::anyhow!("Cannot expand ~: home directory not found"));
                }
            } else {
                config_path.clone()
            };

            match load_mcp_config_file(&expanded_path) {
                Ok(servers) => mcp_servers = servers,
                Err(e) => {
                    return Err(anyhow::anyhow!("Failed to load MCP config file: {}", e));
                }
            }
        }

        for server in &mcp_servers {
            if let Err(e) = server.validate() {
                return Err(anyhow::anyhow!("Invalid MCP server configuration: {}", e));
            }
        }

        if !mcp_servers.is_empty() {
            config = config.mcp_servers(mcp_servers);
        }

        Ok(config)
    }

    /// Build the home directory path for the agent
    fn build_home_dir(&self, agent_type: AgentSoftware) -> anyhow::Result<PathBuf> {
        let base_dir = std::env::var("AH_HOME").map(PathBuf::from).unwrap_or_else(|_| {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".agent-harbor")
        });

        let agent_name = match agent_type {
            AgentSoftware::Claude => "claude",
            AgentSoftware::Codex => "codex",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Acp => "acp",
            _ => "unknown",
        };

        Ok(base_dir.join("agents").join(agent_name))
    }

    /// Run an ACP agent with task manager socket forwarding.
    ///
    /// This is used when `--task-manager-socket` is provided. Instead of exec'ing
    /// the agent directly, we spawn an AcpAgentSession and forward events to the socket.
    async fn run_acp_with_socket_forwarding(
        &self,
        config: AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        use ah_agents::AcpSessionConfig;
        use ah_core::task_manager::SessionEvent;
        use ah_core::task_manager_wire::TaskManagerMessage;
        use ah_domain_types::{AgentActivitySink, AgentActivitySource};
        use tokio::net::UnixStream;

        let socket_path = self.task_manager_socket.as_ref().unwrap();
        // Use the passed session ID, or generate a new one if not provided
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| format!("acp-session-{}", uuid::Uuid::new_v4()));

        info!(
            session_id = %session_id,
            socket_path = %socket_path.display(),
            "Starting ACP agent with task manager socket forwarding"
        );

        // Connect to the task manager socket
        let mut socket = UnixStream::connect(socket_path)
            .await
            .context("Failed to connect to task manager socket")?;

        // Send session ID (length-prefixed) as expected by LocalTaskManager
        use tokio::io::AsyncWriteExt;
        let session_id_bytes = session_id.as_bytes();
        let session_id_len = (session_id_bytes.len() as u32).to_le_bytes();
        socket
            .write_all(&session_id_len)
            .await
            .context("Failed to write session ID length")?;
        socket.write_all(session_id_bytes).await.context("Failed to write session ID")?;

        let (_reader, writer) = socket.into_split();

        // Get the ACP agent command from config
        let acp_command = config
            .acp_stdio_command
            .ok_or_else(|| anyhow::anyhow!("No ACP agent command configured"))?;

        // Create ACP session configuration
        let session_config = AcpSessionConfig {
            agent_command: acp_command,
            workspace_dir: Some(config.working_dir.clone()),
            session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
            sandbox_config: None,
            initial_prompt: config.prompt.clone(),
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
            task_manager_socket: self.task_manager_socket.clone(),
            agent_env_vars: Vec::new(),
        };

        // Create and start ACP session
        info!("Creating AcpAgentSession with config: {:?}", session_config);
        let mut session = ah_agents::AcpAgentSession::new(session_id.clone(), session_config)
            .context("Failed to create ACP session")?;
        info!("AcpAgentSession created successfully");

        // Create channel for events
        let (event_tx, mut event_rx) =
            tokio::sync::mpsc::unbounded_channel::<(String, SessionEvent)>();

        // Spawn background task to write to socket
        let mut writer = writer;
        tokio::spawn(async move {
            while let Some((sid, event)) = event_rx.recv().await {
                if let Some(session_event) = task_event_to_session_event(&sid, &event) {
                    let msg = TaskManagerMessage::SessionEvent(session_event);
                    if let Err(e) = msg.write_to(&mut writer).await {
                        tracing::error!("Failed to forward event to task manager socket: {}", e);
                        break;
                    }
                }
            }
        });

        // Create simple sink that sends to channel
        struct ChannelSink {
            tx: tokio::sync::mpsc::UnboundedSender<(String, SessionEvent)>,
        }

        impl AgentActivitySink<SessionEvent> for ChannelSink {
            fn on_event(&mut self, session_id: &str, event: &SessionEvent) -> bool {
                self.tx.send((session_id.to_string(), event.clone())).is_ok()
            }

            fn on_session_ended(&mut self, _session_id: &str, _exit_code: Option<i32>) {
                // Channel will be dropped when sink is dropped
            }
        }

        // Attach the forwarding sink
        let sink = Box::new(ChannelSink { tx: event_tx });
        session.attach_sink(sink);

        // Start the session
        info!("Starting ACP session...");
        session.start().await.context("Failed to start ACP session")?;
        info!("ACP session started, waiting for completion...");

        // Wait for the session to complete
        session.run_until_ended().await.context("ACP session failed")?;
        info!("ACP session completed");

        info!(session_id = %session_id, "ACP session completed");

        Ok(())
    }

    /// Run legacy agent implementations (not yet migrated to ah-agents)
    async fn run_legacy_agent(&self, agent_type: AgentSoftware) -> anyhow::Result<()> {
        match agent_type {
            AgentSoftware::Opencode => anyhow::bail!("OpenCode agent is not yet implemented"),
            AgentSoftware::Qwen => anyhow::bail!("Qwen agent is not yet implemented"),
            AgentSoftware::Goose => anyhow::bail!("Goose agent is not yet implemented"),
            _ => Ok(()),
        }
    }
}

/// Convert SessionEvent to SessionEvent for task manager socket forwarding.
///
/// This function is based on the implementation in ah-tui/src/acp_client.rs
/// and performs the same conversions. Returns None for events that don't have
/// a corresponding SessionEvent representation.
fn task_event_to_session_event(
    _session_id: &str,
    event: &ah_core::task_manager::SessionEvent,
) -> Option<ah_rest_api_contract::types::SessionEvent> {
    use ah_core::task_manager::SessionEvent as CoreSessionEvent;
    use ah_rest_api_contract::types::{SessionEvent as ApiSessionEvent, SessionLogLevel};

    match event {
        CoreSessionEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(ApiSessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Status { status, ts } => Some(ApiSessionEvent::status(
            map_task_state_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => Some(ApiSessionEvent::log(
            map_log_level_to_session_level(level),
            message.clone(),
            tool_execution_id.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_use(
            tool_name.clone(),
            tool_args.to_string(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolResult {
            tool_name,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_result(
            tool_name.clone(),
            tool_output.clone(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ts,
        } => Some(ApiSessionEvent::file_edit(
            file_path.clone(),
            *lines_added,
            *lines_removed,
            description.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileRead { file_path, ts } => Some(ApiSessionEvent::file_read(
            file_path.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::UserInput { .. } => None,
        CoreSessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!("[sandbox] Starting {}: {}", execution_id, command),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!(
                "[sandbox] Completed {}: exit code {:?}",
                execution_id, exit_code
            ),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::RawAcpMessage {
            raw_json,
            method,
            ts,
            ..
        } => raw_acp_terminal_session_status(raw_json, method.as_deref())
            .map(|status| ApiSessionEvent::status(status, ts.timestamp_millis() as u64)),
        // Fine-grained command trace events are not forwarded to REST API
        CoreSessionEvent::CommandStart { .. }
        | CoreSessionEvent::CommandChunk { .. }
        | CoreSessionEvent::CommandEnd { .. } => None,
    }
}

fn raw_acp_terminal_session_status(
    raw_json: &str,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    let method_matches = method
        .map(|value| {
            let normalized = value.trim().to_ascii_lowercase();
            normalized.is_empty() || normalized.starts_with("session/update")
        })
        .unwrap_or(true);
    if !method_matches {
        return None;
    }

    let value = serde_json::from_str::<serde_json::Value>(raw_json).ok()?;
    raw_json_terminal_status(&value).or_else(|| raw_json_prompt_answer_status(&value, method))
}

fn raw_json_terminal_status(
    value: &serde_json::Value,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    match value {
        serde_json::Value::Object(map) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for (key, nested) in map {
                if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason")
                {
                    if let Some(raw_reason) = nested.as_str() {
                        match stop_reason_to_terminal_status(raw_reason) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                if (key.eq_ignore_ascii_case("sessionUpdate")
                    || key.eq_ignore_ascii_case("session_update"))
                    && nested.as_str().is_some()
                {
                    if let Some(update) = nested.as_str() {
                        match session_update_to_terminal_status(update, Some(map)) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }

            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        serde_json::Value::Array(items) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for nested in items {
                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }
            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn raw_json_prompt_answer_status(
    value: &serde_json::Value,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    // Prompt answers are JSON-RPC responses (`id` + `result`) with no method.
    if method.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }

    let map = value.as_object()?;
    if map.get("id").is_none() || map.get("result").is_none() {
        return None;
    }
    if map.get("error").is_some_and(|value| !value.is_null()) {
        return None;
    }
    if map.get("method").is_some_and(|value| !value.is_null()) {
        return None;
    }
    // stopReason-based mapping remains authoritative.
    if raw_json_terminal_status(value).is_some() {
        return None;
    }

    if map.get("result").is_some_and(result_contains_non_tool_answer_content) {
        // Prompt answer without stopReason maps to Paused (idle-repromptable).
        // Completed is reserved for process exit to avoid blocking reprompt transitions.
        Some(SessionStatus::Paused)
    } else {
        None
    }
}

fn result_contains_non_tool_answer_content(result: &serde_json::Value) -> bool {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ContentOutcome {
        None,
        Answer,
        ToolCall,
    }

    fn merge_content_outcome(left: ContentOutcome, right: ContentOutcome) -> ContentOutcome {
        use ContentOutcome::{Answer, None, ToolCall};
        match (left, right) {
            (ToolCall, _) | (_, ToolCall) => ToolCall,
            (Answer, _) | (_, Answer) => Answer,
            _ => None,
        }
    }

    fn is_non_terminal_tool_type(compact_type: &str) -> bool {
        matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        )
    }

    fn is_textual_content_key(key: &str) -> bool {
        let compact = normalize_stop_reason(key)
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>();
        matches!(compact.as_str(), "text" | "outputtext" | "content")
    }

    fn scan_content_value(value: &serde_json::Value, key_hint: Option<&str>) -> ContentOutcome {
        match value {
            serde_json::Value::Array(items) => scan_content_array(items, key_hint),
            serde_json::Value::Object(map) => scan_content_object(map),
            serde_json::Value::String(text) => {
                if key_hint.is_some_and(is_textual_content_key) && !text.trim().is_empty() {
                    ContentOutcome::Answer
                } else {
                    ContentOutcome::None
                }
            }
            _ => ContentOutcome::None,
        }
    }

    fn scan_content_array(content: &[serde_json::Value], key_hint: Option<&str>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;
        for block in content {
            outcome = merge_content_outcome(outcome, scan_content_value(block, key_hint));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }
        outcome
    }

    fn scan_content_object(map: &serde_json::Map<String, serde_json::Value>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;

        if let Some(block_type) = map.get("type").and_then(|value| value.as_str()) {
            let compact = normalize_stop_reason(block_type)
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>();
            if is_non_terminal_tool_type(compact.as_str()) {
                return ContentOutcome::ToolCall;
            }
        }

        for (key, value) in map {
            if key.eq_ignore_ascii_case("type") {
                continue;
            }

            if is_textual_content_key(key)
                && value.as_str().is_some_and(|text| !text.trim().is_empty())
            {
                outcome = merge_content_outcome(outcome, ContentOutcome::Answer);
                continue;
            }

            outcome = merge_content_outcome(outcome, scan_content_value(value, Some(key.as_str())));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }

        outcome
    }

    let Some(result_obj) = result.as_object() else {
        return false;
    };

    scan_content_object(result_obj) == ContentOutcome::Answer
}

fn stop_reason_to_terminal_status(
    value: &str,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Non-terminal stop reasons should keep the task running.
        "tooluse" => None,
        // Explicit cancellation should map to cancelled status.
        "cancelled" | "canceled" => Some(SessionStatus::Cancelled),
        // Explicit failures should map to failed status.
        "failed" | "error" | "aborted" => Some(SessionStatus::Failed),
        // Turn-complete stop reasons map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks subsequent Running transitions on reprompt.
        // Only process exit should emit Completed.
        "endturn" | "maxtokens" | "maxturnrequests" | "refusal" | "completed" | "contextlimit"
        | "stopsequence" => Some(SessionStatus::Paused),
        // Unknown stop reasons default to idle-repromptable.
        _ => Some(SessionStatus::Paused),
    }
}

fn session_update_to_terminal_status(
    value: &str,
    context: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Turn-complete / idle session updates map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks Running transitions on reprompt.
        "sessioncomplete"
        | "turncomplete"
        | "turnended"
        | "promptanswered"
        | "idle"
        | "waitingforinput"
        | "waitingfornextprompt"
        | "waitingforreprompt"
        | "awaitinginput"
        | "awaitinguserinput"
        | "readyforinput"
        | "readyfornextprompt"
        | "readyforreprompt" => Some(SessionStatus::Paused),
        // Access point emits session_ended with success/exitCode metadata.
        "sessionended" => {
            if let Some(map) = context {
                if let Some(success) = map.get("success").and_then(|v| v.as_bool()) {
                    return Some(if success {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(exit_code) = map
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .or_else(|| map.get("exit_code").and_then(|v| v.as_i64()))
                {
                    return Some(if exit_code == 0 {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(reason) = map.get("reason").and_then(|v| v.as_str()) {
                    let reason_compact = normalize_stop_reason(reason)
                        .chars()
                        .filter(|ch| ch.is_ascii_alphanumeric())
                        .collect::<String>();
                    if matches!(
                        reason_compact.as_str(),
                        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled"
                    ) {
                        return Some(SessionStatus::Cancelled);
                    }
                    if matches!(
                        reason_compact.as_str(),
                        "failed"
                            | "error"
                            | "processerror"
                            | "sessionfailed"
                            | "sessionerror"
                            | "aborted"
                    ) {
                        return Some(SessionStatus::Failed);
                    }
                }
            }
            Some(SessionStatus::Completed)
        }
        // Explicit cancellation/failure updates.
        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled" => {
            Some(SessionStatus::Cancelled)
        }
        "failed" | "error" | "sessionfailed" | "sessionerror" | "aborted" => {
            Some(SessionStatus::Failed)
        }
        _ => None,
    }
}

fn normalize_stop_reason(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_is_alnum = false;
    let mut prev_is_lower = false;

    for ch in value.trim().chars() {
        if ch == '-' || ch == ' ' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch.is_ascii_uppercase() && prev_is_alnum && prev_is_lower && !out.ends_with('_') {
            out.push('_');
        }

        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_is_alnum = true;
            prev_is_lower = ch.is_ascii_lowercase();
        } else {
            prev_is_alnum = false;
            prev_is_lower = false;
        }
    }

    out.trim_matches('_').to_string()
}

/// Map TaskState to SessionStatus
fn map_task_state_to_session_status(
    state: &ah_domain_types::TaskState,
) -> ah_rest_api_contract::types::SessionStatus {
    use ah_domain_types::TaskState;
    use ah_rest_api_contract::types::SessionStatus;

    match state {
        TaskState::Draft => SessionStatus::Queued,
        TaskState::Queued => SessionStatus::Queued,
        TaskState::Provisioning => SessionStatus::Provisioning,
        TaskState::Running => SessionStatus::Running,
        TaskState::Pausing => SessionStatus::Pausing,
        TaskState::Paused => SessionStatus::Paused,
        TaskState::Resuming => SessionStatus::Resuming,
        TaskState::Stopping => SessionStatus::Stopping,
        TaskState::Stopped => SessionStatus::Stopped,
        TaskState::Completed => SessionStatus::Completed,
        TaskState::Failed => SessionStatus::Failed,
        TaskState::Cancelled => SessionStatus::Cancelled,
        TaskState::Merged => SessionStatus::Completed,
    }
}

/// Map LogLevel to SessionLogLevel
fn map_log_level_to_session_level(
    level: &ah_domain_types::LogLevel,
) -> ah_rest_api_contract::types::SessionLogLevel {
    use ah_domain_types::LogLevel;
    use ah_rest_api_contract::types::SessionLogLevel;

    match level {
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Debug => SessionLogLevel::Debug,
        LogLevel::Trace => SessionLogLevel::Debug,
    }
}

/// Map ToolStatus to SessionToolStatus
fn map_tool_status_to_session_status(
    status: &ah_domain_types::task::ToolStatus,
) -> ah_rest_api_contract::types::SessionToolStatus {
    use ah_domain_types::task::ToolStatus;
    use ah_rest_api_contract::types::SessionToolStatus;

    match status {
        ToolStatus::Started => SessionToolStatus::Started,
        ToolStatus::Completed => SessionToolStatus::Completed,
        ToolStatus::Failed => SessionToolStatus::Failed,
    }
}

/// Locate the command-trace shim cdylib on the current host.
///
/// Search order:
/// 1. `AH_CMDTRACE_SHIM_PATH` (explicit override)
/// 2. Sibling directories of the current executable (binary distributions)
/// 3. The workspace `target/<profile>/deps` (dev builds)
fn find_command_trace_shim() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_CMDTRACE_SHIM_PATH") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let mut search_dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            search_dirs.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                search_dirs.push(parent.to_path_buf());
                search_dirs.push(parent.join("lib"));
                search_dirs.push(parent.join("deps"));
            }
        }
    }

    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        search_dirs
            .push(Path::new(manifest_dir).join("..").join("target").join(profile).join("deps"));
    }

    for dir in search_dirs {
        if let Some(found) = scan_for_shim(&dir) {
            return Some(found);
        }
    }

    None
}

/// Merge a shim path into an existing preload variable, avoiding duplicates.
fn prepend_path_var(var: &str, shim_path: &Path) -> String {
    let shim = shim_path.to_string_lossy();
    let existing = std::env::var(var).unwrap_or_default();
    if existing.split(':').any(|entry| entry == shim) {
        return existing;
    }
    if existing.is_empty() {
        shim.into_owned()
    } else {
        format!("{shim}:{existing}")
    }
}

/// Scan a directory for a shim artifact.
fn scan_for_shim(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let is_shim = name.starts_with("libah_command_trace_shim")
            && (name.ends_with(".so") || name.ends_with(".dylib"));
        if is_shim {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Tests parse_bool handles yes/no, true/false, 1/0, y/n values.
    #[test]
    fn test_parse_bool() {
        assert!(parse_bool("true").unwrap());
        assert!(!parse_bool("false").unwrap());
        assert!(parse_bool("yes").unwrap());
        assert!(!parse_bool("no").unwrap());
        assert!(parse_bool("1").unwrap());
        assert!(!parse_bool("0").unwrap());
        assert!(parse_bool("y").unwrap());
        assert!(!parse_bool("n").unwrap());

        assert!(parse_bool("invalid").is_err());
    }

    /// Verifies --acp-agent-cmd flag parses binary path and arguments.
    #[test]
    fn parse_acp_agent_cmd_flag() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            "/tmp/acp-agent --flag-a foo",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper.args.build_agent_config(AgentSoftware::Acp).expect("config builds");

        let launch = config.acp_stdio_command.expect("command parsed");
        assert_eq!(launch.binary, PathBuf::from("/tmp/acp-agent"));
        assert_eq!(launch.args, vec!["--flag-a", "foo"]);
    }

    /// Tests prepend_path_var deduplicates existing paths in LD_PRELOAD.
    #[test]
    fn prepend_path_var_dedupes() {
        let path = PathBuf::from("/tmp/libah_command_trace_shim.so");
        std::env::set_var(
            "LD_PRELOAD",
            "/tmp/other.so:/tmp/libah_command_trace_shim.so",
        );
        let merged = prepend_path_var("LD_PRELOAD", &path);
        assert_eq!(merged, "/tmp/other.so:/tmp/libah_command_trace_shim.so");
    }

    /// Verifies find_command_trace_shim prefers AH_CMDTRACE_SHIM_PATH override.
    #[test]
    fn find_shim_prefers_override() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("libah_command_trace_shim.so");
        std::fs::write(&shim, b"shim").unwrap();
        let prev = std::env::var("AH_CMDTRACE_SHIM_PATH").ok();
        std::env::set_var("AH_CMDTRACE_SHIM_PATH", shim.to_string_lossy().to_string());

        let found = super::find_command_trace_shim();
        assert_eq!(found.as_deref(), Some(shim.as_path()));

        if let Some(v) = prev {
            std::env::set_var("AH_CMDTRACE_SHIM_PATH", v);
        } else {
            std::env::remove_var("AH_CMDTRACE_SHIM_PATH");
        }
    }

    /// Tests MCP config path with tilde expands to home directory.
    #[test]
    fn test_mcp_config_tilde_expansion() {
        // Create a temporary MCP config file in home directory
        let home = dirs::home_dir().expect("Home directory should be available in tests");
        let test_file = home.join("test_mcp_config_tilde.json");

        let mcp_config = r#"{
  "mcpServers": {
    "test": {
      "type": "http",
      "url": "http://localhost:8080",
      "timeout": 30000
    }
  }
}"#;
        std::fs::write(&test_file, mcp_config).expect("Failed to write test config");

        // Manually construct AgentStartArgs with minimal fields
        let args = AgentStartArgs {
            agent: AgentSoftware::Claude,
            non_interactive: false,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Auto,
            fs_snapshots: FsSnapshotsType::Auto,
            cwd: None,
            acp_agent_cmd: None,
            from_snapshot: None,
            sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: Some(PathBuf::from("~/test_mcp_config_tilde.json")),
            task_manager_socket: None,
            session_id: None,
        };

        let result = args.build_agent_config(AgentSoftware::Claude);

        // Clean up
        std::fs::remove_file(&test_file).ok();

        // Verify the config loaded successfully
        assert!(
            result.is_ok(),
            "Should successfully load config with tilde path: {:?}",
            result.err()
        );
        let config = result.unwrap();
        assert_eq!(
            config.mcp_servers.len(),
            1,
            "Should have loaded 1 MCP server"
        );
        assert_eq!(config.mcp_servers[0].name, "test");
    }

    /// Tests MCP config with absolute path loads servers correctly.
    #[test]
    fn test_mcp_config_absolute_path() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a temporary MCP config file
        let mut temp_file = NamedTempFile::new().expect("Failed to create temp file");
        let mcp_config = r#"{
  "mcpServers": {
    "test": {
      "type": "stdio",
      "command": "node",
      "args": ["server.js"]
    }
  }
}"#;
        temp_file
            .write_all(mcp_config.as_bytes())
            .expect("Failed to write to temp file");
        temp_file.flush().expect("Failed to flush temp file");

        let config_path = temp_file.path().to_path_buf();

        // Manually construct AgentStartArgs with minimal fields
        let args = AgentStartArgs {
            agent: AgentSoftware::Claude,
            non_interactive: false,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Auto,
            fs_snapshots: FsSnapshotsType::Auto,
            cwd: None,
            acp_agent_cmd: None,
            from_snapshot: None,
            sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: Some(config_path),
            task_manager_socket: None,
            session_id: None,
        };

        let result = args.build_agent_config(AgentSoftware::Claude);

        // Verify the config loaded successfully
        assert!(
            result.is_ok(),
            "Should successfully load config with absolute path: {:?}",
            result.err()
        );
        let config = result.unwrap();
        assert_eq!(
            config.mcp_servers.len(),
            1,
            "Should have loaded 1 MCP server"
        );
        assert_eq!(config.mcp_servers[0].name, "test");
        assert_eq!(config.mcp_servers[0].command, Some("node".to_string()));
    }

    #[test]
    fn raw_acp_terminal_end_turn_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "stopReason": "end_turn"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "expected terminal raw ACP stopReason to map to paused (idle-repromptable) status"
        );
    }

    #[test]
    fn raw_acp_cancelled_maps_to_status_cancelled() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "result": {
                    "stopReason": "cancelled"
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Cancelled
            ),
            "expected cancelled stopReason to map to cancelled status"
        );
    }

    #[test]
    fn raw_acp_non_terminal_stop_reason_is_not_forwarded() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "method": "session/update",
                "params": {
                    "update": {
                        "stopReason": "tool_use"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "non-terminal stop reasons should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_non_session_method_is_not_forwarded() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "params": {
                    "stopReason": "end_turn"
                }
            })
            .to_string(),
            method: Some("session/request_permission".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "non-session/update raw messages should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_session_update_session_complete_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "session_complete"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "session_complete updates should emit paused status (idle-repromptable, not sticky completed)"
        );
    }

    #[test]
    fn raw_acp_session_update_waiting_for_input_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "waiting_for_input"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "waiting_for_input updates should emit paused status (idle-repromptable, not sticky completed)"
        );
    }

    #[test]
    fn raw_acp_session_update_session_ended_failure_maps_to_status_failed() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "session_ended",
                        "success": false,
                        "exitCode": 1
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Failed
            ),
            "session_ended with success=false should emit failed status"
        );
    }

    #[test]
    fn raw_acp_prompt_answer_without_stop_reason_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-1",
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "All set. I completed the requested change."
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "expected answered prompt response without stopReason to map to paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_answer_with_null_error_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-1",
                "error": null,
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "All set. I completed the requested change."
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "null error prompt responses should still map to paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_tool_use_without_stop_reason_is_not_forwarded() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-2",
                "result": {
                    "content": [
                        {
                            "type": "tool_use",
                            "name": "shell",
                            "id": "tool-123",
                            "input": {
                                "command": "ls"
                            }
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "tool-use responses without stopReason should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_nested_message_output_text_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-3",
                "result": {
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "output_text",
                                    "text": "done"
                                }
                            ]
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "nested output_text prompt responses should emit paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_nested_message_tool_use_without_stop_reason_is_not_forwarded() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-4",
                "result": {
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "tool_use",
                                    "name": "shell",
                                    "id": "tool-234",
                                    "input": {
                                        "command": "ls"
                                    }
                                }
                            ]
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "nested tool_use prompt responses without stopReason should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_wrapped_output_text_maps_to_status_paused() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-5",
                "result": {
                    "response": {
                        "output": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "output_text",
                                        "text": "done"
                                    }
                                ]
                            }
                        ]
                    }
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(ah_rest_api_contract::types::SessionEvent::Status(status_ev))
                    if status_ev.status == ah_rest_api_contract::types::SessionStatus::Paused
            ),
            "wrapped output_text prompt responses should emit paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_wrapped_tool_use_without_stop_reason_is_not_forwarded() {
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-6",
                "result": {
                    "response": {
                        "output": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "tool_use",
                                        "name": "shell",
                                        "id": "tool-345",
                                        "input": {
                                            "command": "ls"
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "wrapped tool_use prompt responses without stopReason should not emit terminal status events"
        );
    }
}
