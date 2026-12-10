// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp Code agent implementation
//!
//! Amp is Sourcegraph's autonomous AI coding agent, the official successor to Cody.
//! It provides agentic capabilities for complex coding tasks.
//!
//! # Authentication
//!
//! Amp supports authentication via:
//! - `AMP_API_KEY` environment variable (for non-interactive environments like CI/CD)
//! - Credentials file at `~/.local/share/amp/secrets.json`
//!
//! # Output Formats
//!
//! - Interactive TUI: `amp` (default)
//! - Single-shot execution: `amp -x/--execute "<prompt>"`
//! - Streaming JSON: `amp --execute --stream-json`
//! - Multi-turn streaming: `amp --execute --stream-json --stream-json-input`
//!
//! # Session Management
//!
//! Amp uses "threads" as its session unit. Threads are:
//! - Stored server-side and synced via Amp Server
//! - Cached locally at `~/.local/share/amp/threads/T-*.json` (XDG_DATA_HOME)
//! - Resumable via `amp threads continue <thread-id>`
//!
//! # MCP Server Configuration
//!
//! Amp supports MCP servers via:
//! - `amp mcp add <name> -- <command>` (CLI)
//! - Global settings at `~/.config/amp/settings.json`
//! - Workspace settings at `.amp/settings.json`
//! - Runtime override via `--mcp-config '<json>'`
//!
//! # References
//!
//! - Website: <https://ampcode.com/>
//! - Documentation: <https://ampcode.com/manual>
//! - Security: <https://ampcode.com/security>

use crate::common::AgentStatus;
use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use ah_domain_types::OutputFormat;
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::fs;
use tokio::process::Child;
use tracing::{debug, info, warn};

/// Amp's data directory (`$XDG_DATA_HOME/amp`; the launcher points
/// `XDG_DATA_HOME` at the launch home's `.local/share`), relative to that
/// home: its `secrets.json` and its threads.
const AMP_DATA_DIR: &str = ".local/share/amp";
/// Amp's configuration directory (`$XDG_CONFIG_HOME/amp`; the launcher points
/// `XDG_CONFIG_HOME` at the launch home's `.config`), relative to that home:
/// its settings and its user skills.
const AMP_CONFIG_DIR: &str = ".config/amp";

/// A skill's `SKILL.md`, relative to the launch home:
/// `$XDG_CONFIG_HOME/amp/skills/<name>/SKILL.md`, where Amp reads user skills.
fn amp_skill_file(name: &str) -> PathBuf {
    Path::new(AMP_CONFIG_DIR).join("skills").join(name).join("SKILL.md")
}

/// The Amp access token a stored Amp account holds: `AMP_API_KEY`, a bare
/// `api_key` / `apiKey`, or an `apiKey@<server URL>` entry of Amp's own
/// `secrets.json`. Agent Harbor hands it to Amp as `AMP_API_KEY`, which Amp
/// documents as its access token and which "takes precedence over stored
/// credentials" (`amp --help`, 0.0.1792022479).
pub fn api_key_from_account(credentials: &serde_json::Value) -> Option<String> {
    let object = credentials.as_object()?;
    ["AMP_API_KEY", "api_key", "apiKey"]
        .iter()
        .filter_map(|key| object.get(*key))
        .chain(
            object
                .iter()
                .filter(|(key, _)| key.starts_with("apiKey@"))
                .map(|(_, value)| value),
        )
        .filter_map(serde_json::Value::as_str)
        .map(str::trim)
        .find(|key| !key.is_empty())
        .map(str::to_string)
}

/// Credential paths for Amp Code agent.
/// These paths are relative to the HOME directory.
///
/// According to Amp's security documentation:
/// - Linux and macOS: `~/.local/share/amp/secrets.json`
/// - Windows: `%USERPROFILE%\.local\share\amp\secrets.json`
pub fn credential_paths() -> Vec<PathBuf> {
    vec![PathBuf::from(".local/share/amp/secrets.json")]
}

/// Return the user's home directory.
///
/// On Unix `home_dir()` already respects the `HOME` env-var, but on
/// Windows it calls `SHGetKnownFolderPath` which cannot be overridden via
/// environment variables. We therefore check `HOME` first so that tests
/// (and other tools that set `HOME`) work uniformly across platforms.
fn home_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

/// Prepare the session's Amp data directory.
///
/// This function:
/// 1. Creates the `.local/share/amp` directory inside `session_home` if it doesn't exist
/// 2. Copies Amp credentials from the user's system home directory if `copy_credentials` is true
/// 3. Creates the config directory at `.config/amp` for settings
///
/// `session_home` is an Agent Harbor-managed home (`prepare_launch` calls
/// this only when [`AgentLaunchConfig::uses_isolated_home`]): it is shared by
/// the agent's sessions and writable by the agent, while the launcher runs
/// outside the agent's sandbox with the operator's rights. Both directories
/// are therefore created through [`crate::managed_home_files::create_dir`],
/// which refuses a symbolic link, or a file, at `~/.local`, `~/.local/share`,
/// `~/.local/share/amp`, `~/.config` or `~/.config/amp`. A link an earlier
/// session planted there carried the credential copy (the operator's
/// `secrets.json`) and the skill installation to wherever it pointed; the
/// refusal fails the launch before anything is copied.
///
/// # Arguments
/// * `session_home` - The session's HOME directory
/// * `copy_credentials` - Whether to copy credentials from the user's system home
///
/// # Returns
/// Ok(()) on success
pub async fn prepare_session_amp_home(
    session_home: &Path,
    copy_credentials: bool,
) -> AgentResult<()> {
    // Create the data directory for secrets and threads
    create_amp_dir(session_home, AMP_DATA_DIR, "data")?;

    // Create the config directory for settings
    create_amp_dir(session_home, AMP_CONFIG_DIR, "config")?;

    // Copy credentials from system home if requested
    if copy_credentials {
        if let Some(system_home) = home_dir() {
            if system_home != session_home {
                let paths = credential_paths();
                if let Err(e) =
                    crate::credentials::copy_files(&paths, &system_home, session_home).await
                {
                    debug!(
                        "Failed to copy Amp credentials (may not exist in system home): {}",
                        e
                    );
                }
            }
        }
    }

    Ok(())
}

/// Create Amp's directory `relative` in the managed home `session_home`, and
/// each missing directory on the way, through
/// [`crate::managed_home_files::create_dir`]: a symbolic link or a file
/// anywhere below the home is refused, naming it. `what` names the directory
/// in the error.
fn create_amp_dir(session_home: &Path, relative: &str, what: &str) -> AgentResult<()> {
    crate::managed_home_files::create_dir(session_home, Path::new(relative)).map_err(|e| {
        let path = session_home.join(relative);
        AgentError::CredentialCopyFailed(format!(
            "Failed to create Amp {what} directory {path:?}: {e}"
        ))
    })
}

/// Amp Code agent executor
///
/// Amp is Sourcegraph's autonomous AI coding agent with:
/// - Thread-based conversation management (server-synced)
/// - Streaming JSON interface for programmatic integrations
/// - MCP server support
/// - Hooks for tool execution customization
pub struct AmpAgent {
    binary_path: String,
}

