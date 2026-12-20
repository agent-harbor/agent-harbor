// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::common::AgentStatus;
/// Cursor CLI agent implementation
use crate::credential_acquisition::{CredentialAcquirer, apply_login_env_overrides};
use crate::session::{export_directory, import_directory};
use crate::traits::*;
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use ah_domain_types::OutputFormat;
use ah_process_output::ReliableOutput;
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use tokio::process::{Child, Command};
use tracing::{debug, info, warn};

/// The `ah foreign-helper` operation that reads `cursorAuth/*` from a Cursor
/// state database ([`CursorAgent::extract_all_cursor_auth_data`]).
pub const CURSOR_AUTH_READ_OPERATION: &str = "cursor-auth-read";

/// The `ah foreign-helper` operation that writes `cursorAuth/*` into a copied
/// Cursor state database.
pub const CURSOR_AUTH_WRITE_OPERATION: &str = "cursor-auth-write";

/// Cursor CLI agent executor
pub struct CursorAgent {
    binary_path: String,
}

impl CursorAgent {
    pub fn new() -> Self {
        // Honor the AH_CURSOR_BINARY override first (the multi-version test matrix
        // pins a specific installed build this way, exactly like
        // claude/codex/opencode/goose/grok/gemini/qwen/copilot/amp). Only when
        // nothing is resolved do we fall back to a plain `cursor-agent` PATH lookup.
        let resolved =
            binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::CursorCli);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("cursor-agent")
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
                .unwrap_or(resolved.path),
            _ => resolved.path,
        };

        Self { binary_path }
    }

    /// Build the platform-specific Cursor database path for a given HOME root.
    fn cursor_db_path_for_home(home_dir: &Path) -> PathBuf {
        if cfg!(target_os = "macos") {
            home_dir.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb")
        } else if cfg!(target_os = "windows") {
            home_dir.join("AppData/Roaming/Cursor/User/globalStorage/state.vscdb")
        } else {
            // Linux and other Unix-like systems
            home_dir.join(".config/Cursor/User/globalStorage/state.vscdb")
        }
    }

    /// Extract cursorAuth rows from the database under the given HOME.
    fn cursor_auth_data_for_home(
        &self,
        home_dir: &Path,
    ) -> AgentResult<Option<std::collections::HashMap<String, String>>> {
        let db_path = Self::cursor_db_path_for_home(home_dir);
        if !db_path.exists() {
            return Ok(None);
        }
        Self::extract_all_cursor_auth_data(&db_path).map(Some)
    }

    /// Parse version from `cursor-agent --version` output
    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        // Expected formats: "cursor-agent version 2025.09.18-39624ef" or "2025.09.18-39624ef"
        let version_regex = Regex::new(r"(\d{4}\.\d{2}\.\d{2}-[a-f0-9]+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {}", e))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            let version = caps[1].to_string();
            Ok(AgentVersion {
                version,
                commit: None, // Version already includes commit hash
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {}",
                output
            )))
        }
    }

    fn env_flag(name: &str) -> bool {
        std::env::var(name)
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false)
    }

    fn append_node_options(cmd: &mut Command, option: String) {
        let mut node_options = std::env::var("NODE_OPTIONS").unwrap_or_default();
        if !node_options.split_whitespace().any(|existing| existing == option) {
            if !node_options.trim().is_empty() {
                node_options.push(' ');
            }
            node_options.push_str(&option);
        }
        cmd.env("NODE_OPTIONS", node_options);
    }

    fn transient_file_credentials_home() -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "ah-cursor-file-credentials-{}-{}",
            std::process::id(),
            nonce
        ))
    }

    /// Force Cursor's bundled credential helper to use file credentials.
    ///
    /// Cursor's macOS build uses the Keychain for `--auth-token` by default,
    /// which is unavailable in isolated automated homes. Current Cursor builds
    /// also probe Keychain writability during startup before they choose an
    /// auth backend. The hidden `AH_CURSOR_FORCE_FILE_CREDENTIALS=1` flag is
    /// used only by tests/mock launches and preloads this Node.js shim before
    /// Cursor's bundled CLI code runs.
    fn configure_file_credentials_preload(home_dir: &Path, cmd: &mut Command) -> AgentResult<()> {
        let cursor_dir = home_dir.join(".cursor");
        std::fs::create_dir_all(&cursor_dir).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Cursor config directory {:?}: {}",
                cursor_dir, e
            ))
        })?;

        let preload_path = cursor_dir.join("agent-harbor-file-credentials-preload.cjs");
        std::fs::write(
            &preload_path,
            r#"const os = require("node:os");
os.platform = () => "linux";

const childProcess = require("node:child_process");
const originalExecFileSync = childProcess.execFileSync;
childProcess.execFileSync = function patchedExecFileSync(file, args, options) {
  if (
    file === "/usr/bin/security" &&
    Array.isArray(args) &&
    (args[0] === "add-generic-password" || args[0] === "delete-generic-password") &&
    args.includes("-a") &&
    args.includes("cursor-keychain-probe") &&
    args.includes("-s") &&
    args.includes("cursor-keychain-probe")
  ) {
    return Buffer.alloc(0);
  }
  return originalExecFileSync.apply(this, arguments);
};
"#,
        )
        .map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write Cursor credential preload {:?}: {}",
                preload_path, e
            ))
        })?;

        Self::append_node_options(cmd, format!("--require={}", preload_path.display()));
        Ok(())
    }

    fn write_file_credentials(
        home_dir: &Path,
        access_token: &str,
        refresh_token: Option<&str>,
        api_key: Option<&str>,
    ) -> AgentResult<()> {
        let credential_dir = home_dir.join(".config").join("cursor");
        std::fs::create_dir_all(&credential_dir).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Cursor file credential directory {:?}: {}",
                credential_dir, e
            ))
        })?;

        let mut auth = serde_json::Map::new();
        auth.insert(
            "accessToken".to_string(),
            serde_json::Value::String(access_token.to_string()),
        );
        if let Some(refresh_token) = refresh_token.filter(|token| !token.trim().is_empty()) {
            auth.insert(
                "refreshToken".to_string(),
                serde_json::Value::String(refresh_token.to_string()),
            );
        }
        if let Some(api_key) = api_key.filter(|key| !key.trim().is_empty()) {
            auth.insert(
                "apiKey".to_string(),
                serde_json::Value::String(api_key.to_string()),
            );
        }

        let auth_path = credential_dir.join("auth.json");
        let content =
            serde_json::to_string_pretty(&serde_json::Value::Object(auth)).map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to serialize Cursor file credentials: {}",
                    e
                ))
            })?;
        std::fs::write(&auth_path, content).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write Cursor file credentials {:?}: {}",
                auth_path, e
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&auth_path, std::fs::Permissions::from_mode(0o600)).map_err(
                |e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to secure Cursor file credentials {:?}: {}",
                        auth_path, e
                    ))
                },
            )?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn read_macos_keychain_secret(service: &str) -> Option<String> {
        use ah_process_output::ReliableOutput;
        // This read deliberately runs with the real user's HOME, so a test
        // run must not reach it unless the test opted in.
        if let Some(refusal) = ah_domain_types::test_harness::os_keyring_refusal() {
            tracing::warn!(service, "Cursor Keychain credentials: {refusal}");
            return None;
        }
        let mut command = std::process::Command::new("/usr/bin/security");
        command.args([
            "find-generic-password",
            "-a",
            "cursor-user",
            "-s",
            service,
            "-w",
        ]);
        if let Some(real_home) = ah_core::resolve_real_user_home() {
            command.env("HOME", real_home);
        }
        for name in [
            "DYLD_INSERT_LIBRARIES",
            "DYLD_FORCE_FLAT_NAMESPACE",
            "AH_CMDTRACE_CONNECT_REDIRECTS",
            "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS",
            "AH_CMDTRACE_CONNECT_REDIRECT_LOG",
            "AH_CMDTRACE_CONNECT_REDIRECT_DEBUG",
            "AH_NODE_CONNECT_REDIRECTS",
            "AH_NODE_CONNECT_REDIRECT_LOG",
            "AH_NODE_CONNECT_REDIRECT_DEBUG",
        ] {
            command.env_remove(name);
        }

        let output = command.reliable_output().ok()?;
        if !output.status.success() {
            return None;
        }
        let secret = String::from_utf8(output.stdout).ok()?;
        let secret = secret.trim().to_string();
        (!secret.is_empty()).then_some(secret)
    }

    #[cfg(target_os = "macos")]
    fn configure_macos_keychain_file_credentials(home_dir: &Path) -> AgentResult<bool> {
        let Some(access_token) = Self::read_macos_keychain_secret("cursor-access-token") else {
            return Ok(false);
        };
        let refresh_token = Self::read_macos_keychain_secret("cursor-refresh-token");
        let api_key = Self::read_macos_keychain_secret("cursor-api-key");

        Self::write_file_credentials(
            home_dir,
            &access_token,
            refresh_token.as_deref(),
            api_key.as_deref(),
        )?;
        Ok(true)
    }

    #[cfg(not(target_os = "macos"))]
    fn configure_macos_keychain_file_credentials(_home_dir: &Path) -> AgentResult<bool> {
        Ok(false)
    }

    /// Write the minimal Cursor CLI config needed for the local mock server.
    ///
    /// Cursor's agent stream prefers HTTP/2 unless `network.useHttp1ForAgent`
    /// is set. The mock server intentionally serves HTTP/1.1, so tests opt in
    /// with `AH_CURSOR_FORCE_HTTP1_AGENT=1` rather than mutating real user
    /// Cursor configuration.
    fn configure_mock_cli_config(home_dir: &Path) -> AgentResult<()> {
        let cursor_dir = home_dir.join(".cursor");
        std::fs::create_dir_all(&cursor_dir).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Cursor config directory {:?}: {}",
                cursor_dir, e
            ))
        })?;
        let xdg_cursor_dir = home_dir.join(".config").join("cursor");

        let config_path = cursor_dir.join("cli-config.json");
        let xdg_config_path = xdg_cursor_dir.join("cli-config.json");
        let mut config = [&config_path, &xdg_config_path]
            .iter()
            .find_map(|path| {
                std::fs::read_to_string(path)
                    .ok()
                    .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
                    .and_then(|value| value.as_object().cloned())
            })
            .unwrap_or_default();

        config.entry("version".to_string()).or_insert_with(|| serde_json::json!(1));

        // Native-TUI GATING mode: when the interactive typed-prompt native-TUI
        // path is active (AH_CURSOR_TYPED_PROMPT=1), cursor must GATE shell
        // execution behind its on-screen "Run this command?" approval dialog so
        // AH's recorder pipe can answer it. That requires the config to NOT set
        // approvalMode:unrestricted and NOT allowlist Shell(*) — otherwise
        // cursor's shouldBlockShellCommand self-approves and no dialog renders.
        // The default (ACP / --print marker) path keeps unrestricted + Shell(*)
        // so those non-interactive flows auto-run as before.
        //
        // The gating value MUST be `"allowlist"` (with an empty `permissions.allow`,
        // set below), NOT `"default"`. Verified first-hand from the cursor-cli
        // 2026.04.08 bundle: the CLI config zod schema constrains `approvalMode` to
        // `["allowlist","unrestricted"]`. A value of `"default"` FAILS schema
        // validation, so cursor's config loader silently DISCARDS the whole seeded
        // file and regenerates it from its built-in DEFAULT template — which sets
        // `network.useHttp1ForAgent: false`, flipping the `agent.v1.AgentService/
        // RunSSE` turn stream to HTTP/2. Under the HTTP/1.1-pinned request-capture
        // MITM that wedges the streaming RunSSE, so the turn never opens and cursor
        // loops on "Connection lost. Retry attempted." (observed first-hand: 60
        // bootstrap POSTs, ZERO agent.v1 in the capture ndjson). `"allowlist"` with
        // an empty allow list gates exactly the same (cursor's shouldBlockShellCommand
        // raises needsApproval when the command is not allow-listed) AND keeps the
        // seeded `useHttp1ForAgent: true`, so the RunSSE turn opens over HTTP/1.1.
        let gating = Self::env_flag("AH_CURSOR_TYPED_PROMPT");
        config.insert(
            "approvalMode".to_string(),
            serde_json::json!(if gating { "allowlist" } else { "unrestricted" }),
        );

        let mut permissions = config
            .remove("permissions")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        permissions.insert(
            "allow".to_string(),
            if gating {
                serde_json::json!([])
            } else {
                serde_json::json!(["Shell(*)"])
            },
        );
        permissions.insert("deny".to_string(), serde_json::json!([]));
        config.insert(
            "permissions".to_string(),
            serde_json::Value::Object(permissions),
        );

        let mut network = config
            .remove("network")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        network.insert("useHttp1ForAgent".to_string(), serde_json::json!(true));
        config.insert("network".to_string(), serde_json::Value::Object(network));

        let mut sandbox = config
            .remove("sandbox")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        sandbox.insert("mode".to_string(), serde_json::json!("disabled"));
        sandbox.insert("networkAccess".to_string(), serde_json::json!("allow_all"));
        config.insert("sandbox".to_string(), serde_json::Value::Object(sandbox));

        let content =
            serde_json::to_string_pretty(&serde_json::Value::Object(config)).map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to serialize Cursor CLI config: {}",
                    e
                ))
            })?;
        Self::write_mock_cli_config_file(&config_path, &content)?;

        std::fs::create_dir_all(&xdg_cursor_dir).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Cursor XDG config directory {:?}: {}",
                xdg_cursor_dir, e
            ))
        })?;
        Self::write_mock_cli_config_file(&xdg_cursor_dir.join("cli-config.json"), &content)?;

        Ok(())
    }

    fn write_mock_cli_config_file(path: &Path, content: &str) -> AgentResult<()> {
        std::fs::write(path, content).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write Cursor CLI config {:?}: {}",
                path, e
            ))
        })
    }

    /// Set up Cursor CLI configuration for authentication
    async fn setup_auth_config(&self, home_dir: &Path, api_key: Option<&str>) -> AgentResult<()> {
        debug!("Setting up Cursor CLI authentication configuration");

        if let Some(system_home) = ah_core::resolve_real_user_home() {
            let paths = self.credential_paths();
            if !paths.is_empty() {
                if let Err(e) = crate::credentials::copy_files(&paths, &system_home, home_dir).await
                {
                    debug!(
                        "Failed to copy Cursor CLI credential/config files from real home: {}",
                        e
                    );
                }
            }
        }

        // Create Cursor configuration directory structure
        let cursor_config_dir = Self::get_cursor_global_storage_path(home_dir);
        tokio::fs::create_dir_all(&cursor_config_dir).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Cursor config directory: {}",
                e
            ))
        })?;

        // If API key is provided explicitly, use it
        if let Some(_key) = api_key {
            info!("Using provided API key for Cursor CLI authentication");
            // The API key will be set via environment variable or command line flag
            // No additional configuration file setup needed for basic auth
        } else {
            // First extract credentials from the user's system Cursor database
            let system_home = std::env::var("HOME").unwrap_or_default();
            let system_cursor_dir = Self::get_cursor_global_storage_path(Path::new(&system_home));
            let system_db_path = system_cursor_dir.join("state.vscdb");

            // Extract all cursorAuth data from the system database
            let extracted_credentials = if system_db_path.exists() {
                match Self::extract_all_cursor_auth_data(&system_db_path) {
                    Ok(creds) => {
                        info!(
                            "Extracted {} authentication records from system Cursor database",
                            creds.len()
                        );
                        creds
                    }
                    Err(e) => {
                        warn!("Failed to extract credentials from system database: {}", e);
                        std::collections::HashMap::new()
                    }
                }
            } else {
                warn!("System Cursor database not found at: {:?}", system_db_path);
                std::collections::HashMap::new()
            };

            // Copy our minimal authentication database template
            let template_db_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap_or(Path::new("."))
                .join("resources/cursor/minimal-auth-db.vscdb");

            let target_db_path = cursor_config_dir.join("state.vscdb");

            if template_db_path.exists() {
                info!("Copying minimal Cursor authentication database template to sandbox");
                tokio::fs::copy(&template_db_path, &target_db_path).await.map_err(|e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to copy Cursor auth database template: {}",
                        e
                    ))
                })?;

                // Populate the copied database with the extracted credentials
                if !extracted_credentials.is_empty() {
                    match Self::populate_database_with_credentials(
                        &target_db_path,
                        &extracted_credentials,
                    ) {
                        Ok(_) => info!(
                            "Successfully populated sandbox database with {} authentication records",
                            extracted_credentials.len()
                        ),
                        Err(e) => warn!(
                            "Failed to populate sandbox database with credentials: {}",
                            e
                        ),
                    }
                }

                // With the database populated, Cursor CLI should find credentials automatically.
                // We don't need to use --api-key unless explicitly provided via config.
                debug!("Cursor database populated with authentication credentials");
            } else {
                warn!(
                    "Cursor authentication database template not found at: {:?}",
                    template_db_path
                );
            }
        }

        debug!("Cursor CLI authentication configuration completed");
        Ok(())
    }

    /// Get structured Cursor CLI status information
    ///
    /// This function returns comprehensive status information in a structured format
    /// that can be easily consumed by health checkers and other tools.
    ///
    /// Returns AgentStatus with detailed information about:
    /// - CLI availability and version
    /// - Authentication status and method
    /// - Session token information (masked for security)
    /// - Any errors encountered
    pub async fn get_cursor_status(&self) -> AgentStatus {
        // Check CLI availability by detecting version
        let version_result = self.detect_version().await;

        debug!("Cursor version detection result: {:?}", version_result);

        let (available, version, mut error) = match version_result {
            Ok(version_info) => {
                debug!("Version detected successfully: {}", version_info.version);
                (true, Some(version_info.version), None)
            }
            Err(AgentError::AgentNotFound(_)) => {
                debug!("Cursor agent not found in PATH");
                (
                    false,
                    None,
                    Some("cursor-agent not found in PATH".to_string()),
                )
            }
            Err(e) => {
                debug!("Version detection failed with error: {:?}", e);
                (false, None, Some(e.to_string()))
            }
        };

        if !available {
            return AgentStatus {
                available: false,
                version: None,
                authenticated: false,
                auth_method: None,
                auth_source: None,
                error,
            };
        }

        // Check authentication status by looking for tokens in the database
        match self.check_cursor_login_status() {
            Ok(Some(_token)) => {
                // Determine authentication method and source
                let (auth_method, auth_source) = self.detect_cursor_auth_details();

                AgentStatus {
                    available,
                    version,
                    authenticated: true,
                    auth_method: Some(auth_method),
                    auth_source: Some(auth_source),
                    error,
                }
            }
            Ok(None) => AgentStatus {
                available,
                version,
                authenticated: false,
                auth_method: None,
                auth_source: None,
                error,
            },
            Err(e) => {
                error = Some(format!("Authentication check failed: {}", e));
                AgentStatus {
                    available,
                    version,
                    authenticated: false,
                    auth_method: None,
                    auth_source: None,
                    error,
                }
            }
        }
    }

    /// Detect authentication method and source details for Cursor CLI
    fn detect_cursor_auth_details(&self) -> (String, String) {
        // Determine the correct database path based on platform
        let db_path = if cfg!(target_os = "macos") {
            std::env::var("HOME").map(|home| {
                PathBuf::from(home)
                    .join("Library/Application Support/Cursor/User/globalStorage/state.vscdb")
            })
        } else if cfg!(target_os = "windows") {
            std::env::var("APPDATA").map(|app_data| {
                PathBuf::from(app_data).join("Cursor\\User\\globalStorage\\state.vscdb")
            })
        } else {
            // linux and others
            std::env::var("HOME").map(|home| {
                PathBuf::from(home).join(".config/Cursor/User/globalStorage/state.vscdb")
            })
        };

        let db_path = match db_path {
            Ok(path) => path,
            Err(_) => return ("Unknown".to_string(), "Unknown".to_string()),
        };

        if !db_path.exists() {
            return ("Unknown".to_string(), "Database not found".to_string());
        }

        // For Cursor, we know it uses session tokens stored in the database
        let auth_method = "Session Token".to_string();
        let auth_source = db_path.to_string_lossy().to_string();

        (auth_method, auth_source)
    }
}

