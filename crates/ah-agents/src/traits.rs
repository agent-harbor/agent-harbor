// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/// Core traits and types for agent abstraction layer
use ah_domain_types::{
    AcpLaunchCommand, AgentOutputConfig, OutputFormat, redact_cli_args_for_diagnostics,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Child;
use tracing::{debug, info};

use crate::mcp_config::McpServerConfig;

/// A skill file to install for the agent.
#[derive(Debug, Clone)]
pub struct SkillConfig {
    /// Skill name (used as directory name, e.g., "desktop-automation")
    pub name: String,
    /// Skill file content (the SKILL.md content)
    pub content: String,
}

/// Agent launch configuration
#[derive(Debug, Clone)]
pub struct AgentLaunchConfig {
    /// Initial prompt for the agent (optional)
    pub prompt: Option<String>,

    /// Custom HOME directory for the agent (for environment isolation)
    pub home_dir: PathBuf,

    /// Whether to run in interactive mode
    pub interactive: bool,

    /// Optional custom API server URL for LLM requests
    pub api_server: Option<String>,

    /// Optional API key for authentication with the LLM service
    pub api_key: Option<String>,

    /// True when [`Self::api_key`] is only a start-it-up PLACEHOLDER rather
    /// than a credential anybody configured.
    ///
    /// Several agent CLIs refuse to launch without *some* key and fall back to
    /// an interactive login no daemon can complete, so Agent Harbor hands them
    /// one when it is routing them through its own LLM proxy. That value is not
    /// a credential and must not behave like one: it never displaces a
    /// credential the operator exported for themselves. See
    /// [`crate::llm_credentials`] for the precedence and why conflating the two
    /// made bring-your-own-key-through-the-proxy impossible.
    pub api_key_is_placeholder: bool,

    /// List of MCP (Model Context Protocol) servers to configure
    pub mcp_servers: Vec<McpServerConfig>,

    /// Additional environment variables to set
    pub env_vars: Vec<(String, String)>,

    /// Working directory for the agent
    pub working_dir: PathBuf,

    /// Whether to automatically copy credentials from system HOME to custom home_dir
    /// Only applies when home_dir differs from system HOME
    pub copy_credentials: bool,

    /// Whether to bypass security restrictions (dangerous)
    /// For Codex: enables --dangerously-bypass-approvals-and-sandbox
    /// For Claude: enables --dangerously-skip-permissions
    /// For Copilot: enables --allow-all-tools
    /// For Amp: enables --dangerously-allow-all
    ///
    /// Ignored when [`Self::allowed_tools`] is set: a launch with an allow-list
    /// never bypasses permissions, whatever this says.
    pub unrestricted: bool,

    /// The per-task tool allow-list (`CreateTaskRequest::allowedTools`,
    /// `ah agent start --allowed-tools`).
    ///
    /// `None`: the launch is as it always was ([`Self::unrestricted`] decides).
    /// `Some(list)`: the agent CLI runs with exactly these tools (entries in the
    /// CLI's own vocabulary), its permission prompts are not bypassed, and a
    /// call outside the list is refused without asking. Only an agent whose
    /// `AgentSoftware::supports_tool_allow_list` is true maps it; `ah agent
    /// start` refuses to launch any other agent with one, and the REST server
    /// refuses the task, so a list is never silently ignored.
    pub allowed_tools: Option<Vec<String>>,

    /// Whether to enable web search capabilities
    /// For Codex: enables --search flag
    /// No effect for Claude yet
    pub web_search: bool,

    /// Command to execute after each tool use or agent edit (if supported by
    /// the agent): a filesystem snapshot. Set only when continuous snapshots
    /// are opted into (`specs/FS-Snapshots/FS-Snapshots-Overview.md`
    /// § "Continuous snapshots are opt-in").
    pub snapshot_cmd: Option<String>,

    /// Base command for turn-boundary notifications (`<cmd> --activity
    /// awaiting-input` / `--activity resumed`), which only notify the session
    /// recorder and never snapshot. Installed whether or not continuous
    /// snapshots are on.
    pub activity_cmd: Option<String>,

    /// The status-line command for agents whose status line reports their
    /// prompt cache (Claude Code 2.1.251 and later): `ah agent status-line`,
    /// which forwards the report to the session recorder and prints the
    /// user's own status line (`specs/Inbox-Prioritization.md` § "Sources,
    /// in order of precedence").
    pub status_line_cmd: Option<String>,

    /// Model to use for the agent (optional, agent-specific defaults apply)
    pub model: Option<String>,

    /// Optional path to an external ACP agent binary (stdio transport)
    pub acp_binary: Option<PathBuf>,

    /// Optional stdio launch command (binary + args) when bridging to external ACP servers
    pub acp_stdio_command: Option<AcpLaunchCommand>,

    /// Output configuration combining TUI style, format, and flavor
    pub output_config: AgentOutputConfig,

    /// Optional path to task manager socket for direct event forwarding
    /// When specified, ACP agents will forward SessionEvents to this socket
    pub task_manager_socket: Option<PathBuf>,

    /// Skill files to install for the agent
    pub skill_files: Vec<SkillConfig>,

    /// A **system prompt** to deliver through the agent's own dedicated
    /// channel, rather than by prepending to the first user turn.
    ///
    /// `specs/Configuration.md` § "System Prompt Modes & Delivery Channels"
    /// names the two channels and their flags; this is the resolved text plus
    /// which of them carries it. `None` is the universal `assembly` case, where
    /// the caller has already folded the instructions into [`Self::prompt`].
    ///
    /// An adapter that cannot carry one **ignores this field**, and
    /// `AgentSoftware::supports_append_system_prompt` /
    /// `supports_replace_system_prompt` are how a caller finds that out
    /// *before* launching — so a role prompt is never handed to an adapter that
    /// would silently drop it.
    pub system_prompt: Option<AgentSystemPrompt>,

    /// Observe this session's context compactions, and carry their
    /// instructions where the agent takes them at launch (Enabled Practices
    /// EP16, [`crate::agent_compaction`]).
    ///
    /// Claude Code and Gemini CLI install their compaction hooks; Codex also
    /// receives `compact_prompt`. Every other adapter **ignores this field**:
    /// [`crate::agent_compaction::compaction_capability`] is how a caller finds
    /// out before launching whether an agent can be observed and its
    /// instructions carried.
    pub compaction: Option<crate::agent_compaction::CompactionLaunch>,

    /// Install the agent notification channel's hook, which drains the
    /// session's notification queue into the agent's context at each tool
    /// call or model step (`specs/Agent-Notification-Channel.md` § "Tiers",
    /// `native-hook`; [`crate::notification_capability::hook`]).
    ///
    /// Codex and Gemini CLI install it **only when** the reported agent
    /// version is inside the range their hook contract was verified for
    /// ([`crate::notification_capability::notification_capability`]); any
    /// other version degrades — nothing is installed, and the session falls
    /// back to the next tier — rather than assuming the contract holds. Every
    /// other adapter **ignores this field**.
    pub notification_hook: Option<crate::notification_capability::NotificationHookLaunch>,

    /// Install the TUI-injection turn-boundary hooks (Agent Notification
    /// Channel M6; [`crate::notification_capability::tui`]): `ah agent start`
    /// sets this for a session it arms TUI injection for, in the format of
    /// the agent's verified row. The adapter of that agent installs them into
    /// its managed home — never into the operator's real HOME — and sets the
    /// variables they need on the agent command. Every other adapter
    /// **ignores this field**.
    pub turn_hooks: Option<crate::notification_capability::TurnHookLaunch>,

    /// Launch the agent so the LLM API proxy's first-response `ah agent
    /// monitor` bootstrap works in its harness
    /// (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
    /// bootstrap"; [`crate::notification_capability::stream`]).
    ///
    /// Claude Code starts its conversation under the pinned id
    /// (`--session-id`), which is how the proxy recognises the session's own
    /// top-level conversation, and is allowed to run the bootstrapped command,
    /// alone or with further arguments (the proxy's re-arm appends
    /// `--since <id>`), under its Bash permission rules, which is what the
    /// harness checks a `Monitor` command against — nothing broader. Every other
    /// adapter **ignores this field**; only Claude Code has a verified
    /// background stream-watching tool.
    pub monitor_bootstrap: Option<crate::notification_capability::MonitorBootstrapLaunch>,

    /// Arguments the operator passed to the agent CLI after `--`
    /// (`ah <agent> … -- AGENT_ARGS…`), verbatim and in order.
    ///
    /// Every adapter appends them with [`crate::passthrough_args::append`] at
    /// the point in its argv where they still parse as the agent's own options
    /// — before a trailing prompt and before any stdin-prompt wrapping — so
    /// each element reaches the agent as exactly one argv element. See
    /// [`crate::passthrough_args`] and `specs/CLI/direct-launchers.md`.
    pub passthrough_args: Vec<String>,

    /// Arguments Shared Agent Configuration's delivery rule 1 adds to the
    /// launch (`specs/Shared-Agent-Configuration/README.md` § "Delivery"):
    /// the session-owned directory the agent reads translated artifacts from,
    /// such as Claude Code's `--add-dir <session dir>`
    /// ([`crate::agent_config::AgentConfigPlan::launch_args`]). An adapter
    /// whose agent has a rule-1 location appends them where they parse as its
    /// own options; every other adapter has none to receive.
    pub agent_config_args: Vec<String>,

    /// Shared Agent Configuration's permission rules and approval mode in
    /// the agent's own terms (SAC-M6,
    /// `specs/Shared-Agent-Configuration/Permissions.md`): members the
    /// adapter merges into the settings it already passes for the process
    /// (Claude Code's `--settings`, OpenCode's `OPENCODE_CONFIG_CONTENT`),
    /// and whether a configured approval mode replaces the adapter's
    /// unattended flag ([`crate::agent_config::permissions`]). `None`, the
    /// case of every launch with no `agent-config.permissions`, leaves the
    /// launch exactly as it was; launch arguments travel in
    /// [`Self::agent_config_args`].
    pub agent_config_permissions: Option<crate::agent_config::permissions::NativePermissions>,

    /// Shared Agent Configuration hook entries the adapter merges into the
    /// hook configuration it passes for Agent Harbor's own hooks, after them
    /// (`specs/Shared-Agent-Configuration/Hooks.md` § Native registration;
    /// [`crate::agent_config::hooks::registration`]). Set only for an agent
    /// whose facet records a launch form (Claude Code's `--settings`, Codex
    /// CLI's `-c hooks={…}`, Muse Code's `-c hooks.<Event>=…`).
    pub agent_config_hooks:
        Option<crate::agent_config::hooks::registration::LaunchHookRegistration>,

    /// The seeded session a resumed launch continues
    /// (`ah <agent> --resume-session-file`): the native session file the
    /// session forker wrote into the fork's workspace. The adapter carries it
    /// into the home and working directory this launch runs the agent with
    /// before the agent starts, where the resume arguments in
    /// [`Self::passthrough_args`] find it ([`crate::resumed_session`]).
    /// Adapters of agents that cannot resume ignore it.
    pub resumed_session_file: Option<PathBuf>,

    /// The agent must authenticate with the login of the login store this
    /// launch names, never with a credential a settings-level helper
    /// produces. Set for a remote-mode launch on a login the remote LLM
    /// proxy holds (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What
    /// the device's agent sees, decision Q44): Claude Code's `apiKeyHelper`
    /// outranks its stored claude.ai login, so the adapter passes an empty
    /// `apiKeyHelper` for this process only (`--settings`), which unsets a
    /// helper of the user, project or local settings. Adapters of agents
    /// without such helpers ignore it.
    pub credential_helpers_disabled: bool,
}

/// A system prompt and the channel it travels on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSystemPrompt {
    /// The instruction text.
    pub text: String,
    /// `true` to append to the agent's built-in system prompt (`lite`),
    /// `false` to replace it (`full`).
    pub append: bool,
}

