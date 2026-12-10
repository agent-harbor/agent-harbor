// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode agent implementation.
//!
//! OpenCode is an open-source AI coding assistant CLI tool with TUI and headless server
//! capabilities, supporting multiple AI providers and custom agents.
//!
//! - **Website**: <https://opencode.dev/>
//! - **Documentation**: <https://docs.opencode.dev/>
//! - **GitHub**: <https://github.com/opencode-ai/opencode>
//!
//! ## ACP Mode
//!
//! OpenCode supports the Agent Client Protocol (ACP) for programmatic agent-client communication
//! via `opencode acp`. This is the recommended mode for automated integration testing.
//!
//! ## Configuration
//!
//! OpenCode follows the XDG Base Directory Specification on every platform,
//! Windows and macOS included (`ah_core::agent_paths` has the source):
//! - Data: `$XDG_DATA_HOME/opencode/` (defaults to `~/.local/share/opencode/`)
//! - Config: `$XDG_CONFIG_HOME/opencode/` (defaults to `~/.config/opencode/`)
//!
//! Launches into an isolated home set `XDG_DATA_HOME` to `<home>/.local/share`
//! explicitly, so the home-relative paths below are the ones that OpenCode
//! uses there whatever the developer's own `XDG_DATA_HOME` is.
//!
//! Configuration precedence (later overrides earlier):
//! 1. Remote well-known configs (lowest priority)
//! 2. Global user config (`~/.opencode/opencode.jsonc`)
//! 3. Custom config via `--config` flag
//! 4. Project config (`./opencode.jsonc` in working directory)
//! 5. Inline config via `OPENCODE_CONFIG_CONTENT` env var (highest priority)
//!
//! ## References
//!
//! - OpenCode ACP implementation: `vendor/opencode/packages/opencode/src/acp/agent.ts`
//! - Provider configuration: `vendor/opencode/packages/opencode/src/provider/provider.ts`
//! - Config loading: `vendor/opencode/packages/opencode/src/config/config.ts`

use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::{debug, info};

/// Credential paths for OpenCode.
/// These paths are relative to the HOME directory.
///
/// OpenCode follows XDG Base Directory Specification:
/// - Data: `$XDG_DATA_HOME/opencode/` (defaults to `~/.local/share/opencode/`)
/// - Config: `$XDG_CONFIG_HOME/opencode/` (defaults to `~/.config/opencode/`)
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        // Authentication file containing API keys and OAuth tokens
        ah_core::agent_paths::opencode_data_dir_relative().join("auth.json"),
    ]
}

/// Config paths for OpenCode.
/// These paths are relative to the HOME directory.
pub fn config_paths() -> Vec<PathBuf> {
    vec![
        // Current XDG global configuration files.
        PathBuf::from(".config/opencode/opencode.jsonc"),
        PathBuf::from(".config/opencode/.opencode.json"),
        PathBuf::from(".config/opencode/opencode.json"),
        // Legacy/global configuration paths documented by OpenCode.
        PathBuf::from(".opencode/opencode.jsonc"),
        PathBuf::from(".opencode.jsonc"),
    ]
}

/// State paths for OpenCode that affect non-interactive model/provider choice.
///
/// OpenCode stores the TUI's recent/favorite model selection in
/// `$XDG_STATE_HOME/opencode/model.json` (defaulting to
/// `$HOME/.local/state/opencode/model.json`). The SQLite database is created
/// and migrated by OpenCode itself; copying this state file is enough to keep
/// isolated smoke launches aligned with the user's normal model selection.
pub fn state_paths() -> Vec<PathBuf> {
    vec![PathBuf::from(".local/state/opencode/model.json")]
}

/// The variable OpenCode reads its whole `auth.json` content from.
///
/// OpenCode 1.19's `Auth.all` returns `JSON.parse(OPENCODE_AUTH_CONTENT)` when
/// the variable is set (and non-empty) and reads
/// `$XDG_DATA_HOME/opencode/auth.json` otherwise; `Auth.set`, which an OAuth
/// refresh calls, still writes that file. Agent Harbor uses it to carry a
/// stored account into a launch that keeps the caller's HOME
/// (specs/Credentials-Management.md § "Stored accounts with the host HOME").
pub use ah_credentials::opencode_login::AUTH_CONTENT_ENV;

/// The environment variables OpenCode reads a provider's API key from, by
/// OpenCode provider id.
///
/// OpenCode takes each provider's key variables from the models.dev catalog
/// (`env` of the provider entry, <https://models.dev/api.json>). Listed are the
/// providers Agent Harbor can name for OpenCode: those its model policy uses
/// and those a stored account can hold.
///
/// `zai-coding-plan` is the member onboarding seals a Z.ai GLM Coding Plan key
/// under (`KeyPlan::opencode_member`), and `zai` the pay-as-you-go Z.ai API;
/// models.dev lists `ZHIPU_API_KEY` for both (checked 2026-11-23,
/// specs/3rd-Party-Agents/Zai-ZCode.md § "OpenCode provider-mapping path").
///
/// `minimax` is the member onboarding seals a MiniMax Token Plan key under;
/// models.dev lists `MINIMAX_API_KEY` for it and for `minimax-coding-plan`,
/// `minimax-cn` and `minimax-cn-coding-plan` (checked 2026-11-25 against
/// OpenCode's models.dev cache, specs/3rd-Party-Agents/MiniMax-Code.md §
/// "OpenCode provider-mapping path").
pub fn provider_env_keys(provider: &str) -> &'static [&'static str] {
    match provider {
        "openai" => &["OPENAI_API_KEY"],
        "anthropic" => &["ANTHROPIC_API_KEY"],
        "google" => &["GOOGLE_GENERATIVE_AI_API_KEY", "GEMINI_API_KEY"],
        "xai" => &["XAI_API_KEY"],
        "openrouter" => &["OPENROUTER_API_KEY"],
        "opencode" => &["OPENCODE_API_KEY"],
        "zai-coding-plan" | "zai" => &["ZHIPU_API_KEY"],
        "minimax" | "minimax-coding-plan" | "minimax-cn" | "minimax-cn-coding-plan" => {
            &["MINIMAX_API_KEY"]
        }
        _ => &[],
    }
}

/// The providers whose key variables ([`provider_env_keys`]) count as an
/// OpenCode provider credential in [`launch_has_provider_credential`]. `zai`
/// shares `zai-coding-plan`'s variable, so it needs no entry of its own.
pub const KEY_VARIABLE_PROVIDERS: &[&str] = &[
    "openai",
    "anthropic",
    "google",
    "xai",
    "openrouter",
    "opencode",
    "zai-coding-plan",
    // The other MiniMax providers share `minimax`'s variable.
    "minimax",
];

/// The warning a one-shot OpenCode launch with no provider credential prints
/// (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast"). Not a
/// refusal: with none, OpenCode 1.19 uses the OpenCode Zen free models, which
/// is a valid setup, but a slow network turn then prints nothing for a long
/// time, which the first fleet matrix measured as "no output in 300 s".
pub const NO_PROVIDER_CREDENTIAL_WARNING: &str = "ah: warning: opencode has no provider \
     credential (checked OPENCODE_AUTH_CONTENT, OpenCode's auth.json and the provider API-key \
     variables); it will use OpenCode Zen free models over the network";