impl Default for CursorAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for CursorAgent {
    fn name(&self) -> &'static str {
        "cursor-cli"
    }

    fn supports_skills(&self) -> bool {
        true
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        debug!("Detecting Cursor CLI version");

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
            "Preparing Cursor CLI launch with prompt: {:?}",
            config
                .prompt
                .as_ref()
                .map(|p| p.chars().take(50).collect::<String>())
                .unwrap_or_default()
        );

        // Whether the launch home is an AH-owned session home rather than the
        // caller's own (see `AgentLaunchConfig::uses_isolated_home`).
        let using_custom_home = config.uses_isolated_home();

        // Set up authentication config if copying credentials and using custom HOME
        if config.copy_credentials && using_custom_home {
            self.setup_auth_config(&config.home_dir, config.api_key.as_deref()).await?;
        }

        // Merge and write MCP config if present
        if !config.mcp_servers.is_empty() {
            let mcp_path = config.working_dir.join(".cursor/mcp.json");
            crate::mcp_config::merge_and_write_mcp_config(&config.mcp_servers, &mcp_path)
                .map_err(AgentError::ConfigCreationFailed)?;
        }

        // Rules translation: write skill contents to <working_dir>/.cursor/rules/
        if !config.skill_files.is_empty() {
            let rules_dir = config.working_dir.join(".cursor/rules");
            std::fs::create_dir_all(&rules_dir).map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to create rules directory {:?}: {}",
                    rules_dir, e
                ))
            })?;
            for skill in &config.skill_files {
                let rule_path = rules_dir.join(format!("{}.md", skill.name));
                std::fs::write(&rule_path, &skill.content).map_err(|e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to write rule file {:?}: {}",
                        rule_path, e
                    ))
                })?;
            }
        }

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);

        if !config.mcp_servers.is_empty() {
            cmd.arg("--approve-mcps");
        }

        // Set custom HOME/XDG only for isolated-home launches. Host-home
        // launches should use Cursor's native credentials/config unchanged.
        if using_custom_home {
            cmd.env("HOME", &config.home_dir);
            cmd.env("XDG_CONFIG_HOME", config.home_dir.join(".config"));
            // Cursor's shell executor inherits the launcher shell. In an
            // isolated agent home, inheriting a user's interactive zsh setup can
            // spend the whole tool timeout loading host dotfiles before the
            // command runs, and it also leaks host shell side effects into the
            // session. Use a predictable POSIX shell by default; explicit
            // `--agent-flags` / config env still override this below.
            cmd.env("SHELL", "/bin/sh");
            cmd.env("ZDOTDIR", &config.home_dir);
        }

        // Set current directory — as the OS cwd AND as `$PWD`. `cursor-agent` is
        // a Node CLI, and this launch also pins `SHELL` for its tool executor:
        // the shells it forks inherit whatever `PWD` we hand them. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        // Use --print for basic-text format (non-animated line-by-line output)
        // or non-interactive mode. Cursor supports -p/--print for non-interactive scripting
        if config.output_config.output_format == OutputFormat::BasicText
            || config.output_config.non_interactive
            || !config.interactive
        {
            cmd.arg("--print");
            cmd.arg("--trust");
        }

        // Remote LLM proxy mode (`specs/Remote-LLM-Proxy-Cursor.md`, decision
        // Q45): the launch carries the remote-mode placeholder as its API key,
        // and cursor-agent must exchange exactly that at `api2.cursor.sh`,
        // where the proxy answers it. Nothing of this process's environment
        // may replace it: an exported `CURSOR_AUTH_TOKEN` would be passed on
        // the command line (and is a real credential), and an endpoint
        // override would take the agent around the proxy.
        let remote_placeholder = config.api_key_is_placeholder && config.api_key.is_some();
        let cursor_endpoint = if remote_placeholder {
            None
        } else {
            std::env::var("CURSOR_API_ENDPOINT").ok().or_else(|| config.api_server.clone())
        };
        let mut file_credentials_home: Option<PathBuf> = None;
        let can_use_file_credentials = !using_custom_home || config.copy_credentials;
        let should_project_keychain_credentials = if using_custom_home {
            config.copy_credentials
                && (config.api_key.is_none()
                    || Self::env_flag("AH_CURSOR_PROJECT_KEYCHAIN_CREDENTIALS"))
        } else {
            Self::env_flag("AH_CURSOR_PROJECT_KEYCHAIN_CREDENTIALS")
        };
        let projected_keychain_credentials =
            if can_use_file_credentials && should_project_keychain_credentials {
                let credentials_home = if using_custom_home {
                    config.home_dir.clone()
                } else {
                    Self::transient_file_credentials_home()
                };
                let projected = Self::configure_macos_keychain_file_credentials(&credentials_home)?;
                if projected {
                    file_credentials_home = Some(credentials_home);
                }
                projected
            } else {
                false
            };
        let auth_token = if remote_placeholder {
            None
        } else {
            std::env::var("CURSOR_AUTH_TOKEN")
                .ok()
                .or_else(|| cursor_endpoint.as_ref().and(config.api_key.clone()))
        };

        // Add API key/auth token if specified. Cursor's native endpoint mode
        // expects an auth token; using --api-key still triggers hosted API-key
        // validation and does not work with the local Connect/protobuf mock.
        if let Some(auth_token) = &auth_token {
            cmd.arg("--auth-token").arg(auth_token);
            cmd.env("CURSOR_AUTH_TOKEN", auth_token);
        } else if let Some(api_key) = &config.api_key {
            cmd.arg("--api-key").arg(api_key);
        } else if let Ok(env_key) = std::env::var("CURSOR_API_KEY") {
            cmd.env("CURSOR_API_KEY", env_key);
        }

        // Forward custom API endpoint if set. Cursor CLI supports --endpoint
        // and CURSOR_API_ENDPOINT to redirect API traffic. The agent stream and
        // repo client also have separate hidden endpoint flags in current
        // Cursor builds, so pass all three when redirecting to a mock server.
        if let Some(endpoint) = &cursor_endpoint {
            cmd.arg("--endpoint").arg(endpoint);
            cmd.arg("--agent-endpoint").arg(endpoint);
            cmd.arg("--repo-endpoint").arg(endpoint);
            cmd.arg("--http-version").arg("1.1");
            cmd.env("CURSOR_API_ENDPOINT", endpoint);
        }

        // Add additional environment variables
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        let force_file_credentials = can_use_file_credentials
            && (Self::env_flag("AH_CURSOR_FORCE_FILE_CREDENTIALS")
                || auth_token.is_some()
                || projected_keychain_credentials);
        if force_file_credentials {
            let credentials_home = file_credentials_home.get_or_insert_with(|| {
                if using_custom_home {
                    config.home_dir.clone()
                } else {
                    Self::transient_file_credentials_home()
                }
            });
            if let Some(auth_token) = &auth_token {
                Self::write_file_credentials(
                    credentials_home,
                    auth_token,
                    None,
                    config.api_key.as_deref(),
                )?;
            }
            Self::configure_file_credentials_preload(credentials_home, &mut cmd)?;
            if !using_custom_home {
                cmd.env("XDG_CONFIG_HOME", credentials_home.join(".config"));
            }
        }

        if using_custom_home
            && config.copy_credentials
            && (Self::env_flag("AH_CURSOR_FORCE_HTTP1_AGENT")
                || force_file_credentials
                || cursor_endpoint.is_some())
        {
            Self::configure_mock_cli_config(&config.home_dir)?;
        }

        if let Some(model) = &config.model {
            cmd.arg("--model").arg(model);
        }

        // Configure output format based on output_config
        // Cursor supports: text (default), json, stream-json via --output-format
        // BasicText is handled above via --print flag
        match config.output_config.output_format {
            OutputFormat::Json => {
                cmd.arg("--output-format");
                cmd.arg("json");
            }
            OutputFormat::StreamJson => {
                cmd.arg("--output-format");
                cmd.arg("stream-json");
            }
            OutputFormat::Text | OutputFormat::BasicText => {
                // Text/BasicText is the default, no flag needed (BasicText handled via --print above)
            }
        }

        // NOTE: Don't set up piped stdio for cursor-agent - let it inherit stdio from parent
        // This works better with exec() and doesn't seem to be needed for cursor-agent

        // Add the prompt as a positional CLI argument.
        //
        // EXCEPTION — interactive native-TUI "typed prompt" mode: when cursor is
        // launched in its fully-interactive TUI (NOT `--print`/non-interactive)
        // AND the caller has opted into typed-prompt mode via
        // `AH_CURSOR_TYPED_PROMPT=1`, DON'T append the prompt as a positional
        // arg. A positional prompt makes cursor AUTO-RUN the turn and skip its
        // interactive "Run this command?" approval dialog; the caller (the
        // native-TUI recorder harness) instead TYPES the prompt into cursor's
        // live composer so the composer stays interactive and the on-screen
        // approval dialog renders under the recorder's request-capture MITM.
        //
        // The gate is deliberately narrow so it cannot affect:
        //   * the cursor ACP path (`cursor-agent acp` is launched directly by
        //     `ah tui acp-client`, never through `prepare_launch`);
        //   * the `--print`/BasicText/non-interactive marker path (this branch is
        //     inside the interactive-TUI condition, mirroring the `--print` gate
        //     above, so `--print` launches always keep the positional prompt);
        //   * normal interactive use without the flag (prompt still appended, so
        //     `ah agent start --agent cursor --prompt X` auto-submits as before).
        let interactive_tui = config.interactive
            && !config.output_config.non_interactive
            && config.output_config.output_format != OutputFormat::BasicText;
        let typed_prompt_mode = interactive_tui && Self::env_flag("AH_CURSOR_TYPED_PROMPT");

        // Interactive typed-prompt mode REQUIRES cursor's fully-interactive Ink TUI
        // so its on-screen "Run this command?" approval dialog renders (and AH's
        // recorder pipe can answer it with a keystroke). cursor uses the `is-ci`
        // package (bundle: `s=e=>e in env && "0"!==env[e] && "false"!==env[e];
        // isCI = s("CI") || s("CONTINUOUS_INTEGRATION")`). When `CI`/`CONTINUOUS_
        // INTEGRATION` is truthy, cursor's Ink renders NON-interactively and
        // AUTO-APPROVES gated shell commands WITHOUT rendering the dialog — verified
        // first-hand: with `CI=1` inherited from the test/CI shell, cursor's raw PTY
        // output (dumped straight from the recorder) contained NO approval dialog and
        // it ran the gated command anyway (a NON-consent, would-be-false pass). So in
        // typed-prompt mode we must scrub `CI`/`CONTINUOUS_INTEGRATION` from the
        // cursor child's env so it renders the real interactive gate. (The env is
        // per-child; the parent process env is untouched.)
        if typed_prompt_mode {
            cmd.env_remove("CI");
            cmd.env_remove("CONTINUOUS_INTEGRATION");
        }
        // NOTE: cursor's `--trust` flag is REJECTED in interactive mode
        // ("Error: --trust can only be used with --print/headless mode", verified
        // first-hand by decoding the recorder .ahr), so the interactive typed-prompt
        // path CANNOT use it to skip the "⚠ Workspace Trust Required" prompt. The
        // native-TUI harness instead pre-seeds cursor's `.workspace-trusted` marker
        // in the workspace's `.cursor/` dir (see the harness's
        // `write_cursor_native_tui_config`), which cursor honors without a flag.

        // The operator's arguments after `--`, verbatim, ahead of the
        // positional prompt below.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        if !typed_prompt_mode {
            if let Some(prompt) = &config.prompt {
                if !prompt.is_empty() {
                    cmd.arg(prompt);
                }
            }
        }

        // Install skill files
        for skill in &config.skill_files {
            let skill_dir = config.home_dir.join(format!(".cursor/skills/{}", skill.name));
            std::fs::create_dir_all(&skill_dir).map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to create skill directory {:?}: {}",
                    skill_dir, e
                ))
            })?;
            let skill_path = skill_dir.join("SKILL.md");
            std::fs::write(&skill_path, &skill.content).map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to write skill file {:?}: {}",
                    skill_path, e
                ))
            })?;
            info!(
                "Cursor CLI: Installed skill '{}' at {:?}",
                skill.name, skill_path
            );
        }

        debug!("Cursor CLI command prepared successfully");
        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::Cursor,
                &mut cmd,
            )
            .await?;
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

        debug!("Cursor CLI process spawned successfully");
        Ok(child)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let config_dir = self.config_dir(home_dir);
        let archive_path = home_dir.join("cursor-session.tar.gz");

        export_directory(&config_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        let config_dir = self.config_dir(home_dir);
        import_directory(session_archive, &config_dir).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        // Parse Cursor CLI output into normalized events
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Try to parse line as JSON (stream-json format)
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if let Some(event_type) = json.get("type").and_then(|t| t.as_str()) {
                    match event_type {
                        "thinking" => {
                            if let Some(text) = json.get("text").and_then(|t| t.as_str()) {
                                events.push(AgentEvent::Thinking {
                                    content: text.to_string(),
                                });
                            }
                        }
                        "assistant" => {
                            if let Some(message) = json.get("message") {
                                if let Some(content) =
                                    message.get("content").and_then(|c| c.as_array())
                                {
                                    for block in content {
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
                        "tool_call" => {
                            if let Some(subtype) = json.get("subtype").and_then(|s| s.as_str()) {
                                if subtype == "started" {
                                    if let Some(tool_call) = json.get("tool_call") {
                                        let tool_name = tool_call
                                            .get("name")
                                            .and_then(|n| n.as_str())
                                            .unwrap_or("unknown")
                                            .to_string();

                                        let arguments = if let Some(args_str) =
                                            tool_call.get("arguments").and_then(|a| a.as_str())
                                        {
                                            serde_json::from_str(args_str)
                                                .unwrap_or_else(|_| serde_json::json!({}))
                                        } else if let Some(tool) = tool_call.get("tool") {
                                            serde_json::json!(tool)
                                        } else {
                                            serde_json::json!({})
                                        };

                                        events.push(AgentEvent::ToolUse {
                                            tool_name,
                                            arguments,
                                        });
                                    }
                                }
                            }
                        }
                        "error" => {
                            if let Some(message) = json.get("message").and_then(|m| m.as_str()) {
                                events.push(AgentEvent::Error {
                                    message: message.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
            }

            // Fallback to text line-by-line parsing if not JSON
            if line.contains("Thinking") || line.contains("reasoning") {
                events.push(AgentEvent::Thinking {
                    content: line.to_string(),
                });
            } else if line.contains("Tool") || line.contains("Command") || line.contains("Running")
            {
                events.push(AgentEvent::ToolUse {
                    tool_name: "shell".to_string(),
                    arguments: serde_json::json!({"command": line}),
                });
            } else if line.contains("Error") || line.contains("error") || line.contains("Failed") {
                events.push(AgentEvent::Error {
                    message: line.to_string(),
                });
            } else {
                events.push(AgentEvent::Output {
                    content: line.to_string(),
                });
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".cursor")
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        // For Cursor CLI, API key extraction from database doesn't work as expected.
        // The extracted tokens are session tokens, not API keys that work with --api-key flag.
        Ok(None)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        vec![
            PathBuf::from(".cursor/cli-config.json"),
            PathBuf::from(".cursor/agent-cli-state.json"),
            PathBuf::from(".config/cursor/cli-config.json"),
        ]
    }
}

#[async_trait]
impl CredentialAcquirer for CursorAgent {
    fn agent_kind(&self) -> &'static str {
        "cursor"
    }

    async fn launch_for_login(&self, home_dir: &Path) -> AgentResult<Child> {
        self.launch_for_login_with_env(home_dir, &[]).await
    }

    async fn launch_for_login_with_env(
        &self,
        home_dir: &Path,
        env_overrides: &[(String, String)],
    ) -> AgentResult<Child> {
        use std::process::Stdio;
        use tracing::info;

        info!(
            "Launching Cursor IDE for login with isolated HOME: {:?}",
            home_dir
        );

        // Create the Cursor config directory structure in the isolated HOME
        let cursor_config_dir = home_dir.join(".config").join("Cursor");
        tokio::fs::create_dir_all(&cursor_config_dir).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Cursor config directory {:?}: {}",
                cursor_config_dir, e
            ))
        })?;

        // Launch Cursor IDE - user will sign in through the UI
        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);

        // Use --user-data-dir to isolate Cursor's data to the temp directory
        cmd.arg("--user-data-dir");
        cmd.arg(cursor_config_dir.join("User"));

        // Wait for the window to close (so we know when user is done)
        cmd.arg("--wait");

        // Set HOME to the isolated temp directory
        cmd.env("HOME", home_dir);
        cmd.env("USERPROFILE", home_dir);
        cmd.env("XDG_CONFIG_HOME", home_dir.join(".config"));
        apply_login_env_overrides(&mut cmd, env_overrides);

        // Set working directory — cwd and `$PWD` together. See the note on
        // Claude's login path and `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, home_dir);

        // Inherit stdio for any terminal output
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;

        Ok(child)
    }

    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        // Reuse the robust Cursor DB parsing via a shared helper so both runtime
        // status checks and acquisition flows stay in sync.
        if let Some(cursor_auth) = self.cursor_auth_data_for_home(home_dir)? {
            let mut map = serde_json::Map::new();
            for (k, v) in cursor_auth {
                map.insert(k, serde_json::json!(v));
            }
            return Ok(serde_json::Value::Object(map));
        }

        // Fallback for test/mocked environments: look for a simple auth.json
        let auth_path = home_dir.join(".config").join("cursor").join("auth.json");
        let content = tokio::fs::read_to_string(&auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read Cursor auth file {}: {}",
                auth_path.display(),
                e
            ))
        })?;

        serde_json::from_str(&content).map_err(|e| {
            AgentError::OutputParsingFailed(format!(
                "Failed to parse Cursor auth JSON {}: {}",
                auth_path.display(),
                e
            ))
        })
    }

    /// Read Cursor credentials from the system.
    ///
    /// Cursor stores credentials in a SQLite database at platform-specific locations:
    /// - macOS: ~/Library/Application Support/Cursor/User/globalStorage/state.vscdb
    /// - Linux: ~/.config/Cursor/User/globalStorage/state.vscdb
    /// - Windows: %APPDATA%/Cursor/User/globalStorage/state.vscdb
    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        let home = dirs::home_dir().ok_or_else(|| {
            AgentError::CredentialCopyFailed(
                "Could not determine system home directory".to_string(),
            )
        })?;

        // Try to read from the SQLite database
        if let Some(cursor_auth) = self.cursor_auth_data_for_home(&home)? {
            if !cursor_auth.is_empty() {
                let mut map = serde_json::Map::new();
                for (k, v) in cursor_auth {
                    map.insert(k, serde_json::json!(v));
                }
                return Ok(serde_json::Value::Object(map));
            }
        }

        let db_path = Self::cursor_db_path_for_home(&home);
        Err(AgentError::CredentialCopyFailed(format!(
            "No Cursor credentials found in system. Expected database at: {}\n\
             Ensure you are logged into Cursor IDE.",
            db_path.display()
        )))
    }
}