fn should_pipe_exec_stdio(agent_name: &str, config: &AgentLaunchConfig) -> bool {
    agent_name == "cursor-cli"
        && (config.output_config.non_interactive
            || !config.interactive
            || matches!(config.output_config.output_format, OutputFormat::BasicText))
}

/// Agent version information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentVersion {
    /// Version string (e.g., "2025.09.18-39624ef")
    pub version: String,

    /// Optional commit hash
    pub commit: Option<String>,

    /// Optional release date
    pub release_date: Option<String>,
}

/// Normalized API events from agent output
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Agent is thinking/reasoning
    Thinking { content: String },

    /// Agent is using a tool
    ToolUse {
        tool_name: String,
        arguments: serde_json::Value,
    },

    /// Agent produced a log message
    Log { level: String, message: String },

    /// Agent produced output text
    Output { content: String },

    /// Agent encountered an error
    Error { message: String },

    /// Agent completed successfully
    Complete { summary: Option<String> },
}

/// Authentication mode and credential information for proxy authentication.
///
/// Both are defined in `ah_credentials::provider_headers`, next to the shared
/// credential → provider-header mapping that the local launch and the remote
/// LLM proxy both use, and re-exported here under their historical names.
pub use ah_credentials::provider_headers::{AuthMode, CredentialInfo};

