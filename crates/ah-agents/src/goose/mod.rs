// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose session file format support.
//!
//! This module provides:
//! - [`GooseAgent`] for launching Goose through the unified agent executor
//! - [`GooseSessionWriter`] for generating, trimming, and modifying session files
//!
//! # Goose Session Format
//!
//! Current Goose (1.2x+) persists every session into a single SQLite database
//! whose directory is PLATFORM-SPECIFIC (goose resolves it through `etcetera`):
//! ```text
//! unix:    ~/.local/share/goose/sessions/sessions.db
//! Windows: %APPDATA%\Block\goose\data\sessions\sessions.db
//! ```
//! Always derive it from [`ah_core::agent_paths::goose_sessions_dir`] rather
//! than hardcoding either form.
//!
//! [`GooseSessionWriter`] synthesizes a resumable `sessions.db` (schema v15)
//! from an observed event timeline; see [`session_writer`] for the schema and
//! `content_json` block shapes. Older per-session `*.jsonl` files are a legacy
//! import format still parsed by the read watcher for backwards compatibility.
//!
//! # Line 1 - Header
//!
//! ```json
//! {
//!   "working_dir": "/path/to/project",
//!   "description": "Session started at 2025-06-25",
//!   "message_count": 12,
//!   "total_tokens": 4523,
//!   "model": "claude-3-5-sonnet-20241022",
//!   "provider": "anthropic",
//!   "session_id": "abc123-def456",
//!   "created": 1719324750.123
//! }
//! ```
//!
//! # Message Entries (Lines 2+)
//!
//! Each subsequent line is a message with role, content blocks, and timestamp:
//!
//! ```json
//! {"role": "user", "content": [{"type": "text", "text": "List files"}], "created": 1719324751.0}
//! {"role": "assistant", "content": [{"type": "text", "text": "I'll list the files."}, {"type": "toolRequest", "id": "tc_001", "tool_name": "developer__shell", "arguments": {"command": "ls -la"}}], "created": 1719324752.0}
//! {"role": "assistant", "content": [{"type": "toolResponse", "id": "tc_001", "tool_name": "developer__shell", "content": "total 8\ndrwxr-xr-x ..."}], "created": 1719324753.0}
//! ```
//!
//! # Content Block Types
//!
//! - `text`: Plain text content
//! - `toolRequest`: Tool invocation request with id, tool_name, and arguments
//! - `toolResponse`: Tool execution result with id, tool_name, and content
//!
//! # Tool Name Mapping
//!
//! Agent Harbor tools are mapped to Goose-specific tool names:
//! - Bash -> developer__shell
//! - Read -> developer__text_editor
//! - Write -> developer__text_editor
//! - Edit -> developer__text_editor
//! - Grep -> developer__text_editor
//! - Glob -> developer__text_editor
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::goose::GooseSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = GooseSessionWriter::new();
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::Goose, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSONL", content.len());
//! ```
//!
//! # References
//!
//! - Goose project: https://github.com/block/goose
//! - Session format based on reverse engineering of Goose session files

use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use ah_core::agent_paths::{
    GOOSE_PATH_ROOT_ENV_VAR, goose_data_dir, goose_isolated_home_env, goose_logs_dir,
    goose_sessions_db_path, goose_sessions_dir,
};
use ah_domain_types::OutputFormat;
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info};

mod session_writer;

pub use session_writer::{
    GOOSE_SCHEMA_VERSION, GooseContentBlock, GooseHeader, GooseMessage, GooseSessionWriter,
    goose_session_id, map_tool_name_to_goose,
};

const DEFAULT_OPENAI_BASE_PATH: &str = "v1/chat/completions";