impl AmpAgent {
    pub fn new() -> Self {
        // Honor the AH_AMP_BINARY override first (the multi-version test matrix
        // pins a specific installed build this way, exactly like
        // claude/codex/opencode/goose/grok/gemini/qwen/copilot). Only when
        // nothing is resolved do we fall back to a plain `amp` PATH lookup.
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Amp);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("amp")
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
                .unwrap_or(resolved.path),
            _ => resolved.path,
        };

        Self { binary_path }
    }

    /// Parse version from `amp --version` output
    ///
    /// Expected formats:
    /// - "amp v0.0.1770366910-g1852ef"
    /// - "0.0.1770366910-g1852ef"
    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        // Amp version format: X.Y.Z or X.Y.Z-gCOMMIT
        let version_regex = Regex::new(r"(\d+\.\d+\.\d+)(?:-g([a-fA-F0-9]+))?").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {}", e))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            let version = caps[1].to_string();
            let commit = caps.get(2).map(|m| m.as_str().to_string());
            Ok(AgentVersion {
                version,
                commit,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {}",
                output
            )))
        }
    }

    /// Read the Amp secrets file from a provided HOME directory.
    ///
    /// Secrets file location: `~/.local/share/amp/secrets.json`
    /// Format (example): `{"apiKey@http://localhost:8317": "your-client-secret-key"}`
    async fn read_secrets_from_home(home_dir: &Path) -> AgentResult<Option<String>> {
        let secrets_path = home_dir.join(".local/share/amp/secrets.json");
        match fs::read_to_string(&secrets_path).await {
            Ok(content) => Ok(Some(content)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AgentError::CredentialCopyFailed(format!(
                "Failed to read Amp secrets file {}: {}",
                secrets_path.display(),
                e
            ))),
        }
    }

    /// Get comprehensive status information for Amp CLI
    ///
    /// Returns AgentStatus with detailed information about:
    /// - CLI availability and version
    /// - Authentication status and method
    /// - API key information source
    /// - Any errors encountered
    pub async fn get_amp_status(&self) -> AgentStatus {
        // Check CLI availability by detecting version
        let (available, version, mut error) = match self.detect_version().await {
            Ok(version_info) => (true, Some(version_info.version), None),
            Err(AgentError::AgentNotFound(_)) => {
                (false, None, Some("Amp CLI not found in PATH".to_string()))
            }
            Err(e) => (false, None, Some(e.to_string())),
        };

        if !available {
            return AgentStatus::new()
                .with_error(error.unwrap_or_else(|| "Binary not available".to_string()));
        }

        // Check authentication status
        let (authenticated, auth_method, auth_source) = match self.get_user_api_key().await {
            Ok(Some(_api_key)) => {
                let method = self.detect_auth_method().await;
                let source = self.detect_auth_source().await;
                (true, Some(method), Some(source))
            }
            Ok(None) => (false, None, None),
            Err(e) => {
                error = Some(format!("Authentication check failed: {}", e));
                (false, None, None)
            }
        };

        let mut status = AgentStatus::new().with_available(available);

        if let Some(v) = version {
            status = status.with_version(v);
        }

        if authenticated {
            status = status.with_authenticated(authenticated);
        }

        if let Some(method) = auth_method {
            status = status.with_auth_method(method);
        }

        if let Some(source) = auth_source {
            status = status.with_auth_source(source);
        }

        if let Some(err) = error {
            status = status.with_error(err);
        }

        status
    }

    /// Detect which authentication method is being used for Amp
    async fn detect_auth_method(&self) -> String {
        // Check in order of precedence
        if std::env::var("AMP_API_KEY").is_ok() {
            return "AMP_API_KEY environment variable".to_string();
        }

        // Check for secrets file
        if let Some(home_dir) = home_dir() {
            let secrets_path = home_dir.join(".local/share/amp/secrets.json");
            if secrets_path.exists() {
                return "Amp secrets file".to_string();
            }
        }

        "Unknown".to_string()
    }

    /// Detect the source of authentication for Amp
    async fn detect_auth_source(&self) -> String {
        // Check in order of precedence
        if std::env::var("AMP_API_KEY").is_ok() {
            return "AMP_API_KEY".to_string();
        }

        // Check for secrets file
        if let Some(home_dir) = home_dir() {
            let secrets_path = home_dir.join(".local/share/amp/secrets.json");
            if secrets_path.exists() {
                return secrets_path.to_string_lossy().to_string();
            }
        }

        "Unknown".to_string()
    }

    /// Configure MCP servers for Amp via --mcp-config flag
    ///
    /// Amp uses a JSON format for MCP configuration:
    /// ```json
    /// {
    ///   "server-name": {
    ///     "command": "npx",
    ///     "args": ["-y", "@package/mcp-server"]
    ///   }
    /// }
    /// ```
    fn build_mcp_config_json(config: &AgentLaunchConfig) -> Option<String> {
        if config.mcp_servers.is_empty() {
            return None;
        }

        let mut mcp_config = serde_json::Map::new();

        for server in &config.mcp_servers {
            let mut server_config = serde_json::Map::new();

            match server.transport_type {
                ah_domain_types::McpTransportType::Stdio
                | ah_domain_types::McpTransportType::Local => {
                    // STDIO transport - use command/args
                    if let Some(cmd) = &server.command {
                        server_config.insert(
                            "command".to_string(),
                            serde_json::Value::String(cmd.clone()),
                        );
                    }
                    if let Some(args) = &server.args {
                        let args_array: Vec<serde_json::Value> =
                            args.iter().map(|a| serde_json::Value::String(a.clone())).collect();
                        server_config
                            .insert("args".to_string(), serde_json::Value::Array(args_array));
                    }
                    // Add environment variables
                    if let Some(env) = &server.env {
                        let mut env_obj = serde_json::Map::new();
                        for (key, value) in env {
                            env_obj.insert(key.clone(), serde_json::Value::String(value.clone()));
                        }
                        server_config.insert("env".to_string(), serde_json::Value::Object(env_obj));
                    }
                }
                ah_domain_types::McpTransportType::Http
                | ah_domain_types::McpTransportType::Sse => {
                    // HTTP/SSE transport - use url
                    if let Some(url) = &server.url {
                        server_config
                            .insert("url".to_string(), serde_json::Value::String(url.clone()));
                    }
                    // Add headers if present
                    if let Some(headers) = &server.headers {
                        let mut headers_obj = serde_json::Map::new();
                        for (key, value) in headers {
                            headers_obj
                                .insert(key.clone(), serde_json::Value::String(value.clone()));
                        }
                        server_config.insert(
                            "headers".to_string(),
                            serde_json::Value::Object(headers_obj),
                        );
                    }
                }
            }

            mcp_config.insert(
                server.name.clone(),
                serde_json::Value::Object(server_config),
            );
        }

        serde_json::to_string(&serde_json::Value::Object(mcp_config)).ok()
    }
}