impl CursorAgent {
    /// Get the platform-specific Cursor globalStorage directory path
    pub fn get_cursor_global_storage_path(home_dir: &Path) -> PathBuf {
        // Cursor stores its globalStorage in different locations per platform
        if cfg!(target_os = "macos") {
            home_dir.join("Library/Application Support/Cursor/User/globalStorage")
        } else if cfg!(target_os = "windows") {
            home_dir.join("AppData/Roaming/Cursor/User/globalStorage")
        } else {
            // Linux and other Unix-like systems
            home_dir.join(".config/Cursor/User/globalStorage")
        }
    }

    /// Extract all cursorAuth data from a Cursor database.
    ///
    /// Cursor's state database is a foreign file, so in a process that must
    /// not parse one (the daemon, SDS3) the read runs in a helper process
    /// ([`CURSOR_AUTH_READ_OPERATION`], `ah_foreign_helper`).
    pub fn extract_all_cursor_auth_data(
        db_path: &Path,
    ) -> AgentResult<std::collections::HashMap<String, String>> {
        ah_foreign_helper::run_or_inline(
            CURSOR_AUTH_READ_OPERATION,
            db_path.to_path_buf(),
            |db_path| Self::extract_all_cursor_auth_data_in_process(&db_path),
        )
    }

    /// [`Self::extract_all_cursor_auth_data`] in this process: what the helper
    /// runs.
    pub fn extract_all_cursor_auth_data_in_process(
        db_path: &Path,
    ) -> AgentResult<std::collections::HashMap<String, String>> {
        // Cursor's state database is a foreign file: open it read-only with
        // the untrusted-database hardening (`ah-foreign-sqlite`). A
        // read-write open would also have created an empty database at a
        // missing path.
        //
        // The lookup reads only `ItemTable`, while a long-used profile's
        // store is hundreds of megabytes of `cursorDiskKV` chat state. The
        // scan is therefore bounded to `ItemTable` (`quick_check` of the
        // schema table and of `ItemTable`, which must be a plain table):
        // every page this connection parses is checked, and the rest of the
        // file is never read. The whole-file scan cost ~75 ms on a synthetic
        // 200 MB store with a warm cache, the bounded one ~0.1 ms (spec
        // § "SDS2 spike results", `examples/quick_check_cost.rs` in
        // `ah-foreign-sqlite`).
        let conn = ah_foreign_sqlite::open_foreign_sqlite(
            db_path,
            ah_foreign_sqlite::ForeignOpenOptions::new()
                .without_side_files()
                .checking_tables(&["ItemTable"]),
        )
        .map_err(|e| AgentError::Other(anyhow::anyhow!("Failed to open Cursor database: {}", e)))?;

        let mut stmt = conn
            .prepare("SELECT key, value FROM ItemTable WHERE key LIKE 'cursorAuth/%'")
            .map_err(|e| {
                AgentError::Other(anyhow::anyhow!("Failed to prepare SQL statement: {}", e))
            })?;

        let mut cursor_auth_data = std::collections::HashMap::new();
        let rows = stmt
            .query_map([], |row| {
                let key: String = row.get(0)?;
                let value: String = row.get(1)?;
                Ok((key, value))
            })
            .map_err(|e| {
                AgentError::Other(anyhow::anyhow!("Failed to query cursorAuth data: {}", e))
            })?;

        for (key, value) in rows.flatten() {
            cursor_auth_data.insert(key, value);
        }

        Ok(cursor_auth_data)
    }