/// Mark an isolated Goose store as already configured, so an interactive launch
/// starts a session instead of goose's first-run onboarding wizard.
///
/// Load-bearing since goose 1.41. Verified first-hand under a PTY on Windows
/// against goose 1.41.0 driven through `ah agent record`:
///
/// * With **no** `config.yaml` under the store, an interactive goose paints
///   "Welcome to goose! Let's get you set up.", then the "Share anonymous usage
///   data to help improve goose?" consent select, then "How would you like to set
///   up your provider?". It never reaches the composer, never opens
///   `sessions.db`, and exits 1 when the wizard is not answered. `GOOSE_PROVIDER`
///   / `GOOSE_MODEL` in the environment do NOT suppress it, and neither does
///   `GOOSE_TELEMETRY_OFF=1` — that variable overrides the effective telemetry
///   setting, not the first-run wizard that asks for it.
/// * With a `config.yaml` present, the same launch goes straight to
///   "goose is ready" with the `>` composer mounted and creates `sessions.db`.
///   Reproduced with a file carrying only an unrelated key, so it is the file's
///   existence — not any single setting — that ends first-run.
/// * A non-interactive `goose run` never showed the wizard on either arm, which
///   is why this only surfaced on the native-TUI path.
///
/// The keys written are goose's own configuration names (the same ones
/// `goose configure` persists), so the file states the truth about the launch
/// rather than merely existing: the provider/model this store is pinned to, and
/// an explicit opt-out from telemetry.
///
/// Existing configuration is never overwritten — a store that has already been
/// configured is past first-run by definition.
pub fn write_goose_first_run_config(
    config_path: &Path,
    provider: &str,
    model: &str,
) -> std::io::Result<()> {
    if config_path.exists() {
        return Ok(());
    }
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let config = serde_yaml::to_string(&serde_yaml::Value::Mapping(
        [
            ("GOOSE_PROVIDER", serde_yaml::Value::from(provider)),
            ("GOOSE_MODEL", serde_yaml::Value::from(model)),
            ("GOOSE_TELEMETRY_ENABLED", serde_yaml::Value::from(false)),
        ]
        .into_iter()
        .map(|(key, value)| (serde_yaml::Value::from(key), value))
        .collect(),
    ))
    .map_err(std::io::Error::other)?;
    std::fs::write(config_path, config)
}

/// Unified executor for Block's Goose CLI.
pub struct GooseAgent {
    binary_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenAiEndpoint {
    host: String,
    base_path: String,
    base_url: String,
}

impl GooseAgent {
    pub fn new() -> Self {
        // Honor the AH_GOOSE_BINARY override first (the multi-version test
        // matrix pins a specific installed build this way, exactly like
        // claude/codex/opencode/grok). Only when nothing is resolved do we fall
        // back to a plain `goose` PATH lookup.
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Goose);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("goose")
                .ok()
                .and_then(|p| p.to_str().map(ToOwned::to_owned))
                .unwrap_or(resolved.path),
            _ => resolved.path,
        };