/// Whether an OpenCode launch built from `config` has a provider credential
/// or a provider of its own: `OPENCODE_AUTH_CONTENT` (a projected stored
/// account), an `auth.json` with an entry in the data directory OpenCode
/// reads, a non-placeholder key in one of the providers' key variables
/// ([`provider_env_keys`]), or a configured endpoint (`--llm-api`,
/// `OPENCODE_CONFIG_CONTENT`).
///
/// Provider settings in OpenCode's `opencode.json` files are not inspected,
/// so a configuration that names a provider key there still gets the warning
/// this feeds; it says what was checked.
pub fn launch_has_provider_credential(config: &AgentLaunchConfig) -> bool {
    let launch_env = |key: &str| {
        config
            .env_vars
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(key).ok())
            .filter(|value| !value.trim().is_empty())
    };
    if config.api_server.is_some()
        || launch_env(AUTH_CONTENT_ENV).is_some()
        || launch_env("OPENCODE_CONFIG_CONTENT").is_some()
    {
        return true;
    }
    let has_key = KEY_VARIABLE_PROVIDERS
        .iter()
        .flat_map(|provider| provider_env_keys(provider).iter())
        .any(|key| {
            config.credential_for_var("opencode", key).is_some()
                || launch_env(key).is_some_and(|value| {
                    !crate::llm_credentials::is_known_placeholder_api_key(&value)
                })
        });
    if has_key {
        return true;
    }
    let data_dir = match launch_env("XDG_DATA_HOME") {
        Some(data_home) if !config.uses_isolated_home() => {
            ah_core::agent_paths::opencode_data_dir_under_data_home(Path::new(&data_home))
        }
        _ => config.home_dir.join(ah_core::agent_paths::opencode_data_dir_relative()),
    };
    std::fs::read_to_string(data_dir.join("auth.json"))
        .ok()
        .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
        .and_then(|value| value.as_object().map(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

/// Whether `entry` is one `auth.json` entry as OpenCode decodes it: an `api`
/// key, an `oauth` login or a `wellknown` token.
fn is_native_auth_entry(entry: &serde_json::Value) -> bool {
    let text = |key: &str| entry.get(key).and_then(serde_json::Value::as_str).is_some();
    match entry.get("type").and_then(serde_json::Value::as_str) {
        Some("api") => text("key"),
        Some("oauth") => text("refresh") || text("access"),
        Some("wellknown") => text("key") && text("token"),
        _ => false,
    }
}

/// OpenCode's `auth.json` content for a stored OpenCode account.
///
/// An account stored in OpenCode's own `auth.json` shape keeps its entries.
/// Otherwise the provider keys it holds, in the spellings Agent Harbor's
/// credential store accepts for OpenCode (`OPENAI_API_KEY`,
/// `{"anthropic": {"key": …}}`, `{"providers": {"google": {"api_key": …}}}`,
/// OpenCode's own `OPENCODE_API_KEY`, …), become `{"<provider>": {"type":
/// "api", "key": …}}` entries. `None` when the account holds nothing OpenCode
/// can use.
pub fn auth_content_from_account(
    credentials: &serde_json::Value,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let object = credentials.as_object()?;
    let native: serde_json::Map<_, _> = object
        .iter()
        .filter(|(_, entry)| is_native_auth_entry(entry))
        .map(|(provider, entry)| (provider.clone(), entry.clone()))
        .collect();
    if !native.is_empty() {
        return Some(native);
    }

    let at = |path: &[&str]| {
        let mut value = credentials;
        for key in path {
            value = value.get(key)?;
        }
        value.as_str().map(str::trim).filter(|key| !key.is_empty()).map(str::to_string)
    };
    let first = |paths: &[&[&str]]| paths.iter().find_map(|path| at(path));
    let mut content = serde_json::Map::new();
    for (provider, paths) in [
        (
            "openai",
            &[
                &["OPENAI_API_KEY"][..],
                &["openai", "api_key"],
                &["openai", "apiKey"],
                &["openai", "key"],
                &["providers", "openai", "api_key"],
                &["providers", "openai", "key"],
            ][..],
        ),
        (
            "anthropic",
            &[
                &["ANTHROPIC_API_KEY"][..],
                &["anthropic", "api_key"],
                &["anthropic", "apiKey"],
                &["anthropic", "key"],
                &["providers", "anthropic", "api_key"],
                &["providers", "anthropic", "key"],
            ][..],
        ),
        (
            "google",
            &[
                &["GOOGLE_API_KEY"][..],
                &["GEMINI_API_KEY"],
                &["google", "api_key"],
                &["google", "apiKey"],
                &["google", "key"],
                &["gemini", "api_key"],
                &["gemini", "key"],
                &["providers", "google", "api_key"],
                &["providers", "google", "key"],
            ][..],
        ),
        (
            "opencode",
            &[&["OPENCODE_API_KEY"][..], &["api_key"], &["apiKey"]][..],
        ),
    ] {
        if let Some(key) = first(paths) {
            content.insert(
                provider.to_string(),
                serde_json::json!({"type": "api", "key": key}),
            );
        }
    }
    (!content.is_empty()).then_some(content)
}

/// Whether `content` holds an OAuth login, which OpenCode refreshes by
/// rewriting `auth.json` in its data directory.
pub fn auth_content_has_oauth(content: &serde_json::Map<String, serde_json::Value>) -> bool {
    content
        .values()
        .any(|entry| entry.get("type").and_then(serde_json::Value::as_str) == Some("oauth"))
}

fn snapshot_command_argv(snapshot_cmd: &str) -> AgentResult<(String, Vec<String>)> {
    let mut parts = shell_words::split(snapshot_cmd).map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to parse OpenCode snapshot command {:?}: {}",
            snapshot_cmd, e
        ))
    })?;

    let mut idx = 0;
    while idx < parts.len() {
        if parts[idx] == "2>" {
            parts.drain(idx..parts.len().min(idx + 2));
            break;
        }
        if parts[idx].starts_with("2>") {
            parts.remove(idx);
            break;
        }
        idx += 1;
    }

    if parts.is_empty() {
        return Err(AgentError::ConfigCreationFailed(
            "OpenCode snapshot command is empty".to_string(),
        ));
    }

    let command = parts.remove(0);
    Ok((command, parts))
}

/// Prepare the session's OpenCode data directory.
///
/// This function:
/// 1. Creates the `.local/share/opencode` directory inside `session_home` if it doesn't exist
/// 2. Copies OpenCode credentials from the user's system home directory if `copy_credentials` is true
///    and the credentials haven't already been populated (e.g., by a credential manager)
///
/// OpenCode uses XDG directories, so when `$HOME` is set to the session home, it will
/// automatically look for config in `$HOME/.local/share/opencode/`.
///
/// This is used by `AcpAgent` when launching `opencode-local acp`.
///
/// `session_home` must be an Agent Harbor-managed home
/// ([`AgentLaunchConfig::uses_isolated_home`]). A host-home launch runs
/// OpenCode in the operator's own home, on their own data, configuration and
/// login, and its callers (`OpenCode::prepare_launch`, `AcpAgent`) leave that
/// home as it is.
///
/// A managed home is shared by the agent's sessions and writable by the agent,
/// while this runs outside the agent's sandbox, so the data directory is
/// created with [`crate::managed_home_files::create_dir`]: a symbolic link (or
/// a file) anywhere on the way, at `~/.local` or at `~/.local/share/opencode`
/// say, is refused before anything is written. Such a link used to carry the
/// directory, and the operator's login copied into it, wherever it pointed.
/// The copies go through [`crate::credentials::copy_files`], which refuses a
/// link at the file.
///
/// # Arguments
/// * `session_home` - The session's HOME directory (e.g., `~/.agent-harbor/agents/opencode/`)
/// * `copy_credentials` - Whether to copy credentials from the user's system home
///
/// # Returns
/// Ok(()) on success
pub async fn prepare_session_opencode_home(
    session_home: &Path,
    copy_credentials: bool,
) -> AgentResult<()> {
    let data_dir_relative = ah_core::agent_paths::opencode_data_dir_relative();
    let opencode_data_dir = session_home.join(&data_dir_relative);

    // Create the data directory if it doesn't exist. Every directory on the
    // way is checked even when it exists: `Path::exists` and `create_dir_all`
    // follow links, which is how a planted link carried the writes elsewhere.
    crate::managed_home_files::create_dir(session_home, &data_dir_relative).map_err(|e| {
        AgentError::CredentialCopyFailed(format!(
            "Failed to create OpenCode data directory {:?}: {}",
            opencode_data_dir, e
        ))
    })?;

    // Copy credentials from system home if requested.
    // Always copy fresh credentials to ensure we have the latest tokens (they may have been
    // refreshed in the user's home). This is safe because we're copying FROM the user's
    // credentials TO the session directory, not the other way around.
    if copy_credentials {
        if let Some(system_home) = ah_core::resolve_real_user_home() {
            if system_home != session_home {
                // Copy credentials
                let paths = credential_paths();
                if let Err(e) =
                    crate::credentials::copy_files(&paths, &system_home, session_home).await
                {
                    debug!(
                        "Failed to copy OpenCode credentials (may not exist in system home): {}",
                        e
                    );
                }

                // Also copy config files for consistent behavior
                let config_paths = config_paths();
                if let Err(e) =
                    crate::credentials::copy_files(&config_paths, &system_home, session_home).await
                {
                    debug!(
                        "Failed to copy OpenCode config (may not exist in system home): {}",
                        e
                    );
                }

                let state_paths = state_paths();
                if let Err(e) =
                    crate::credentials::copy_files(&state_paths, &system_home, session_home).await
                {
                    debug!(
                        "Failed to copy OpenCode state (may not exist in system home): {}",
                        e
                    );
                }
            }
        }
    }

    Ok(())
}