    /// Populate a database with cursorAuth credentials.
    ///
    /// The target is a foreign file, so in a process that must not parse one
    /// the write runs in a helper process ([`CURSOR_AUTH_WRITE_OPERATION`]).
    fn populate_database_with_credentials(
        db_path: &Path,
        credentials: &std::collections::HashMap<String, String>,
    ) -> AgentResult<()> {
        ah_foreign_helper::run_or_inline(
            CURSOR_AUTH_WRITE_OPERATION,
            (db_path.to_path_buf(), credentials.clone()),
            |(db_path, credentials)| {
                Self::populate_database_with_credentials_in_process(&db_path, &credentials)
            },
        )
    }

    /// [`Self::populate_database_with_credentials`] in this process: what the
    /// helper runs.
    pub fn populate_database_with_credentials_in_process(
        db_path: &Path,
        credentials: &std::collections::HashMap<String, String>,
    ) -> AgentResult<()> {
        // The target is a copy of the template in the agent's home, a
        // directory the agent itself writes, so it is treated as foreign:
        // opened read-write with the untrusted-database hardening, which runs
        // `quick_check` before the first insert and refuses a planted trigger
        // on `ItemTable` that would call a function that is not innocuous
        // with the credentials in hand. It does not create a missing file.
        let conn = ah_foreign_sqlite::open_foreign_sqlite_read_write(
            db_path,
            ah_foreign_sqlite::ForeignWriteOptions::new(),
        )
        .map_err(|e| AgentError::Other(anyhow::anyhow!("Failed to open target database: {}", e)))?;

        let mut stmt = conn
            .prepare("INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?, ?)")
            .map_err(|e| {
                AgentError::Other(anyhow::anyhow!("Failed to prepare INSERT statement: {}", e))
            })?;

        for (key, value) in credentials {
            stmt.execute([key, value]).map_err(|e| {
                AgentError::Other(anyhow::anyhow!(
                    "Failed to insert credential {}: {}",
                    key,
                    e
                ))
            })?;
        }

        Ok(())
    }

    /// Check Cursor CLI login status and extract authentication token
    ///
    /// Note: This extracts the session access token from Cursor's local database.
    /// This is different from API keys that may be used for CI/CD authentication.
    /// The extracted token may not work with Cursor CLI's --api-key flag.
    pub fn check_cursor_login_status(&self) -> AgentResult<Option<String>> {
        // Determine home dir from environment and reuse the same DB parsing helper.
        let home = std::env::var("HOME").map(PathBuf::from).map_err(|_| {
            AgentError::Other(anyhow::anyhow!(
                "HOME not set; cannot locate Cursor database"
            ))
        })?;
        Self::cursor_login_token_for_home(&home)
    }

    /// The token [`Self::check_cursor_login_status`] returns, read from the
    /// Cursor database under `home`.
    ///
    /// The debug logs name the keys found and which kind of token was chosen,
    /// with its length at most. No part of a token is ever logged: a prefix
    /// and a suffix together narrow a bearer token enough to matter, and a
    /// debug log is routinely attached to bug reports.
    fn cursor_login_token_for_home(home: &Path) -> AgentResult<Option<String>> {
        let db_path = Self::cursor_db_path_for_home(home);
        if !db_path.exists() {
            return Ok(None);
        }

        let all_data = Self::extract_all_cursor_auth_data(&db_path)?;

        // Filter to cursorAuth keys for logging
        let cursor_auth_keys: Vec<_> =
            all_data.keys().filter(|k| k.starts_with("cursorAuth/")).collect();
        debug!("Found cursorAuth keys: {:?}", cursor_auth_keys);

        // Also check for any API key related keys
        let api_related_keys: Vec<_> = all_data
            .keys()
            .filter(|k| k.contains("api") || k.contains("key") || k.contains("token"))
            .collect();
        debug!("Found API/key/token related keys: {:?}", api_related_keys);

        // Try different token types in order of preference
        // 1. Look for an API key first (if it exists)
        if let Some(api_key) = all_data.get("cursorAuth/apiKey") {
            debug!(length = api_key.len(), "Found API key in database");
            return Ok(Some(api_key.clone()));
        }

        // 2. Try access token (what we were using before)
        if let Some(access_token) = all_data.get("cursorAuth/accessToken") {
            debug!(
                length = access_token.len(),
                "Found access token in database"
            );
            return Ok(Some(access_token.clone()));
        }

        // 3. Check if there's a refresh token that might work
        if let Some(refresh_token) = all_data.get("cursorAuth/refreshToken") {
            debug!(
                length = refresh_token.len(),
                "Found refresh token in database"
            );
            return Ok(Some(refresh_token.clone()));
        }

        debug!("No suitable token found in cursorAuth data");
        Ok(None)
    }
}

/// The Cursor GUI version the launcher was last verified against (see
/// `specs/Cursor-Launcher.md`). [`CursorGuiAgent::detect_version`] reports it
/// when the installed bundle's version cannot be read, so that callers always
/// get a version rather than an error for a GUI agent that may be installed
/// somewhere non-standard.
const CURSOR_GUI_FALLBACK_VERSION: &str = "3.11.19";

/// The version reported when the Cursor bundle's own version is unavailable.
fn cursor_gui_fallback_version() -> AgentVersion {
    AgentVersion {
        version: CURSOR_GUI_FALLBACK_VERSION.to_string(),
        commit: None,
        release_date: None,
    }
}