        Self { binary_path }
    }

    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let version_regex = Regex::new(r"v?(\d+\.\d+\.\d+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {e}"))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            Ok(AgentVersion {
                version: caps[1].to_string(),
                commit: None,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {output}"
            )))
        }
    }

    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        // Platform-aware: on Windows goose's store is NOT the XDG layout — see
        // `ah_core::agent_paths` for goose's own `etcetera` resolution.
        for dir in [
            self.config_dir(&config.home_dir),
            goose_sessions_dir(&config.home_dir),
            goose_logs_dir(&config.home_dir),
        ] {
            tokio::fs::create_dir_all(&dir).await.map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to create Goose directory {:?}: {e}",
                    dir
                ))
            })?;
        }

        if config.copy_credentials {
            if let Some(system_home) = ah_core::resolve_real_user_home() {
                if system_home != config.home_dir {
                    if let Err(e) = crate::credentials::copy_files(
                        &self.credential_paths(),
                        &system_home,
                        &config.home_dir,
                    )
                    .await
                    {
                        debug!("Failed to copy Goose credentials/config: {e}");
                    }
                }
            }
        }

        Ok(())
    }

    fn config_env(config: &AgentLaunchConfig, key: &str) -> Option<String> {
        config
            .env_vars
            .iter()
            .rev()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value.clone())
            .filter(|value| !value.trim().is_empty())
    }

    fn process_env(key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|value| !value.trim().is_empty())
    }

    fn config_or_process_env(config: &AgentLaunchConfig, key: &str) -> Option<String> {
        Self::config_env(config, key).or_else(|| Self::process_env(key))
    }

    /// Whether the caller asked Goose to keep its native session store on disk
    /// (via `AH_PRESERVE_NATIVE_SESSION_FILES`). Used by the AHR session-file
    /// agreement harness so a non-interactive run still writes `sessions.db`.
    fn preserve_native_session_files_requested(config: &AgentLaunchConfig) -> bool {
        Self::config_or_process_env(config, "AH_PRESERVE_NATIVE_SESSION_FILES")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false)
    }

    fn api_key(config: &AgentLaunchConfig) -> Option<String> {
        config
            .credential_for_var_in_roles(
                &[crate::llm_credentials::OPENAI_API_KEY_ROLE],
                "OPENAI_API_KEY",
            )
            .or_else(|| {
                config
                    .api_key
                    .is_none()
                    .then(|| Self::config_env(config, "OPENAI_API_KEY"))
                    .flatten()
            })
            .or_else(|| {
                config.api_key.is_none().then(|| Self::process_env("OPENAI_API_KEY")).flatten()
            })
    }

    pub(crate) fn native_setting(config: &AgentLaunchConfig, key: &str) -> Option<String> {
        let path = config.home_dir.join(".config/goose/config.yaml");
        let path = if path.exists() || !config.copy_credentials {
            path
        } else {
            ah_core::resolve_real_user_home()?.join(".config/goose/config.yaml")
        };
        let text = std::fs::read_to_string(path).ok()?;
        let value: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
        value
            .get(key)?
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    }

    pub(crate) fn provider(config: &AgentLaunchConfig, has_openai_config: bool) -> Option<String> {
        Self::config_env(config, "GOOSE_PROVIDER")
            .or_else(|| Self::process_env("GOOSE_PROVIDER"))
            .or_else(|| Self::native_setting(config, "GOOSE_PROVIDER"))
            .or_else(|| has_openai_config.then(|| "openai".to_string()))
    }

    /// The model Goose is told to use: a requested one, or one the user already
    /// configured for Goose. With neither, Goose keeps the default of its
    /// provider (specs/Model-Selection.md).
    fn model(config: &AgentLaunchConfig) -> Option<String> {
        config
            .model
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| Self::config_env(config, "GOOSE_MODEL"))
            .or_else(|| Self::process_env("GOOSE_MODEL"))
            .or_else(|| Self::native_setting(config, "GOOSE_MODEL"))
    }

    fn has_config_openai_env(config: &AgentLaunchConfig) -> bool {
        config.api_server.is_some()
            || config.api_key.is_some()
            || [
                "OPENAI_HOST",
                "OPENAI_BASE_PATH",
                "OPENAI_BASE_URL",
                "OPENAI_API_BASE",
            ]
            .iter()
            .any(|key| Self::config_env(config, key).is_some())
    }

    fn openai_endpoint(config: &AgentLaunchConfig) -> AgentResult<Option<OpenAiEndpoint>> {
        if let Some(api_server) =
            config.api_server.as_ref().filter(|value| !value.trim().is_empty())
        {
            return Self::split_openai_endpoint(api_server).map(Some);
        }

        if let Some(host) = Self::config_or_process_env(config, "OPENAI_HOST") {
            return Self::endpoint_from_host_and_path(
                &host,
                Self::config_or_process_env(config, "OPENAI_BASE_PATH"),
            )
            .map(Some);
        }

        if let Some(base_url) = Self::config_or_process_env(config, "OPENAI_BASE_URL")
            .or_else(|| Self::config_or_process_env(config, "OPENAI_API_BASE"))
        {
            return Self::split_openai_endpoint(&base_url).map(Some);
        }

        Ok(None)
    }

    fn endpoint_from_host_and_path(
        host: &str,
        base_path: Option<String>,
    ) -> AgentResult<OpenAiEndpoint> {
        let parsed = Self::split_openai_endpoint(host)?;
        let base_path =
            base_path.as_deref().map(Self::normalize_base_path).unwrap_or(parsed.base_path);
        let base_url = format!("{}/{}", parsed.host.trim_end_matches('/'), base_path);

        Ok(OpenAiEndpoint {
            host: parsed.host,
            base_path,
            base_url,
        })
    }

    fn split_openai_endpoint(raw: &str) -> AgentResult<OpenAiEndpoint> {
        let url = reqwest::Url::parse(raw.trim()).map_err(|e| {
            AgentError::ConfigurationError(format!("Invalid OpenAI endpoint URL {raw:?}: {e}"))
        })?;
        let host_name = url.host_str().ok_or_else(|| {
            AgentError::ConfigurationError(format!("OpenAI endpoint URL has no host: {raw:?}"))
        })?;

        let mut host = format!("{}://{}", url.scheme(), host_name);
        if let Some(port) = url.port() {
            host.push(':');
            host.push_str(&port.to_string());
        }

        let base_path = Self::normalize_base_path(url.path());
        let base_url = format!("{}/{}", host.trim_end_matches('/'), base_path);

        Ok(OpenAiEndpoint {
            host,
            base_path,
            base_url,
        })
    }

    fn normalize_base_path(path: &str) -> String {
        let trimmed = path.trim().trim_start_matches('/').trim_end_matches('/');

        if trimmed.is_empty() {
            DEFAULT_OPENAI_BASE_PATH.to_string()
        } else if trimmed == "v1" || trimmed.ends_with("/v1") {
            format!("{trimmed}/chat/completions")
        } else {
            trimmed.to_string()
        }
    }
}