impl Default for AmpAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for AmpAgent {
    fn name(&self) -> &'static str {
        "amp"
    }

    fn supports_skills(&self) -> bool {
        true
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        debug!("Detecting Amp CLI version");

        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = crate::binary_resolver::agent_command(&self.binary_path);
        command.arg("--version");
        let output =
            crate::installed_version::detect_version_output(command, &self.binary_path).await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // Try stdout first, then stderr
        let version_output = if !stdout.trim().is_empty() {
            stdout.to_string()
        } else {
            stderr.to_string()
        };

        Self::parse_version(&version_output)
    }

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command> {
        info!(
            "Preparing Amp CLI launch with prompt: {:?}",
            config
                .prompt
                .as_ref()
                .map(|p| p.chars().take(50).collect::<String>())
                .unwrap_or_else(|| "None".to_string())
        );

        // Whether the launch home is an AH-owned session home rather than the
        // caller's own (see `AgentLaunchConfig::uses_isolated_home`).
        let using_custom_home = config.uses_isolated_home();

        // Prepare Amp home directories and copy credentials if needed.
        //
        // M11: an explicit auth input — a key configured for this launch, or an
        // `AMP_API_KEY` the operator exported — makes the session
        // self-contained, so the developer's real Amp state is not projected
        // into the session home beside it. The same fence Claude has had.
        if using_custom_home {
            let should_copy_credentials = config.copy_credentials
                && config.api_key.is_none()
                && !config.has_operator_auth_env("amp");
            prepare_session_amp_home(&config.home_dir, should_copy_credentials).await?;
        }

        // Determine output format and add appropriate flags
        // Amp uses:
        // - No flags for interactive TUI
        // - `--execute` or `-x` for single-shot execution
        // - `--stream-json` for machine-readable JSONL (requires --execute)
        // - `--stream-json-input` for multi-turn programmatic input
        let needs_execute = config.output_config.output_format == OutputFormat::BasicText
            || config.output_config.non_interactive
            || !config.interactive;

        // Check if we have a prompt to send in interactive mode
        // Amp requires stdin piping for interactive mode with initial prompt: `echo "prompt" | amp`
        // For execute mode, we can pass the prompt as argument: `amp -x "prompt"`
        let has_prompt = config.prompt.as_ref().is_some_and(|p| !p.is_empty());
        let use_shell_wrapper = has_prompt && !needs_execute;

        let mut cmd = if use_shell_wrapper {
            // For interactive mode with a prompt, we need to use a shell wrapper
            // to pipe the prompt to stdin: `echo "prompt" | amp`
            // This allows Amp to process the prompt and then continue in interactive mode.
            let prompt = config.prompt.as_ref().unwrap();
            // Use printf instead of echo for proper handling of escape sequences and special chars
            // The prompt is passed as a separate argument to avoid shell injection issues
            let mut shell_cmd = tokio::process::Command::new("/bin/sh");
            shell_cmd.arg("-c");
            // Use env vars and "$@" to safely pass the prompt and preserve any
            // later Amp flags such as --mcp-config or --dangerously-allow-all.
            // The agent it runs is marked with this shell's pid
            // (`ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`), as the shell
            // itself is with the launcher's: neither is a command.
            shell_cmd.arg(
                "printf '%s\\n' \"$AMP_PROMPT\" | AH_AGENT_LAUNCHED_BY=$$ \"$AMP_BINARY\" \"$@\"",
            );
            shell_cmd.arg("amp");
            shell_cmd.env("AMP_PROMPT", prompt);
            shell_cmd.env("AMP_BINARY", &self.binary_path);
            crate::prompt_stdin::mark_agent_launch(shell_cmd.as_std_mut());
            shell_cmd
        } else {
            crate::binary_resolver::agent_command(&self.binary_path)
        };

        // For non-shell-wrapper mode, add --execute and prompt as arguments
        if needs_execute && !use_shell_wrapper {
            cmd.arg("--execute");
            if let Some(prompt) = &config.prompt {
                if !prompt.is_empty() {
                    cmd.arg(prompt);
                }
            }
        }

        // Set HOME directory
        cmd.env("HOME", &config.home_dir);

        // Set XDG directories to ensure Amp uses the session's directories
        cmd.env("XDG_DATA_HOME", config.home_dir.join(".local/share"));
        cmd.env("XDG_CONFIG_HOME", config.home_dir.join(".config"));

        // Set current directory — as the OS cwd AND as `$PWD`. Amp is a Node CLI,
        // and on the `use_shell_wrapper` path the child is `/bin/sh` running an
        // `amp` invocation, so both halves of the pair need to agree. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        // Add API key - either from config or inherit from parent environment
        // This ensures AMP_API_KEY is passed through even when the user has it
        // set in their shell but not explicitly passed via config.api_key.
        //
        // `credential_for_var` decides which of the two applies: a
        // deployment-configured key wins, but a start-it-up PLACEHOLDER does
        // not displace an exported `AMP_API_KEY` — that one is passed through
        // to the proxy verbatim. See `crate::llm_credentials`.
        if let Some(api_key) = config.credential_for_var("amp", "AMP_API_KEY") {
            cmd.env("AMP_API_KEY", api_key);
            debug!("Using AMP_API_KEY from config");
        } else if let Ok(api_key) = std::env::var("AMP_API_KEY") {
            // Inherit AMP_API_KEY from parent environment if not explicitly set
            cmd.env("AMP_API_KEY", api_key);
            debug!("Inherited AMP_API_KEY from parent environment");
        } else {
            debug!("No AMP_API_KEY found in config or environment");
        }

        // Add custom API server if specified
        if let Some(api_server) = &config.api_server {
            cmd.env("AMP_URL", api_server);
        } else if let Ok(api_server) = std::env::var("AMP_URL") {
            // Inherit AMP_URL from parent environment if not explicitly set
            cmd.env("AMP_URL", api_server);
        }

        // Add additional environment variables
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // Configure stdio based on interactive mode
        if config.interactive {
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        } else {
            // A one-shot `--execute` gets a CLOSED stdin, not an open pipe.
            //
            // Amp's execute-mode completion check requires `inputDone` — stdin
            // at EOF — alongside the assistant's turn being finished. Handed a
            // pipe nobody ever writes to or closes, amp finishes the turn and
            // then waits on stdin: measured against the mocked service, the same
            // run takes 1.0s with stdin closed and 30.9s ending in a non-zero
            // exit with it held open. In a spawned session that is a session
            // which never returns, and every phase downstream of it blocks. The
            // prompt is on the command line in this form, so there is nothing to
            // write to that pipe in the first place.
            //
            // The shell-wrapper form below pipes the prompt in and the pipe
            // closes with `printf`, so it must keep a real stdin.
            if needs_execute && !use_shell_wrapper {
                cmd.stdin(Stdio::null());
            } else {
                cmd.stdin(Stdio::piped());
            }
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }

        // Configure output format
        match config.output_config.output_format {
            OutputFormat::Json | OutputFormat::StreamJson => {
                // Amp's --stream-json requires --execute
                if !needs_execute {
                    cmd.arg("--execute");
                }
                cmd.arg("--stream-json");
            }
            OutputFormat::Text | OutputFormat::BasicText => {
                // Text/BasicText is the default; BasicText uses --execute above
            }
        }

        // Note: Amp doesn't have a direct --model flag documented in the public manual.
        // Model selection is done via "agent modes" (smart/rush/deep) which can be
        // switched via Ctrl+O or Ctrl+S in interactive mode.
        // The --mode flag is unstable/reverse-engineered, so we skip it for now.
        if config.model.is_some() {
            debug!(
                "Amp: model specification via CLI is not officially documented; ignoring model setting"
            );
        }

        // The operator's own `--dangerously-allow-all` after `--` is appended
        // later; emitting ours as well would repeat the flag
        // (specs/CLI/direct-launchers.md §"Permission posture").
        if config.unrestricted
            && !crate::passthrough_args::contains_option(
                &config.passthrough_args,
                &crate::passthrough_args::DANGEROUSLY_ALLOW_ALL,
            )
        {
            cmd.arg("--dangerously-allow-all");
        }

        // Configure MCP servers via --mcp-config if present
        if !config.mcp_servers.is_empty() {
            if let Some(mcp_json) = Self::build_mcp_config_json(&config) {
                cmd.arg("--mcp-config");
                cmd.arg(&mcp_json);
                info!(
                    "Amp CLI: Using MCP config with {} server{}",
                    config.mcp_servers.len(),
                    if config.mcp_servers.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                );
            }
        }

        // Skills go into the launch home's `$XDG_CONFIG_HOME/amp/skills`,
        // where Amp reads user skills. A launch that runs in the operator's
        // own home has no session-private location for them: writing the real
        // `~/.config/amp/skills` would leave the skill in every later Amp
        // session Agent Harbor did not launch, so nothing is written and the
        // omission is logged (Shared-Agent-Configuration README, "Delivery",
        // reason `no-session-private-location`). A managed home is shared by
        // the agent's sessions and writable by the agent, so each file goes
        // through `crate::managed_home_files`: a symbolic link on the way or
        // at `SKILL.md`, or a skill name that is not a plain path, refuses the
        // launch instead of carrying the write out of the home.
        if !config.skill_files.is_empty() {
            if using_custom_home {
                for skill in &config.skill_files {
                    let relative = amp_skill_file(&skill.name);
                    crate::managed_home_files::write(
                        &config.home_dir,
                        &relative,
                        skill.content.as_bytes(),
                    )?;
                    let skill_path = config.home_dir.join(relative);
                    info!("Amp: Installed skill '{}' at {:?}", skill.name, skill_path);
                }
            } else {
                let skills: Vec<&str> =
                    config.skill_files.iter().map(|skill| skill.name.as_str()).collect();
                warn!(
                    component = "ah-agents",
                    operation = "skill_install",
                    agent = "amp",
                    skills = ?skills,
                    reason = "no-session-private-location",
                    "not installing skills: Amp's user skills live in \
                     $XDG_CONFIG_HOME/amp/skills, which this launch points at the operator's \
                     real ~/.config/amp"
                );
            }
        }

        // The operator's arguments after `--`, verbatim. On the interactive
        // shell-wrapper path they become `"$@"` of the wrapped `amp` call.
        // Shared Agent Configuration's launch arguments (`crate::agent_config`:
        // session settings such as the reasoning effort), before the operator's own.
        cmd.args(&config.agent_config_args);
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        let diagnostic_args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        info!(
            program = %cmd.as_std().get_program().to_string_lossy(),
            args = ?ah_domain_types::redact_cli_args_for_diagnostics(&diagnostic_args),
            "Amp CLI command prepared"
        );

        debug!("Amp CLI command prepared successfully");
        Ok(cmd)
    }

    async fn launch(&self, config: AgentLaunchConfig) -> AgentResult<Child> {
        let mut cmd = self.prepare_launch(config).await?;
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;

        debug!("Amp CLI process spawned successfully");
        Ok(child)
    }

    /// Platform-specific credential paths for Amp
    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        // 1. Check direct environment variable (Amp-specific: AMP_API_KEY)
        if let Ok(api_key) = std::env::var("AMP_API_KEY") {
            if !api_key.trim().is_empty() {
                debug!("Found Amp API key in environment variable");
                return Ok(Some(api_key));
            }
        }

        // 2. Try to extract from Amp secrets file
        // Format: {"apiKey@<url>": "<key>"}
        if let Some(home_dir) = home_dir() {
            if let Ok(Some(secrets_json)) = Self::read_secrets_from_home(&home_dir).await {
                if let Ok(secrets) = serde_json::from_str::<serde_json::Value>(&secrets_json) {
                    if let Some(obj) = secrets.as_object() {
                        // Find any key that starts with "apiKey@"
                        for (key, value) in obj {
                            if key.starts_with("apiKey@") {
                                if let Some(api_key) = value.as_str() {
                                    debug!("Found Amp API key in secrets file");
                                    return Ok(Some(api_key.to_string()));
                                }
                            }
                        }
                    }
                }
            }
        }

        debug!("No Amp API key found");
        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("amp-session.tar.gz");

        export_directory(&data_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        let data_dir = self.state_dir(home_dir);
        import_directory(session_archive, &data_dir).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        // Parse Amp output into normalized events
        // Amp's streaming JSON format outputs one JSON object per line
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Try to parse as JSON (streaming JSON mode)
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
                // Amp streaming JSON events have a "type" field
                if let Some(event_type) = json.get("type").and_then(|t| t.as_str()) {
                    match event_type {
                        "system" | "assistant" => {
                            if let Some(message) = json.get("message") {
                                if let Some(content) = message.get("content") {
                                    if let Some(arr) = content.as_array() {
                                        for block in arr {
                                            if let Some(text) =
                                                block.get("text").and_then(|t| t.as_str())
                                            {
                                                events.push(AgentEvent::Output {
                                                    content: text.to_string(),
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        "result" => {
                            // Final result event
                            if let Some(session_id) =
                                json.get("session_id").and_then(|s| s.as_str())
                            {
                                events.push(AgentEvent::Complete {
                                    summary: Some(format!("Session: {}", session_id)),
                                });
                            } else {
                                events.push(AgentEvent::Complete { summary: None });
                            }
                        }
                        _ => {
                            // Unknown event type, output as-is
                            events.push(AgentEvent::Output {
                                content: trimmed.to_string(),
                            });
                        }
                    }
                }
            } else {
                // Plain text output
                if trimmed.to_lowercase().contains("error") {
                    events.push(AgentEvent::Error {
                        message: trimmed.to_string(),
                    });
                } else {
                    events.push(AgentEvent::Output {
                        content: trimmed.to_string(),
                    });
                }
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        // Amp config directory: ~/.config/amp/
        home.join(".config/amp")
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        // Amp data directory: ~/.local/share/amp/
        // This contains threads, secrets, etc.
        home.join(".local/share/amp")
    }
}

#[cfg(test)]
mod tests {
    use ah_domain_types::AgentOutputConfig;

    use super::*;
    use crate::test_support::HomeGuard;

    // Constructed only by the `cfg(unix)` non-interactive-stdin test below, so
    // the helper is gated the same way its single user is.
    #[cfg(unix)]
    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    #[cfg(unix)]
    impl TestLog {
        fn new(name: &str) -> Self {
            use std::io::Write as _;

            let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("target/test-logs/ah-agents/amp");
            std::fs::create_dir_all(&directory).expect("create Amp test log directory");
            let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let mut file = std::fs::File::create(&path).expect("create Amp test log");
            writeln!(file, "test={name}").expect("initialize Amp test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            use std::io::Write as _;

            writeln!(self.file, "{message}").expect("write Amp test log");
        }
    }

    #[cfg(unix)]
    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    // ===== Helper Functions =====

    /// Creates a minimal AgentLaunchConfig for testing
    fn create_test_config(home_dir: &Path, working_dir: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig {
            home_dir: home_dir.to_path_buf(),
            working_dir: working_dir.to_path_buf(),
            prompt: None,
            api_key: None,
            api_key_is_placeholder: false,
            api_server: None,
            model: None,
            interactive: false,
            output_config: AgentOutputConfig::default(),
            unrestricted: false,
            web_search: false,
            copy_credentials: false,
            env_vars: vec![],
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            mcp_servers: vec![],
            acp_binary: None,
            acp_stdio_command: None,
            task_manager_socket: None,
            skill_files: vec![],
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
            allowed_tools: None,
        }
    }

    /// Creates an AmpAgent with a fake binary path for testing
    fn create_test_agent() -> AmpAgent {
        AmpAgent {
            binary_path: "true".to_string(), // Use harmless binary that exists on all Unix systems
        }
    }

    // ===== Version Parsing Tests =====

    /// Verifies version parsing from "amp vX.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version() {
        let output = "amp v0.0.1770366910";
        let result = AmpAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.0.1770366910");
        assert_eq!(version.commit, None);
        assert_eq!(version.release_date, None);
    }

    /// Verifies version parsing with git commit hash.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_with_commit() {
        let output = "0.0.1770366910-g1852ef";
        let result = AmpAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.0.1770366910");
        assert_eq!(version.commit, Some("1852ef".to_string()));
    }

    /// Verifies version parsing with uppercase commit hash.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_with_uppercase_commit() {
        let output = "1.2.3-gABCDEF";
        let result = AmpAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "1.2.3");
        assert_eq!(version.commit, Some("ABCDEF".to_string()));
    }

    /// Verifies version parsing from bare version number.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_simple() {
        let output = "0.0.1760534862";
        let result = AmpAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.0.1760534862");
        assert_eq!(version.commit, None);
    }

    /// Verifies version parsing fails gracefully for invalid input.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_invalid_format() {
        let test_cases = [
            "",            // Empty string
            "amp",         // No version
            "version",     // Text only
            "v",           // Just prefix
            "1.2",         // Missing patch version
            "abc.def.ghi", // Non-numeric
        ];

        for input in test_cases {
            let result = AmpAgent::parse_version(input);
            assert!(
                result.is_err(),
                "Expected error for input '{}', got: {:?}",
                input,
                result
            );
            if let Err(AgentError::VersionDetectionFailed(msg)) = result {
                assert!(
                    msg.contains("Could not parse version"),
                    "Error message should indicate parsing failure: {}",
                    msg
                );
            }
        }
    }

    /// Verifies version parsing with surrounding whitespace and text.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_with_extra_text() {
        let test_cases = [
            ("  1.2.3  ", "1.2.3", None),
            ("Version: 1.2.3", "1.2.3", None),
            (
                "amp version 1.2.3-gabcdef is installed",
                "1.2.3",
                Some("abcdef"),
            ),
        ];

        for (input, expected_version, expected_commit) in test_cases {
            let result = AmpAgent::parse_version(input);
            assert!(result.is_ok(), "Failed to parse: {}", input);
            let version = result.unwrap();
            assert_eq!(version.version, expected_version);
            assert_eq!(version.commit, expected_commit.map(String::from));
        }
    }

    // ===== Basic Agent Properties Tests =====

    /// Verifies agent name returns "amp".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_name() {
        let agent = AmpAgent::new();
        assert_eq!(agent.name(), "amp");
    }

    /// Verifies Default trait implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_default() {
        let agent = AmpAgent::default();
        assert_eq!(agent.name(), "amp");
    }

    /// Verifies config directory is ~/.config/amp under home.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_dir() {
        let agent = AmpAgent::new();
        let home = PathBuf::from("/home/user");
        let config = agent.config_dir(&home);
        assert_eq!(config, PathBuf::from("/home/user/.config/amp"));
    }

    /// Verifies config_dir handles various path formats.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_dir_various_paths() {
        let agent = AmpAgent::new();

        // Absolute path
        assert_eq!(
            agent.config_dir(Path::new("/root")),
            PathBuf::from("/root/.config/amp")
        );

        // Path with trailing slash (join handles this)
        assert_eq!(
            agent.config_dir(Path::new("/home/user/")),
            PathBuf::from("/home/user/.config/amp")
        );
    }

    /// Verifies state directory is ~/.local/share/amp under home.
    #[test]
    #[serial_test::parallel(env)]
    fn test_state_dir() {
        let agent = AmpAgent::new();
        let home = PathBuf::from("/home/user");
        let state = agent.state_dir(&home);
        assert_eq!(state, PathBuf::from("/home/user/.local/share/amp"));
    }

    /// Verifies credential_paths includes secrets.json path.
    #[test]
    #[serial_test::parallel(env)]
    fn test_credential_paths() {
        let agent = AmpAgent::new();
        let paths = agent.credential_paths();
        assert_eq!(paths.len(), 1);
        assert!(paths.contains(&PathBuf::from(".local/share/amp/secrets.json")));
    }

    /// Verifies module-level credential_paths function.
    #[test]
    #[serial_test::parallel(env)]
    fn test_module_credential_paths() {
        let paths = credential_paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], PathBuf::from(".local/share/amp/secrets.json"));
    }

    // ===== Session Home Preparation Tests =====

    /// Verifies prepare_session_amp_home creates necessary directories.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_session_amp_home_creates_directories() {
        let temp_home = tempfile::TempDir::new().unwrap();

        let result = prepare_session_amp_home(temp_home.path(), false).await;
        assert!(result.is_ok());

        // Check that both directories were created
        let data_dir = temp_home.path().join(".local/share/amp");
        let config_dir = temp_home.path().join(".config/amp");

        assert!(data_dir.exists(), "Data directory should exist");
        assert!(config_dir.exists(), "Config directory should exist");
    }

    /// Verifies prepare_session_amp_home is idempotent.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_session_amp_home_idempotent() {
        let temp_home = tempfile::TempDir::new().unwrap();

        // Call twice
        prepare_session_amp_home(temp_home.path(), false).await.unwrap();
        let result = prepare_session_amp_home(temp_home.path(), false).await;

        assert!(result.is_ok(), "Second call should also succeed");
    }

    // ===== Read Secrets Tests =====

    /// Verifies read_secrets_from_home returns None when file doesn't exist.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_read_secrets_from_home_not_found() {
        let temp_home = tempfile::TempDir::new().unwrap();

        let result = AmpAgent::read_secrets_from_home(temp_home.path()).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), None);
    }

    /// Verifies read_secrets_from_home reads existing file.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_read_secrets_from_home_exists() {
        let temp_home = tempfile::TempDir::new().unwrap();
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();

        let secrets_content = r#"{"apiKey@https://ampcode.com": "test-key-123"}"#;
        std::fs::write(secrets_dir.join("secrets.json"), secrets_content).unwrap();

        let result = AmpAgent::read_secrets_from_home(temp_home.path()).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some(secrets_content.to_string()));
    }

    // ===== Status Detection Tests =====

    /// Verifies status reports unavailable when Amp CLI is not found.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_amp_status_agent_not_found() {
        use crate::test_support::EnvVarGuard;

        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        let agent = AmpAgent {
            binary_path: "nonexistent-amp-agent-xyz123".to_string(),
        };

        let status = agent.get_amp_status().await;

        assert!(!status.available, "Should not be available");
        assert!(status.version.is_none(), "Version should be None");
        assert!(!status.authenticated, "Should not be authenticated");
        assert!(status.auth_method.is_none(), "Auth method should be None");
        assert!(status.auth_source.is_none(), "Auth source should be None");
        assert!(status.error.is_some(), "Error should be present");
        assert!(
            status.error.as_ref().unwrap().contains("Amp CLI not found"),
            "Error message should indicate CLI not found: {:?}",
            status.error
        );
    }

    // ===== Authentication Detection Tests =====

    /// Verifies AMP_API_KEY detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_amp_api_key() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "test-api-key");

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "AMP_API_KEY environment variable");
    }

    /// Verifies secrets file detected as auth method when env var not set.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_secrets_file() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        // Create secrets file
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(
            secrets_dir.join("secrets.json"),
            r#"{"apiKey@https://ampcode.com": "test-key"}"#,
        )
        .unwrap();

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "Amp secrets file");
    }

    /// Verifies env var takes precedence over secrets file.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_env_takes_precedence() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "env-key");

        // Also create secrets file
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(
            secrets_dir.join("secrets.json"),
            r#"{"apiKey@https://ampcode.com": "file-key"}"#,
        )
        .unwrap();

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "AMP_API_KEY environment variable");
    }

    /// Verifies "Unknown" returned when no auth methods available.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_unknown() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "Unknown");
    }

    /// Verifies AMP_API_KEY detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_amp_api_key() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "test-api-key");

        let auth_source = agent.detect_auth_source().await;
        assert_eq!(auth_source, "AMP_API_KEY");
    }

    /// Verifies secrets file path detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_secrets_file() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        // Create secrets file
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(
            secrets_dir.join("secrets.json"),
            r#"{"apiKey@https://ampcode.com": "test-key"}"#,
        )
        .unwrap();

        let auth_source = agent.detect_auth_source().await;
        let normalized = auth_source.replace('\\', "/");
        assert!(
            normalized.contains(".local/share/amp/secrets.json"),
            "Auth source should contain secrets.json path: {}",
            auth_source
        );
    }

    /// Verifies "Unknown" returned as auth source when nothing configured.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_unknown() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        let auth_source = agent.detect_auth_source().await;
        assert_eq!(auth_source, "Unknown");
    }

    // ===== API Key Retrieval Tests =====

    /// Verifies API key retrieval from environment variable.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_from_env() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "test-api-key-12345");

        let result = agent.get_user_api_key().await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some("test-api-key-12345".to_string()));
    }

    /// Verifies empty env var is ignored.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_empty_env_ignored() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "   "); // Whitespace only

        let result = agent.get_user_api_key().await;
        assert!(result.is_ok());
        // Empty/whitespace env var should be ignored, so should fall back to None
        assert_eq!(result.unwrap(), None);
    }

    /// Verifies API key retrieval from secrets file.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_from_secrets_file() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        // Create secrets file with API key
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(
            secrets_dir.join("secrets.json"),
            r#"{"apiKey@https://ampcode.com": "secrets-file-key"}"#,
        )
        .unwrap();

        let result = agent.get_user_api_key().await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some("secrets-file-key".to_string()));
    }

    /// Verifies API key retrieval works with different server URLs in secrets.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_from_secrets_various_urls() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        // Create secrets file with different URL patterns
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(
            secrets_dir.join("secrets.json"),
            r#"{"apiKey@http://localhost:8317": "local-key"}"#,
        )
        .unwrap();

        let result = agent.get_user_api_key().await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some("local-key".to_string()));
    }

    /// Verifies None returned when no API key available.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_none() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        let result = agent.get_user_api_key().await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), None);
    }

    /// Verifies env var takes precedence over secrets file for API key.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_env_takes_precedence() {
        use crate::test_support::EnvVarGuard;

        let agent = AmpAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = HomeGuard::new(temp_home.path());
        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "env-api-key");

        // Also create secrets file
        let secrets_dir = temp_home.path().join(".local/share/amp");
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(
            secrets_dir.join("secrets.json"),
            r#"{"apiKey@https://ampcode.com": "file-api-key"}"#,
        )
        .unwrap();

        let result = agent.get_user_api_key().await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some("env-api-key".to_string()));
    }

    // ===== MCP Config JSON Generation Tests =====

    /// Verifies MCP config JSON generation for stdio server.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_stdio() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.mcp_servers = vec![McpServerConfig {
            name: "github".to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some("npx".to_string()),
            args: Some(vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-github".to_string(),
            ]),
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert!(json["github"].is_object());
        assert_eq!(json["github"]["command"], "npx");
        assert_eq!(json["github"]["args"][0], "-y");
        assert_eq!(
            json["github"]["args"][1],
            "@modelcontextprotocol/server-github"
        );
        // Should not have url field for stdio
        assert!(json["github"]["url"].is_null());
    }

    /// Verifies MCP config JSON includes environment variables.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_stdio_with_env() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;
        use std::collections::HashMap;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());

        let mut env = HashMap::new();
        env.insert("GITHUB_TOKEN".to_string(), "gh_token_123".to_string());
        env.insert("DEBUG".to_string(), "true".to_string());

        config.mcp_servers = vec![McpServerConfig {
            name: "github".to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some("mcp-server".to_string()),
            args: None,
            url: None,
            env: Some(env),
            headers: None,
            timeout: None,
            tools: None,
        }];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert_eq!(json["github"]["env"]["GITHUB_TOKEN"], "gh_token_123");
        assert_eq!(json["github"]["env"]["DEBUG"], "true");
    }

    /// Verifies MCP config JSON generation for Local transport (same as Stdio).
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_local() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.mcp_servers = vec![McpServerConfig {
            name: "local-server".to_string(),
            transport_type: McpTransportType::Local,
            command: Some("./local-mcp".to_string()),
            args: Some(vec!["--config".to_string(), "config.json".to_string()]),
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert_eq!(json["local-server"]["command"], "./local-mcp");
        assert_eq!(json["local-server"]["args"][0], "--config");
    }

    /// Verifies MCP config JSON generation for HTTP server.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_http() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.mcp_servers = vec![McpServerConfig {
            name: "weather".to_string(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: Some("http://localhost:8080".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert!(json["weather"].is_object());
        assert_eq!(json["weather"]["url"], "http://localhost:8080");
        // Should not have command/args for HTTP
        assert!(json["weather"]["command"].is_null());
    }

    /// Verifies MCP config JSON generation for SSE transport.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_sse() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.mcp_servers = vec![McpServerConfig {
            name: "sse-server".to_string(),
            transport_type: McpTransportType::Sse,
            command: None,
            args: None,
            url: Some("https://api.example.com/mcp/sse".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert_eq!(json["sse-server"]["url"], "https://api.example.com/mcp/sse");
    }

    /// Verifies MCP config JSON includes headers for HTTP/SSE.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_http_with_headers() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;
        use std::collections::HashMap;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());

        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer token123".to_string());
        headers.insert("X-Custom-Header".to_string(), "custom-value".to_string());

        config.mcp_servers = vec![McpServerConfig {
            name: "auth-api".to_string(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: Some("https://api.example.com/mcp".to_string()),
            env: None,
            headers: Some(headers),
            timeout: None,
            tools: None,
        }];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert_eq!(
            json["auth-api"]["headers"]["Authorization"],
            "Bearer token123"
        );
        assert_eq!(
            json["auth-api"]["headers"]["X-Custom-Header"],
            "custom-value"
        );
    }

    /// Verifies None returned when no MCP servers configured.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_empty() {
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let config = create_test_config(temp_home.path(), temp_work.path());

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_none());
    }

    /// Verifies MCP config JSON with multiple servers.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_mcp_config_json_multiple_servers() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;

        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.mcp_servers = vec![
            McpServerConfig {
                name: "stdio-server".to_string(),
                transport_type: McpTransportType::Stdio,
                command: Some("node".to_string()),
                args: Some(vec!["server.js".to_string()]),
                url: None,
                env: None,
                headers: None,
                timeout: None,
                tools: None,
            },
            McpServerConfig {
                name: "http-server".to_string(),
                transport_type: McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://localhost:9000".to_string()),
                env: None,
                headers: None,
                timeout: None,
                tools: None,
            },
        ];

        let json_str = AmpAgent::build_mcp_config_json(&config);
        assert!(json_str.is_some());

        let json: serde_json::Value = serde_json::from_str(&json_str.unwrap()).unwrap();
        assert!(json["stdio-server"].is_object());
        assert!(json["http-server"].is_object());
        assert_eq!(json["stdio-server"]["command"], "node");
        assert_eq!(json["http-server"]["url"], "http://localhost:9000");
    }

    // ===== Prepare Launch Tests =====

    /// Verifies prepare_launch sets correct environment variables.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_environment() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("test prompt".to_string());
        config.api_key = Some("test-api-key".to_string());
        config.api_server = Some("http://localhost:8080".to_string());
        config.env_vars = vec![("CUSTOM_VAR".to_string(), "custom_value".to_string())];

        let cmd = agent.prepare_launch(config).await.unwrap();

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("AMP_API_KEY"),
            Some(&"test-api-key".to_string())
        );
        assert_eq!(
            env_map.get("AMP_URL"),
            Some(&"http://localhost:8080".to_string())
        );
        assert_eq!(env_map.get("CUSTOM_VAR"), Some(&"custom_value".to_string()));
        assert_eq!(
            env_map.get("HOME"),
            Some(&temp_home.path().to_string_lossy().to_string())
        );
    }

    /// Verifies XDG directories are set correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_xdg_dirs() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let config = create_test_config(temp_home.path(), temp_work.path());
        let cmd = agent.prepare_launch(config).await.unwrap();

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        let expected_data = temp_home.path().join(".local/share").to_string_lossy().to_string();
        let expected_config = temp_home.path().join(".config").to_string_lossy().to_string();

        assert_eq!(env_map.get("XDG_DATA_HOME"), Some(&expected_data));
        assert_eq!(env_map.get("XDG_CONFIG_HOME"), Some(&expected_config));
    }

    /// Verifies --execute and --stream-json flags are added for streaming JSON output.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_stream_json() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("test prompt".to_string());
        config.interactive = false;
        config.output_config = AgentOutputConfig {
            output_format: OutputFormat::StreamJson,
            ..Default::default()
        };

        let cmd = agent.prepare_launch(config).await.unwrap();

        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(args.contains(&"--execute".to_string()));
        assert!(args.contains(&"--stream-json".to_string()));
        assert!(args.contains(&"test prompt".to_string()));
    }

    /// Verifies JSON output format also adds --execute and --stream-json.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_json_output() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.interactive = false;
        config.output_config = AgentOutputConfig {
            output_format: OutputFormat::Json,
            ..Default::default()
        };

        let cmd = agent.prepare_launch(config).await.unwrap();

        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(args.contains(&"--execute".to_string()));
        assert!(args.contains(&"--stream-json".to_string()));
    }

    /// Verifies non-interactive text launches pass the prompt through --execute.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_non_interactive_text_uses_execute_prompt() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("create test.txt".to_string());
        config.interactive = false;
        config.output_config = AgentOutputConfig {
            output_format: OutputFormat::Text,
            non_interactive: true,
            ..Default::default()
        };

        let cmd = agent.prepare_launch(config).await.unwrap();

        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(args.contains(&"--execute".to_string()));
        assert!(args.contains(&"create test.txt".to_string()));
    }

    /// The production command must expose EOF, not an unwritten stdin pipe.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_non_interactive_execute_observes_closed_stdin() {
        let mut log = TestLog::new("non-interactive-execute-closes-stdin");
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();
        let stdin_result = temp_work.path().join("stdin-result");
        let fake_amp = temp_work.path().join("amp-stdin-probe");
        ah_test_process_tree::write_executable(
            &fake_amp,
            format!(
                "#!/bin/sh\nif IFS= read -r line; then\n  printf 'read:%s\\n' \"$line\" > '{}'\n  exit 19\nfi\nprintf 'eof\\n' > '{}'\n",
                stdin_result.display(),
                stdin_result.display()
            ),
        )
        .expect("write fake Amp stdin probe");
        let agent = AmpAgent {
            binary_path: fake_amp.to_string_lossy().into_owned(),
        };

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("create test.txt".to_string());
        config.interactive = false;
        config.output_config = AgentOutputConfig {
            output_format: OutputFormat::Text,
            non_interactive: true,
            ..Default::default()
        };

        let mut cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();
        log.record(format!("args={args:?}"));
        assert!(args.contains(&"--execute".to_string()));
        assert!(args.contains(&"create test.txt".to_string()));

        // This probe blocks in `read` while any writer owns fd 0, but records
        // EOF and exits immediately for the production Stdio::null contract.
        let mut child = cmd.spawn().expect("spawn fake Amp stdin probe");
        assert!(
            child.stdin.is_none(),
            "execute-mode Amp must not expose a writable child stdin handle; log={}",
            log.path.display()
        );
        // A hang guard, not a latency bound: with closed stdin the probe exits
        // as soon as its shell runs, so only a probe blocked on a held stdin
        // ever reaches it. Under a loaded test run starting `/bin/sh` alone
        // can take seconds, so the guard is generous; the passing case never
        // waits for it.
        const BLOCKED_ON_STDIN_GUARD: std::time::Duration = std::time::Duration::from_secs(60);
        let status = match tokio::time::timeout(BLOCKED_ON_STDIN_GUARD, child.wait()).await {
            Ok(result) => result.expect("wait for fake Amp stdin probe"),
            Err(_) => {
                log.record("timeout=child-still-waiting-for-stdin");
                let kill_result = child.start_kill();
                let reap_result =
                    tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await;
                log.record(format!(
                    "kill_result={kill_result:?} reap_result={reap_result:?}"
                ));
                panic!(
                    "fake Amp remained blocked reading stdin instead of observing EOF; \
                         kill_result={kill_result:?}; reap_result={reap_result:?}; log={}",
                    log.path.display()
                );
            }
        };
        let observed = std::fs::read_to_string(&stdin_result).expect("read stdin probe result");
        log.record(format!("status={status} stdin={observed:?}"));
        assert!(
            status.success(),
            "the fake Amp must exit cleanly after stdin EOF; log={}",
            log.path.display()
        );
        assert_eq!(
            observed,
            "eof\n",
            "a one-shot Amp launch must observe closed stdin; log={}",
            log.path.display()
        );
    }

    /// Verifies unrestricted launches use Amp's documented permission bypass flag.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_unrestricted_uses_dangerously_allow_all() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.unrestricted = true;

        let cmd = agent.prepare_launch(config).await.unwrap();

        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(args.contains(&"--dangerously-allow-all".to_string()));
    }

    /// Verifies MCP config passed via --mcp-config flag.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_with_mcp_servers() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;

        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("test".to_string());
        config.mcp_servers = vec![McpServerConfig {
            name: "test-server".to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some("node".to_string()),
            args: Some(vec!["server.js".to_string()]),
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let cmd = agent.prepare_launch(config).await.unwrap();

        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(args.contains(&"--mcp-config".to_string()));

        // Find and validate the MCP config argument
        if let Some(idx) = args.iter().position(|s| s == "--mcp-config") {
            assert!(idx + 1 < args.len(), "--mcp-config should have a value");
            let config_arg = &args[idx + 1];
            let config_json: serde_json::Value =
                serde_json::from_str(config_arg).expect("MCP config should be valid JSON");
            assert!(config_json["test-server"].is_object());
            assert_eq!(config_json["test-server"]["command"], "node");
        } else {
            panic!("--mcp-config flag not found in args");
        }
    }

    /// Verifies interactive mode with prompt uses shell wrapper.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_interactive_with_prompt() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("interactive test prompt".to_string());
        config.interactive = true;
        config.output_config = AgentOutputConfig {
            output_format: OutputFormat::Text, // Not BasicText or non_interactive
            non_interactive: false,
            ..Default::default()
        };

        let cmd = agent.prepare_launch(config).await.unwrap();

        // When interactive=true with a prompt and Text format, should use shell wrapper
        let program = cmd.as_std().get_program().to_string_lossy().to_string();
        assert_eq!(
            program, "/bin/sh",
            "Should use shell wrapper for interactive mode with prompt"
        );

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("AMP_PROMPT"),
            Some(&"interactive test prompt".to_string())
        );
        assert!(env_map.contains_key("AMP_BINARY"));
    }

    /// Verifies interactive prompt piping still forwards later Amp flags.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_interactive_shell_wrapper_forwards_flags() {
        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.prompt = Some("interactive test prompt".to_string());
        config.interactive = true;
        config.unrestricted = true;
        config.output_config = AgentOutputConfig {
            output_format: OutputFormat::Text,
            non_interactive: false,
            ..Default::default()
        };

        let cmd = agent.prepare_launch(config).await.unwrap();

        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert_eq!(args.first(), Some(&"-c".to_string()));
        assert!(
            args.get(1).is_some_and(|script| script.contains("\"$AMP_BINARY\" \"$@\"")),
            "shell wrapper must forward appended Amp flags: {args:?}"
        );
        assert_eq!(args.get(2), Some(&"amp".to_string()));
        assert!(args.contains(&"--dangerously-allow-all".to_string()));
    }

    /// Verifies API key inheritance from parent environment when not explicitly set.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_inherits_env_api_key() {
        use crate::test_support::EnvVarGuard;

        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let _amp_api_key_guard = EnvVarGuard::set("AMP_API_KEY", "inherited-key");

        let config = create_test_config(temp_home.path(), temp_work.path());
        let cmd = agent.prepare_launch(config).await.unwrap();

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("AMP_API_KEY"),
            Some(&"inherited-key".to_string())
        );
    }

    /// Verifies AMP_URL inheritance from parent environment.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_inherits_env_amp_url() {
        use crate::test_support::EnvVarGuard;

        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let _amp_url_guard = EnvVarGuard::set("AMP_URL", "http://inherited-server:8080");

        let config = create_test_config(temp_home.path(), temp_work.path());
        let cmd = agent.prepare_launch(config).await.unwrap();

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("AMP_URL"),
            Some(&"http://inherited-server:8080".to_string())
        );
    }

    /// Verifies config api_server takes precedence over env var.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_api_server_precedence() {
        use crate::test_support::EnvVarGuard;

        let agent = create_test_agent();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_work = tempfile::TempDir::new().unwrap();

        let _amp_url_guard = EnvVarGuard::set("AMP_URL", "http://env-server:8080");

        let mut config = create_test_config(temp_home.path(), temp_work.path());
        config.api_server = Some("http://config-server:9000".to_string());

        let cmd = agent.prepare_launch(config).await.unwrap();

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("AMP_URL"),
            Some(&"http://config-server:9000".to_string())
        );
    }

    // ===== Output Parsing Tests =====

    /// Verifies output parsing for streaming JSON assistant events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_streaming_json() {
        let agent = AmpAgent::new();

        let output = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello, world!"}]}}
{"type":"result","session_id":"T-12345"}"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 2);

        match &events[0] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "Hello, world!");
            }
            _ => panic!("Expected Output event, got {:?}", events[0]),
        }

        match &events[1] {
            AgentEvent::Complete { summary } => {
                assert!(summary.as_ref().unwrap().contains("T-12345"));
            }
            _ => panic!("Expected Complete event, got {:?}", events[1]),
        }
    }

    /// Verifies output parsing for system events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_system_event() {
        let agent = AmpAgent::new();

        let output =
            r#"{"type":"system","message":{"content":[{"type":"text","text":"System message"}]}}"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "System message");
            }
            _ => panic!("Expected Output event for system type"),
        }
    }

    /// Verifies output parsing handles result without session_id.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_result_without_session_id() {
        let agent = AmpAgent::new();

        let output = r#"{"type":"result"}"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Complete { summary } => {
                assert!(summary.is_none());
            }
            _ => panic!("Expected Complete event"),
        }
    }

    /// Verifies output parsing for unknown JSON event types.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_unknown_json_type() {
        let agent = AmpAgent::new();

        let output = r#"{"type":"custom_event","data":"some data"}"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Output { content } => {
                assert!(content.contains("custom_event"));
            }
            _ => panic!("Expected Output event for unknown type"),
        }
    }

    /// Verifies output parsing for plain text.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_plain_text() {
        let agent = AmpAgent::new();

        let output = "Processing your request...\nDone!";
        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 2);

        match &events[0] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "Processing your request...");
            }
            _ => panic!("Expected Output event"),
        }

        match &events[1] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "Done!");
            }
            _ => panic!("Expected Output event"),
        }
    }

    /// Verifies error lines detected in output (case insensitive).
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_error() {
        let agent = AmpAgent::new();

        let test_cases = [
            "Error: Something went wrong",
            "error: lowercase error",
            "ERROR: uppercase error",
            "There was an error in processing",
        ];

        for input in test_cases {
            let events = agent.parse_output(input.as_bytes()).unwrap();
            assert_eq!(events.len(), 1, "Expected 1 event for: {}", input);
            match &events[0] {
                AgentEvent::Error { message } => {
                    assert!(
                        message.to_lowercase().contains("error"),
                        "Error message should contain 'error': {}",
                        message
                    );
                }
                _ => panic!("Expected Error event for: {}", input),
            }
        }
    }

    /// Verifies empty output returns empty events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_empty() {
        let agent = AmpAgent::new();

        let events = agent.parse_output(b"").unwrap();
        assert!(events.is_empty());

        let events = agent.parse_output(b"   \n\n  \n").unwrap();
        assert!(events.is_empty());
    }

    /// Verifies mixed JSON and plain text parsing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_mixed() {
        let agent = AmpAgent::new();

        let output = r#"Starting process...
{"type":"assistant","message":{"content":[{"type":"text","text":"Working"}]}}
Done!"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 3);

        // First line is plain text
        match &events[0] {
            AgentEvent::Output { content } => assert_eq!(content, "Starting process..."),
            _ => panic!("Expected Output event"),
        }

        // Second line is JSON
        match &events[1] {
            AgentEvent::Output { content } => assert_eq!(content, "Working"),
            _ => panic!("Expected Output event"),
        }

        // Third line is plain text
        match &events[2] {
            AgentEvent::Output { content } => assert_eq!(content, "Done!"),
            _ => panic!("Expected Output event"),
        }
    }

    /// Verifies parsing handles multi-content blocks in assistant message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_multi_content_blocks() {
        let agent = AmpAgent::new();

        let output = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"First"},{"type":"text","text":"Second"}]}}"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 2);
        match &events[0] {
            AgentEvent::Output { content } => assert_eq!(content, "First"),
            _ => panic!("Expected Output event"),
        }
        match &events[1] {
            AgentEvent::Output { content } => assert_eq!(content, "Second"),
            _ => panic!("Expected Output event"),
        }
    }

    /// Verifies parsing handles invalid JSON gracefully (treats as plain text).
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_invalid_json() {
        let agent = AmpAgent::new();

        let output = r#"{invalid json here}"#;

        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Output { content } => {
                assert!(content.contains("invalid"));
            }
            _ => panic!("Expected Output event for invalid JSON"),
        }
    }

    /// Verifies parsing handles UTF-8 content.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_utf8() {
        let agent = AmpAgent::new();

        let output = "Hello, 世界! 🌍";
        let events = agent.parse_output(output.as_bytes()).unwrap();

        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "Hello, 世界! 🌍");
            }
            _ => panic!("Expected Output event"),
        }
    }

    // The helpers below serve only the `cfg(unix)` and Linux/macOS tests that
    // follow, so they are gated the same way their users are.

    /// What a planted link points at: the operator's own Amp settings (or
    /// any other file the link names).
    #[cfg(unix)]
    const OUTSIDE_SETTINGS: &str = "{\n  \"amp.notifications.enabled\": false\n}\n";

    /// The operator's Amp login (`~/.local/share/amp/secrets.json`).
    #[cfg(unix)]
    const OPERATORS_SECRETS: &str = "{\"apiKey@https://ampcode.com/\": \"the operator's key\"}";

    /// A skill the operator installed themselves, which a launch must leave
    /// as it is.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const OPERATORS_SKILL: &str = "---\nname: amp-launch-skill\ndescription: theirs\n---\n";

    /// The skill a launch installs.
    #[cfg(unix)]
    fn amp_skill() -> crate::traits::SkillConfig {
        crate::traits::SkillConfig {
            name: "amp-launch-skill".to_string(),
            content: "---\nname: amp-launch-skill\ndescription: d\n---\nbody\n".to_string(),
        }
    }

    /// The names in `dir`, sorted.
    #[cfg(unix)]
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A symbolic link planted in an Agent Harbor-managed home carried the
    /// launcher's skill installation to wherever it points. The managed home
    /// is shared by the agent's sessions and writable by the agent, so an
    /// earlier session can leave such a link, and the launcher runs outside
    /// the agent's sandbox. With a link at `~/.config/amp` (to the operator's
    /// real Amp configuration directory, say) or at `~/.config/amp/skills`,
    /// the launch's `SKILL.md` landed in the directory the link names. The
    /// launch is refused, and nothing behind the link is rewritten or
    /// created.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn amp_refuses_a_link_planted_in_a_managed_home() {
        for planted in [".config/amp", ".config/amp/skills"] {
            let root = tempfile::TempDir::new().unwrap();
            let work = tempfile::TempDir::new().unwrap();
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            let link = home.join(planted);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("settings.json"), OUTSIDE_SETTINGS).unwrap();
            std::os::unix::fs::symlink(&outside, &link).unwrap();

            let mut config = create_test_config(&home, work.path());
            config.skill_files = vec![amp_skill()];
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let result = create_test_agent().prepare_launch(config).await;

            assert_eq!(
                std::fs::read_to_string(outside.join("settings.json")).unwrap(),
                OUTSIDE_SETTINGS,
                "the launch rewrote the file behind the link planted at ~/{planted}"
            );
            assert_eq!(
                entries(&outside),
                ["settings.json"],
                "the launch wrote behind the link planted at ~/{planted}"
            );
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal must name the link planted at ~/{planted}: {error}"
            );
        }
    }

    /// The credential projection into a managed home followed a link planted
    /// at `~/.local/share/amp`: the operator's Amp `secrets.json`, their API
    /// key, was copied into whatever directory the link names. The launch is
    /// refused before anything is copied, and nothing is written behind the
    /// link.
    ///
    /// `HOME` and `_AH_TEST_HOME` name a stand-in for the operator's home,
    /// which the credential copy reads.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn amp_refuses_a_link_planted_at_the_data_dir_of_a_managed_home() {
        use crate::test_support::EnvVarGuard;

        let root = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let operator_home = root.path().join("operator-home");
        std::fs::create_dir_all(operator_home.join(".local/share/amp")).unwrap();
        std::fs::write(
            operator_home.join(".local/share/amp/secrets.json"),
            OPERATORS_SECRETS,
        )
        .unwrap();
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(home.join(".local/share")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("settings.json"), OUTSIDE_SETTINGS).unwrap();
        std::os::unix::fs::symlink(&outside, home.join(".local/share/amp")).unwrap();
        let _operator_home_guard = HomeGuard::new(&operator_home);
        let _api_key_guard = EnvVarGuard::remove("AMP_API_KEY");

        let mut config = create_test_config(&home, work.path());
        config.copy_credentials = true;
        assert!(
            config.uses_isolated_home(),
            "the temp home must stand for a managed home"
        );
        let result = create_test_agent().prepare_launch(config).await;

        assert_eq!(
            entries(&outside),
            ["settings.json"],
            "the operator's Amp secrets were copied behind the link planted at ~/.local/share/amp"
        );
        assert_eq!(
            std::fs::read_to_string(outside.join("settings.json")).unwrap(),
            OUTSIDE_SETTINGS,
            "the launch rewrote the file behind the link planted at ~/.local/share/amp"
        );
        let error = result.expect_err("a launch through a planted data-dir link must be refused");
        assert!(
            error.to_string().contains("symbolic link"),
            "the refusal must name the link: {error}"
        );
    }

    /// A host-home launch (`--home-isolation host`) runs in the operator's
    /// own home, and Amp reads user skills from `$XDG_CONFIG_HOME/amp/skills`,
    /// which the launcher points at that home's `.config`: the operator's
    /// real `~/.config/amp/skills`. The launcher used to install the launch's
    /// skills there: they outlived the session, loaded in every later Amp
    /// session on the host, and overwrote the operator's own skill of the
    /// same name. Nothing is written into the operator's home now (the
    /// omission is logged with reason `no-session-private-location`), and the
    /// launch is otherwise the same.
    ///
    /// `_AH_TEST_HOME` stands in for the passwd home (what
    /// `build_agent_config` passes for `--home-isolation host`), and `HOME` is
    /// redirected elsewhere, as a sandbox wrapper or a test does.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn amp_host_home_launch_installs_no_skill_in_the_operators_home() {
        use crate::test_support::EnvVarGuard;

        for existing in [Some(OPERATORS_SKILL), None] {
            let real_home = tempfile::TempDir::new().unwrap();
            let redirected_home = tempfile::TempDir::new().unwrap();
            let work = tempfile::TempDir::new().unwrap();
            let _home_guard = EnvVarGuard::set("HOME", redirected_home.path());
            let _test_home_guard = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
            let launch_home = ah_core::resolve_real_user_home().expect("real home");
            assert_eq!(
                launch_home,
                real_home.path(),
                "the stand-in must be in effect"
            );
            let skill = amp_skill();
            let skill_file =
                real_home.path().join(".config/amp/skills").join(&skill.name).join("SKILL.md");
            if let Some(text) = existing {
                std::fs::create_dir_all(skill_file.parent().unwrap()).unwrap();
                std::fs::write(&skill_file, text).unwrap();
            }

            let mut config = create_test_config(&launch_home, work.path());
            config.skill_files = vec![skill];
            assert!(
                !config.uses_isolated_home(),
                "the stand-in must count as the operator's own home"
            );
            let cmd = create_test_agent().prepare_launch(config).await.unwrap();

            match existing {
                Some(text) => assert_eq!(
                    std::fs::read_to_string(&skill_file).unwrap(),
                    text,
                    "a host-home launch overwrote the operator's own Amp skill"
                ),
                None => assert!(
                    entries(real_home.path()).is_empty(),
                    "a host-home launch installed a skill in the operator's ~/.config/amp"
                ),
            }
            assert!(
                entries(redirected_home.path()).is_empty(),
                "a host-home launch wrote into the caller's HOME"
            );
            let xdg_config_home = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "XDG_CONFIG_HOME")
                .and_then(|(_, value)| value.map(PathBuf::from));
            assert_eq!(
                xdg_config_home.as_deref(),
                Some(launch_home.join(".config").as_path()),
                "the launch must still run Amp on the operator's own configuration"
            );
        }
    }
}