/// OpenCode agent executor.
///
/// This executor manages the lifecycle of the OpenCode CLI using the `opencode run`
/// subcommand, which produces terminal output suitable for PTY recording and the
/// session viewer overlay.
///
/// ## Modes
///
/// - **`opencode run`** (default, used by this executor): Non-interactive CLI mode
///   with formatted terminal output. Compatible with the AHR recorder.
/// - **`opencode acp`** (used via `ah opencode --acp`): ACP mode with JSON-RPC 2.0
///   over stdin/stdout. Routes through the ACP agent code path, not this executor.
///
/// ## Environment Variables
///
/// - `OPENCODE_API_KEY` - API key for authentication
/// - `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` - Provider-specific API keys
/// - `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` - Custom API base URLs
/// - `OPENCODE_CONFIG_CONTENT` - Inline JSON config (highest priority)
pub struct OpenCode {
    binary_path: String,
}

impl OpenCode {
    /// Create a new OpenCode agent executor.
    ///
    /// Attempts to find the `opencode` binary in PATH, falling back to `opencode-local`
    /// (the local build from the nix dev shell).
    pub fn new() -> Self {
        // Honor the AH_OPENCODE_BINARY override first (the multi-version test
        // matrix pins a specific installed build this way, exactly like
        // claude/codex/grok). Only when nothing is resolved do we fall back to
        // `opencode` then `opencode-local` (the nix dev shell alias), which the
        // plain PATH lookup inside the resolver doesn't know about.
        let resolved =
            binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Opencode);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("opencode")
                .or_else(|_| which::which("opencode-local"))
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
                .unwrap_or(resolved.path),
            _ => resolved.path,
        };

        Self { binary_path }
    }

    /// The binary this executor launches: the one an `ah opencode` launch
    /// runs, and so the one whose store a continuation import must match
    /// (`opencode_session::schema_template_from_binary`).
    pub fn binary_path(&self) -> &str {
        &self.binary_path
    }

    /// Parse version from `opencode --version` output.
    ///
    /// Expected formats:
    /// - "opencode X.Y.Z"
    /// - "X.Y.Z"
    /// - "vX.Y.Z"
    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        // Match version patterns like "0.6.3", "v0.6.3", "opencode 0.6.3"
        let version_regex = Regex::new(r"v?(\d+\.\d+\.\d+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {}", e))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            let version = caps[1].to_string();
            Ok(AgentVersion {
                version,
                commit: None,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {}",
                output
            )))
        }
    }

    /// Install a snapshot plugin into the workspace's `.opencode/plugin/` directory.
    ///
    /// This creates a TypeScript plugin that hooks into `tool.execute.after` events
    /// to trigger filesystem snapshots after each tool execution, matching the
    /// PostToolUse mechanism used by Claude Code and Codex.
    async fn install_snapshot_plugin(
        &self,
        working_dir: &Path,
        snapshot_cmd: &str,
    ) -> AgentResult<()> {
        let plugin_dir = working_dir.join(".opencode/plugin");
        fs::create_dir_all(&plugin_dir).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create OpenCode plugin directory {:?}: {}",
                plugin_dir, e
            ))
        })?;

        let (snapshot_bin, snapshot_args) = snapshot_command_argv(snapshot_cmd)?;
        let snapshot_bin_json = serde_json::to_string(&snapshot_bin).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to encode OpenCode snapshot command: {}",
                e
            ))
        })?;
        let snapshot_args_json = serde_json::to_string(&snapshot_args).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to encode OpenCode snapshot arguments: {}",
                e
            ))
        })?;

        // The plugin runs the snapshot command after each tool execution.
        // Invoke it with structured argv and ignored stdio instead of a shell
        // template so labels are not subject to shell parsing and hook output
        // never leaks into OpenCode's TUI.
        let plugin_content = format!(
            r#"import {{ spawn }} from "node:child_process"
import type {{ Plugin }} from "@opencode-ai/plugin"

const snapshotCommand = {snapshot_bin_json}
const snapshotArgs = {snapshot_args_json}

function runSnapshot(label: string): Promise<void> {{
  return new Promise((resolve) => {{
    const child = spawn(snapshotCommand, [...snapshotArgs, "--label", label], {{
      stdio: "ignore",
    }})
    child.once("error", () => resolve())
    child.once("close", () => resolve())
  }})
}}

const plugin: Plugin = async () => {{
  return {{
    "tool.execute.after": async (toolInput, _output) => {{
      try {{
        const label = `shim-tool-result-${{toolInput.tool}}:${{toolInput.callID}}`
        await runSnapshot(label)
      }} catch {{
        // Suppress errors — snapshot is best-effort
      }}
    }},
  }}
}}

export default plugin
"#
        );

        let plugin_path = plugin_dir.join("ah-snapshot.ts");
        fs::write(&plugin_path, plugin_content).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write OpenCode snapshot plugin {:?}: {}",
                plugin_path, e
            ))
        })?;

        debug!("Installed OpenCode snapshot plugin at {:?}", plugin_path);
        Ok(())
    }

    /// Import the seeded session in `source` (a fork's `opencode.db`) with
    /// `opencode import`, run as `agent_cmd` would run opencode — the same
    /// binary, environment and working directory — so it lands in the store,
    /// project and directory the agent resumes it from, through opencode's own
    /// schema, migrations and locking. Returns the session's ID.
    async fn import_resumed_session(
        &self,
        agent_cmd: &tokio::process::Command,
        source: &Path,
    ) -> AgentResult<String> {
        const IMPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
        let failed = |message: String| {
            AgentError::SessionImportFailed(format!(
                "cannot resume the seeded session: opencode import {message}"
            ))
        };
        let (session_id, document) = crate::resumed_session::opencode_import_document(source)?;
        let mut file = tempfile::Builder::new()
            .prefix("ah-opencode-resume-")
            .suffix(".json")
            .tempfile()
            .map_err(|error| failed(format!("could not stage its input: {error}")))?;
        serde_json::to_writer(&mut file, &document)
            .map_err(|error| failed(format!("could not stage its input: {error}")))?;

        let mut import = crate::binary_resolver::agent_command(&self.binary_path);
        let agent_std = agent_cmd.as_std();
        for (key, value) in agent_std.get_envs() {
            match value {
                Some(value) => import.env(key, value),
                None => import.env_remove(key),
            };
        }
        if let Some(dir) = agent_std.get_current_dir() {
            import.current_dir(dir);
        }
        import
            .arg("import")
            .arg(file.path())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(IMPORT_TIMEOUT, import.output())
            .await
            .map_err(|_| failed(format!("did not finish within {IMPORT_TIMEOUT:?}")))?
            .map_err(|error| failed(format!("could not run: {error}")))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        // `opencode import` reports a file it cannot read on stdout with a
        // zero exit status, so success is its confirmation line.
        if !output.status.success() || !stdout.contains(&format!("Imported session: {session_id}"))
        {
            return Err(failed(format!(
                "failed ({}): {} {}",
                output.status,
                stdout.trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(session_id)
    }

    /// Read auth.json from the specified home directory.
    ///
    /// OpenCode stores credentials at `~/.local/share/opencode/auth.json`.
    async fn read_auth_from_home(home_dir: &Path) -> AgentResult<String> {
        let auth_path = home_dir
            .join(ah_core::agent_paths::opencode_data_dir_relative())
            .join("auth.json");
        tokio::fs::read_to_string(&auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read OpenCode auth file {}: {}",
                auth_path.display(),
                e
            ))
        })
    }

    /// Extract API key from auth.json content.
    ///
    /// The auth.json format may contain different authentication schemes:
    /// - Direct API key: `{"api_key": "..."}`
    /// - Provider tokens: `{"anthropic": {"api_key": "..."}}`
    fn extract_api_key_from_auth(auth_json: &str) -> AgentResult<Option<String>> {
        let json: serde_json::Value = serde_json::from_str(auth_json).map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to parse auth.json: {}", e))
        })?;

        // Try direct api_key first
        if let Some(api_key) = json.get("api_key").and_then(|v| v.as_str()) {
            return Ok(Some(api_key.to_string()));
        }

        // Try provider-specific keys (anthropic, openai, etc.)
        for provider in ["anthropic", "openai", "google"] {
            if let Some(provider_config) = json.get(provider) {
                if let Some(api_key) = provider_config.get("api_key").and_then(|v| v.as_str()) {
                    return Ok(Some(api_key.to_string()));
                }
            }
        }

        Ok(None)
    }
}