/// Result type for agent operations
pub type AgentResult<T> = Result<T, AgentError>;

/// Errors that can occur during agent operations
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Failed to spawn agent process: {0}")]
    ProcessSpawnFailed(#[from] std::io::Error),

    #[error("Agent not found in PATH: {0}")]
    AgentNotFound(String),

    #[error("Version detection failed: {0}")]
    VersionDetectionFailed(String),

    #[error("Unsupported agent version: {version} (expected {expected})")]
    UnsupportedVersion { version: String, expected: String },

    #[error("Credential copy failed: {0}")]
    CredentialCopyFailed(String),

    #[error("Session export failed: {0}")]
    SessionExportFailed(String),

    #[error("Session import failed: {0}")]
    SessionImportFailed(String),

    #[error("Output parsing failed: {0}")]
    OutputParsingFailed(String),

    #[error("Configuration error: {0}")]
    ConfigurationError(String),

    #[error("Config creation failed: {0}")]
    ConfigCreationFailed(String),

    #[error("Other error: {0}")]
    Other(#[from] anyhow::Error),
}

/// An agent operation the foreign-database helper could not run, or whose
/// error arrived from the helper as a message (`ah_foreign_helper`).
impl From<ah_foreign_helper::HelperError> for AgentError {
    fn from(error: ah_foreign_helper::HelperError) -> Self {
        AgentError::Other(anyhow::anyhow!("{error}"))
    }
}

/// Core trait for agent execution and management
#[async_trait]
pub trait AgentExecutor: Send + Sync {
    /// Get the name of this agent (e.g., "claude", "codex")
    fn name(&self) -> &'static str;

    /// Detect the installed version of this agent
    async fn detect_version(&self) -> AgentResult<AgentVersion>;

    /// Refuse when the program this executor would start is not this agent,
    /// by the program's own answer. A launch calls it before anything of the
    /// launch reaches the program. Only an agent whose executable name other
    /// packages also install checks anything: Cursor CLI
    /// ([`crate::cursor_identity::ensure_program_is_cursor_cli`]).
    async fn check_program_identity(&self) -> AgentResult<()> {
        Ok(())
    }

    /// Prepare an agent launch by setting up the environment and returning a configured Command
    ///
    /// This method sets up the temporary HOME directory, copies credentials if needed,
    /// and configures all environment variables and command arguments, but does not spawn the process.
    /// The returned Command can then be used with `ah agent record` for session recording.
    ///
    /// Returns a configured Command ready to be spawned
    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command>;

    /// Launch the agent with the given configuration
    ///
    /// Returns a process handle that can be monitored for output
    async fn launch(&self, config: AgentLaunchConfig) -> AgentResult<Child> {
        let mut cmd = self.prepare_launch(config).await?;
        let child = cmd.spawn().map_err(AgentError::ProcessSpawnFailed)?;
        Ok(child)
    }

    /// Execute the agent by replacing the current process with the agent
    ///
    /// This replaces the current process image with the agent process using execve.
    /// Unlike launch(), this does not return and the current process is replaced.
    ///
    /// ## Log File Preservation
    ///
    /// Because agents may run with a different HOME directory than the parent process,
    /// we preserve the current log file path via the `AH_LOG_FILE` environment variable.
    /// This ensures the exec'd process continues logging to the same file.
    async fn exec(&self, config: AgentLaunchConfig) -> AgentResult<()> {
        // Department SaaS Connectors M7f: no capture wrapper runs around an
        // exec'd agent, so it must not carry connector shield patterns.
        crate::request_capture::refuse_unwrapped_exec_with_department_shield_patterns(
            crate::request_capture::process_env,
        )
        .map_err(AgentError::ConfigurationError)?;
        let pipe_stdio = should_pipe_exec_stdio(self.name(), &config);
        let mut cmd = self.prepare_launch(config).await?;
        // Log the command being executed
        let program = cmd.as_std().get_program().to_string_lossy();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
        let command_line = format!(
            "{} {}",
            program,
            redact_cli_args_for_diagnostics(&args).join(" ")
        );
        info!("Executing agent command: {}", command_line);
        log_raw_connect_exec_env_if_requested(cmd.as_std(), self.name());

        // Preserve the current log file path for the child process.
        // This is critical because prepare_launch() may set a different HOME directory,
        // which would cause the child to log to a different file if we don't override.
        //
        // We use get_current_log_file_path() which returns the actual log file path that was
        // used during logging initialization (e.g., from --log CLI argument), rather than
        // computing a default path based on the current HOME.
        if let Some(log_path) = ah_logging::get_current_log_file_path() {
            cmd.as_std_mut().env(ah_logging::AH_LOG_FILE_ENV, &log_path);
            debug!(
                log_path = %log_path.display(),
                "Setting {} for child process",
                ah_logging::AH_LOG_FILE_ENV
            );
        }

        if pipe_stdio {
            let mut child = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(AgentError::ProcessSpawnFailed)?;

            if let Some(mut stdout) = child.stdout.take() {
                let mut parent_stdout = tokio::io::stdout();
                tokio::io::copy(&mut stdout, &mut parent_stdout)
                    .await
                    .map_err(AgentError::ProcessSpawnFailed)?;
            }

            let status = child.wait().await.map_err(AgentError::ProcessSpawnFailed)?;
            std::process::exit(status.code().unwrap_or(1));
        }

        #[cfg(unix)]
        {
            // Convert tokio command to std command and replace the current process image.
            use std::os::unix::process::CommandExt;
            crate::launcher_lifecycle::die_with_launcher_across_exec(cmd.as_std_mut());
            let err = cmd
                .as_std_mut()
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .exec();
            // This should never return on success, but if it does, it's an error.
            Err(AgentError::ProcessSpawnFailed(err))
        }

        #[cfg(windows)]
        {
            // Windows has no execve-equivalent for replacing the current process.
            // Spawn the child attached to current stdio and mirror its exit code.
            //
            // Do NOT override stdin here: on Windows we cannot use the Unix
            // `sh -c '"$@" < prompt_file'` wrapper (MSYS bash mangles argv with
            // embedded quotes; see `codex::wrap_command_with_prompt_stdin`), so
            // for non-interactive launches with a prompt file, prepare_launch
            // already set stdin to `Stdio::from(File)` pointing at the prompt
            // file. Overriding it to `inherit()` would clobber that redirection
            // and leave the child hung waiting on ah's (empty) stdin.
            let status = cmd
                .as_std_mut()
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()
                .map_err(AgentError::ProcessSpawnFailed)?;
            std::process::exit(status.code().unwrap_or(1));
        }
    }

    /// Copy credentials from source HOME to destination HOME
    ///
    /// This allows setting up a custom HOME directory with authentication
    /// credentials copied from the user's actual home directory.
    ///
    /// Default implementation gets credential paths and uses utility functions
    /// to perform the copying.
    async fn copy_credentials(&self, src_home: &Path, dst_home: &Path) -> AgentResult<()> {
        let paths = self.credential_paths();
        if !paths.is_empty() {
            crate::credentials::copy_files(&paths, src_home, dst_home).await
        } else {
            Ok(())
        }
    }

    /// Get API key from user credentials for external API access
    ///
    /// This method retrieves API keys that can be used for proxy routing
    /// or direct API calls. For agents that use OAuth, this may involve
    /// token exchange to obtain API keys from OAuth credentials.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>>;

    /// Get credential information including token and authentication mode.
    ///
    /// This method returns detailed credential information that can be used
    /// to configure the LLM API proxy with the appropriate authentication mode.
    ///
    /// The default implementation calls `get_user_api_key()` and returns
    /// `CredentialInfo::api_key()`. Agent implementations that support OAuth
    /// should override this method to detect OAuth tokens and return
    /// `CredentialInfo::oauth_subscription()` when appropriate.
    ///
    /// # OAuth Token Detection
    ///
    /// - **Claude**: OAuth tokens have prefix `sk-ant-oat01-`
    /// - **Codex**: Check `auth_mode` field in `~/.codex/auth.json`
    async fn get_credential_info(&self) -> AgentResult<Option<CredentialInfo>> {
        // Default implementation: use API key mode
        match self.get_user_api_key().await? {
            Some(token) => Ok(Some(CredentialInfo::api_key(token))),
            None => Ok(None),
        }
    }

    /// Export agent session from HOME directory to compressed archive
    ///
    /// Creates a tar.gz archive containing all agent state, config, and session files
    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf>;

    /// Import agent session from compressed archive to HOME directory
    ///
    /// Extracts archive contents to populate the agent's HOME directory
    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()>;

    /// Parse raw agent output into normalized API events
    ///
    /// This is a streaming parser that processes chunks of output as they arrive
    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>>;

    /// Whether this agent supports skill files (SKILL.md).
    /// Agents that return true will have skill files written to their
    /// agent-specific skills directory during prepare_launch().
    /// Agents that return false will rely on MCP tool descriptions only.
    fn supports_skills(&self) -> bool {
        false // Default: no skill support
    }

    /// Get the expected configuration directory path for this agent
    ///
    /// For example: ~/.cursor, ~/.config/crush, ~/.copilot
    fn config_dir(&self, home: &Path) -> PathBuf;

    /// Get platform-specific credential file paths for this agent
    ///
    /// Returns the relative paths to credential files that should be copied
    /// when setting up a custom agent home directory.
    fn credential_paths(&self) -> Vec<PathBuf>;

    /// Get the expected state/data directory path for this agent
    ///
    /// Some agents separate config and state; this returns the state directory
    fn state_dir(&self, home: &Path) -> PathBuf {
        // Default: same as config directory
        self.config_dir(home)
    }
}

fn log_raw_connect_exec_env_if_requested(cmd: &std::process::Command, agent_name: &str) {
    let enabled = std::env::var("AH_CMDTRACE_CONNECT_REDIRECT_DEBUG")
        .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
        .unwrap_or(false);
    if !enabled {
        return;
    }
    let Ok(out_dir) = std::env::var("AH_RAW_TLS_MITM_OUT_DIR") else {
        return;
    };
    if out_dir.trim().is_empty() {
        return;
    }
    let path = PathBuf::from(out_dir).join("agent-exec-env.log");
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let envs: std::collections::HashMap<String, Option<String>> = cmd
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let preload_var = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    let _ = writeln!(
        file,
        "{{\"event\":\"agent-exec-env\",\"pid\":{},\"agent\":\"{}\",\"program\":\"{}\",\"preload_var\":\"{}\",\"preload_present\":{},\"preload_value\":{},\"skip_count\":{},\"redirects_present\":{}}}",
        std::process::id(),
        agent_name.replace('"', "\\\""),
        cmd.get_program().to_string_lossy().replace('"', "\\\""),
        preload_var,
        envs.get(preload_var).and_then(|value| value.as_ref()).is_some(),
        json_string(envs.get(preload_var).and_then(|value| value.as_ref())),
        json_string(
            envs.get("AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT").and_then(|value| value.as_ref())
        ),
        envs.get("AH_CMDTRACE_CONNECT_REDIRECTS")
            .and_then(|value| value.as_ref())
            .is_some()
    );
}

fn json_string(value: Option<&String>) -> String {
    value
        .map(|value| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
        .unwrap_or_else(|| "null".to_string())
}

/// Builder for launch configuration
impl AgentLaunchConfig {
    pub fn new(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            prompt: None,
            home_dir: home_dir.into(),
            interactive: false,
            api_server: None,
            api_key: None,
            api_key_is_placeholder: false,
            mcp_servers: Vec::new(),
            env_vars: Vec::new(),
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            copy_credentials: true, // Default to true for convenience
            unrestricted: true,
            allowed_tools: None,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            model: None,
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig::default(),
            task_manager_socket: None,
            skill_files: Vec::new(),
            system_prompt: None,
            compaction: None,
            notification_hook: None,
            turn_hooks: None,
            monitor_bootstrap: None,
            passthrough_args: Vec::new(),
            agent_config_args: Vec::new(),
            agent_config_permissions: None,
            agent_config_hooks: None,
            resumed_session_file: None,
            credential_helpers_disabled: false,
        }
    }

    /// Carry the seeded session at `path` into this launch's agent home
    /// before the agent starts (see [`Self::resumed_session_file`]).
    pub fn resumed_session_file(mut self, path: Option<PathBuf>) -> Self {
        self.resumed_session_file = path;
        self
    }

    /// Disable settings-level credential helpers for this launch (see
    /// [`Self::credential_helpers_disabled`]).
    pub fn credential_helpers_disabled(mut self, disabled: bool) -> Self {
        self.credential_helpers_disabled = disabled;
        self
    }

    /// Forward `args` — the operator's arguments after `--` — to the agent CLI
    /// verbatim (see [`Self::passthrough_args`]).
    pub fn passthrough_args(mut self, args: Vec<String>) -> Self {
        self.passthrough_args = args;
        self
    }

    /// Whether the operator's passthrough arguments already choose `agent`'s
    /// model, so Agent Harbor must not add a `--model` of its own
    /// ([`crate::passthrough_args::selects_model`]).
    pub fn passthrough_selects_model(&self, agent: ah_domain_types::AgentSoftware) -> bool {
        crate::passthrough_args::selects_model(agent, &self.passthrough_args)
    }

    /// Observe this session's compactions (and carry launch-time compaction
    /// instructions) as `launch` says.
    pub fn compaction(mut self, launch: crate::agent_compaction::CompactionLaunch) -> Self {
        self.compaction = Some(launch);
        self
    }

    /// Install the notification hook as `launch` says (see
    /// [`Self::notification_hook`]).
    pub fn notification_hook(
        mut self,
        launch: crate::notification_capability::NotificationHookLaunch,
    ) -> Self {
        self.notification_hook = Some(launch);
        self
    }

    /// Install the turn-boundary hooks as `launch` says (see
    /// [`Self::turn_hooks`]).
    pub fn turn_hooks(mut self, launch: crate::notification_capability::TurnHookLaunch) -> Self {
        self.turn_hooks = Some(launch);
        self
    }

    /// Install `self.turn_hooks` when they are in `format` and the launch has
    /// an isolated home, and set the variables they need on `cmd`. A launch on
    /// the operator's real HOME gets none (logged); `ah agent start` declines
    /// TUI injection for it.
    ///
    /// # Errors
    ///
    /// Returns an error when the hook configuration cannot be written.
    pub async fn apply_turn_hooks(
        &self,
        format: crate::notification_capability::TurnHookFormat,
        cmd: &mut tokio::process::Command,
    ) -> AgentResult<()> {
        let Some(launch) = self.turn_hooks.as_ref().filter(|launch| launch.format() == format)
        else {
            return Ok(());
        };
        if !self.uses_isolated_home() {
            tracing::warn!(
                component = "ah-agents",
                operation = "tui_inject",
                ?format,
                "not installing the turn-boundary hooks: this launch uses the operator's real \
                 HOME"
            );
            return Ok(());
        }
        for (key, value) in
            crate::notification_capability::install_turn_hooks(launch, &self.home_dir).await?
        {
            cmd.env(key, value);
        }
        Ok(())
    }

    /// Launch the agent for the proxy's monitor bootstrap as `launch` says
    /// (see [`Self::monitor_bootstrap`]).
    pub fn monitor_bootstrap(
        mut self,
        launch: crate::notification_capability::MonitorBootstrapLaunch,
    ) -> Self {
        self.monitor_bootstrap = Some(launch);
        self
    }

    /// Deliver `text` as the agent's system prompt, appended or replacing.
    pub fn system_prompt(mut self, text: impl Into<String>, append: bool) -> Self {
        self.system_prompt = Some(AgentSystemPrompt {
            text: text.into(),
            append,
        });
        self
    }

    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// Set the output configuration (TUI style, output format, output flavor)
    pub fn output_config(mut self, config: AgentOutputConfig) -> Self {
        self.output_config = config;
        self
    }

    pub fn api_server(mut self, url: impl Into<String>) -> Self {
        self.api_server = Some(url.into());
        self
    }

    /// Set a custom LLM API endpoint (alias for api_server)
    pub fn llm_api(mut self, url: impl Into<String>) -> Self {
        self.api_server = Some(url.into());
        self
    }

    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self.api_key_is_placeholder = false;
        self
    }

    /// Set the API key for the custom LLM API (alias for api_key)
    pub fn llm_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self.api_key_is_placeholder = false;
        self
    }

    /// Set a start-it-up PLACEHOLDER rather than a credential.
    ///
    /// Use this — never [`Self::api_key`] — for a value invented so the CLI
    /// will launch. It is handed to the agent only when the operator has not
    /// exported a credential of their own; theirs is otherwise passed through
    /// to the proxy untouched. See [`crate::llm_credentials`].
    pub fn placeholder_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self.api_key_is_placeholder = true;
        self
    }

    /// What this launch has to offer the agent as its provider credential.
    ///
    /// Placeholder is trusted provenance, not a value classification. Only a
    /// builder path that owns the synthetic value may set
    /// [`Self::api_key_is_placeholder`]; an arbitrary caller supplying a string
    /// that happens to match a known placeholder still supplied a configured
    /// value. This prevents a task caller from relabeling its endpoint's key and
    /// causing the executor's ambient credential to be forwarded there.
    pub fn credential(&self) -> crate::llm_credentials::AgentCredential {
        use crate::llm_credentials::AgentCredential;
        match &self.api_key {
            None => AgentCredential::Inherit,
            Some(key) if self.api_key_is_placeholder => AgentCredential::Placeholder(key.clone()),
            Some(key) => AgentCredential::Configured(key.clone()),
        }
    }

    /// True when [`Self::home_dir`] is an isolated session home Agent Harbor
    /// owns, false when it is the caller's own home.
    ///
    /// Launchers seed onboarding state, hook settings and credential
    /// projections into the launch home only when this is true, and only then
    /// point the child's `HOME` at it. A host-home launch (`--home-isolation
    /// host`) passes the REAL user home, which differs from `$HOME` whenever
    /// the caller's `$HOME` was redirected (a test, a sandbox wrapper); the
    /// launchers used to compare with `$HOME` alone and so wrote their seed
    /// files into the user's real `~/.claude.json` and
    /// `~/.claude/settings.json`. See [`ah_core::is_callers_own_home`] for the
    /// homes that count as the caller's.
    pub fn uses_isolated_home(&self) -> bool {
        !ah_core::is_callers_own_home(&self.home_dir)
    }

    /// True when the operator has already supplied `agent_name`'s credential in
    /// any form its CLI accepts — this launch's own `env_vars` first, then the
    /// process environment.
    ///
    /// The launcher's fence against projecting the developer's REAL agent home
    /// into an isolated session home: an explicit auth input makes the launch
    /// self-contained, so copying `~/.codex` / `~/.gemini` / … into it adds a
    /// second credential nobody asked for. See
    /// [`crate::llm_credentials::operator_supplied_credential`].
    pub fn has_operator_auth_env(&self, agent_name: &str) -> bool {
        crate::llm_credentials::operator_supplied_credential(agent_name, &|name| {
            self.exported_credential(name)
        })
    }

    /// What the operator put in `name` — this launch's `env_vars` (which are
    /// applied to the child after the credential) first, then the process
    /// environment. Blank counts as unset.
    fn exported_credential(&self, name: &str) -> Option<String> {
        self.env_vars
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| crate::llm_credentials::exported_in_process_env(name))
    }

    /// The value to export for `var` when launching `agent_name`, or `None` to
    /// leave whatever the operator exported alone.
    ///
    /// Consults this launch's own `env_vars` before the process environment:
    /// those are applied to the child after the credential is set, so a
    /// credential named there is already the operator's answer for that role.
    pub fn credential_for_var(&self, agent_name: &str, var: &str) -> Option<String> {
        let credential = self.credential();
        crate::llm_credentials::credential_for_var(agent_name, var, &credential, &|name| {
            self.exported_credential(name)
        })
    }

    /// The explicit-role form of [`Self::credential_for_var`].
    ///
    /// REST launches support a few agents that are deliberately absent from
    /// the narrower `ah ask` dispatch table. Their launchers use this method so
    /// a synthetic custom-endpoint placeholder cannot overwrite a credential
    /// the first-stage executor already resolved into the environment.
    pub fn credential_for_var_in_roles(
        &self,
        roles: &[crate::llm_credentials::CredentialRole],
        var: &str,
    ) -> Option<String> {
        let credential = self.credential();
        crate::llm_credentials::credential_for_var_in_roles(roles, var, &credential, &|name| {
            self.exported_credential(name)
        })
    }

    /// Apply this launch's credential for one role to the final child command.
    ///
    /// Callers must invoke this after applying [`Self::env_vars`]. That ordering
    /// lets a deployment-configured credential suppress same-role aliases from
    /// both the parent process and per-launch overrides. Taking one role rather
    /// than an agent name prevents a configured value from suppressing an
    /// independent role owned by the same agent. Placeholder and inherit
    /// provenance retain the operator's chosen name and value unchanged.
    pub fn apply_credential_role_to_command(
        &self,
        role: crate::llm_credentials::CredentialRole,
        command: &mut tokio::process::Command,
    ) {
        let credential = self.credential();
        crate::llm_credentials::apply_credential_role_to_command(
            command.as_std_mut(),
            role,
            &credential,
            &|name| self.exported_credential(name),
        );
    }

    pub fn mcp_server(mut self, server: McpServerConfig) -> Self {
        self.mcp_servers.push(server);
        self
    }

    pub fn mcp_servers(mut self, servers: Vec<McpServerConfig>) -> Self {
        self.mcp_servers = servers;
        self
    }

    pub fn skill(mut self, skill: SkillConfig) -> Self {
        self.skill_files.push(skill);
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.push((key.into(), value.into()));
        self
    }

    pub fn unrestricted(mut self, unrestricted: bool) -> Self {
        self.unrestricted = unrestricted;
        self
    }

    /// Bound the launch to `tools` ([`Self::allowed_tools`]).
    pub fn allowed_tools(mut self, tools: Option<Vec<String>>) -> Self {
        self.allowed_tools = tools;
        self
    }

    pub fn web_search(mut self, web_search: bool) -> Self {
        self.web_search = web_search;
        self
    }

    pub fn snapshot_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.snapshot_cmd = Some(cmd.into());
        self
    }

    pub fn activity_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.activity_cmd = Some(cmd.into());
        self
    }

    pub fn status_line_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.status_line_cmd = Some(cmd.into());
        self
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn working_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = dir.into();
        self
    }

    pub fn copy_credentials(mut self, copy: bool) -> Self {
        self.copy_credentials = copy;
        self
    }

    pub fn acp_binary(mut self, path: impl Into<PathBuf>) -> Self {
        let binary = path.into();
        self.acp_stdio_command = Some(AcpLaunchCommand {
            binary: binary.clone(),
            args: Vec::new(),
        });
        self.acp_binary = Some(binary);
        self
    }

    /// Set an explicit ACP stdio launch command (binary + args)
    pub fn acp_stdio_command(mut self, command: AcpLaunchCommand) -> Self {
        self.acp_binary = Some(command.binary.clone());
        self.acp_stdio_command = Some(command);
        self
    }

    /// Convenience helper to set stdio binary plus arguments
    pub fn acp_stdio_command_with_args(
        mut self,
        binary: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let binary_path = binary.into();
        let args_vec = args.into_iter().map(|a| a.into()).collect();
        self.acp_stdio_command = Some(AcpLaunchCommand {
            binary: binary_path.clone(),
            args: args_vec,
        });
        self.acp_binary = Some(binary_path);
        self
    }

    /// Set the task manager socket path for direct event forwarding
    pub fn task_manager_socket(mut self, socket: impl Into<PathBuf>) -> Self {
        self.task_manager_socket = Some(socket.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn cursor_non_interactive_exec_pipes_stdio() {
        let mut config = AgentLaunchConfig::new("/tmp/agent-home");
        config.output_config.non_interactive = true;

        assert!(should_pipe_exec_stdio("cursor-cli", &config));
        assert!(!should_pipe_exec_stdio("codex", &config));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cursor_interactive_exec_keeps_stdin() {
        let config = AgentLaunchConfig::new("/tmp/agent-home").interactive(true);

        assert!(!should_pipe_exec_stdio("cursor-cli", &config));
    }

    /// A placeholder and a configured credential are different things, and the
    /// launch config says which it is holding.
    #[test]
    #[serial_test::parallel(env)]
    fn a_placeholder_is_not_a_configured_credential() {
        use crate::llm_credentials::AgentCredential;

        assert_eq!(
            AgentLaunchConfig::new("/tmp/h").api_key("sk-real").credential(),
            AgentCredential::Configured("sk-real".to_string())
        );
        assert_eq!(
            AgentLaunchConfig::new("/tmp/h")
                .placeholder_api_key("ah-proxy-managed")
                .credential(),
            AgentCredential::Placeholder("ah-proxy-managed".to_string())
        );
        assert_eq!(
            AgentLaunchConfig::new("/tmp/h").credential(),
            AgentCredential::Inherit
        );

        // Setting a real key after a placeholder clears the placeholder flag,
        // and vice versa — the two builders are alternatives, not layers.
        assert_eq!(
            AgentLaunchConfig::new("/tmp/h")
                .placeholder_api_key("ah-proxy-managed")
                .api_key("sk-real")
                .credential(),
            AgentCredential::Configured("sk-real".to_string())
        );
    }

    /// A credential named for THIS launch counts as the operator's answer, so a
    /// placeholder does not overwrite it.
    ///
    /// `env_vars` are applied to the child after the credential is set, so one
    /// named there would win anyway — but it must also SUPPRESS the placeholder,
    /// or the agent is handed a fake credential in one alias of a role and a
    /// real one in another and picks whichever it prefers.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launchs_own_env_vars_count_as_the_operators_credential() {
        let config = AgentLaunchConfig::new("/tmp/h")
            .placeholder_api_key("ah-proxy-managed")
            .env("GEMINI_API_KEY", "the-operators-own");

        assert_eq!(
            config.credential_for_var("gemini", "GEMINI_API_KEY").as_deref(),
            Some("the-operators-own")
        );
        assert_eq!(
            config.credential_for_var("gemini", "GOOGLE_API_KEY").as_deref(),
            Some("the-operators-own"),
            "the two are aliases of one credential; the placeholder must reach neither"
        );

        // A deployment-configured credential is a deliberate choice and wins
        // over anything the operator supplied.
        let configured = AgentLaunchConfig::new("/tmp/h")
            .api_key("sk-deployment")
            .env("AMP_API_KEY", "theirs");
        assert_eq!(
            configured.credential_for_var("amp", "AMP_API_KEY"),
            Some("sk-deployment".to_string())
        );
    }

    /// Placeholder provenance cannot be forged by choosing a known literal.
    ///
    /// Public task inputs and ordinary `--llm-api-key` values are configured
    /// credentials. Only an in-process builder that generated the stand-in may
    /// set the provenance bit and receive placeholder precedence.
    #[test]
    #[serial_test::parallel(env)]
    fn placeholder_provenance_requires_the_trusted_builder_path() {
        use crate::llm_credentials::AgentCredential;

        let bare = AgentLaunchConfig::new("/tmp/h").api_key("default-key");
        assert_eq!(
            bare.credential(),
            AgentCredential::Configured("default-key".to_string())
        );

        let trusted = AgentLaunchConfig::new("/tmp/h")
            .placeholder_api_key("default-key")
            .env("ANTHROPIC_API_KEY", "sk-ant-the-operators-own");
        assert_eq!(
            trusted.credential_for_var("claude", "ANTHROPIC_API_KEY").as_deref(),
            Some("sk-ant-the-operators-own")
        );
    }

    /// The copy fence sees this launch's own `env_vars` as well as the process
    /// environment, so a credential named for THIS launch counts.
    ///
    /// The negative direction is asserted against the pure predicate in
    /// `llm_credentials`, which takes the environment as a parameter: this one
    /// reads the real process environment, and a developer box that exports
    /// `OPENAI_API_KEY` would make "nothing is supplied" untrue for reasons
    /// that have nothing to do with the code under test.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_env_credential_counts_as_an_explicit_auth_input() {
        let config = AgentLaunchConfig::new("/tmp/h").env("CODEX_API_KEY", "theirs");
        assert!(config.has_operator_auth_env("codex"));
        // An agent with no credential role table has nothing to have supplied,
        // whatever the ambient environment holds.
        assert!(!config.has_operator_auth_env("bogus-agent"));
    }
}