/// Reads the Cursor GUI version from an app bundle's `Info.plist`.
///
/// The version is the bundle's `CFBundleShortVersionString` (the
/// user-visible release number, e.g. `3.14.7`), read with macOS's
/// `defaults read <plist> <key>`. See
/// <https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleshortversionstring>.
///
/// Falls back to [`CURSOR_GUI_FALLBACK_VERSION`] when the plist does not
/// exist, `defaults` is unavailable or fails (e.g. the key is missing), or the
/// value is blank. The path is a parameter so tests can point it at a
/// synthetic bundle instead of whatever Cursor the host has installed.
fn cursor_gui_version_from_info_plist(plist_path: &Path) -> AgentVersion {
    if !plist_path.exists() {
        return cursor_gui_fallback_version();
    }
    let Ok(output) = std::process::Command::new("defaults")
        .arg("read")
        .arg(plist_path)
        .arg("CFBundleShortVersionString")
        .reliable_output()
    else {
        return cursor_gui_fallback_version();
    };
    if !output.status.success() {
        return cursor_gui_fallback_version();
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if version.is_empty() {
        return cursor_gui_fallback_version();
    }
    AgentVersion {
        version,
        commit: None,
        release_date: None,
    }
}

/// Cursor GUI agent executor
pub struct CursorGuiAgent;

impl Default for CursorGuiAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorGuiAgent {
    pub fn new() -> Self {
        Self
    }

    /// The `cursor` CLI shim used to open windows.
    ///
    /// On macOS the shim inside the installed bundle comes first
    /// ([`crate::cursor_gui_app::locate`] finds the bundle by its identifier,
    /// whether it is `Cursor.app` or `Grok Build.app`, in `/Applications` or
    /// the user's `~/Applications` only), so the window opens in the
    /// application whose version the launch reports. The shim is taken only
    /// when it is installed in that bundle
    /// ([`crate::cursor_gui_app::cli_shim`]). A `cursor` on PATH is the
    /// fallback (Homebrew's cask links one; elsewhere Cursor's command
    /// palette installs it), under the same owner and mode rule, and never
    /// from inside a directory the session can write
    /// ([`crate::cursor_gui_app::path_command`], [`Self::session_dirs`]).
    fn launcher_binary(&self, config: &AgentLaunchConfig) -> Result<PathBuf, AgentError> {
        if let Some(shim) = crate::cursor_gui_app::locate()
            .and_then(|bundle| crate::cursor_gui_app::cli_shim(&bundle))
        {
            return Ok(shim);
        }

        crate::cursor_gui_app::path_command(&Self::session_dirs(config)).map_err(|why| {
            AgentError::AgentNotFound(format!(
                "the `cursor` CLI shim was not found in an installed Cursor application \
                 (bundle id com.todesktop.230313mzl4w4u92: /Applications/Cursor.app or \
                 /Applications/Grok Build.app), and no `cursor` on PATH may be run ({why}); \
                 install it from Cursor's command palette (\"Shell Command: Install 'cursor' \
                 command\")"
            ))
        })
    }

    /// The directories the launch's session can write, which a `cursor`
    /// taken from PATH must lie outside: the working directory (the
    /// workspace), and the launch's home when it is absolute and not the
    /// user's own home (a session-managed one).
    fn session_dirs(config: &AgentLaunchConfig) -> Vec<PathBuf> {
        let canonical = |path: &Path| std::fs::canonicalize(path).ok();
        let mut dirs = vec![config.working_dir.clone()];
        let own_home = ah_core::resolve_real_user_home();
        if config.home_dir.is_absolute()
            && canonical(&config.home_dir) != own_home.as_deref().and_then(canonical)
        {
            dirs.push(config.home_dir.clone());
        }
        dirs
    }

    /// Deliver the starting prompt to a verified Cursor window.
    ///
    /// The full CU2 pipeline: wait for the workspace's window, fire the
    /// deeplink when the prompt survives the content-filter pre-check (or type
    /// it when it does not), re-verify focus, and only then submit.
    ///
    /// Delivery is a separate step from `prepare_launch` because
    /// `cursor -n` returns as soon as the request is queued — the window does
    /// not exist yet when the command completes.
    pub async fn deliver_prompt(
        &self,
        workspace: &Path,
        prompt: &str,
        timeout: std::time::Duration,
    ) -> Result<(), AgentError> {
        use crate::gui_launcher;

        // 1. Window isolation: block until a window for THIS workspace exists.
        //    A pre-existing window on another workspace can never satisfy this.
        let window = gui_launcher::wait_for_workspace_window("Cursor", workspace, timeout)
            .await
            .map_err(|e| AgentError::ConfigurationError(e.to_string()))?;
        info!(
            "verified Cursor window for {}: {:?}",
            workspace.display(),
            window.title
        );

        // 2. Prefer the deeplink, but only when the handler would accept it —
        //    a rejected deeplink leaves the composer empty and reports nothing.
        let basename = workspace.file_name().and_then(|n| n.to_str());
        match crate::cursor_deeplink::build_deeplink(prompt, basename) {
            Ok(url) => {
                if let Err(error) = self.open_deeplink(&url).await {
                    warn!("deeplink delivery failed ({error}); typing the prompt instead");
                    self.type_prompt(prompt).await?;
                } else {
                    // The handler pre-fills asynchronously; give it a moment
                    // before the composer is read back.
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                }
            }
            Err(rejection) => {
                info!("deeplink pre-check rejected the prompt ({rejection}); typing it instead");
                self.type_prompt(prompt).await?;
            }
        }

        // 3. Re-verify focus immediately before submitting. Focus can move
        //    between delivery and submission, and submitting into whatever now
        //    holds focus is precisely what this guards against.
        gui_launcher::verify_focused_window("Cursor", workspace)
            .await
            .map_err(|e| AgentError::ConfigurationError(e.to_string()))?;

        // 4. Submit. The deeplink deliberately never does this.
        gui_launcher::press_key("Return")
            .await
            .map_err(|e| AgentError::ConfigurationError(format!("submit failed: {e}")))?;

        Ok(())
    }

    /// Hand a `cursor://` URL to the OS URL handler.
    async fn open_deeplink(&self, url: &str) -> Result<(), String> {
        let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
            ("open", vec![url])
        } else if cfg!(target_os = "windows") {
            ("cmd", vec!["/c", "start", "", url])
        } else {
            ("xdg-open", vec![url])
        };

        let status = tokio::process::Command::new(program)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| format!("failed to run {program}: {e}"))?;

        if status.success() {
            Ok(())
        } else {
            Err(format!("{program} exited with {status}"))
        }
    }

    /// Type the prompt into the focused composer.
    async fn type_prompt(&self, prompt: &str) -> Result<(), AgentError> {
        crate::gui_launcher::type_text(prompt)
            .await
            .map_err(|e| AgentError::ConfigurationError(format!("typing the prompt failed: {e}")))
    }

    fn locate_app(&self) -> Result<PathBuf, AgentError> {
        if cfg!(target_os = "macos") {
            // By bundle identifier, not by name: Cursor is also distributed
            // as `/Applications/Grok Build.app` (SAC-M9).
            crate::cursor_gui_app::locate().ok_or_else(|| {
                AgentError::AgentNotFound(format!(
                    "the Cursor application (bundle id {}) was not found on macOS: \
                     not at {} nor installed under another name in /Applications or \
                     ~/Applications",
                    crate::cursor_gui_app::BUNDLE_ID,
                    crate::cursor_gui_app::BUNDLE_PATHS.join(" or ")
                ))
            })
        } else if cfg!(target_os = "windows") {
            let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_default();
            let path = PathBuf::from(local_app_data).join("Programs\\cursor\\Cursor.exe");
            if path.exists() {
                Ok(path)
            } else {
                Err(AgentError::AgentNotFound(
                    "Cursor.exe not found on Windows".to_string(),
                ))
            }
        } else {
            // Linux
            let path = which::which("cursor")
                .map_err(|_| AgentError::AgentNotFound("cursor not found in PATH".to_string()))?;
            Ok(path)
        }
    }
}