impl Default for OpenCode {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for OpenCode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        debug!("Detecting OpenCode version");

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
            "Preparing OpenCode launch with prompt: {:?}",
            config
                .prompt
                .as_ref()
                .map(|p| p.chars().take(50).collect::<String>())
                .unwrap_or_else(|| "None".to_string())
        );

        // Whether the launch home is an AH-owned session home rather than the
        // caller's own (see `AgentLaunchConfig::uses_isolated_home`).
        let using_custom_home = config.uses_isolated_home();

        // Prepare session directory and copy credentials only when using an
        // isolated HOME. Host-home launches should use OpenCode's native
        // credentials, config and state directly.
        if using_custom_home {
            prepare_session_opencode_home(&config.home_dir, config.copy_credentials).await?;
        }

        // Install PostToolUse snapshot hook as an OpenCode plugin if requested.
        // OpenCode supports plugins in `.opencode/plugin/` that can hook into
        // `tool.execute.after` events (equivalent to PostToolUse).
        if let Some(snapshot_cmd) = &config.snapshot_cmd {
            let full_snapshot_cmd = crate::snapshot::build_snapshot_command(snapshot_cmd);
            self.install_snapshot_plugin(&config.working_dir, &full_snapshot_cmd).await?;
        }

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);

        let non_interactive = config.output_config.non_interactive || !config.interactive;

        // Use `opencode run` only for non-interactive CLI execution. Regular
        // interactive sessions must launch the top-level OpenCode TUI so the
        // recorder observes the same terminal UI a user would see.
        if non_interactive {
            cmd.arg("run");
        }

        // Set custom HOME/XDG directories only for isolated-home launches.
        // `XDG_CACHE_HOME` is deliberately not among them: the managed home
        // isolates credentials, configuration and state, not caches, and the
        // launcher exports the developer's cache location for every agent
        // (specs/Credentials-Management.md § "Developer Caches In An AH-Managed
        // Home").
        if using_custom_home {
            cmd.env("HOME", &config.home_dir);
            cmd.env("XDG_DATA_HOME", config.home_dir.join(".local/share"));
            cmd.env("XDG_CONFIG_HOME", config.home_dir.join(".config"));
            cmd.env("XDG_STATE_HOME", config.home_dir.join(".local/state"));
        }

        // Set current directory — as the OS cwd AND as `$PWD`.
        //
        // OpenCode is the measured case for this invariant: `opencode run`
        // bootstraps an instance for `process.cwd()` and a SECOND one for `$PWD`,
        // then runs the turn in the latter. Leaving `PWD` inherited therefore
        // sends the whole session to whatever directory `ah` itself was launched
        // from, not to the workspace. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        // Pin OpenCode to the legacy single-file SQLite store name `opencode.db`.
        //
        // OpenCode >= 1.16 derives its session database name from the release
        // *channel*: `<XDG_DATA_HOME>/opencode/opencode-<channel>.db` (e.g. a
        // stable build writes `opencode-stable.db`), collapsing to plain
        // `opencode.db` only for the `latest`/`beta`/`prod` channels or when
        // `OPENCODE_DISABLE_CHANNEL_DB` is set. Agent Harbor's session machinery
        // (the SQLite session writer, the resume/fork path, and the on-disk
        // session watcher) all target the single canonical `opencode.db`. Forcing
        // this env var keeps the launched binary's database name aligned with that
        // assumption across every installed channel, so resume/fork/watch work
        // regardless of which build is on PATH.
        cmd.env("OPENCODE_DISABLE_CHANNEL_DB", "1");

        if non_interactive {
            // `--dir` is a `opencode run` flag. The top-level TUI takes the
            // project path as its positional argument instead.
            cmd.arg("--dir");
            cmd.arg(&config.working_dir);
            // OpenCode otherwise asks the model for an automatic title in
            // addition to the user prompt. Non-interactive launches are
            // single-turn automation, so provide a deterministic title and
            // avoid an extra LLM request before the actual task starts.
            cmd.arg("--title");
            cmd.arg("");
        }

        // Add custom API server if specified
        // OpenCode uses base URL configuration through provider settings
        if let Some(api_server) = &config.api_server {
            // OpenCode expects the base URL to be set via config or environment
            // For OpenAI-compatible APIs:
            cmd.env("OPENAI_BASE_URL", api_server);
            // For Anthropic APIs:
            cmd.env("ANTHROPIC_BASE_URL", api_server);
        }

        // OpenCode accepts the same provider credential under three aliases.
        // Resolve them as one role so AgentStart's synthetic custom-endpoint
        // placeholder cannot displace a credential the REST executor inherited
        // into this process.
        let credential_role = [crate::llm_credentials::OPENCODE_API_KEY_ROLE];
        let opencode_api_key =
            config.credential_for_var_in_roles(&credential_role, "OPENCODE_API_KEY");
        let openai_api_key = config.credential_for_var_in_roles(&credential_role, "OPENAI_API_KEY");
        let anthropic_api_key =
            config.credential_for_var_in_roles(&credential_role, "ANTHROPIC_API_KEY");
        for (name, value) in [
            ("OPENCODE_API_KEY", opencode_api_key.as_ref()),
            ("OPENAI_API_KEY", openai_api_key.as_ref()),
            ("ANTHROPIC_API_KEY", anthropic_api_key.as_ref()),
        ] {
            if let Some(value) = value {
                cmd.env(name, value);
            }
        }

        // Resolve the effective `--model` argument.
        //
        // OpenCode addresses models as `provider/model` and REJECTS any model
        // that isn't registered on a known provider (`ProviderModelNotFoundError`).
        // A custom `--llm-api` endpoint (`config.api_server`) serving an arbitrary
        // bare model name (e.g. `local-default`) therefore can't be selected by
        // setting OPENAI_BASE_URL + `--model local-default` alone — OpenCode has no
        // provider offering that model.
        //
        // Worse, when NO model is pinned, OpenCode 1.17.9 does NOT honor
        // OPENAI_BASE_URL at all: it selects its built-in models.dev catalog
        // default (currently `qwen3.7-plus`) and talks to that provider's real
        // endpoint, yielding `Error: Invalid API key` against a mock/custom
        // endpoint. So a custom endpoint MUST pin the model onto a synthesized
        // provider regardless of whether the caller supplied `--model`.
        //
        // When we have a custom endpoint and either no model or a bare model name
        // (no `/`), synthesize an OpenAI-compatible provider named `local` via
        // OPENCODE_CONFIG_CONTENT (highest-priority inline config, deep-merged over
        // user config) that registers exactly this model against the endpoint, then
        // reference it as `local/<model>`. With no `--model`, a placeholder
        // `local-default` model name is used (the mock proxy is model-agnostic).
        // Models that already carry a `provider/` prefix, or launches without a
        // custom endpoint, are passed through unchanged.
        let effective_model = match (&config.api_server, &config.model) {
            (Some(api_server), model) if model.as_deref().is_none_or(|m| !m.contains('/')) => {
                let model_name = model.clone().unwrap_or_else(|| "local-default".to_string());
                let mut options = serde_json::json!({ "baseURL": api_server });
                if let Some(api_key) = openai_api_key
                    .as_ref()
                    .or(opencode_api_key.as_ref())
                    .or(anthropic_api_key.as_ref())
                {
                    options["apiKey"] = serde_json::Value::String(api_key.clone());
                }
                let provider_config = serde_json::json!({
                    "provider": {
                        "local": {
                            "npm": "@ai-sdk/openai-compatible",
                            "name": "Local (ah --llm-api)",
                            "options": options,
                            "models": { model_name.clone(): {} },
                        }
                    }
                });
                cmd.env("OPENCODE_CONFIG_CONTENT", provider_config.to_string());
                Some(format!("local/{model_name}"))
            }
            (_, model) => model.clone(),
        };

        // Add model specification if provided — unless the operator's
        // arguments after `--` already choose one. `ah agent start` clears
        // `config.model` in that case, but the custom-endpoint branch above
        // synthesizes `local/local-default` even without one, and a second
        // `--model` would displace the operator's choice
        // (`specs/Model-Selection.md`).
        if let Some(model) = &effective_model {
            if !config.passthrough_selects_model(ah_domain_types::AgentSoftware::Opencode) {
                cmd.arg("--model");
                cmd.arg(model);
            }
        }

        // Add additional environment variables
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // A resumed launch continues the session its fork seeded: import it
        // into the store of the home and project this launch runs opencode
        // with, where `--session <id>` finds it (`crate::resumed_session`).
        if let Some(source) = crate::resumed_session::seeded_session_file(&config)? {
            let source = source.as_path();
            let session_id = self.import_resumed_session(&cmd, source).await?;
            info!(
                session_id,
                "Imported the resumed opencode session into its store"
            );
        }

        // Configure stdio - inherit from parent for interactive mode (PTY),
        // pipe the output for non-interactive scripting.
        //
        // Stdin is never a pipe nobody closes: `opencode run` reads stdin to
        // its end whenever it is not a terminal (OpenCode 1.19.0's bundled
        // `run`: `process.stdin.isTTY ? void 0 : await Bun.stdin.text()`), and
        // appends it to the message. A pipe a caller holds open would stall the
        // launch before its first request (HL11). The prompt travels in argv.
        use std::process::Stdio;
        if config.interactive {
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        } else {
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }

        // Shared Agent Configuration's permission rules and approval mode
        // (SAC-M6): the `permission` member of the inline configuration, the
        // highest-priority layer, added to the provider block above or to an
        // inline configuration the launch inherits. A launch with no
        // `agent-config.permissions` leaves the variable as it was.
        if let Some(permissions) = &config.agent_config_permissions {
            let base = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "OPENCODE_CONFIG_CONTENT")
                .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
                .or_else(|| {
                    config
                        .env_vars
                        .iter()
                        .rev()
                        .find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
                        .map(|(_, value)| value.clone())
                })
                .or_else(|| std::env::var("OPENCODE_CONFIG_CONTENT").ok());
            if let Some(content) = crate::agent_config::permissions::opencode_config_content(
                base.as_deref(),
                permissions,
            ) {
                cmd.env("OPENCODE_CONFIG_CONTENT", content);
            }
        }

        // The operator's arguments after `--`, verbatim. They must precede the
        // `-- <prompt>` of `opencode run` and the TUI's positional project
        // directory below.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        // Add the prompt if provided. Non-interactive `opencode run` takes it
        // as the message after `--`; the top-level TUI uses `--prompt`.
        if let Some(prompt) = &config.prompt {
            if !prompt.is_empty() {
                if non_interactive {
                    cmd.arg("--");
                    cmd.arg(prompt);
                } else {
                    cmd.arg("--prompt");
                    cmd.arg(prompt);
                }
            }
        }

        // The TUI's positional project directory. It is left out when the
        // operator's arguments after `--` already hold a positional, such as a
        // subcommand (`ah opencode -- run hi`, which the dotfiles `ai --ah-lite`
        // wrapper passes for a one-shot prompt) or their own project path:
        // appended after `run hi` it would become part of the message. The
        // child's working directory and `$PWD` are the working copy either way
        // (set above), which is where OpenCode starts without one.
        let passthrough_has_positional =
            config.passthrough_args.iter().any(|arg| !arg.starts_with('-'));
        if !non_interactive && !passthrough_has_positional {
            cmd.arg(&config.working_dir);
        }

        debug!("OpenCode command prepared successfully");
        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::OpenCode,
                &mut cmd,
            )
            .await?;
        Ok(cmd)
    }

    /// Platform-specific credential paths for OpenCode
    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        // 1. Check direct environment variable (OpenCode-specific)
        if let Ok(api_key) = std::env::var("OPENCODE_API_KEY") {
            if !api_key.trim().is_empty() {
                debug!("Found OpenCode API key in environment variable");
                return Ok(Some(api_key));
            }
        }

        // 2. Check OpenAI API key (fallback since OpenCode supports OpenAI providers)
        if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
            if !api_key.trim().is_empty() {
                debug!("Found OpenAI API key in environment variable");
                return Ok(Some(api_key));
            }
        }

        // 3. Check Anthropic API key (fallback since OpenCode supports Anthropic)
        if let Ok(api_key) = std::env::var("ANTHROPIC_API_KEY") {
            if !api_key.trim().is_empty() {
                debug!("Found Anthropic API key in environment variable");
                return Ok(Some(api_key));
            }
        }

        // 4. Try to extract API key from auth.json in user's home directory
        if let Some(home_dir) = dirs::home_dir() {
            match Self::read_auth_from_home(&home_dir).await {
                Ok(auth_json) => match Self::extract_api_key_from_auth(&auth_json) {
                    Ok(Some(api_key)) => {
                        debug!("Found API key in OpenCode auth.json");
                        return Ok(Some(api_key));
                    }
                    Ok(None) => {
                        debug!("No API key found in OpenCode auth.json");
                    }
                    Err(e) => {
                        debug!("Failed to extract API key from auth.json: {}", e);
                    }
                },
                Err(e) => {
                    debug!("Failed to read OpenCode auth.json: {}", e);
                }
            }
        }

        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("opencode-session.tar.gz");

        export_directory(&data_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        let data_dir = self.state_dir(home_dir);
        import_directory(session_archive, &data_dir).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        // Parse OpenCode output into normalized events
        // In ACP mode, OpenCode outputs JSON-RPC 2.0 messages, but for native TUI mode
        // we need to parse the terminal output
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        // Basic line-by-line parsing for native mode
        for line in output.lines() {
            if line.contains("thinking") || line.contains("Thinking") {
                events.push(AgentEvent::Thinking {
                    content: line.to_string(),
                });
            } else if line.contains("tool") || line.contains("Tool") {
                events.push(AgentEvent::ToolUse {
                    tool_name: "unknown".to_string(),
                    arguments: serde_json::json!({}),
                });
            } else if line.contains("error") || line.contains("Error") {
                events.push(AgentEvent::Error {
                    message: line.to_string(),
                });
            } else if !line.trim().is_empty() {
                events.push(AgentEvent::Output {
                    content: line.to_string(),
                });
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        // OpenCode config directory follows XDG specification
        home.join(".config/opencode")
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        // OpenCode's data directory, where sessions and auth are stored. A
        // launch into `home` pins `XDG_DATA_HOME` to `<home>/.local/share`, so
        // this is the default, home-relative one (`ah_core::agent_paths`).
        home.join(ah_core::agent_paths::opencode_data_dir_relative())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle, OutputFormat};
    use tempfile::TempDir;
    use tokio::process::Command;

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
            model: Some("openai/gpt-4o".to_string()),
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

    /// Verifies credential_paths includes opencode auth.json.
    #[test]
    #[serial_test::parallel(env)]
    fn test_credential_paths() {
        let paths = credential_paths();
        assert!(paths.contains(&PathBuf::from(".local/share/opencode/auth.json")));
    }

    /// Verifies config_paths includes both opencode config file variants.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_paths() {
        let paths = config_paths();
        assert!(paths.contains(&PathBuf::from(".config/opencode/.opencode.json")));
        assert!(paths.contains(&PathBuf::from(".config/opencode/opencode.json")));
    }

    /// Verifies state_paths includes OpenCode's model selection state.
    #[test]
    #[serial_test::parallel(env)]
    fn test_state_paths() {
        let paths = state_paths();
        assert!(paths.contains(&PathBuf::from(".local/state/opencode/model.json")));
    }

    /// Verifies opencode data directory created in session home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_session_opencode_home_creates_directory() {
        let temp = TempDir::new().unwrap();
        let session_home = temp.path();

        // Run without copying credentials (no system home match)
        let result = prepare_session_opencode_home(session_home, false).await;
        assert!(result.is_ok());

        // Verify directory was created
        let opencode_dir = session_home.join(".local/share/opencode");
        assert!(opencode_dir.exists());
    }

    /// Verifies agent name returns "opencode".
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_name() {
        let agent = OpenCode::new();
        assert_eq!(agent.name(), "opencode");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_opencode_prepare_launch_noninteractive_uses_run_subcommand() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        let config = test_config(home.path(), work.path());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert_eq!(args.first().map(String::as_str), Some("run"));
        assert!(args.windows(2).any(|w| w == ["--dir", work.path().to_str().unwrap()]));
        assert!(args.windows(2).any(|w| w == ["--title", ""]));
        assert!(args.windows(2).any(|w| w == ["--model", "openai/gpt-4o"]));
        assert!(args.windows(2).any(|w| w == ["--", "write a file"]));
        assert!(!args.contains(&"--prompt".to_string()));
    }

    /// HL9: an interactive launch whose arguments after `--` are a one-shot
    /// subcommand (`ah opencode -- run hi`, the dotfiles `ai --ah-lite`
    /// form) ends with those arguments: the TUI's positional project
    /// directory is not appended, where it would join the `run` message.
    /// Without passthrough positionals the TUI still gets it.
    ///
    /// Fails with the project directory appended unconditionally.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn one_shot_passthrough_subcommand_ends_the_interactive_argv() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        let interactive = |passthrough: &[&str]| {
            let mut config = test_config(home.path(), work.path());
            config.prompt = None;
            config.interactive = true;
            config.output_config.non_interactive = false;
            config.passthrough_args = passthrough.iter().map(|arg| (*arg).to_string()).collect();
            config
        };

        let args = command_args(&agent.prepare_launch(interactive(&["run", "hi"])).await.unwrap());
        assert!(
            args.ends_with(&["run".to_string(), "hi".to_string()]),
            "the one-shot arguments end the argv: {args:?}"
        );
        let work_dir = work.path().to_string_lossy().into_owned();
        assert!(!args.contains(&work_dir), "no project directory: {args:?}");

        let args =
            command_args(&agent.prepare_launch(interactive(&["--print-logs"])).await.unwrap());
        assert_eq!(
            args.last(),
            Some(&work_dir),
            "the TUI keeps its project directory: {args:?}"
        );
    }

    /// HL11: a non-interactive `opencode run` never waits on its stdin. The
    /// stand-in reads stdin to its end, as `opencode run` does when stdin is
    /// not a terminal, while this test keeps every handle it was given; the
    /// stand-in must still finish at once. Fails with `Stdio::piped()`
    /// restored for stdin: the read blocks until the timeout.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn non_interactive_run_gets_a_closed_stdin() {
        use tokio::io::AsyncReadExt as _;

        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let stand_in = home.path().join("opencode");
        ah_test_process_tree::write_executable(
            &stand_in,
            "#!/bin/sh\ncat >/dev/null\necho stdin-reached-eof\n",
        )
        .unwrap();
        let agent = OpenCode {
            binary_path: stand_in.to_string_lossy().into_owned(),
        };
        let mut cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        assert!(
            command_args(&cmd).first().is_some_and(|arg| arg == "run"),
            "a non-interactive launch runs `opencode run`"
        );
        let mut child = cmd.kill_on_drop(true).spawn().expect("spawn the stand-in");

        // The subject, checked directly: a non-interactive launch hands the
        // child no stdin pipe at all, so there is nothing a caller could hold
        // open. This was inferred before from a 10 s race -- hold whatever
        // stdin exists, and call it piped if the stand-in has not echoed by
        // then -- which reports a starved child and a piped stdin as the same
        // failure. It did: this test passed on run 41362274436 and failed on
        // 41657925477 at exactly 10.088 s with no output, with no change to
        // the launch path between them (a comment and one `None` field) and
        // 3/3 passes locally in 0.5 s. `is_none()` cannot be starved.
        assert!(
            child.stdin.is_none(),
            "a non-interactive launch must not hand the child a stdin pipe"
        );

        // And end to end: the stand-in reads stdin to its end and echoes, as
        // `opencode run` does when stdin is not a terminal. The bound is only
        // a backstop against a hang now that it is not the detector, so it is
        // generous enough not to fire under a shard running 20k tests.
        let mut stdout = child.stdout.take().expect("stdout is piped");
        let mut output = String::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            stdout.read_to_string(&mut output),
        )
        .await;
        assert!(
            read.is_ok() && output.contains("stdin-reached-eof"),
            "`opencode run` must see the end of its stdin at once (read finished: {}, output \
             {output:?})",
            read.is_ok()
        );
    }

    /// HL11: the one-shot warning's condition. A launch with nothing (or only
    /// a placeholder key) has no provider credential; a projected account, an
    /// `auth.json` entry, a provider key or an endpoint of its own does.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn provider_credential_is_found_where_opencode_reads_it() {
        use crate::test_support::EnvVarGuard;

        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let mut guards = vec![
            EnvVarGuard::remove(AUTH_CONTENT_ENV),
            EnvVarGuard::remove("OPENCODE_CONFIG_CONTENT"),
            EnvVarGuard::remove("XDG_DATA_HOME"),
        ];
        for provider in KEY_VARIABLE_PROVIDERS {
            for key in provider_env_keys(provider) {
                guards.push(EnvVarGuard::remove(*key));
            }
        }
        let bare = || {
            let mut config = test_config(home.path(), work.path());
            config.api_server = None;
            config.api_key = None;
            config.model = None;
            config
        };
        assert!(!launch_has_provider_credential(&bare()), "nothing at all");

        let mut placeholder = bare();
        placeholder.env_vars.push(("OPENAI_API_KEY".into(), "test-api-key".into()));
        assert!(
            !launch_has_provider_credential(&placeholder),
            "a placeholder is no credential"
        );

        let mut key = bare();
        key.env_vars.push(("ANTHROPIC_API_KEY".into(), "fixture-anthropic-key".into()));
        assert!(launch_has_provider_credential(&key), "a provider key");

        let mut zai = bare();
        zai.env_vars.push(("ZHIPU_API_KEY".into(), "fixture-zai-key".into()));
        assert!(
            launch_has_provider_credential(&zai),
            "a Z.ai key (zai-coding-plan / zai)"
        );

        let mut projected = bare();
        projected.env_vars.push((
            AUTH_CONTENT_ENV.into(),
            r#"{"openai":{"type":"api","key":"fixture"}}"#.into(),
        ));
        assert!(
            launch_has_provider_credential(&projected),
            "a projected account"
        );

        let mut endpoint = bare();
        endpoint.api_server = Some("http://127.0.0.1:9/v1".into());
        assert!(launch_has_provider_credential(&endpoint), "--llm-api");

        let auth = home.path().join(ah_core::agent_paths::opencode_data_dir_relative());
        std::fs::create_dir_all(&auth).unwrap();
        std::fs::write(auth.join("auth.json"), "{}").unwrap();
        assert!(
            !launch_has_provider_credential(&bare()),
            "an empty auth.json"
        );
        std::fs::write(
            auth.join("auth.json"),
            r#"{"openai":{"type":"api","key":"fixture"}}"#,
        )
        .unwrap();
        assert!(
            launch_has_provider_credential(&bare()),
            "an auth.json entry"
        );
        drop(guards);
    }

    /// ZCode campaign M22: a launched `zai-coding-plan` account (the member
    /// onboarding seals a Z.ai GLM Coding Plan key under) resolves both a
    /// provider and a model in OpenCode: its key variable is `ZHIPU_API_KEY`
    /// (so an exported key is found, and blanked beside the account), and a
    /// fresh configuration runs the pinned GLM model of that provider rather
    /// than OpenCode's own first choice (OpenCode Zen).
    ///
    /// Fails without the mapping: `provider_env_keys` returns nothing and
    /// `opencode_model_for_provider` returns `None`, leaving the turn to Zen.
    #[test]
    #[serial_test::serial(env)]
    fn opencode_zai_coding_plan_account_resolves() {
        use crate::test_support::EnvVarGuard;

        let _guards: Vec<EnvVarGuard> = [
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_CONFIG",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "AH_MODEL_DEFAULT_ZAI",
        ]
        .into_iter()
        .map(EnvVarGuard::remove)
        .collect();
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let config = test_config(home.path(), work.path());

        for provider in ["zai-coding-plan", "zai"] {
            assert_eq!(
                provider_env_keys(provider),
                &["ZHIPU_API_KEY"],
                "{provider}"
            );
            assert_eq!(
                crate::opencode_model_for_provider(&config, provider),
                Some(format!(
                    "{provider}/{}",
                    ah_domain_types::model_defaults::ZAI
                )),
                "{provider}"
            );
        }
    }

    /// MiniMax Code campaign M22: a launched `minimax` account (the member
    /// onboarding seals a MiniMax Token Plan key under) and the other MiniMax
    /// providers resolve both a provider and a model in OpenCode: the key
    /// variable is `MINIMAX_API_KEY`, and a fresh configuration runs Agent
    /// Harbor's MiniMax model, which every MiniMax provider on models.dev
    /// offers, rather than OpenCode's own first choice (OpenCode Zen).
    ///
    /// Fails without the mapping: `provider_env_keys` returns nothing and
    /// `opencode_model_for_provider` returns `None`, leaving the turn to Zen.
    #[test]
    #[serial_test::serial(env)]
    fn opencode_minimax_account_resolves() {
        use crate::test_support::EnvVarGuard;

        let _guards: Vec<EnvVarGuard> = [
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_CONFIG",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "AH_MODEL_DEFAULT_MINIMAX",
        ]
        .into_iter()
        .map(EnvVarGuard::remove)
        .collect();
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let config = test_config(home.path(), work.path());

        for provider in [
            "minimax",
            "minimax-coding-plan",
            "minimax-cn",
            "minimax-cn-coding-plan",
        ] {
            assert_eq!(
                provider_env_keys(provider),
                &["MINIMAX_API_KEY"],
                "{provider}"
            );
            assert_eq!(
                crate::opencode_model_for_provider(&config, provider),
                Some(format!(
                    "{provider}/{}",
                    ah_domain_types::model_defaults::MINIMAX
                )),
                "{provider}"
            );
        }
    }

    /// A custom `--llm-api` endpoint serving a bare model name (no `provider/`
    /// prefix) must be turned into a synthesized OpenAI-compatible `local`
    /// provider so OpenCode accepts the model instead of raising
    /// `ProviderModelNotFoundError`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_opencode_synthesizes_local_provider_for_bare_model() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        let mut config = test_config(home.path(), work.path());
        config.api_server = Some("http://high-mem-server.local:18081/v1".to_string());
        config.model = Some("local-default".to_string());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        // Model is addressed under the synthesized `local` provider.
        assert!(args.windows(2).any(|w| w == ["--model", "local/local-default"]));

        // The provider block is injected via OPENCODE_CONFIG_CONTENT and
        // registers exactly this model against the custom endpoint.
        let content = cmd
            .as_std()
            .get_envs()
            .find(|(k, _)| k.to_str() == Some("OPENCODE_CONFIG_CONTENT"))
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
            .expect("OPENCODE_CONFIG_CONTENT should be set");
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            json["provider"]["local"]["options"]["baseURL"],
            "http://high-mem-server.local:18081/v1"
        );
        assert!(json["provider"]["local"]["models"].get("local-default").is_some());
        assert_eq!(
            json["provider"]["local"]["npm"],
            "@ai-sdk/openai-compatible"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn placeholder_api_key_preserves_inherited_operator_key_in_inline_provider() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        let mut config = test_config(home.path(), work.path());
        config.api_server = Some("http://127.0.0.1:18081/v1".to_string());
        config.api_key = Some("ah-proxy-managed".to_string());
        config.api_key_is_placeholder = true;
        config.model = Some("production-model".to_string());
        config
            .env_vars
            .push(("OPENCODE_API_KEY".to_string(), "operator-key".to_string()));

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                Some((
                    key.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        for name in ["OPENCODE_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
            assert_eq!(envs.get(name).map(String::as_str), Some("operator-key"));
        }
        let inline: serde_json::Value =
            serde_json::from_str(envs.get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(
            inline["provider"]["local"]["options"]["apiKey"],
            "operator-key"
        );
        assert!(!inline.to_string().contains("ah-proxy-managed"));
    }

    /// A custom `--llm-api` endpoint with NO `--model` must STILL synthesize the
    /// `local` provider and pin `--model local/local-default`. Otherwise OpenCode
    /// 1.17.9 ignores OPENAI_BASE_URL, selects its built-in catalog default
    /// (`qwen3.7-plus`) and hits that provider's real endpoint (`Invalid API key`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_opencode_synthesizes_local_provider_when_no_model() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        let mut config = test_config(home.path(), work.path());
        config.api_server = Some("http://127.0.0.1:18081/v1".to_string());
        config.model = None;

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        // A placeholder model is pinned under the synthesized `local` provider so
        // OpenCode routes to the custom endpoint instead of its catalog default.
        assert!(args.windows(2).any(|w| w == ["--model", "local/local-default"]));

        let content = cmd
            .as_std()
            .get_envs()
            .find(|(k, _)| k.to_str() == Some("OPENCODE_CONFIG_CONTENT"))
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
            .expect("OPENCODE_CONFIG_CONTENT should be set");
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            json["provider"]["local"]["options"]["baseURL"],
            "http://127.0.0.1:18081/v1"
        );
        assert!(json["provider"]["local"]["models"].get("local-default").is_some());
    }

    /// A model that already carries a `provider/` prefix (or a launch with no
    /// custom endpoint) must be passed through untouched — no synthesized
    /// provider block.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_opencode_prefixed_model_passes_through_unchanged() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        // test_config already uses model = "openai/gpt-4o" with a custom server.
        let config = test_config(home.path(), work.path());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(args.windows(2).any(|w| w == ["--model", "openai/gpt-4o"]));
        assert!(
            cmd.as_std()
                .get_envs()
                .all(|(k, _)| k.to_str() != Some("OPENCODE_CONFIG_CONTENT"))
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_opencode_prepare_launch_interactive_uses_regular_tui_prompt() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };
        let mut config = test_config(home.path(), work.path());
        config.interactive = true;
        config.output_config.non_interactive = false;

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(!args.iter().any(|arg| arg == "run"));
        assert!(!args.contains(&"--dir".to_string()));
        assert!(args.windows(2).any(|w| w == ["--model", "openai/gpt-4o"]));
        assert!(args.windows(2).any(|w| w == ["--prompt", "write a file"]));
        assert_eq!(args.last().map(String::as_str), work.path().to_str());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_opencode_snapshot_plugin_uses_structured_spawn_with_label() {
        let work = TempDir::new().unwrap();
        let agent = OpenCode {
            binary_path: "opencode".to_string(),
        };

        agent
            .install_snapshot_plugin(
                work.path(),
                "ah agent fs snapshot --recorder-socket /tmp/recorder.sock 2>/dev/null",
            )
            .await
            .unwrap();

        let plugin =
            std::fs::read_to_string(work.path().join(".opencode/plugin/ah-snapshot.ts")).unwrap();

        assert!(
            plugin
                .contains("const label = `shim-tool-result-${toolInput.tool}:${toolInput.callID}`")
        );
        assert!(plugin.contains("import { spawn } from \"node:child_process\""));
        assert!(plugin.contains("const snapshotCommand = \"ah\""));
        assert!(plugin.contains(
            "const snapshotArgs = [\"agent\",\"fs\",\"snapshot\",\"--recorder-socket\",\"/tmp/recorder.sock\"]"
        ));
        assert!(plugin.contains("spawn(snapshotCommand, [...snapshotArgs, \"--label\", label]"));
        assert!(plugin.contains("stdio: \"ignore\""));
        assert!(plugin.contains("await runSnapshot(label)"));
        assert!(!plugin.contains("2>/dev/null"));
        assert!(!plugin.contains("input.$"));
        assert!(!plugin.contains("Bun.$"));
        assert!(!plugin.contains("|| true"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_snapshot_command_argv_removes_stderr_redirection() {
        let (command, args) = snapshot_command_argv(
            "ah agent fs snapshot --recorder-socket /tmp/recorder.sock 2>/dev/null",
        )
        .unwrap();

        assert_eq!(command, "ah");
        assert_eq!(
            args,
            vec![
                "agent",
                "fs",
                "snapshot",
                "--recorder-socket",
                "/tmp/recorder.sock"
            ]
        );
    }

    /// Verifies config directory is ~/.config/opencode under home.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_config_dir() {
        let agent = OpenCode::new();
        let home = PathBuf::from("/home/user");
        let config = agent.config_dir(&home);
        assert_eq!(config, PathBuf::from("/home/user/.config/opencode"));
    }

    /// Verifies state directory is ~/.local/share/opencode under home.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_state_dir() {
        let agent = OpenCode::new();
        let home = PathBuf::from("/home/user");
        let state = agent.state_dir(&home);
        assert_eq!(state, PathBuf::from("/home/user/.local/share/opencode"));
    }

    /// Verifies version parsing from "opencode X.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_parse_version() {
        let output = "opencode 0.6.3";
        let result = OpenCode::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.6.3");
    }

    /// Verifies version parsing from bare version number string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_parse_version_simple() {
        let output = "0.6.3";
        let result = OpenCode::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.6.3");
    }

    /// Verifies version parsing from "vX.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_parse_version_with_v_prefix() {
        let output = "v0.6.3";
        let result = OpenCode::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.6.3");
    }

    /// Verifies version parsing fails gracefully on invalid output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_parse_version_invalid() {
        let output = "invalid version output";
        let result = OpenCode::parse_version(output);
        assert!(result.is_err());
    }

    /// Verifies credential_paths returns expected paths via trait method.
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_credential_paths_trait() {
        let agent = OpenCode::new();
        let paths = agent.credential_paths();
        assert!(paths.contains(&PathBuf::from(".local/share/opencode/auth.json")));
    }

    /// Verifies API key extraction from auth.json with direct api_key.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_api_key_direct() {
        let auth_json = r#"{"api_key": "test-api-key-12345"}"#;
        let result = OpenCode::extract_api_key_from_auth(auth_json);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some("test-api-key-12345".to_string()));
    }

    /// Verifies API key extraction from auth.json with provider-specific key.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_api_key_provider_specific() {
        let auth_json = r#"{"anthropic": {"api_key": "sk-ant-test-key"}}"#;
        let result = OpenCode::extract_api_key_from_auth(auth_json);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some("sk-ant-test-key".to_string()));
    }

    /// Verifies None returned when no API key found in auth.json.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_api_key_missing() {
        let auth_json = r#"{"some_other_field": "value"}"#;
        let result = OpenCode::extract_api_key_from_auth(auth_json);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), None);
    }

    /// Verifies error returned for invalid JSON.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_api_key_invalid_json() {
        let auth_json = "not valid json";
        let result = OpenCode::extract_api_key_from_auth(auth_json);
        assert!(result.is_err());
    }

    /// The operator's OpenCode login, in the stand-in for their real home.
    #[cfg(unix)]
    const OPERATORS_AUTH: &str = r#"{"openai":{"type":"api","key":"the operator's key"}}"#;

    /// A file outside the managed home that a planted link points at.
    #[cfg(unix)]
    const OUTSIDE_FILE: &str = "the operator's own\n";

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

    /// A link planted in an Agent Harbor-managed home at `~/.local`, or at
    /// OpenCode's data directory `~/.local/share/opencode`, carried the
    /// launcher's writes to the directory it names: the data directory was
    /// created behind a `~/.local` link, and the operator's OpenCode login
    /// (`auth.json`) was copied behind either. The managed home is shared by
    /// the agent's sessions and writable by the agent, so an earlier session
    /// can leave such a link; the launcher, which runs outside the agent's
    /// sandbox, then wrote wherever it pointed. The launch is refused, and
    /// nothing is written behind the link.
    ///
    /// `_AH_TEST_HOME` stands in for the operator's real home, which the
    /// credential copy reads.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn opencode_refuses_a_link_planted_in_a_managed_home() {
        use crate::test_support::EnvVarGuard;

        for link_at in [".local", ".local/share/opencode"] {
            let root = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let real_home = root.path().join("real-home");
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            let real_data = real_home.join(ah_core::agent_paths::opencode_data_dir_relative());
            std::fs::create_dir_all(&real_data).unwrap();
            std::fs::write(real_data.join("auth.json"), OPERATORS_AUTH).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("kept.txt"), OUTSIDE_FILE).unwrap();
            let link = home.join(link_at);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let _test_home = EnvVarGuard::set("_AH_TEST_HOME", &real_home);

            let mut config = test_config(&home, work.path());
            config.copy_credentials = true;
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let agent = OpenCode {
                binary_path: "true".to_string(),
            };
            let result = agent.prepare_launch(config).await;

            assert_eq!(
                entries(&outside),
                ["kept.txt"],
                "the launch wrote behind a link planted at ~/{link_at}"
            );
            assert_eq!(
                std::fs::read_to_string(outside.join("kept.txt")).unwrap(),
                OUTSIDE_FILE,
                "the launch rewrote a file behind a link planted at ~/{link_at}"
            );
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal of a link at ~/{link_at} must name it: {error}"
            );
        }
    }
}