impl Default for GooseAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for GooseAgent {
    fn name(&self) -> &'static str {
        "goose"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = crate::binary_resolver::agent_command(&self.binary_path);
        command.arg("--version");
        let output =
            crate::installed_version::detect_version_output(command, &self.binary_path).await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let version_output = if !stdout.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Self::parse_version(&version_output)
    }

    async fn prepare_launch(&self, config: AgentLaunchConfig) -> AgentResult<Command> {
        info!(
            "Preparing Goose launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        self.prepare_session_home(&config).await?;

        // A resumed launch continues the session its fork seeded: import it
        // into the session store goose runs with (always under
        // `config.home_dir`, see the isolation below), where
        // `--resume --session-id <id>` finds it (`crate::resumed_session`).
        if let Some(source) = crate::resumed_session::seeded_session_file(&config)? {
            let source = source.as_path();
            let store = goose_sessions_db_path(&config.home_dir);
            let session_id = crate::resumed_session::carry_goose_session(source, &store)?;
            info!(
                session_id,
                store = %store.display(),
                "Carried the resumed goose session into its session store"
            );
        }

        let non_interactive = config.output_config.non_interactive || !config.interactive;
        let prompt = config.prompt.clone().unwrap_or_default();
        if non_interactive && prompt.trim().is_empty() {
            return Err(AgentError::ConfigurationError(
                "Goose non-interactive launch requires a prompt".to_string(),
            ));
        }

        let openai_endpoint = Self::openai_endpoint(&config)?;
        let api_key = Self::api_key(&config);
        let has_openai_config =
            Self::has_config_openai_env(&config) || openai_endpoint.is_some() || api_key.is_some();
        let provider = Self::provider(&config, has_openai_config);
        let model = Self::model(&config);

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        cmd.env("GOOSE_WORKING_DIR", &config.working_dir);
        cmd.env(
            "GOOSE_MODE",
            if config.unrestricted {
                "auto"
            } else {
                "approve"
            },
        );
        cmd.current_dir(&config.working_dir);

        if let Some(endpoint) = &openai_endpoint {
            cmd.env("OPENAI_HOST", &endpoint.host);
            cmd.env("OPENAI_BASE_PATH", &endpoint.base_path);
            cmd.env("OPENAI_BASE_URL", &endpoint.base_url);
            cmd.env("OPENAI_API_BASE", &endpoint.base_url);
        }

        if let Some(api_key) = &api_key {
            cmd.env("OPENAI_API_KEY", api_key);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }
        // The resolved pair includes explicit AH choices, which outrank env.
        if let Some(provider) = &provider {
            cmd.env("GOOSE_PROVIDER", provider);
        }
        if let Some(model) = &model {
            cmd.env("GOOSE_MODEL", model);
        }

        // State isolation is an invariant of `AgentLaunchConfig::home_dir`, not
        // an optional caller hint. Apply it after generic overrides so an
        // inherited or forwarded XDG/APPDATA value cannot redirect Goose back
        // into the developer's profile. Goose 1.28 checks GOOSE_PATH_ROOT before
        // every one of these variables, so it must be removed as well.
        for (key, value) in goose_isolated_home_env(&config.home_dir) {
            cmd.env(key, value);
        }
        cmd.env_remove(GOOSE_PATH_ROOT_ENV_VAR);

        if non_interactive || !prompt.trim().is_empty() {
            cmd.arg("run");
            cmd.arg("--no-profile");
            cmd.arg("--with-builtin").arg("developer");

            if non_interactive {
                // By default a non-interactive `goose run` is executed with
                // `--no-session` so automated runs leave no persisted session
                // store behind. The AHR session-file agreement harness, however,
                // needs Goose's native `sessions.db` to compare against the AHR
                // event stream, so it requests preservation via
                // `AH_PRESERVE_NATIVE_SESSION_FILES`. When that is set we keep the
                // session persisted (omit `--no-session`) so the SQLite session
                // store is written to `ah_core::agent_paths::goose_sessions_dir`
                // under the isolated home (platform-specific: XDG on unix,
                // `%APPDATA%\Block\goose\data\sessions` on Windows).
                //
                // A resumed launch continues a stored session (`--resume`), which
                // goose refuses together with `--no-session`.
                if Self::preserve_native_session_files_requested(&config) {
                    debug!(
                        "Goose: AH_PRESERVE_NATIVE_SESSION_FILES set — persisting native session store"
                    );
                } else if config.resumed_session_file.is_some()
                    || config.passthrough_args.iter().any(|arg| arg == "--resume" || arg == "-r")
                {
                    debug!("Goose: resuming a stored session — persisting native session store");
                } else {
                    cmd.arg("--no-session");
                }
            } else {
                cmd.arg("--interactive");
            }

            if let Some(provider) = &provider {
                cmd.arg("--provider").arg(provider);
            }
            if let Some(model) = &model {
                cmd.arg("--model").arg(model);
            }

            match config.output_config.output_format {
                OutputFormat::Json => {
                    cmd.arg("--output-format").arg("json");
                }
                OutputFormat::StreamJson => {
                    cmd.arg("--output-format").arg("stream-json");
                }
                OutputFormat::Text | OutputFormat::BasicText => {
                    cmd.arg("--output-format").arg("text");
                }
            }

            cmd.arg("--text").arg(prompt);
        } else {
            cmd.arg("session");
        }

        // Shared Agent Configuration's launch arguments
        // (`crate::agent_config`: `agents.goose.builtin-extensions` is one
        // `--with-builtin <name>` each), options of either subcommand, before
        // the operator's own.
        cmd.args(&config.agent_config_args);
        // The operator's arguments after `--`, verbatim, as options of the
        // `run` / `session` subcommand chosen above.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        if non_interactive {
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        } else {
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }

        debug!("Goose command prepared successfully");
        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::Goose,
                &mut cmd,
            )
            .await?;
        // Last: the agent starts from a cleared environment plus the base
        // allowlist and what the launch set above (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, "goose");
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
        Ok(child)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        vec![
            PathBuf::from(".config/goose/config.yaml"),
            PathBuf::from(".config/goose/secrets.yaml"),
            PathBuf::from(".config/goose/profiles.yaml"),
        ]
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
            if let Some(value) = Self::process_env(key) {
                return Ok(Some(value));
            }
        }

        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("goose-session.tar.gz");
        export_directory(&data_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        import_directory(session_archive, &self.state_dir(home_dir)).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if trimmed.contains("developer__") || trimmed.contains("tool") {
                events.push(AgentEvent::ToolUse {
                    tool_name: "unknown".to_string(),
                    arguments: serde_json::json!({}),
                });
            } else if trimmed.contains("error") || trimmed.contains("Error") {
                events.push(AgentEvent::Error {
                    message: trimmed.to_string(),
                });
            } else {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".config/goose")
    }

    /// Goose's data directory inside `home`.
    ///
    /// Platform-specific: `<home>/.local/share/goose` on unix,
    /// `<home>/AppData/Roaming/Block/goose/data` on Windows. Both come from the
    /// single shared derivation in [`ah_core::agent_paths`], which documents
    /// goose's own `etcetera` resolution.
    fn state_dir(&self, home: &Path) -> PathBuf {
        goose_data_dir(home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle};
    use std::collections::HashMap;
    use tempfile::TempDir;
    use uuid::Uuid;

    fn test_config(home: &Path, work: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig {
            prompt: Some("write a file".to_string()),
            home_dir: home.to_path_buf(),
            interactive: false,
            api_server: Some("http://127.0.0.1:12345/v1".to_string()),
            api_key: Some("test-key".to_string()),
            api_key_is_placeholder: false,
            mcp_servers: Vec::new(),
            env_vars: Vec::new(),
            working_dir: work.to_path_buf(),
            copy_credentials: false,
            unrestricted: true,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            model: Some("gpt-4o".to_string()),
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig {
                output_format: OutputFormat::Text,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: true,
            },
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
            allowed_tools: None,
        }
    }

    fn command_args(cmd: &Command) -> Vec<String> {
        cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    fn command_envs(cmd: &Command) -> HashMap<String, String> {
        cmd.as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                Some((
                    key.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect()
    }

    fn write_test_log(test_name: &str, content: &str) -> PathBuf {
        let log_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/goose-launch");
        std::fs::create_dir_all(&log_dir).expect("create Goose launch test log directory");
        let path = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&path, content).expect("write Goose launch test log");
        path
    }

    fn test_log_hint(path: &Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", path.display())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_parse_version() {
        let version = GooseAgent::parse_version("goose 1.23.2").unwrap();
        assert_eq!(version.version, "1.23.2");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_splits_openai_base_url_for_goose_env() {
        let endpoint = GooseAgent::split_openai_endpoint("http://127.0.0.1:12345/v1").unwrap();
        assert_eq!(endpoint.host, "http://127.0.0.1:12345");
        assert_eq!(endpoint.base_path, "v1/chat/completions");
        assert_eq!(
            endpoint.base_url,
            "http://127.0.0.1:12345/v1/chat/completions"
        );

        let endpoint =
            GooseAgent::split_openai_endpoint("https://proxy.example.test/api/openai/v1").unwrap();
        assert_eq!(endpoint.host, "https://proxy.example.test");
        assert_eq!(endpoint.base_path, "api/openai/v1/chat/completions");
    }

    #[test]
    #[serial_test::serial(env)]
    fn goose_selects_no_model_unless_one_was_requested_or_configured() {
        let _model = crate::test_support::EnvVarGuard::remove("GOOSE_MODEL");
        let _provider = crate::test_support::EnvVarGuard::remove("GOOSE_PROVIDER");
        let home = tempfile::tempdir().unwrap();
        let log = home.path().join("goose-policy.log");
        std::fs::write(&log, "provider pairing and explicit precedence").unwrap();
        let config = AgentLaunchConfig::new(home.path()).copy_credentials(false);
        assert_eq!(GooseAgent::model(&config), None);
        let config = config.env("GOOSE_PROVIDER", "anthropic");
        assert_eq!(
            GooseAgent::model(&config),
            None,
            "a provider alone does not choose a model"
        );
        let config = config.env("GOOSE_MODEL", "user-model");
        assert_eq!(GooseAgent::model(&config).as_deref(), Some("user-model"));
        let config = config.model("explicit-model");
        assert_eq!(
            GooseAgent::model(&config).as_deref(),
            Some("explicit-model")
        );
    }

    /// A resumed launch imports the seeded session into the session store
    /// goose runs with, beside the store's other sessions, and runs `goose
    /// run --resume` without `--no-session`, which goose refuses with it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_resumed_launch_carries_the_seeded_session_and_persists_it() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let seeded = work.path().join("seeded.db");
        {
            let conn = rusqlite::Connection::open(&seeded).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                     created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, \
                     updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
                 CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, \
                     session_id TEXT NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL, \
                     created_timestamp INTEGER NOT NULL);
                 INSERT INTO sessions (id, working_dir) VALUES ('20261018_1000000007', '/w');
                 INSERT INTO messages (session_id, role, content_json, created_timestamp) \
                     VALUES ('20261018_1000000007', 'user', '[]', 1);",
            )
            .unwrap();
        }
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.passthrough_args = vec![
            "--resume".to_string(),
            "--session-id".to_string(),
            "20261018_1000000007".to_string(),
        ];
        config.resumed_session_file = Some(seeded);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(!args.contains(&"--no-session".to_string()), "{args:?}");
        assert!(args.contains(&"--resume".to_string()), "{args:?}");
        let store = goose_sessions_db_path(home.path());
        let conn = rusqlite::Connection::open(store).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE session_id = '20261018_1000000007'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    /// Agent-config launch arguments reach `goose run` (regression: the
    /// launcher dropped them, so `agents.goose.builtin-extensions` was
    /// reported delivered and never passed).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_prepare_launch_passes_agent_config_args() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.agent_config_args = vec!["--with-builtin".to_string(), "memory".to_string()];

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(
            args.windows(2).any(|w| w == ["--with-builtin", "memory"]),
            "{args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--with-builtin", "developer"]),
            "{args:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_prepare_launch_openai_noninteractive_flags_and_env() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();

        let cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        let args = command_args(&cmd);
        let envs = command_envs(&cmd);

        assert_eq!(args.first().map(String::as_str), Some("run"));
        assert!(args.windows(2).any(|w| w == ["--text", "write a file"]));
        assert!(args.contains(&"--no-session".to_string()));
        assert!(args.contains(&"--no-profile".to_string()));
        assert!(args.windows(2).any(|w| w == ["--with-builtin", "developer"]));
        assert!(args.windows(2).any(|w| w == ["--provider", "openai"]));
        assert!(args.windows(2).any(|w| w == ["--model", "gpt-4o"]));
        assert!(args.windows(2).any(|w| w == ["--output-format", "text"]));

        assert_eq!(
            envs.get("OPENAI_HOST").map(String::as_str),
            Some("http://127.0.0.1:12345")
        );
        assert_eq!(
            envs.get("OPENAI_BASE_PATH").map(String::as_str),
            Some("v1/chat/completions")
        );
        assert_eq!(
            envs.get("OPENAI_API_KEY").map(String::as_str),
            Some("test-key")
        );
        assert_eq!(
            envs.get("GOOSE_PROVIDER").map(String::as_str),
            Some("openai")
        );
        assert_eq!(envs.get("GOOSE_MODEL").map(String::as_str), Some("gpt-4o"));
        assert_eq!(envs.get("GOOSE_MODE").map(String::as_str), Some("auto"));
        assert_eq!(
            envs.get("AH_AGENT_WORKING_DIR").map(String::as_str),
            Some(work.path().to_str().unwrap())
        );

        assert!(home.path().join(".config/goose").is_dir());
        // The session store and log directories are PLATFORM-SPECIFIC (goose
        // resolves them through `etcetera`), so assert against the single
        // shared derivation rather than a hardcoded XDG path — on Windows the
        // XDG path is a directory goose never reads.
        assert!(
            goose_sessions_dir(home.path()).is_dir(),
            "missing {}",
            goose_sessions_dir(home.path()).display()
        );
        assert!(
            goose_logs_dir(home.path()).is_dir(),
            "missing {}",
            goose_logs_dir(home.path()).display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn placeholder_api_key_preserves_operator_key_in_goose_environment() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.api_key = Some("ah-proxy-managed".to_string());
        config.api_key_is_placeholder = true;
        config.env_vars.push(("OPENAI_API_KEY".to_string(), "operator-key".to_string()));

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs = command_envs(&cmd);
        assert_eq!(
            envs.get("OPENAI_API_KEY").map(String::as_str),
            Some("operator-key")
        );
        assert!(envs.values().all(|value| value != "ah-proxy-managed"));
    }

    /// REGRESSION: Goose 1.28 prefers `GOOSE_PATH_ROOT`, then resolves its
    /// platform directories from XDG on unix or APPDATA on Windows. Any one of
    /// those inherited host values could bypass an isolated `HOME` and mutate
    /// the developer's real `sessions.db`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_prepare_launch_isolates_every_state_root() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.env_vars = [
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "APPDATA",
            "LOCALAPPDATA",
            GOOSE_PATH_ROOT_ENV_VAR,
        ]
        .into_iter()
        .map(|key| (key.to_string(), format!("/developer/state/{key}")))
        .collect();

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs = command_envs(&cmd);
        let expected = goose_isolated_home_env(home.path())
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string_lossy().into_owned()))
            .collect::<HashMap<_, _>>();
        let removed_path_root = cmd
            .as_std()
            .get_envs()
            .any(|(key, value)| key == GOOSE_PATH_ROOT_ENV_VAR && value.is_none());
        let log_path = write_test_log(
            "isolates-every-state-root",
            &format!(
                "home={}\nexpected={expected:#?}\nactual={envs:#?}\n\
                 goose_path_root_removed={removed_path_root}\n",
                home.path().display()
            ),
        );
        let hint = test_log_hint(&log_path);

        for (key, expected_value) in expected {
            assert_eq!(
                envs.get(&key),
                Some(&expected_value),
                "Goose launch retained a host override for {key}; {hint}"
            );
        }
        assert!(
            removed_path_root,
            "Goose's highest-precedence path override was not removed; {hint}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_prepare_launch_interactive_prompt_uses_tui_session_flags() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.interactive = true;
        config.output_config.non_interactive = false;

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert_eq!(args.first().map(String::as_str), Some("run"));
        assert!(args.contains(&"--interactive".to_string()));
        assert!(!args.contains(&"--no-session".to_string()));
        assert!(args.windows(2).any(|w| w == ["--text", "write a file"]));
        assert!(args.windows(2).any(|w| w == ["--with-builtin", "developer"]));
        assert!(args.windows(2).any(|w| w == ["--provider", "openai"]));
        assert!(args.windows(2).any(|w| w == ["--model", "gpt-4o"]));
        assert!(args.windows(2).any(|w| w == ["--output-format", "text"]));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_prepare_launch_accepts_openai_host_and_base_path_env() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.api_server = None;
        config.env_vars = vec![
            (
                "OPENAI_HOST".to_string(),
                "http://127.0.0.1:23456".to_string(),
            ),
            (
                "OPENAI_BASE_PATH".to_string(),
                "custom/v1/chat/completions".to_string(),
            ),
        ];

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs = command_envs(&cmd);

        assert_eq!(
            envs.get("OPENAI_HOST").map(String::as_str),
            Some("http://127.0.0.1:23456")
        );
        assert_eq!(
            envs.get("OPENAI_BASE_PATH").map(String::as_str),
            Some("custom/v1/chat/completions")
        );
        assert_eq!(
            envs.get("GOOSE_PROVIDER").map(String::as_str),
            Some("openai")
        );
    }

    /// A non-interactive launch that resumes a stored session (`goose run
    /// --resume --session-id <id>`, the session forker's resume arguments)
    /// keeps the session store: goose refuses `--resume` with `--no-session`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_noninteractive_resume_omits_no_session() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.passthrough_args = vec![
            "--resume".to_string(),
            "--session-id".to_string(),
            "20261018_1000000007".to_string(),
        ];

        let args = command_args(&agent.prepare_launch(config).await.unwrap());

        assert!(!args.contains(&"--no-session".to_string()), "{args:?}");
        assert!(args.contains(&"--resume".to_string()), "{args:?}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_prepare_launch_rejects_noninteractive_without_prompt() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GooseAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.prompt = None;

        let err = agent.prepare_launch(config).await.unwrap_err();
        assert!(matches!(err, AgentError::ConfigurationError(_)));
    }
}