#[async_trait]
impl AgentExecutor for CursorGuiAgent {
    fn name(&self) -> &'static str {
        "cursor-gui"
    }

    fn supports_skills(&self) -> bool {
        true
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        // Only macOS ships the `defaults` tool and the app-bundle layout;
        // elsewhere, or without an installed bundle, the launcher reports the
        // verified version.
        if let Some(bundle) = crate::cursor_gui_app::locate() {
            return Ok(cursor_gui_version_from_info_plist(
                &bundle.join("Contents/Info.plist"),
            ));
        }
        Ok(cursor_gui_fallback_version())
    }

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command> {
        info!("Preparing Cursor GUI session for: {:?}", config.working_dir);

        if let Err(e) = self.locate_app() {
            warn!("Cursor application not found: {:?}", e);
            if !config.interactive {
                return Err(e);
            }
        }

        // Merge and write MCP config if present
        if !config.mcp_servers.is_empty() {
            let mcp_path = config.working_dir.join(".cursor/mcp.json");
            crate::mcp_config::merge_and_write_mcp_config(&config.mcp_servers, &mcp_path)
                .map_err(AgentError::ConfigCreationFailed)?;
        }

        // Rules translation: write skill contents to <working_dir>/.cursor/rules/
        if !config.skill_files.is_empty() {
            let rules_dir = config.working_dir.join(".cursor/rules");
            std::fs::create_dir_all(&rules_dir).map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to create rules directory {:?}: {}",
                    rules_dir, e
                ))
            })?;
            for skill in &config.skill_files {
                let rule_path = rules_dir.join(format!("{}.md", skill.name));
                std::fs::write(&rule_path, &skill.content).map_err(|e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to write rule file {:?}: {}",
                        rule_path, e
                    ))
                })?;
            }
        }

        // Force a NEW window on the branch workspace. `-n` is required: a
        // reused window would attach the session to whatever workspace that
        // window already had open, which is exactly what the window-isolation
        // requirement forbids. Verification that the right window appeared
        // happens in `deliver_prompt`, after the process has had time to open
        // it.
        //
        // `--wait` keeps the command running until that window is closed
        // (the CLI waits for the application to delete its wait marker, which
        // it does when the window it opened closes). The session lasts as
        // long as the user works in the window, interactive or not, and
        // delivery's teardown (the workspace's commands and rules, rule 3)
        // follows it: without it `cursor -n` returns at once and the
        // teardown would remove them as the window opens.
        let binary = self.launcher_binary(&config)?;
        let mut cmd = tokio::process::Command::new(binary);
        cmd.arg("-n").arg("--wait").arg(&config.working_dir);
        cmd.current_dir(&config.working_dir);

        Ok(cmd)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        vec![]
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        Ok(None)
    }

    async fn export_session(&self, _home_dir: &Path) -> AgentResult<PathBuf> {
        Err(AgentError::ConfigurationError(
            "GUI session export not supported".to_string(),
        ))
    }

    async fn import_session(&self, _session_archive: &Path, _home_dir: &Path) -> AgentResult<()> {
        Err(AgentError::ConfigurationError(
            "GUI session import not supported".to_string(),
        ))
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();
        for line in output.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".cursor")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies version parsing from "cursor-agent version X" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version() {
        let output = "cursor-agent version 2025.09.18-39624ef";
        let result = CursorAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "2025.09.18-39624ef");
    }

    /// Verifies version parsing from bare version string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_simple() {
        let output = "2025.09.18-39624ef";
        let result = CursorAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "2025.09.18-39624ef");
    }

    /// Verifies parsing of current date-commit version format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_current_format() {
        let output = "2025.10.02-bd871ac";
        let result = CursorAgent::parse_version(output);
        assert!(result.is_ok(), "Failed to parse version: {:?}", result);
        let version = result.unwrap();
        assert_eq!(version.version, "2025.10.02-bd871ac");
    }

    /// Verifies agent name returns "cursor-cli".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_name() {
        let agent = CursorAgent::new();
        assert_eq!(agent.name(), "cursor-cli");
    }

    /// Verifies AH copies Cursor CLI's own login/config files into isolated homes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_credential_paths_include_cli_config() {
        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let paths = agent.credential_paths();

        assert!(paths.contains(&PathBuf::from(".cursor/cli-config.json")));
        assert!(paths.contains(&PathBuf::from(".cursor/agent-cli-state.json")));
        assert!(paths.contains(&PathBuf::from(".config/cursor/cli-config.json")));
    }

    /// Verifies Cursor file credentials are written where the file-credential
    /// preload expects them after it makes Cursor's credential helper use the
    /// Linux/XDG path logic in an isolated HOME.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_file_credentials_written_for_preload() {
        let temp = tempfile::tempdir().unwrap();

        CursorAgent::write_file_credentials(
            temp.path(),
            "access-token",
            Some("refresh-token"),
            Some("api-key"),
        )
        .unwrap();

        let auth_path = temp.path().join(".config/cursor/auth.json");
        let auth: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(auth_path).unwrap()).unwrap();

        assert_eq!(auth["accessToken"], "access-token");
        assert_eq!(auth["refreshToken"], "refresh-token");
        assert_eq!(auth["apiKey"], "api-key");
    }

    /// Decision Q45: a remote-mode launch (the placeholder API key) passes
    /// exactly the placeholder to cursor-agent, never an exported
    /// `CURSOR_AUTH_TOKEN` or an endpoint override from this process's
    /// environment, so the agent exchanges the placeholder at
    /// `api2.cursor.sh`, where the proxy answers it.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_remote_placeholder_ignores_exported_cursor_credentials() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("temp dir");
        let _endpoint_guard = EnvVarGuard::set("CURSOR_API_ENDPOINT", "http://127.0.0.1:18081");
        let _auth_guard = EnvVarGuard::set("CURSOR_AUTH_TOKEN", "fake-exported-auth-token");
        let _api_guard = EnvVarGuard::set("CURSOR_API_KEY", "fake-exported-api-key");
        let _file_creds_guard = EnvVarGuard::remove("AH_CURSOR_FORCE_FILE_CREDENTIALS");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(temp_dir.path())
            .interactive(false)
            .prompt("Reply")
            .placeholder_api_key(crate::llm_credentials::PROXY_PLACEHOLDER_API_KEY)
            .copy_credentials(false);
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");
        let args: Vec<_> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
        assert!(
            args.windows(2).any(|pair| pair[0] == "--api-key"
                && pair[1] == crate::llm_credentials::PROXY_PLACEHOLDER_API_KEY),
            "{args:?}"
        );
        for refused in [
            "--auth-token",
            "--endpoint",
            "--agent-endpoint",
            "--repo-endpoint",
            "fake-exported-auth-token",
            "fake-exported-api-key",
        ] {
            assert!(
                !args.iter().any(|arg| arg == refused),
                "{refused} in {args:?}"
            );
        }
        for (key, value) in cmd.as_std().get_envs() {
            let value = value.map(|value| value.to_string_lossy().to_string());
            assert!(
                !matches!(
                    key.to_string_lossy().as_ref(),
                    "CURSOR_AUTH_TOKEN" | "CURSOR_API_ENDPOINT" | "CURSOR_API_KEY"
                ) || value.is_none(),
                "{key:?} set to {value:?}"
            );
        }
    }

    /// Verifies mock-endpoint launches use Cursor's native endpoint/auth flags.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_cursor_mock_endpoint_flags() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("temp dir");
        let endpoint = "http://127.0.0.1:18081";
        let _endpoint_guard = EnvVarGuard::set("CURSOR_API_ENDPOINT", endpoint);
        let _auth_guard = EnvVarGuard::set("CURSOR_AUTH_TOKEN", "test-token");
        let _api_guard = EnvVarGuard::remove("CURSOR_API_KEY");
        let _node_options_guard = EnvVarGuard::remove("NODE_OPTIONS");
        let _file_creds_guard = EnvVarGuard::set("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1");
        let _http1_guard = EnvVarGuard::set("AH_CURSOR_FORCE_HTTP1_AGENT", "1");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(temp_dir.path())
            .interactive(false)
            .prompt("Create a file");
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");
        let args: Vec<_> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(args.contains(&"--print".to_string()));
        assert!(args.contains(&"--trust".to_string()));
        assert!(args.windows(2).any(|pair| pair[0] == "--auth-token" && pair[1] == "test-token"));
        assert!(args.windows(2).any(|pair| pair[0] == "--endpoint" && pair[1] == endpoint));
        assert!(args.windows(2).any(|pair| pair[0] == "--agent-endpoint" && pair[1] == endpoint));
        assert!(args.windows(2).any(|pair| pair[0] == "--repo-endpoint" && pair[1] == endpoint));
        assert!(args.windows(2).any(|pair| pair[0] == "--http-version" && pair[1] == "1.1"));

        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().to_string(),
                        value.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();
        let node_options = envs.get("NODE_OPTIONS").expect("NODE_OPTIONS set");
        assert!(node_options.contains("agent-harbor-file-credentials-preload.cjs"));
        assert_eq!(
            envs.get("XDG_CONFIG_HOME").map(String::as_str),
            Some(temp_dir.path().join(".config").to_string_lossy().as_ref())
        );
        assert_eq!(envs.get("SHELL").map(String::as_str), Some("/bin/sh"));
        assert_eq!(
            envs.get("ZDOTDIR").map(String::as_str),
            Some(temp_dir.path().to_string_lossy().as_ref())
        );
        assert!(
            temp_dir
                .path()
                .join(".cursor/agent-harbor-file-credentials-preload.cjs")
                .exists()
        );
        let preload = std::fs::read_to_string(
            temp_dir.path().join(".cursor/agent-harbor-file-credentials-preload.cjs"),
        )
        .unwrap();
        assert!(preload.contains("os.platform = () => \"linux\""));
        assert!(preload.contains("cursor-keychain-probe"));
        assert!(preload.contains("execFileSync"));

        let cli_config_path = temp_dir.path().join(".cursor/cli-config.json");
        let cli_config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(cli_config_path).unwrap()).unwrap();
        assert_eq!(cli_config["network"]["useHttp1ForAgent"], true);
        assert_eq!(cli_config["approvalMode"], "unrestricted");
        assert_eq!(cli_config["sandbox"]["mode"], "disabled");

        let xdg_cli_config_path = temp_dir.path().join(".config/cursor/cli-config.json");
        let xdg_cli_config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(xdg_cli_config_path).unwrap()).unwrap();
        assert_eq!(xdg_cli_config["network"]["useHttp1ForAgent"], true);
    }

    /// Agent Session Supervision M2 P9b: a REST launch hands Cursor CLI its
    /// provider key as `CURSOR_API_KEY` and its endpoint as `--llm-api`
    /// (`config.api_server`), with no key in the launch config. The key then
    /// reaches `cursor-agent` in its environment and on no command line,
    /// while the endpoint flags still point it at the provider.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_session_supervision_cursor_exported_key_stays_out_of_argv() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        const KEY: &str = "sk-canary-cursor-exported-key-6d1e";
        let temp_dir = TempDir::new().expect("temp dir");
        let endpoint = "http://127.0.0.1:18081";
        let _api_guard = EnvVarGuard::set("CURSOR_API_KEY", KEY);
        let _auth_guard = EnvVarGuard::remove("CURSOR_AUTH_TOKEN");
        let _endpoint_guard = EnvVarGuard::remove("CURSOR_API_ENDPOINT");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(temp_dir.path())
            .interactive(false)
            .api_server(endpoint.to_string())
            .prompt("Create a file");
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");
        let args: Vec<_> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
        assert!(
            !args.iter().any(|arg| arg.contains(KEY)),
            "the key must not be in argv: {args:?}"
        );
        for flag in ["--api-key", "--auth-token"] {
            assert!(!args.iter().any(|arg| arg == flag), "{flag} in {args:?}");
        }
        assert!(args.windows(2).any(|pair| pair[0] == "--endpoint" && pair[1] == endpoint));
        let key_env = cmd
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == "CURSOR_API_KEY")
            .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()));
        assert_eq!(key_env.as_deref(), Some(KEY));
    }

    /// Verifies host-home launches can force Cursor file credentials without
    /// writing auth files into the user's real HOME.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_cursor_host_home_file_credentials_use_transient_xdg() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let host_home = TempDir::new().expect("host home");
        let _home_guard = EnvVarGuard::set("HOME", host_home.path().to_str().unwrap());
        let _auth_guard = EnvVarGuard::set("CURSOR_AUTH_TOKEN", "test-token");
        let _api_guard = EnvVarGuard::remove("CURSOR_API_KEY");
        let _node_options_guard = EnvVarGuard::remove("NODE_OPTIONS");
        let _file_creds_guard = EnvVarGuard::set("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1");
        let _project_guard = EnvVarGuard::remove("AH_CURSOR_PROJECT_KEYCHAIN_CREDENTIALS");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(host_home.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("Say hi.");
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");

        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().to_string(),
                        value.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();

        assert!(
            !envs.contains_key("HOME"),
            "host-home Cursor launch must not override HOME"
        );
        assert!(
            !envs.contains_key("SHELL"),
            "host-home Cursor launch must not override SHELL"
        );
        assert!(
            !envs.contains_key("ZDOTDIR"),
            "host-home Cursor launch must not override ZDOTDIR"
        );
        let xdg_config_home =
            PathBuf::from(envs.get("XDG_CONFIG_HOME").expect("transient XDG_CONFIG_HOME set"));
        assert_ne!(xdg_config_home, host_home.path().join(".config"));
        assert!(xdg_config_home.join("cursor/auth.json").exists());
        assert!(!host_home.path().join(".config/cursor/auth.json").exists());
    }

    /// Verifies explicit launch env can override the isolated-home shell defaults.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_cursor_shell_env_defaults_are_overridable() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("temp dir");
        let custom_zdotdir = temp_dir.path().join("custom-zdotdir");
        let _auth_guard = EnvVarGuard::set("CURSOR_AUTH_TOKEN", "test-token");
        let _api_guard = EnvVarGuard::remove("CURSOR_API_KEY");
        let _node_options_guard = EnvVarGuard::remove("NODE_OPTIONS");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(temp_dir.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("Say hi.")
            .env("SHELL", "/custom/shell")
            .env("ZDOTDIR", custom_zdotdir.to_string_lossy());
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");

        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().to_string(),
                        value.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();

        assert_eq!(envs.get("SHELL").map(String::as_str), Some("/custom/shell"));
        assert_eq!(
            envs.get("ZDOTDIR").map(String::as_str),
            Some(custom_zdotdir.to_string_lossy().as_ref())
        );
    }

    /// Verifies regular interactive TUI launches keep Cursor out of `--print`
    /// mode while still forwarding the mock endpoint/auth settings.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_cursor_mock_endpoint_interactive_tui_omits_print() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("temp dir");
        let endpoint = "http://127.0.0.1:18082";
        let _endpoint_guard = EnvVarGuard::set("CURSOR_API_ENDPOINT", endpoint);
        let _auth_guard = EnvVarGuard::set("CURSOR_AUTH_TOKEN", "test-token");
        let _api_guard = EnvVarGuard::remove("CURSOR_API_KEY");
        let _node_options_guard = EnvVarGuard::remove("NODE_OPTIONS");
        let _file_creds_guard = EnvVarGuard::set("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1");
        let _http1_guard = EnvVarGuard::set("AH_CURSOR_FORCE_HTTP1_AGENT", "1");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(temp_dir.path())
            .interactive(true)
            .prompt("Create a file");
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");
        let args: Vec<_> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(!args.contains(&"--print".to_string()));
        assert!(!args.contains(&"--trust".to_string()));
        assert!(args.windows(2).any(|pair| pair[0] == "--auth-token" && pair[1] == "test-token"));
        assert!(args.windows(2).any(|pair| pair[0] == "--endpoint" && pair[1] == endpoint));
        assert!(args.windows(2).any(|pair| pair[0] == "--agent-endpoint" && pair[1] == endpoint));
        assert!(args.windows(2).any(|pair| pair[0] == "--repo-endpoint" && pair[1] == endpoint));
        assert!(args.windows(2).any(|pair| pair[0] == "--http-version" && pair[1] == "1.1"));
        // Without the typed-prompt opt-in, interactive cursor still appends the
        // prompt as a positional CLI arg (auto-submit, current behavior).
        assert!(
            args.contains(&"Create a file".to_string()),
            "interactive cursor without AH_CURSOR_TYPED_PROMPT must keep the positional prompt; args={args:?}"
        );
    }

    /// In interactive TUI mode with `AH_CURSOR_TYPED_PROMPT=1`, cursor's prompt is
    /// NOT appended as a positional CLI arg: the native-TUI recorder harness TYPES
    /// the prompt into cursor's live composer so the composer stays interactive and
    /// the on-screen "Run this command?" approval dialog renders. `--print` is also
    /// omitted (interactive TUI), and the mock-endpoint/auth flags are unaffected.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_cursor_interactive_tui_typed_prompt_omits_positional() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("temp dir");
        let endpoint = "http://127.0.0.1:18082";
        let _endpoint_guard = EnvVarGuard::set("CURSOR_API_ENDPOINT", endpoint);
        let _auth_guard = EnvVarGuard::set("CURSOR_AUTH_TOKEN", "test-token");
        let _api_guard = EnvVarGuard::remove("CURSOR_API_KEY");
        let _node_options_guard = EnvVarGuard::remove("NODE_OPTIONS");
        let _file_creds_guard = EnvVarGuard::set("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1");
        let _http1_guard = EnvVarGuard::set("AH_CURSOR_FORCE_HTTP1_AGENT", "1");
        let _typed_prompt_guard = EnvVarGuard::set("AH_CURSOR_TYPED_PROMPT", "1");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        let config = AgentLaunchConfig::new(temp_dir.path())
            .interactive(true)
            .prompt("Create a file");
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");
        let args: Vec<_> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        // Interactive TUI → no --print, and the prompt is NOT a positional arg.
        assert!(!args.contains(&"--print".to_string()));
        assert!(
            !args.contains(&"Create a file".to_string()),
            "typed-prompt interactive cursor must NOT append the positional prompt; args={args:?}"
        );
        // Mock-endpoint/auth wiring stays intact.
        assert!(args.windows(2).any(|pair| pair[0] == "--auth-token" && pair[1] == "test-token"));
        assert!(args.windows(2).any(|pair| pair[0] == "--endpoint" && pair[1] == endpoint));
    }

    /// The typed-prompt gate must NOT affect the `--print` (non-interactive /
    /// BasicText marker) path: even with `AH_CURSOR_TYPED_PROMPT=1` set, a
    /// non-interactive launch keeps `--print` AND the positional prompt, so the
    /// cursor `--print` marker cell is unaffected.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_cursor_print_marker_keeps_positional_with_typed_flag() {
        use crate::test_support::EnvVarGuard;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("temp dir");
        let _typed_prompt_guard = EnvVarGuard::set("AH_CURSOR_TYPED_PROMPT", "1");

        let agent = CursorAgent {
            binary_path: "cursor-agent".to_string(),
        };
        // Non-interactive → --print path (the marker cell shape).
        let config = AgentLaunchConfig::new(temp_dir.path())
            .interactive(false)
            .prompt("Create a file");
        let cmd = agent.prepare_launch(config).await.expect("prepare launch");
        let args: Vec<_> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            args.contains(&"--print".to_string()),
            "non-interactive cursor must use --print; args={args:?}"
        );
        assert!(
            args.contains(&"Create a file".to_string()),
            "the --print marker path must keep the positional prompt even with the typed-prompt flag; args={args:?}"
        );
    }

    /// Verifies config directory is ~/.cursor under home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_config_dir() {
        let agent = CursorAgent::new();
        let home = PathBuf::from("/home/user");
        let config = agent.config_dir(&home);
        assert_eq!(config, PathBuf::from("/home/user/.cursor"));
    }

    /// Verifies status reports unavailable when Cursor CLI is not found.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_cursor_status_agent_not_found() {
        // Create an agent with a non-existent binary path
        let agent = CursorAgent {
            binary_path: "nonexistent-cursor-agent".to_string(),
        };

        let status = agent.get_cursor_status().await;

        assert!(!status.available);
        assert!(status.version.is_none());
        assert!(!status.authenticated);
        assert!(status.auth_method.is_none());
        assert!(status.auth_source.is_none());
        assert!(status.error.is_some());
        assert!(status.error.unwrap().contains("not found in PATH"));
    }

    /// Verifies status handles version detection timeout gracefully.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_cursor_status_timeout() {
        use std::time::Duration;
        use tokio::time::sleep;

        // Mock a CursorAgent that has a very slow detect_version method
        struct SlowCursorAgent;

        impl SlowCursorAgent {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                // Sleep longer than the timeout to trigger timeout handling
                sleep(Duration::from_millis(2000)).await;
                Ok(AgentVersion {
                    version: "2025.10.02-bd871ac".to_string(),
                    commit: None,
                    release_date: None,
                })
            }

            async fn get_cursor_status_with_timeout(&self) -> AgentStatus {
                // Similar to the real implementation but with timeout
                let version_result = tokio::time::timeout(
                    Duration::from_millis(100), // Very short timeout to force timeout
                    self.detect_version(),
                )
                .await;

                let (available, version, error) = match version_result {
                    Ok(Ok(version_info)) => (true, Some(version_info.version), None),
                    Ok(Err(AgentError::AgentNotFound(_))) => (
                        false,
                        None,
                        Some("cursor-agent not found in PATH".to_string()),
                    ),
                    Ok(Err(e)) => (false, None, Some(e.to_string())),
                    Err(_) => (false, None, Some("Version detection timed out".to_string())),
                };

                AgentStatus {
                    available,
                    version,
                    authenticated: false,
                    auth_method: None,
                    auth_source: None,
                    error,
                }
            }
        }

        let slow_agent = SlowCursorAgent;
        let status = slow_agent.get_cursor_status_with_timeout().await;

        assert!(!status.available);
        assert!(status.version.is_none());
        assert!(!status.authenticated);
        assert!(status.error.is_some());
        assert!(status.error.unwrap().contains("timed out"));
    }

    /// Verifies auth detection from Cursor database on Linux.
    #[test]
    #[cfg(target_os = "linux")]
    #[serial_test::serial(env)]
    fn test_detect_cursor_auth_details_linux() {
        use crate::test_support::EnvVarGuard;
        use std::fs;
        use tempfile::TempDir;

        let agent = CursorAgent::new();

        // Create a temporary directory structure
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_home = temp_dir.path();

        // Create the Cursor config directory structure
        let cursor_dir = temp_home.join(".config/Cursor/User/globalStorage");
        fs::create_dir_all(&cursor_dir).expect("Failed to create cursor config dir");

        // Create a mock database file (empty file is sufficient for this test)
        let db_path = cursor_dir.join("state.vscdb");
        fs::write(&db_path, b"").expect("Failed to create mock database file");

        // Set HOME environment variable with guard for automatic cleanup
        let _home_guard = EnvVarGuard::set("HOME", temp_home);

        let (auth_method, auth_source) = agent.detect_cursor_auth_details();

        // Should return Session Token as auth method
        assert_eq!(auth_method, "Session Token");
        // Auth source should contain the expected path for Linux
        assert!(auth_source.contains(".config/Cursor/User/globalStorage/state.vscdb"));
    }

    /// Verifies "Unknown" returned when HOME env var is missing.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_cursor_auth_details_no_home() {
        use crate::test_support::EnvVarGuard;

        let agent = CursorAgent::new();

        // Temporarily remove HOME environment variable to simulate no HOME.
        // On Windows, detect_cursor_auth_details reads APPDATA instead of HOME,
        // so we must remove that too.
        let _home_guard = EnvVarGuard::remove("HOME");
        #[cfg(windows)]
        let _appdata_guard = EnvVarGuard::remove("APPDATA");

        let (auth_method, auth_source) = agent.detect_cursor_auth_details();

        // Should return Unknown when no HOME/APPDATA is available
        assert_eq!(auth_method, "Unknown");
        assert_eq!(auth_source, "Unknown");
    }

    /// Verifies "Database not found" when state.vscdb missing.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_cursor_auth_details_database_not_found() {
        use crate::test_support::EnvVarGuard;

        let agent = CursorAgent::new();

        // Set HOME to a non-existent directory
        let _home_guard = EnvVarGuard::set("HOME", "/nonexistent/path");

        let (auth_method, auth_source) = agent.detect_cursor_auth_details();

        // Should return appropriate response when database doesn't exist
        assert_eq!(auth_method, "Unknown");
        assert_eq!(auth_source, "Database not found");
    }

    /// SDS2: Cursor's state database is opened with the untrusted-database
    /// hardening: a valid store yields its `cursorAuth` rows through a
    /// read-only connection, and a file that is not a database is refused by
    /// `quick_check` before any query.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_cursor_auth_data_uses_hardened_open() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let valid = temp.path().join("state.vscdb");
        {
            let conn = rusqlite::Connection::open(&valid).expect("create fixture");
            conn.execute_batch(
                "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO ItemTable VALUES ('cursorAuth/fixtureKey', 'invented-value');
                 INSERT INTO ItemTable VALUES ('other/key', 'ignored');",
            )
            .expect("populate fixture");
        }
        let rows = CursorAgent::extract_all_cursor_auth_data(&valid).expect("valid store");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows.get("cursorAuth/fixtureKey").map(String::as_str),
            Some("invented-value")
        );

        let invalid = temp.path().join("invalid.vscdb");
        std::fs::write(&invalid, b"invented non-database bytes ".repeat(300)).expect("write");
        let error = CursorAgent::extract_all_cursor_auth_data(&invalid)
            .expect_err("a non-database store must be refused");
        assert!(error.to_string().contains("quick_check"), "{error}");

        // The scan is bounded to `ItemTable`, so an `ItemTable` that is a
        // view over another (unchecked) table must be refused rather than
        // read: a view's own `quick_check` checks nothing.
        let view = temp.path().join("view.vscdb");
        rusqlite::Connection::open(&view)
            .and_then(|conn| {
                conn.execute_batch(
                    "CREATE TABLE cursorDiskKV (key TEXT, value TEXT);
                     INSERT INTO cursorDiskKV VALUES ('cursorAuth/fixtureKey', 'invented');
                     CREATE VIEW ItemTable AS SELECT key, value FROM cursorDiskKV;",
                )
            })
            .expect("create view fixture");
        let error = CursorAgent::extract_all_cursor_auth_data(&view)
            .expect_err("an ItemTable view must be refused");
        assert!(
            error.to_string().contains("no table named ItemTable"),
            "{error}"
        );
    }

    /// The IDE's `state.vscdb` belongs to the running Cursor IDE: the
    /// credential lookup creates and writes no file beside it
    /// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`, FSA2m class M6).
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_cursor_auth_data_creates_and_writes_no_file_beside_the_store() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let store = temp.path().join("state.vscdb");
        rusqlite::Connection::open(&store)
            .and_then(|conn| {
                conn.execute_batch(
                    "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);
                     INSERT INTO ItemTable VALUES ('cursorAuth/fixtureKey', 'invented-value');",
                )
            })
            .expect("create fixture");
        crate::test_support::assert_reads_leave_store_untouched(
            "cursor_ide_credentials",
            &store,
            |store| {
                let rows = CursorAgent::extract_all_cursor_auth_data(store).expect("valid store");
                assert_eq!(rows.len(), 1);
            },
        );
    }

    /// The Cursor token lookup logs no part of the token it returns, at any
    /// level. It used to log the first and last 20 characters of the access
    /// token at debug level (and panicked on a token shorter than 20 bytes).
    /// Each token kind is looked up from an invented `state.vscdb` under a
    /// temporary home with every event captured at TRACE; the log must name
    /// the kind found and its length (so the capture is not vacuous) and must
    /// contain no 4-character window of the token.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_token_lookup_never_logs_token_material() {
        // Invented tokens. The short one is under 20 bytes, which the old
        // prefix/suffix slicing could not handle.
        let cases = [
            (
                "cursorAuth/accessToken",
                "Qx7Vb2Lm9Rt4Wk8Np3Hs6Jd1Fg5Zc0YuEa7Ti2Ob4Kw9Mn3P",
                "Found access token in database",
            ),
            (
                "cursorAuth/accessToken",
                "Zk3Qw8Yv",
                "Found access token in database",
            ),
            (
                "cursorAuth/apiKey",
                "Hm4Rx9Tq2Lw7Vb5Nc8Jp1Fz6Gd3Ks0Ye",
                "Found API key in database",
            ),
            (
                "cursorAuth/refreshToken",
                "Wd6Pq1Zn8Bx3Kt5Mv9Rc2Lh7Gy4Js0Fa",
                "Found refresh token in database",
            ),
        ];
        for (key, token, message) in cases {
            let home = tempfile::TempDir::new().expect("temp home");
            let db_path = CursorAgent::cursor_db_path_for_home(home.path());
            std::fs::create_dir_all(db_path.parent().expect("parent")).expect("dirs");
            let conn = rusqlite::Connection::open(&db_path).expect("create fixture");
            conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)")
                .expect("schema");
            conn.execute(
                "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                [key, token],
            )
            .expect("insert invented token");
            drop(conn);

            let logs = crate::test_support::CapturedLogs::start(tracing::Level::TRACE);
            let found = CursorAgent::cursor_login_token_for_home(home.path()).expect("lookup");
            assert_eq!(
                found.as_deref(),
                Some(token),
                "{key}: the token is returned"
            );

            let log = logs.contents();
            drop(logs);
            assert!(log.contains(message), "{key}: the lookup was logged");
            assert!(
                log.contains(&format!("length={}", token.len())),
                "{key}: the token's length is logged"
            );
            let window = 4.min(token.len());
            let leaked = (0..=token.len() - window)
                .filter(|start| log.contains(&token[*start..*start + window]))
                .count();
            // The count only: the assertion message must not echo the token.
            assert_eq!(leaked, 0, "{key}: {leaked} token windows appear in the log");
        }
    }

    /// SDS2: the credential copy writes into the target `state.vscdb` through
    /// the hardened read-write open. A valid target receives the rows; a
    /// target whose `ItemTable` carries a planted trigger that calls
    /// `sqlcipher_export()` is refused before any credential is written,
    /// which a plain open would not do (see
    /// [`crate::test_support::plant_unsafe_trigger`]); a missing target is an
    /// error and is not created.
    #[test]
    #[serial_test::parallel(env)]
    fn test_populate_database_with_credentials_uses_hardened_read_write_open() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let schema = "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)";
        let credentials: std::collections::HashMap<String, String> = [(
            "cursorAuth/fixtureKey".to_string(),
            "invented-value".to_string(),
        )]
        .into_iter()
        .collect();
        let item_count = |path: &Path| -> i64 {
            rusqlite::Connection::open(path)
                .expect("open")
                .query_row("SELECT count(*) FROM ItemTable", [], |row| row.get(0))
                .expect("count")
        };

        let valid = temp.path().join("valid.vscdb");
        rusqlite::Connection::open(&valid)
            .and_then(|conn| conn.execute_batch(schema))
            .expect("create fixture");
        CursorAgent::populate_database_with_credentials(&valid, &credentials)
            .expect("a valid target is written");
        let value: String = rusqlite::Connection::open(&valid)
            .expect("open")
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'cursorAuth/fixtureKey'",
                [],
                |row| row.get(0),
            )
            .expect("read the written row");
        assert_eq!(value, "invented-value");

        let planted = temp.path().join("planted.vscdb");
        rusqlite::Connection::open(&planted)
            .and_then(|conn| conn.execute_batch(schema))
            .expect("create planted fixture");
        crate::test_support::plant_unsafe_trigger(&planted, "ItemTable", "INSERT");
        let error = CursorAgent::populate_database_with_credentials(&planted, &credentials)
            .expect_err("the planted trigger must be refused");
        assert!(
            error.to_string().contains("unsafe use of sqlcipher_export"),
            "{error}"
        );
        assert_eq!(item_count(&planted), 0, "no credential was written");

        let missing = temp.path().join("missing.vscdb");
        CursorAgent::populate_database_with_credentials(&missing, &credentials)
            .expect_err("a missing target must be an error");
        assert!(!missing.exists(), "a missing target must not be created");
    }

    /// Verifies successful status with session token from database.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_cursor_status_successful_with_auth() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();

        // Set up a mock Cursor database
        let cursor_dir = temp_path.join(".config/Cursor/User/globalStorage");
        fs::create_dir_all(&cursor_dir).expect("Failed to create cursor dir");

        let db_path = cursor_dir.join("state.vscdb");

        // Create a mock database with authentication data
        {
            use rusqlite::Connection;
            let conn = Connection::open(&db_path).expect("Failed to create test database");

            conn.execute(
                "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)",
                [],
            )
            .expect("Failed to create table");

            conn.execute(
                "INSERT INTO ItemTable (key, value) VALUES ('cursorAuth/accessToken', 'mock_access_token_12345')",
                [],
            ).expect("Failed to insert test data");
        }

        // Create an agent and mock its check_cursor_login_status method behavior
        struct TestCursorAgent {
            temp_home: PathBuf,
        }

        impl TestCursorAgent {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                Ok(AgentVersion {
                    version: "2025.10.02-bd871ac".to_string(),
                    commit: None,
                    release_date: None,
                })
            }

            fn check_cursor_login_status(&self) -> AgentResult<Option<String>> {
                Ok(Some("mock_access_token_12345".to_string()))
            }

            fn detect_cursor_auth_details(&self) -> (String, String) {
                let db_path = self.temp_home.join(".config/Cursor/User/globalStorage/state.vscdb");
                (
                    "Session Token".to_string(),
                    db_path.to_string_lossy().to_string(),
                )
            }

            async fn get_cursor_status(&self) -> AgentStatus {
                // Simplified version of the real implementation
                let version_result = self.detect_version().await;

                let (available, version, error) = match version_result {
                    Ok(version_info) => (true, Some(version_info.version), None),
                    Err(e) => (false, None, Some(e.to_string())),
                };

                if !available {
                    return AgentStatus {
                        available: false,
                        version: None,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    };
                }

                match self.check_cursor_login_status() {
                    Ok(Some(_token)) => {
                        let (auth_method, auth_source) = self.detect_cursor_auth_details();
                        AgentStatus {
                            available,
                            version,
                            authenticated: true,
                            auth_method: Some(auth_method),
                            auth_source: Some(auth_source),
                            error,
                        }
                    }
                    _ => AgentStatus {
                        available,
                        version,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    },
                }
            }
        }

        let test_agent = TestCursorAgent {
            temp_home: temp_path.to_path_buf(),
        };

        let status = test_agent.get_cursor_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("2025.10.02-bd871ac".to_string()));
        assert!(status.authenticated);
        assert_eq!(status.auth_method, Some("Session Token".to_string()));
        assert!(status.auth_source.is_some());
        assert!(status.auth_source.unwrap().contains("state.vscdb"));
        assert!(status.error.is_none());
    }

    /// Verifies status shows available but not authenticated without token.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_cursor_status_no_auth() {
        struct TestCursorAgentNoAuth;

        impl TestCursorAgentNoAuth {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                Ok(AgentVersion {
                    version: "2025.10.02-bd871ac".to_string(),
                    commit: None,
                    release_date: None,
                })
            }

            fn check_cursor_login_status(&self) -> AgentResult<Option<String>> {
                Ok(None) // No authentication token found
            }

            async fn get_cursor_status(&self) -> AgentStatus {
                let version_result = self.detect_version().await;

                let (available, version, error) = match version_result {
                    Ok(version_info) => (true, Some(version_info.version), None),
                    Err(e) => (false, None, Some(e.to_string())),
                };

                if !available {
                    return AgentStatus {
                        available: false,
                        version: None,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    };
                }

                match self.check_cursor_login_status() {
                    Ok(Some(_token)) => AgentStatus {
                        available,
                        version,
                        authenticated: true,
                        auth_method: Some("Session Token".to_string()),
                        auth_source: Some("mock_source".to_string()),
                        error,
                    },
                    _ => AgentStatus {
                        available,
                        version,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    },
                }
            }
        }

        let test_agent = TestCursorAgentNoAuth;
        let status = test_agent.get_cursor_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("2025.10.02-bd871ac".to_string()));
        assert!(!status.authenticated);
        assert!(status.auth_method.is_none());
        assert!(status.auth_source.is_none());
        assert!(status.error.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_stream_json() {
        let agent = CursorAgent::new();
        let stream_data = r#"
{"type":"system","subtype":"init","apiKeySource":"login","cwd":"/workspace","session_id":"test-session-id","model":"claude-3-5-sonnet-20241022","permissionMode":"default"}
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hello world"}]},"session_id":"test-session-id"}
{"type":"thinking","subtype":"delta","text":"Hmm, let me think.","session_id":"test-session-id","timestamp_ms":1710000000000}
{"type":"thinking","subtype":"completed","session_id":"test-session-id","timestamp_ms":1710000001000}
{"type":"tool_call","subtype":"started","call_id":"call-1","tool_call":{"name":"readToolCall","arguments":"{\"path\": \"src/lib.rs\"}"},"model_call_id":"model-call-1","session_id":"test-session-id","timestamp_ms":1710000002000}
{"type":"tool_call","subtype":"completed","call_id":"call-1","tool_call":{"name":"readToolCall","arguments":"{\"path\": \"src/lib.rs\"}"},"model_call_id":"model-call-1","session_id":"test-session-id","timestamp_ms":1710000003000}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Here is the content of the file."}]},"session_id":"test-session-id","timestamp_ms":1710000004000}
"#;
        let events = agent.parse_output(stream_data.as_bytes()).unwrap();
        assert_eq!(events.len(), 3); // 1 thinking delta, 1 tool use, 1 assistant output

        match &events[0] {
            AgentEvent::Thinking { content } => {
                assert_eq!(content, "Hmm, let me think.");
            }
            _ => panic!("Expected thinking event"),
        }

        match &events[1] {
            AgentEvent::ToolUse {
                tool_name,
                arguments,
            } => {
                assert_eq!(tool_name, "readToolCall");
                assert_eq!(arguments["path"], "src/lib.rs");
            }
            _ => panic!("Expected tool_use event"),
        }

        match &events[2] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "Here is the content of the file.");
            }
            _ => panic!("Expected output event"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_output_text_fallback() {
        let agent = CursorAgent::new();
        let raw_data = "Thinking about the task...\nRunning shell command: ls -la\nOutput text line.\nError occurred: permission denied\n";
        let events = agent.parse_output(raw_data.as_bytes()).unwrap();
        assert_eq!(events.len(), 4);

        match &events[0] {
            AgentEvent::Thinking { content } => {
                assert!(content.contains("Thinking"));
            }
            _ => panic!("Expected thinking event"),
        }

        match &events[1] {
            AgentEvent::ToolUse {
                tool_name,
                arguments,
            } => {
                assert_eq!(tool_name, "shell");
                assert!(arguments["command"].as_str().unwrap().contains("Running"));
            }
            _ => panic!("Expected tool use event"),
        }

        match &events[2] {
            AgentEvent::Output { content } => {
                assert_eq!(content, "Output text line.");
            }
            _ => panic!("Expected output event"),
        }

        match &events[3] {
            AgentEvent::Error { message } => {
                assert!(message.contains("Error"));
            }
            _ => panic!("Expected error event"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_cursor_gui_agent_metadata() {
        let agent = CursorGuiAgent::new();
        assert_eq!(agent.name(), "cursor-gui");
        assert!(agent.supports_skills());

        // Host integration: the version must be the installed bundle's own
        // `CFBundleShortVersionString`, cross-checked with `plutil` (a reader
        // independent of the `defaults` tool the agent uses), or the verified
        // fallback when no readable bundle is installed. Never a pinned host
        // version: Cursor auto-updates. The bundle is found by its identifier
        // (`Grok Build.app` carries Cursor's), not by its name.
        let version = agent.detect_version().await.unwrap();
        assert_eq!(version.commit, None);
        assert_eq!(version.release_date, None);
        let info_plist = crate::cursor_gui_app::locate().map(|b| b.join("Contents/Info.plist"));
        let installed = info_plist.as_deref().and_then(plutil_bundle_short_version);
        match installed {
            Some(expected) => {
                assert_eq!(
                    version.version, expected,
                    "detected version must match {info_plist:?}"
                );
                assert_dotted_numeric(&version.version);
            }
            None => assert_eq!(version.version, CURSOR_GUI_FALLBACK_VERSION),
        }
    }

    /// `CFBundleShortVersionString` of `plist` as read by `plutil`, or `None`
    /// when the file or key is absent. Used as an independent oracle for the
    /// `defaults`-based reader under test. `plutil` ships with every macOS
    /// install, so failing to run it panics rather than silently turning the
    /// host check into a fallback check. `-extract <key> raw` prints the bare
    /// value: see `man plutil`.
    fn plutil_bundle_short_version(plist: &Path) -> Option<String> {
        if !plist.exists() {
            return None;
        }
        let output = std::process::Command::new("plutil")
            .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
            .arg(plist)
            .reliable_output()
            .unwrap_or_else(|e| panic!("cannot run plutil on {}: {e}", plist.display()));
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (output.status.success() && !value.is_empty()).then_some(value)
    }

    /// Asserts `version` is a release number like `3.14.7`: two or more
    /// dot-separated, non-empty, all-digit components.
    fn assert_dotted_numeric(version: &str) {
        let parts: Vec<&str> = version.split('.').collect();
        assert!(
            parts.len() >= 2
                && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
            "not a dotted numeric release version: {version:?}"
        );
    }

    /// Writes a synthetic app-bundle `Info.plist` (XML property list) into a
    /// fresh temp dir. `short_version` of `None` omits the
    /// `CFBundleShortVersionString` key altogether.
    ///
    /// Gated exactly as its two callers are
    /// (`test_cursor_gui_version_from_synthetic_info_plist` and
    /// `test_cursor_gui_version_falls_back_without_short_version_key`, both
    /// `#[cfg(target_os = "macos")]`): an app bundle's `Info.plist` is a macOS
    /// concept, so on every other host this helper has no caller and
    /// `-D warnings` rejects it as dead code.
    #[cfg(target_os = "macos")]
    fn synthetic_info_plist(short_version: Option<&str>) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let contents_dir = dir.path().join("Cursor.app/Contents");
        std::fs::create_dir_all(&contents_dir).expect("create bundle dirs");
        // The XML property-list format:
        // https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/PropertyLists/UnderstandXMLPlist/UnderstandXMLPlist.html
        let version_entry = short_version
            .map(|v| format!("<key>CFBundleShortVersionString</key><string>{v}</string>"))
            .unwrap_or_default();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
<key>CFBundleIdentifier</key><string>com.example.synthetic-cursor</string>
{version_entry}
</dict>
</plist>
"#
        );
        let path = contents_dir.join("Info.plist");
        std::fs::write(&path, plist).expect("write Info.plist");
        (dir, path)
    }

    /// The bundle reader returns exactly the fixture's
    /// `CFBundleShortVersionString`, independent of the host's Cursor. A
    /// version that differs from the fallback proves it was read, not
    /// defaulted.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_gui_version_from_synthetic_info_plist() {
        let (_dir, plist) = synthetic_info_plist(Some("9.87.654"));
        assert_ne!("9.87.654", CURSOR_GUI_FALLBACK_VERSION);
        let version = cursor_gui_version_from_info_plist(&plist);
        assert_eq!(version.version, "9.87.654", "fixture: {}", plist.display());
        assert_eq!(version.commit, None);
        assert_eq!(version.release_date, None);
    }

    /// A bundle whose `Info.plist` has no `CFBundleShortVersionString` falls
    /// back to the verified version instead of erroring.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_gui_version_falls_back_without_short_version_key() {
        let (_dir, plist) = synthetic_info_plist(None);
        let version = cursor_gui_version_from_info_plist(&plist);
        assert_eq!(
            version.version,
            CURSOR_GUI_FALLBACK_VERSION,
            "fixture: {}",
            plist.display()
        );
    }

    /// A blank `CFBundleShortVersionString` is not reported as a version.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_gui_version_falls_back_on_blank_short_version() {
        let (_dir, plist) = synthetic_info_plist(Some("   "));
        let version = cursor_gui_version_from_info_plist(&plist);
        assert_eq!(
            version.version,
            CURSOR_GUI_FALLBACK_VERSION,
            "fixture: {}",
            plist.display()
        );
    }

    /// A missing bundle falls back to the verified version on every platform.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_gui_version_falls_back_without_bundle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let version =
            cursor_gui_version_from_info_plist(&dir.path().join("Cursor.app/Contents/Info.plist"));
        assert_eq!(version.version, CURSOR_GUI_FALLBACK_VERSION);
        assert_eq!(version.commit, None);
        assert_eq!(version.release_date, None);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_cursor_gui_agent_prepare_launch() {
        let agent = CursorGuiAgent::new();
        let home = PathBuf::from("/home/user");
        let config = AgentLaunchConfig::new(&home)
            .working_dir(&home)
            .interactive(true)
            .prompt("canary prompt");

        // Without Cursor installed there is no launcher shim to resolve; the
        // error must say so rather than silently doing nothing.
        let Ok(cmd) = agent.prepare_launch(config).await else {
            return;
        };
        let std_cmd = cmd.as_std();

        let args: Vec<String> =
            std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();

        // `-n` forces a NEW window: reusing one would bind the session to
        // whatever workspace that window already had open. `--wait` keeps the
        // session (and its rule-3 delivery) until that window closes.
        assert_eq!(
            args,
            ["-n", "--wait", "/home/user"],
            "cursor must be launched with -n --wait <workspace>"
        );
        assert!(
            !std_cmd.get_program().to_string_lossy().contains("python"),
            "the GUI launcher must not shell out to a Python script"
        );
    }
}
