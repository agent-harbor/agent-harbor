// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::common::AgentStatus;
use crate::session::{export_directory, import_directory};
use crate::traits::*;
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use ah_domain_types::OutputFormat;
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Child;
use tracing::{debug, info, warn};

/// Copilot CLI's configuration and state directory, relative to the launch
/// home: the launcher points `$COPILOT_HOME` at it.
const COPILOT_DIR: &str = ".copilot";
/// Copilot CLI's internal state file, relative to the launch home
/// (`$COPILOT_HOME/config.json`): its stored logins, trusted folders and theme.
const COPILOT_CONFIG: &str = ".copilot/config.json";

/// A skill's `SKILL.md`, relative to the launch home:
/// `$COPILOT_HOME/skills/<name>/SKILL.md`, where Copilot CLI reads personal
/// skills.
fn copilot_skill_file(name: &str) -> PathBuf {
    Path::new(COPILOT_DIR).join("skills").join(name).join("SKILL.md")
}

pub struct CopilotAgent {
    binary_path: String,
}

impl CopilotAgent {
    pub fn new() -> Self {
        // Honor the AH_COPILOT_BINARY override first (the multi-version test
        // matrix pins a specific installed build this way, exactly like
        // claude/codex/opencode/goose/grok/gemini/qwen). Only when nothing is
        // resolved do we fall back to a plain `copilot` PATH lookup.
        let resolved =
            binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Copilot);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("copilot")
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
                .unwrap_or(resolved.path),
            _ => resolved.path,
        };

        Self { binary_path }
    }

    /// Parse version from `copilot --version` output
    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        // Typical format:
        //   0.0.341
        //   Commit: 5725358
        let version_regex = Regex::new(r"(\d+\.\d+\.\d+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {}", e))
        })?;

        let commit_regex = Regex::new(r"Commit:\s*([a-fA-F0-9]+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Commit regex compilation failed: {}", e))
        })?;

        let version = if let Some(caps) = version_regex.captures(output) {
            caps[0].to_string()
        } else {
            return Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {}",
                output
            )));
        };

        let commit = commit_regex.captures(output).map(|caps| caps[1].to_string());

        Ok(AgentVersion {
            version,
            commit,
            release_date: None,
        })
    }

    async fn read_token_file(path: &str) -> Option<String> {
        match tokio::fs::read_to_string(path).await {
            Ok(content) => {
                let token = content.trim().to_string();
                if token.is_empty() { None } else { Some(token) }
            }
            Err(e) => {
                warn!("Failed to read token file {}: {}", path, e);
                None
            }
        }
    }

    /// Best-effort extraction of oauth_token from gh hosts.yml without pulling a YAML parser
    fn extract_token_from_gh_hosts_yaml(contents: &str) -> Option<String> {
        // Look for a line like: oauth_token: ghp_abc... or oauth_token: github_pat_...
        let re = Regex::new(r"oauth_token:\s*([A-Za-z0-9_\.-]+)").ok()?;
        re.captures(contents)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            .filter(|s| !s.is_empty())
    }

    fn custom_provider_configured(config: &AgentLaunchConfig) -> bool {
        config.api_server.is_some()
            || config
                .env_vars
                .iter()
                .any(|(key, value)| key == "COPILOT_PROVIDER_BASE_URL" && !value.is_empty())
            || std::env::var_os("COPILOT_PROVIDER_BASE_URL").is_some_and(|value| !value.is_empty())
    }

    #[cfg(test)]
    async fn setup_onboarding_skip(&self, home_dir: &Path, working_dir: &Path) -> AgentResult<()> {
        self.setup_onboarding_skip_with(home_dir, working_dir, None).await
    }

    /// [`Self::setup_onboarding_skip`], merging Shared Agent Configuration's
    /// session values (`crate::agent_config::keyed_files`) over this rewrite,
    /// so they win over the launcher's own keys (its `theme`) and every other
    /// key of the file, Copilot's login among them, is kept.
    ///
    /// `home_dir` is an Agent Harbor-managed home (`prepare_launch` calls this
    /// only when [`AgentLaunchConfig::uses_isolated_home`]): it is shared by
    /// the agent's sessions and writable by the agent, while the launcher runs
    /// outside the agent's sandbox with the operator's rights. The rewrite
    /// therefore goes through [`crate::managed_home_files::update`], which
    /// refuses a symbolic link at `~/.copilot` or at `config.json` and then
    /// writes nothing: a link an earlier session planted there used to carry
    /// the launcher's read and rewrite of the file to wherever it pointed.
    ///
    /// One link there is Copilot's own: its start-up migration moves
    /// `config.json` out of the session home and leaves behind a link that
    /// resolves to the operator's own Copilot configuration
    /// (`crate::credentials::copy_files` skips copying onto it for the same
    /// reason). Writing through that link rewrites the operator's real
    /// `config.json`; refusing it fails every launch after the first. It is
    /// left as it is and the rewrite is skipped, with a warning
    /// ([`Self::copilots_own_config_link`]).
    async fn setup_onboarding_skip_with(
        &self,
        home_dir: &Path,
        working_dir: &Path,
        session_settings: Option<serde_json::Value>,
    ) -> AgentResult<()> {
        debug!("Setting up Copilot CLI configuration to skip onboarding");

        let cfg_path = home_dir.join(COPILOT_CONFIG);
        if let Some(resolved) = Self::copilots_own_config_link(home_dir) {
            warn!(
                component = "ah-agents",
                operation = "copilot_config_rewrite",
                agent = "copilot",
                link = %cfg_path.display(),
                resolves_to = %resolved.display(),
                session_settings_skipped = session_settings.is_some(),
                "not rewriting the session's Copilot config.json: it is the link Copilot's \
                 start-up migration leaves to the operator's own configuration, which the \
                 launcher never writes through; this launch gets no theme, trusted folders or \
                 session settings from the launcher"
            );
            return Ok(());
        }

        crate::managed_home_files::update(home_dir, Path::new(COPILOT_CONFIG), |current| {
            Self::onboarding_config(current, working_dir, session_settings)
        })?;

        debug!("Created/updated Copilot configuration at {:?}", cfg_path);
        Ok(())
    }

    /// What the managed home's `~/.copilot/config.json` resolves to when it is
    /// the link Copilot CLI's start-up migration leaves there: a symbolic link,
    /// in a real `~/.copilot` directory, that resolves to the same file as the
    /// operator's own `.copilot/config.json` (in `$HOME`, which the credential
    /// copy reads, or in the real user home). `None` for anything else (no
    /// file, a regular file, a link at `~/.copilot`, a link to another file
    /// or to nothing), which [`crate::managed_home_files::update`] then
    /// rewrites or refuses.
    ///
    /// The answer only ever leads to writing nothing, so a link swapped in
    /// after this check is still never written through.
    fn copilots_own_config_link(home: &Path) -> Option<PathBuf> {
        let dir = std::fs::symlink_metadata(home.join(COPILOT_DIR)).ok()?;
        let link = home.join(COPILOT_CONFIG);
        let file = std::fs::symlink_metadata(&link).ok()?;
        if !dir.file_type().is_dir() || !file.file_type().is_symlink() {
            return None;
        }
        let resolved = std::fs::canonicalize(&link).ok()?;
        let operator_homes = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .chain(ah_core::resolve_real_user_home());
        let is_the_operators = operator_homes
            .filter_map(|own_home| std::fs::canonicalize(own_home.join(COPILOT_CONFIG)).ok())
            .any(|own_config| own_config == resolved);
        is_the_operators.then_some(resolved)
    }

    /// The managed home's `~/.copilot/config.json` after the launcher's
    /// rewrite, made from its `current` bytes (`None`: there is no file yet):
    /// every key kept (Copilot's login among them), `theme` set to `dark`,
    /// the session home's entries and `working_dir` added to
    /// `trusted_folders`, then Shared Agent Configuration's
    /// `session_settings` merged over the result. Bytes that are not a JSON
    /// object are replaced, as before.
    fn onboarding_config(
        current: Option<&[u8]>,
        working_dir: &Path,
        session_settings: Option<serde_json::Value>,
    ) -> Result<Vec<u8>, String> {
        let mut obj = serde_json::Map::new();
        if let Some(content) = current {
            if let Ok(serde_json::Value::Object(map)) =
                serde_json::from_slice::<serde_json::Value>(content)
            {
                obj = map;
            }
        }

        obj.insert(
            "theme".to_string(),
            serde_json::Value::String("dark".to_string()),
        );

        let mut folders: Vec<serde_json::Value> = obj
            .get("trusted_folders")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut ensure = |s: &str| {
            if !folders.iter().any(|v| v.as_str() == Some(s)) {
                folders.push(serde_json::Value::String(s.to_string()));
            }
        };

        ensure(".");
        ensure("./config.json");
        ensure(&working_dir.to_string_lossy());

        obj.insert(
            "trusted_folders".to_string(),
            serde_json::Value::Array(folders),
        );

        let mut document = serde_json::Value::Object(obj);
        if let Some(settings) = session_settings {
            crate::agent_config::keyed_files::merge_over(&mut document, settings);
        }
        serde_json::to_vec_pretty(&document)
            .map_err(|e| format!("Failed to serialize Copilot config.json: {e}"))
    }

    /// Get structured Copilot CLI status information
    ///
    /// This function returns comprehensive status information in a structured format
    /// that can be easily consumed by health checkers and other tools.
    ///
    /// Returns AgentStatus with detailed information about:
    /// - CLI availability and version
    /// - Authentication status and method
    /// - API key information (masked for security)
    /// - Any errors encountered
    pub async fn get_copilot_status(&self) -> AgentStatus {
        // Check CLI availability by detecting version
        let (available, version, mut error) = match self.detect_version().await {
            Ok(version_info) => (true, Some(version_info.version), None),
            Err(AgentError::AgentNotFound(_)) => (
                false,
                None,
                Some("Copilot CLI not found in PATH".to_string()),
            ),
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

        // Check authentication status
        let (authenticated, auth_method, auth_source) = match self.get_user_api_key().await {
            Ok(Some(_api_key)) => {
                let method = self.detect_auth_method().await;
                let source = self.detect_auth_source().await;
                (true, Some(method), Some(source))
            }
            Ok(None) => {
                // Add more detailed error message for debugging macOS issues
                let debug_msg = if cfg!(target_os = "macos") {
                    "No authentication found. Check GitHub CLI login or environment variables (GH_TOKEN/GITHUB_TOKEN)"
                } else {
                    "No authentication found"
                };
                error = Some(debug_msg.to_string());
                (false, None, None)
            }
            Err(e) => {
                error = Some(format!("Authentication check failed: {}", e));
                (false, None, None)
            }
        };

        AgentStatus {
            available,
            version,
            authenticated,
            auth_method,
            auth_source,
            error,
        }
    }

    /// Detect which authentication method is being used
    async fn detect_auth_method(&self) -> String {
        // Check in order of precedence to determine which method is being used
        if std::env::var("GH_TOKEN").is_ok() {
            return "GH_TOKEN environment variable".to_string();
        }
        if std::env::var("GITHUB_TOKEN").is_ok() {
            return "GITHUB_TOKEN environment variable".to_string();
        }
        if std::env::var("GH_TOKEN_FILE").is_ok() {
            return "GH_TOKEN_FILE".to_string();
        }
        if std::env::var("GITHUB_TOKEN_FILE").is_ok() {
            return "GITHUB_TOKEN_FILE".to_string();
        }

        // Check credential files using credential_paths()
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            for credential_path in self.credential_paths() {
                let full_path = home_dir.join(&credential_path);

                if !full_path.exists() {
                    continue;
                }

                // Check for gh hosts.yml
                if credential_path.file_name() == Some(std::ffi::OsStr::new("hosts.yml")) {
                    if let Ok(contents) = std::fs::read_to_string(&full_path) {
                        if Self::extract_token_from_gh_hosts_yaml(&contents).is_some() {
                            return "GitHub CLI hosts.yml".to_string();
                        }
                    }
                }

                // Check for copilot config.json
                if credential_path.file_name() == Some(std::ffi::OsStr::new("config.json")) {
                    return "Copilot CLI config.json".to_string();
                }
            }
        }

        "Unknown".to_string()
    }

    /// Detect the specific source of authentication (file path, env var name, etc.)
    async fn detect_auth_source(&self) -> String {
        // Check in order of precedence to determine the specific source
        if std::env::var("GH_TOKEN").is_ok() {
            return "GH_TOKEN".to_string();
        }
        if std::env::var("GITHUB_TOKEN").is_ok() {
            return "GITHUB_TOKEN".to_string();
        }
        if let Ok(path) = std::env::var("GH_TOKEN_FILE") {
            return format!("GH_TOKEN_FILE ({})", path);
        }
        if let Ok(path) = std::env::var("GITHUB_TOKEN_FILE") {
            return format!("GITHUB_TOKEN_FILE ({})", path);
        }

        // Check credential files using credential_paths()
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            for credential_path in self.credential_paths() {
                let full_path = home_dir.join(&credential_path);

                if !full_path.exists() {
                    continue;
                }

                // Check for gh hosts.yml
                if credential_path.file_name() == Some(std::ffi::OsStr::new("hosts.yml")) {
                    if let Ok(contents) = std::fs::read_to_string(&full_path) {
                        if Self::extract_token_from_gh_hosts_yaml(&contents).is_some() {
                            return full_path.to_string_lossy().to_string();
                        }
                    }
                }

                // Check for copilot config.json
                if credential_path.file_name() == Some(std::ffi::OsStr::new("config.json")) {
                    return full_path.to_string_lossy().to_string();
                }
            }
        }

        "Unknown".to_string()
    }
}

impl Default for CopilotAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for CopilotAgent {
    fn name(&self) -> &'static str {
        "copilot-cli"
    }

    fn supports_skills(&self) -> bool {
        true
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        debug!("Detecting GitHub Copilot CLI version");

        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = crate::binary_resolver::agent_command(&self.binary_path);
        command.arg("--version");
        let output =
            crate::installed_version::detect_version_output(command, &self.binary_path).await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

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
            "Preparing Copilot CLI launch with prompt: {:?}",
            config
                .prompt
                .as_deref()
                .unwrap_or("<empty>")
                .chars()
                .take(50)
                .collect::<String>()
        );

        // Whether the launch home is an AH-owned session home rather than the
        // caller's own (see `AgentLaunchConfig::uses_isolated_home`).
        let using_custom_home = config.uses_isolated_home();
        // Shared Agent Configuration's values for `config.json`, which only a
        // managed home's rewrite takes; the marker never reaches Copilot.
        let (session_settings, agent_config_args) =
            crate::agent_config::keyed_files::split_launcher_settings(&config.agent_config_args);

        // Copy credentials if requested and home_dir differs from system HOME.
        //
        // M11: an explicit auth input — a key configured for this launch, or a
        // `GH_TOKEN` / `GITHUB_TOKEN` / `COPILOT_PROVIDER_API_KEY` the operator
        // exported — makes the session self-contained, so the developer's real
        // Copilot state is not projected into the session home beside it. The
        // same fence Claude has had.
        let should_copy_credentials = config.copy_credentials
            && config.api_key.is_none()
            && !config.has_operator_auth_env("copilot");
        if should_copy_credentials && using_custom_home {
            if let Ok(system_home) = std::env::var("HOME") {
                let system_home = PathBuf::from(system_home);
                debug!(
                    "Copying credentials from {:?} to {:?}",
                    system_home, config.home_dir
                );
                self.copy_credentials(&system_home, &config.home_dir).await?;
            }
        }

        if using_custom_home {
            debug!(
                "Creating Copilot configuration to skip onboarding in {:?}",
                config.home_dir
            );
            self.setup_onboarding_skip_with(
                &config.home_dir,
                &config.working_dir,
                session_settings,
            )
            .await?;
        }

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);

        // Pin Copilot to the version that was provisioned. Left to itself the
        // CLI auto-downloads newer builds into a user dir and runs THOSE — a
        // store-realized `copilot` pinned at 1.0.83 was observed running
        // 1.0.85 — which defeats the pin the catalog exists to hold. Unlike
        // Claude Code, Copilot has no environment-variable disable
        // (`COPILOT_NO_AUTO_UPDATE` is ignored); its only lever is the
        // `--no-auto-update` flag, which "runs the version bundled in the
        // executable you launched". It is a global flag, so it goes on FIRST,
        // before the prompt/subcommand args added below.
        cmd.arg("--no-auto-update");

        // Copilot 1.0.40 resolves its live config and session-state root from
        // COPILOT_HOME, falling back to Node's `os.homedir()/.copilot`.
        // Publish both platform home variables as a defense-in-depth fallback;
        // XDG_CONFIG_HOME/XDG_STATE_HOME are used only by Copilot's migration
        // code and are not native state roots.
        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        cmd.env("COPILOT_HOME", config.home_dir.join(".copilot"));

        // The OS cwd AND `$PWD`: the Copilot CLI is a Node program and can
        // resolve its project root from `$PWD`. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        if config.interactive {
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        } else {
            cmd.stdin(Stdio::piped());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }

        if let Some(prompt) = &config.prompt {
            if config.interactive {
                cmd.arg("--interactive");
            } else {
                cmd.arg("--prompt");
            }
            cmd.arg(prompt);
        }

        if let Some(api_server) = &config.api_server {
            // BYOK mode: COPILOT_PROVIDER_BASE_URL redirects all LLM traffic
            // to a custom endpoint and disables GitHub authentication.
            // The URL should include /v1 (Copilot appends /chat/completions).
            cmd.env("COPILOT_PROVIDER_BASE_URL", api_server);
            cmd.env("COPILOT_PROVIDER_TYPE", "openai");
        }

        // Copilot authenticates as GitHub AND, separately, at its BYOK
        // provider, so it has TWO credential roles and they are decided
        // independently: a developer with `GH_TOKEN` exported keeps it, and
        // still gets the placeholder for `COPILOT_PROVIDER_API_KEY` — without
        // which BYOK mode will not start at all. A deployment-configured key
        // fills both. See `crate::llm_credentials`.
        for var in ["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_PROVIDER_API_KEY"] {
            if let Some(api_key) = config.credential_for_var("copilot", var) {
                cmd.env(var, api_key);
            }
        }

        // Additional environment variables from config
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        if !config.interactive {
            cmd.arg("--allow-all-tools");
            cmd.env("COPILOT_ALLOW_ALL", "true");
            cmd.arg("--add-dir");
            cmd.arg(config.working_dir.as_os_str());
        }

        if !config.interactive || Self::custom_provider_configured(&config) {
            // Copilot CLI 1.0.21's custom-provider Chat adapter validates
            // streamed chunks as complete chat completions and rejects normal
            // OpenAI streaming chunks with `finish_reason: null`. The
            // `--stream` flag is global, so apply the same BYOK safeguard to
            // interactive TUI sessions while keeping ordinary Copilot sessions
            // on the CLI default.
            cmd.arg("--stream");
            cmd.arg("off");
        }

        if config.unrestricted {
            cmd.arg("--allow-all-paths");
            cmd.env("COPILOT_ALLOW_ALL", "true");
            cmd.arg("--allow-all-tools");
            cmd.env("COPILOT_ALLOW_ALL", "true");
        }

        if let Some(model) = &config.model {
            cmd.arg("--model");
            cmd.arg(model);
            cmd.env("COPILOT_MODEL", model);
        }

        // Configure output format based on output_config
        // Note: Copilot CLI has limited output format support
        // - TUI style: -p flag enables non-interactive mode (used with prompt)
        // - JSON output: Not supported (text only)
        match config.output_config.output_format {
            OutputFormat::Json | OutputFormat::StreamJson => {
                warn!("JSON output is not supported by Copilot CLI; using text output");
            }
            OutputFormat::Text => {
                // Text is the default, no flag needed
            }
            OutputFormat::BasicText => {
                // Basic text output doesn't have a separate flag in Copilot CLI
                // The -p flag handles non-interactive mode when a prompt is provided
                debug!("BasicText output requested; Copilot CLI will use -p with prompt");
            }
        }

        // Add MCP server configuration if present
        if !config.mcp_servers.is_empty() {
            // Transform MCP servers for Copilot: default tools to ["*"] if not set
            let copilot_servers: Vec<_> = config
                .mcp_servers
                .iter()
                .map(|server| {
                    let mut copilot_server = server.clone();
                    if copilot_server.tools.is_none() {
                        copilot_server.tools = Some(vec!["*".to_string()]);
                    }
                    copilot_server
                })
                .collect();

            // In a managed home the file is written without following a link
            // the agent could have planted at its name
            // (`crate::mcp_config::write_launch_mcp_config`).
            let mcp_config_path = crate::mcp_config::write_launch_mcp_config(
                &copilot_servers,
                &config.home_dir,
                config.uses_isolated_home(),
            )
            .map_err(|e| {
                AgentError::ConfigCreationFailed(format!("Failed to write MCP config: {}", e))
            })?;

            // GitHub Copilot uses @ prefix for file paths
            let config_arg = format!("@{}", mcp_config_path.display());
            cmd.arg("--additional-mcp-config");
            cmd.arg(&config_arg);

            info!(
                "GitHub Copilot CLI: Using MCP config with {} servers at {:?}",
                config.mcp_servers.len(),
                mcp_config_path
            );
        }

        // Skills go into the launch home's `$COPILOT_HOME/skills`, where
        // Copilot CLI reads personal skills. A launch that runs in the
        // operator's own home has no session-private location for them:
        // writing the real `~/.copilot/skills` would leave the skill in every
        // later Copilot session Agent Harbor did not launch, so nothing is
        // written and the omission is logged (Shared-Agent-Configuration
        // README, "Delivery", reason `no-session-private-location`). A managed
        // home is shared by the agent's sessions and writable by the agent,
        // so each file goes through `crate::managed_home_files`: a symbolic
        // link on the way or at `SKILL.md`, or a skill name that is not a
        // plain path, refuses the launch instead of carrying the write out of
        // the home.
        if !config.skill_files.is_empty() {
            if using_custom_home {
                for skill in &config.skill_files {
                    let relative = copilot_skill_file(&skill.name);
                    crate::managed_home_files::write(
                        &config.home_dir,
                        &relative,
                        skill.content.as_bytes(),
                    )?;
                    let skill_path = config.home_dir.join(relative);
                    info!(
                        "Copilot CLI: Installed skill '{}' at {:?}",
                        skill.name, skill_path
                    );
                }
            } else {
                let skills: Vec<&str> =
                    config.skill_files.iter().map(|skill| skill.name.as_str()).collect();
                warn!(
                    component = "ah-agents",
                    operation = "skill_install",
                    agent = "copilot",
                    skills = ?skills,
                    reason = "no-session-private-location",
                    "not installing skills: Copilot CLI's personal skills live in \
                     $COPILOT_HOME/skills, which this launch points at the operator's real \
                     ~/.copilot"
                );
            }
        }

        // The operator's arguments after `--`, verbatim. The prompt travels as
        // an option value, so their relative order is immaterial.
        // Shared Agent Configuration's launch arguments (`crate::agent_config`:
        // session settings such as the reasoning effort), before the operator's own.
        cmd.args(&agent_config_args);
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        debug!("Copilot CLI command prepared successfully");

        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::Copilot,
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

        debug!("Copilot CLI process spawned successfully");
        Ok(child)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        vec![
            PathBuf::from(".config/gh/hosts.yml"),
            PathBuf::from(".copilot/config.json"),
        ]
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        // 1) Direct environment variables
        if let Ok(token) = std::env::var("GH_TOKEN") {
            if !token.trim().is_empty() {
                debug!("Found GH_TOKEN in environment");
                return Ok(Some(token));
            }
        }
        if let Ok(token) = std::env::var("GITHUB_TOKEN") {
            if !token.trim().is_empty() {
                debug!("Found GITHUB_TOKEN in environment");
                return Ok(Some(token));
            }
        }

        // 2) File path specified via env
        if let Ok(path) = std::env::var("GH_TOKEN_FILE") {
            if let Some(token) = Self::read_token_file(&path).await {
                return Ok(Some(token));
            }
        }
        if let Ok(path) = std::env::var("GITHUB_TOKEN_FILE") {
            if let Some(token) = Self::read_token_file(&path).await {
                return Ok(Some(token));
            }
        }

        // 3) Parse gh hosts.yml for oauth_token
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            let hosts = home_dir.join(".config/gh/hosts.yml");
            if hosts.exists() {
                match std::fs::read_to_string(&hosts) {
                    Ok(contents) => {
                        if let Some(token) = Self::extract_token_from_gh_hosts_yaml(&contents) {
                            debug!("Extracted oauth_token from gh hosts.yml");
                            return Ok(Some(token));
                        }
                    }
                    Err(e) => warn!("Failed to read {:?}: {}", hosts, e),
                }
            }
        }

        // 4) Copilot CLI config.json tokens
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            let cfg = home_dir.join(".copilot/config.json");
            if cfg.exists() {
                match std::fs::read_to_string(&cfg) {
                    Ok(contents) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&contents) {
                            // Copilot config can store last_logged_in_user as:
                            // - a string login, OR
                            // - an object with { host, login }
                            let (mut host_opt, mut login_opt): (Option<String>, Option<String>) =
                                (None, None);

                            if let Some(llu) = val.get("last_logged_in_user") {
                                if let Some(s) = llu.as_str() {
                                    // Old/simple format: just the login string
                                    login_opt = Some(s.to_string());
                                } else if let Some(o) = llu.as_object() {
                                    login_opt = o
                                        .get("login")
                                        .and_then(|v| v.as_str())
                                        .map(|s| s.to_string());
                                    host_opt = o
                                        .get("host")
                                        .and_then(|v| v.as_str())
                                        .map(|s| s.to_string());
                                }
                            }

                            let tokens_obj = val.get("copilot_tokens").and_then(|v| v.as_object());

                            // Utility function to try retrieving a token by (host, login) tuple
                            let try_get_token = |host: &str, login: &str| -> Option<String> {
                                let key = format!("{}:{}", host, login);
                                tokens_obj
                                    .and_then(|obj| obj.get(&key))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                            };

                            // First, try last_logged_in_user if present
                            if let Some(login) = login_opt.clone() {
                                let host = host_opt
                                    .clone()
                                    .unwrap_or_else(|| "https://github.com".to_string());
                                if let Some(token) = try_get_token(&host, &login) {
                                    debug!("Found token for {} in Copilot config.json", login);
                                    return Ok(Some(token));
                                }
                            }

                            // Fallback: iterate logged_in_users array and try each
                            if let Some(users) =
                                val.get("logged_in_users").and_then(|v| v.as_array())
                            {
                                for u in users {
                                    if let Some(o) = u.as_object() {
                                        if let (Some(login), host) = (
                                            o.get("login").and_then(|v| v.as_str()),
                                            o.get("host")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("https://github.com"),
                                        ) {
                                            if let Some(token) = try_get_token(host, login) {
                                                debug!(
                                                    "Found token for {} in Copilot config.json",
                                                    login
                                                );
                                                return Ok(Some(token));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => warn!("Failed to read Copilot config.json at {:?}: {}", cfg, e),
                }
            }
        }

        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let config_dir = self.config_dir(home_dir);
        let archive_path = home_dir.join("copilot-session.tar.gz");

        export_directory(&config_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        let config_dir = self.config_dir(home_dir);
        import_directory(session_archive, &config_dir).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        // Parse Copilot CLI output into normalized events.
        // Heuristic approach until a formal stream format is adopted.
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        for line in output.lines() {
            let lt = line.trim();
            if lt.is_empty() {
                continue;
            }

            if lt.contains("Thinking") || lt.contains("reasoning") {
                events.push(AgentEvent::Thinking {
                    content: lt.to_string(),
                });
            } else if lt.contains("Tool")
                || lt.contains("Command")
                || lt.contains("Running")
                || lt.contains("shell(")
            {
                events.push(AgentEvent::ToolUse {
                    tool_name: "shell".to_string(),
                    arguments: serde_json::json!({"line": lt}),
                });
            } else if lt.to_lowercase().contains("error") || lt.to_lowercase().contains("failed") {
                events.push(AgentEvent::Error {
                    message: lt.to_string(),
                });
            } else {
                events.push(AgentEvent::Output {
                    content: lt.to_string(),
                });
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".copilot")
    }
}

#[cfg(test)]
mod tests {
    use ah_domain_types::AgentOutputConfig;
    use tokio::process::Command;

    use super::*;
    use std::fs;

    fn interactive_copilot_launch_config(home_dir: &Path, working_dir: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig {
            home_dir: home_dir.to_path_buf(),
            working_dir: working_dir.to_path_buf(),
            interactive: true,
            prompt: Some("Test prompt".to_string()),
            model: Some("gpt-4".to_string()),
            api_server: None,
            api_key: Some("test-key".to_string()),
            api_key_is_placeholder: false,
            copy_credentials: false,
            env_vars: vec![],
            unrestricted: false,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig::default(),
            mcp_servers: vec![],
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

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_publishes_the_real_cross_platform_copilot_home()
    -> anyhow::Result<()> {
        let log_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/copilot-launch");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "isolated-copilot-home-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new()?;
        let temp_working = tempfile::TempDir::new()?;
        let config = interactive_copilot_launch_config(temp_home.path(), temp_working.path());
        let command = agent.prepare_launch(config).await?;
        let envs = command
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect::<std::collections::HashMap<_, _>>();
        std::fs::write(&log_path, format!("envs={envs:#?}\n"))?;
        let home = temp_home.path().to_string_lossy();
        let copilot_home = temp_home.path().join(".copilot").to_string_lossy().into_owned();
        anyhow::ensure!(
            envs.get("HOME").map(String::as_str) == Some(home.as_ref())
                && envs.get("USERPROFILE").map(String::as_str) == Some(home.as_ref())
                && envs.get("COPILOT_HOME").map(String::as_str) == Some(copilot_home.as_str()),
            "Copilot child can escape its isolated native home; log={}",
            log_path.display()
        );
        anyhow::ensure!(
            !envs.contains_key("XDG_CONFIG_HOME") && !envs.contains_key("XDG_STATE_HOME"),
            "Copilot migration variables were mistaken for live state roots; log={}",
            log_path.display()
        );
        Ok(())
    }

    fn command_args(cmd: &Command) -> Vec<String> {
        cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect()
    }

    fn command_envs(cmd: &Command) -> std::collections::HashMap<String, String> {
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

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn placeholder_after_agent_launch_config_preserves_both_copilot_credential_roles() {
        let agent = CopilotAgent::new();
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let mut config = interactive_copilot_launch_config(home.path(), work.path());
        config.interactive = false;
        config.api_server = Some("http://127.0.0.1:18081/v1".to_string());
        config.api_key = Some("ah-proxy-managed".to_string());
        config.api_key_is_placeholder = true;
        config.env_vars = vec![
            (
                "GITHUB_TOKEN".to_string(),
                "operator-github-token".to_string(),
            ),
            (
                "COPILOT_PROVIDER_API_KEY".to_string(),
                "operator-provider-key".to_string(),
            ),
        ];

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs = command_envs(&cmd);
        assert_eq!(
            envs.get("GH_TOKEN").map(String::as_str),
            Some("operator-github-token")
        );
        assert_eq!(
            envs.get("GITHUB_TOKEN").map(String::as_str),
            Some("operator-github-token")
        );
        assert_eq!(
            envs.get("COPILOT_PROVIDER_API_KEY").map(String::as_str),
            Some("operator-provider-key")
        );
        assert_eq!(
            envs.get("COPILOT_PROVIDER_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:18081/v1")
        );
        assert!(envs.values().all(|value| value != "ah-proxy-managed"));
    }

    /// Verifies version parsing from "copilot version X.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version() {
        let output = "copilot version 1.2.3";
        let result = CopilotAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "1.2.3");
    }

    /// Verifies version parsing from bare version number string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_simple() {
        let output = "1.2.3";
        let result = CopilotAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "1.2.3");
        assert_eq!(version.commit, None);
    }

    /// Verifies version parsing with commit hash on second line.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_with_commit() {
        let output = "0.0.341\nCommit: 5725358";
        let result = CopilotAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.0.341");
        assert_eq!(version.commit, Some("5725358".to_string()));
    }

    /// Output with no version in it is an error, never a placeholder version:
    /// a recording stamps whatever this returns.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_without_a_version_is_an_error() {
        assert!(CopilotAgent::parse_version("copilot: command not found").is_err());
        assert!(CopilotAgent::parse_version("").is_err());
    }

    /// Verifies agent name returns "copilot-cli".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_name() {
        let agent = CopilotAgent::new();
        assert_eq!(agent.name(), "copilot-cli");
    }

    /// Verifies config directory is ~/.copilot under home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_config_dir() {
        let agent = CopilotAgent::new();
        let home = PathBuf::from("/home/user");
        let config = agent.config_dir(&home);
        assert_eq!(config, PathBuf::from("/home/user/.copilot"));
    }

    /// Verifies credential_paths includes gh hosts.yml path.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_credential_paths() {
        let agent = CopilotAgent::new();
        let paths = agent.credential_paths();
        assert!(
            paths
                .iter()
                .any(|p| p.as_path() == std::path::Path::new(".config/gh/hosts.yml"))
        );
    }

    /// Verifies onboarding skip config file created with trusted folders.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_setup_skip_onboarding_config_creates_file() {
        let agent = CopilotAgent::new();
        let temp = tempfile::TempDir::new().unwrap();

        let working_dir = temp.path().join("repo");
        tokio::fs::create_dir_all(&working_dir).await.unwrap();

        agent
            .setup_onboarding_skip(temp.path(), &working_dir)
            .await
            .expect("setup should succeed");

        let cfg_path = temp.path().join(".copilot/config.json");
        assert!(cfg_path.exists());

        let s = fs::read_to_string(&cfg_path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v.get("theme").and_then(|v| v.as_str()), Some("dark"));
        let arr = v.get("trusted_folders").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let items: Vec<_> = arr.iter().filter_map(|x| x.as_str()).collect();
        assert!(items.contains(&"."));
        assert!(items.contains(&"./config.json"));
        let wd_s = working_dir.to_string_lossy().to_string();
        assert!(items.iter().any(|s| *s == wd_s));
    }

    /// Verifies API key retrieval priority from env vars and config files.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_user_api_key_sources() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();

        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // 0) No tokens anywhere (clean env by default)
        let token = agent.get_user_api_key().await.unwrap();
        assert_eq!(token, None);

        // 1) GH_TOKEN takes precedence
        {
            let _gh_token_guard = EnvVarGuard::set("GH_TOKEN", "token_env1");
            let token = agent.get_user_api_key().await.unwrap();
            assert_eq!(token.as_deref(), Some("token_env1"));
        } // _gh_token_guard dropped, GH_TOKEN restored

        // 2) GITHUB_TOKEN
        {
            let _github_token_guard = EnvVarGuard::set("GITHUB_TOKEN", "token_env2");
            let token = agent.get_user_api_key().await.unwrap();
            assert_eq!(token.as_deref(), Some("token_env2"));
        } // _github_token_guard dropped, GITHUB_TOKEN restored

        // 3) GH_TOKEN_FILE
        {
            let token_file1 = temp_home.path().join("gh_token_file.txt");
            fs::write(&token_file1, "filetoken1\n").unwrap();
            let _gh_token_file_guard = EnvVarGuard::set("GH_TOKEN_FILE", &token_file1);
            let token = agent.get_user_api_key().await.unwrap();
            assert_eq!(token.as_deref(), Some("filetoken1"));
        } // _gh_token_file_guard dropped, GH_TOKEN_FILE restored

        // 4) GITHUB_TOKEN_FILE
        {
            let token_file2 = temp_home.path().join("github_token_file.txt");
            fs::write(&token_file2, "filetoken2").unwrap();
            let _github_token_file_guard = EnvVarGuard::set("GITHUB_TOKEN_FILE", &token_file2);
            let token = agent.get_user_api_key().await.unwrap();
            assert_eq!(token.as_deref(), Some("filetoken2"));
        } // _github_token_file_guard dropped, GITHUB_TOKEN_FILE restored

        // 5) gh hosts.yml oauth_token
        let gh_dir = temp_home.path().join(".config/gh");
        std::fs::create_dir_all(&gh_dir).unwrap();
        let hosts_yml = gh_dir.join("hosts.yml");
        let hosts_content = "github.com:\n  oauth_token: ghp_yaml_token_123\n";
        fs::write(&hosts_yml, hosts_content).unwrap();
        let token = agent.get_user_api_key().await.unwrap();
        assert_eq!(token.as_deref(), Some("ghp_yaml_token_123"));
        // Remove to allow testing next source
        std::fs::remove_file(&hosts_yml).unwrap();

        // 6) Copilot config.json with last_logged_in_user as string
        let copilot_dir = temp_home.path().join(".copilot");
        std::fs::create_dir_all(&copilot_dir).unwrap();
        let cfg_path = copilot_dir.join("config.json");
        let cfg1 = serde_json::json!({
            "last_logged_in_user": "alice",
            "copilot_tokens": {
                "https://github.com:alice": "token_alice"
            }
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&cfg1).unwrap()).unwrap();
        let token = agent.get_user_api_key().await.unwrap();
        assert_eq!(token.as_deref(), Some("token_alice"));

        // 7) Copilot config.json fallback via logged_in_users
        let cfg2 = serde_json::json!({
            "logged_in_users": [
                { "login": "bob", "host": "https://github.com" }
            ],
            "copilot_tokens": {
                "https://github.com:bob": "token_bob"
            }
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&cfg2).unwrap()).unwrap();
        let token = agent.get_user_api_key().await.unwrap();
        assert_eq!(token.as_deref(), Some("token_bob"));
    }

    /// Verifies status reports unavailable when Copilot CLI is not found.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_copilot_status_agent_not_found() {
        use crate::test_support::EnvVarGuard;

        // Clean environment variables to ensure consistent test results
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Create an agent with a non-existent binary path
        let agent = CopilotAgent {
            binary_path: "nonexistent-copilot-agent".to_string(),
        };

        let status = agent.get_copilot_status().await;

        assert!(!status.available);
        assert!(status.version.is_none());
        assert!(!status.authenticated);
        assert!(status.auth_method.is_none());
        assert!(status.auth_source.is_none());
        assert!(status.error.is_some());
        assert!(status.error.unwrap().contains("Copilot CLI not found"));
    }

    /// Verifies successful status with version and authentication details.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_copilot_status_successful_with_auth() {
        // Create a test agent that mocks successful version detection and authentication
        struct TestCopilotAgent {}

        impl TestCopilotAgent {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                Ok(AgentVersion {
                    version: "0.0.341".to_string(),
                    commit: Some("5725358".to_string()),
                    release_date: None,
                })
            }

            async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
                Ok(Some("ghp_mock_api_key_12345".to_string()))
            }

            async fn detect_auth_method(&self) -> String {
                "GH_TOKEN environment variable".to_string()
            }

            async fn detect_auth_source(&self) -> String {
                "GH_TOKEN".to_string()
            }

            async fn get_copilot_status(&self) -> AgentStatus {
                // Simplified version of the real implementation
                let version_result = self.detect_version().await;

                let (available, version, error) = match version_result {
                    Ok(version_info) => (true, Some(version_info.version), None),
                    Err(AgentError::AgentNotFound(_)) => (
                        false,
                        None,
                        Some("Copilot CLI not found in PATH".to_string()),
                    ),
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

                match self.get_user_api_key().await {
                    Ok(Some(_api_key)) => {
                        let method = self.detect_auth_method().await;
                        let source = self.detect_auth_source().await;
                        AgentStatus {
                            available,
                            version,
                            authenticated: true,
                            auth_method: Some(method),
                            auth_source: Some(source),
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

        let test_agent = TestCopilotAgent {};

        let status = test_agent.get_copilot_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("0.0.341".to_string()));
        assert!(status.authenticated);
        assert_eq!(
            status.auth_method,
            Some("GH_TOKEN environment variable".to_string())
        );
        assert_eq!(status.auth_source, Some("GH_TOKEN".to_string()));
        assert!(status.error.is_none());
    }

    /// Verifies status shows available but not authenticated without token.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_copilot_status_no_auth() {
        struct TestCopilotAgentNoAuth;

        impl TestCopilotAgentNoAuth {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                Ok(AgentVersion {
                    version: "0.0.341".to_string(),
                    commit: Some("5725358".to_string()),
                    release_date: None,
                })
            }

            async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
                Ok(None) // No API key found
            }

            async fn get_copilot_status(&self) -> AgentStatus {
                let version_result = self.detect_version().await;

                let (available, version, error) = match version_result {
                    Ok(version_info) => (true, Some(version_info.version), None),
                    Err(AgentError::AgentNotFound(_)) => (
                        false,
                        None,
                        Some("Copilot CLI not found in PATH".to_string()),
                    ),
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

                match self.get_user_api_key().await {
                    Ok(Some(_api_key)) => AgentStatus {
                        available,
                        version,
                        authenticated: true,
                        auth_method: Some("mock".to_string()),
                        auth_source: Some("mock".to_string()),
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

        let test_agent = TestCopilotAgentNoAuth;
        let status = test_agent.get_copilot_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("0.0.341".to_string()));
        assert!(!status.authenticated);
        assert!(status.auth_method.is_none());
        assert!(status.auth_source.is_none());
        assert!(status.error.is_none());
    }

    /// Verifies GH_TOKEN detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_gh_token() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars first
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Set GH_TOKEN and verify it's detected
        let _gh_token_guard = EnvVarGuard::set("GH_TOKEN", "test-token");
        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "GH_TOKEN environment variable");
    }

    /// Verifies GITHUB_TOKEN detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_github_token() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Set GITHUB_TOKEN and verify it's detected
        let _github_token_guard = EnvVarGuard::set("GITHUB_TOKEN", "test-token");
        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "GITHUB_TOKEN environment variable");
    }

    /// Verifies GH_TOKEN_FILE detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_gh_token_file() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Set GH_TOKEN_FILE and verify it's detected
        let token_file = temp_home.path().join("token.txt");
        fs::write(&token_file, "test-token").unwrap();
        let _gh_token_file_guard = EnvVarGuard::set("GH_TOKEN_FILE", &token_file);
        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "GH_TOKEN_FILE");
    }

    /// Verifies GITHUB_TOKEN_FILE detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_github_token_file() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");

        // Set GITHUB_TOKEN_FILE and verify it's detected
        let token_file = temp_home.path().join("token.txt");
        fs::write(&token_file, "test-token").unwrap();
        let _github_token_file_guard = EnvVarGuard::set("GITHUB_TOKEN_FILE", &token_file);
        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "GITHUB_TOKEN_FILE");
    }

    /// Verifies GitHub CLI hosts.yml detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_gh_hosts_yml() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean all env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Create gh hosts.yml file
        let gh_dir = temp_home.path().join(".config/gh");
        fs::create_dir_all(&gh_dir).unwrap();
        let hosts_yml = gh_dir.join("hosts.yml");
        let hosts_content = "github.com:\n  oauth_token: ghp_yaml_token_123\n";
        fs::write(&hosts_yml, hosts_content).unwrap();

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "GitHub CLI hosts.yml");
    }

    /// Verifies Copilot CLI config.json detected as auth method.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_copilot_config() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean all env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Create copilot config.json file
        let copilot_dir = temp_home.path().join(".copilot");
        fs::create_dir_all(&copilot_dir).unwrap();
        let cfg_path = copilot_dir.join("config.json");
        let cfg = serde_json::json!({
            "last_logged_in_user": "alice",
            "copilot_tokens": {
                "https://github.com:alice": "token_alice"
            }
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "Copilot CLI config.json");
    }

    /// Verifies "Unknown" returned when no auth methods available.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_method_unknown() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean all env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        let auth_method = agent.detect_auth_method().await;
        assert_eq!(auth_method, "Unknown");
    }

    /// Verifies GH_TOKEN detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_gh_token() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Set GH_TOKEN and verify source is detected
        let _gh_token_guard = EnvVarGuard::set("GH_TOKEN", "test-token");
        let auth_source = agent.detect_auth_source().await;
        assert_eq!(auth_source, "GH_TOKEN");
    }

    /// Verifies GITHUB_TOKEN detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_github_token() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Set GITHUB_TOKEN and verify source is detected
        let _github_token_guard = EnvVarGuard::set("GITHUB_TOKEN", "test-token");
        let auth_source = agent.detect_auth_source().await;
        assert_eq!(auth_source, "GITHUB_TOKEN");
    }

    /// Verifies GH_TOKEN_FILE path detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_gh_token_file() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Set GH_TOKEN_FILE and verify source includes path
        let token_file = temp_home.path().join("token.txt");
        fs::write(&token_file, "test-token").unwrap();
        let _gh_token_file_guard = EnvVarGuard::set("GH_TOKEN_FILE", &token_file);
        let auth_source = agent.detect_auth_source().await;
        assert!(auth_source.starts_with("GH_TOKEN_FILE ("));
        assert!(auth_source.contains("token.txt"));
    }

    /// Verifies GITHUB_TOKEN_FILE path detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_github_token_file() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean other env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");

        // Set GITHUB_TOKEN_FILE and verify source includes path
        let token_file = temp_home.path().join("token.txt");
        fs::write(&token_file, "test-token").unwrap();
        let _github_token_file_guard = EnvVarGuard::set("GITHUB_TOKEN_FILE", &token_file);
        let auth_source = agent.detect_auth_source().await;
        assert!(auth_source.starts_with("GITHUB_TOKEN_FILE ("));
        assert!(auth_source.contains("token.txt"));
    }

    /// Verifies gh hosts.yml path detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_gh_hosts_yml() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean all env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Create gh hosts.yml file
        let gh_dir = temp_home.path().join(".config/gh");
        fs::create_dir_all(&gh_dir).unwrap();
        let hosts_yml = gh_dir.join("hosts.yml");
        let hosts_content = "github.com:\n  oauth_token: ghp_yaml_token_123\n";
        fs::write(&hosts_yml, hosts_content).unwrap();

        let auth_source = agent.detect_auth_source().await;
        assert!(auth_source.contains(".config/gh/hosts.yml"));
    }

    /// Verifies Copilot config.json path detected as auth source.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_copilot_config() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean all env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        // Create copilot config.json file
        let copilot_dir = temp_home.path().join(".copilot");
        fs::create_dir_all(&copilot_dir).unwrap();
        let cfg_path = copilot_dir.join("config.json");
        let cfg = serde_json::json!({
            "last_logged_in_user": "alice",
            "copilot_tokens": {
                "https://github.com:alice": "token_alice"
            }
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let auth_source = agent.detect_auth_source().await;
        assert!(auth_source.contains(".copilot/config.json"));
    }

    /// Verifies "Unknown" returned when no auth sources available.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_auth_source_unknown() {
        use crate::test_support::EnvVarGuard;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let _home_guard = EnvVarGuard::set_home(temp_home.path());

        // Clean all env vars
        let _gh_token_guard = EnvVarGuard::remove("GH_TOKEN");
        let _github_token_guard = EnvVarGuard::remove("GITHUB_TOKEN");
        let _gh_token_file_guard = EnvVarGuard::remove("GH_TOKEN_FILE");
        let _github_token_file_guard = EnvVarGuard::remove("GITHUB_TOKEN_FILE");

        let auth_source = agent.detect_auth_source().await;
        assert_eq!(auth_source, "Unknown");
    }

    /// Verifies MCP config JSON generated with default tools wildcard.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_with_mcp_servers() {
        use crate::mcp_config::McpServerConfig;
        use crate::traits::AgentLaunchConfig;
        use ah_domain_types::McpTransportType;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        // Create MCP server configurations
        let mcp_servers = vec![
            McpServerConfig {
                name: "test-http".to_string(),
                transport_type: McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://localhost:8080".to_string()),
                env: None,
                headers: None,
                timeout: Some(30000),
                tools: None,
            },
            McpServerConfig {
                name: "test-stdio".to_string(),
                transport_type: McpTransportType::Stdio,
                command: Some("node".to_string()),
                args: Some(vec!["server.js".to_string()]),
                url: None,
                env: None,
                headers: None,
                timeout: Some(30000),
                tools: None,
            },
        ];

        let config = AgentLaunchConfig {
            home_dir: temp_home.path().to_path_buf(),
            working_dir: temp_working.path().to_path_buf(),
            interactive: false,
            prompt: Some("Test prompt".to_string()),
            model: None,
            api_server: None,
            api_key: Some("test-key".to_string()),
            api_key_is_placeholder: false,
            copy_credentials: false,
            env_vars: vec![],
            unrestricted: false,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig::default(),
            mcp_servers,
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
        };

        let result = agent.prepare_launch(config).await;
        assert!(result.is_ok());

        // Verify MCP config file was created
        let mcp_config_path = temp_home.path().join("mcp-config.json");
        assert!(
            mcp_config_path.exists(),
            "MCP config file should exist at {:?}",
            mcp_config_path
        );

        // Verify the config file content
        let config_content = fs::read_to_string(&mcp_config_path).unwrap();
        let config_json: serde_json::Value = serde_json::from_str(&config_content).unwrap();

        // Check that both servers are in the config
        assert!(config_json["mcpServers"]["test-http"].is_object());
        assert!(config_json["mcpServers"]["test-stdio"].is_object());

        // Verify HTTP server configuration
        assert_eq!(config_json["mcpServers"]["test-http"]["type"], "http");
        assert_eq!(
            config_json["mcpServers"]["test-http"]["url"],
            "http://localhost:8080"
        );
        // Verify tools field is automatically set to ["*"] for Copilot
        assert_eq!(
            config_json["mcpServers"]["test-http"]["tools"],
            serde_json::json!(["*"]),
            "Copilot CLI should default tools to ['*']"
        );

        // Verify stdio server configuration
        assert_eq!(config_json["mcpServers"]["test-stdio"]["type"], "stdio");
        assert_eq!(config_json["mcpServers"]["test-stdio"]["command"], "node");
        assert_eq!(
            config_json["mcpServers"]["test-stdio"]["args"][0],
            "server.js"
        );
        // Verify tools field is automatically set to ["*"] for Copilot
        assert_eq!(
            config_json["mcpServers"]["test-stdio"]["tools"],
            serde_json::json!(["*"]),
            "Copilot CLI should default tools to ['*']"
        );

        // Verify the command includes --additional-mcp-config with @ prefix
        let cmd = result.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(
            args.contains(&"--additional-mcp-config".to_string()),
            "Command should contain --additional-mcp-config flag"
        );

        // Find the config argument (should be right after --additional-mcp-config)
        let config_arg_idx = args.iter().position(|s| s == "--additional-mcp-config").unwrap();
        let config_arg = &args[config_arg_idx + 1];
        assert!(
            config_arg.starts_with('@'),
            "Config argument should start with @, got: {}",
            config_arg
        );
        assert!(
            config_arg.contains("mcp-config.json"),
            "Config argument should reference mcp-config.json, got: {}",
            config_arg
        );
    }

    /// Verifies custom tools field preserved in MCP config.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_with_custom_tools_field() {
        use crate::mcp_config::McpServerConfig;
        use crate::traits::AgentLaunchConfig;
        use ah_domain_types::McpTransportType;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        // Create MCP server with custom tools field
        let mcp_servers = vec![McpServerConfig {
            name: "custom-tools".to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some("docker".to_string()),
            args: Some(vec![
                "run".to_string(),
                "--rm".to_string(),
                "-i".to_string(),
            ]),
            url: None,
            env: None,
            headers: None,
            timeout: Some(30000),
            tools: Some(vec!["search".to_string(), "read_file".to_string()]), // Custom tools
        }];

        let config = AgentLaunchConfig {
            home_dir: temp_home.path().to_path_buf(),
            working_dir: temp_working.path().to_path_buf(),
            interactive: false,
            prompt: Some("Test prompt".to_string()),
            model: None,
            api_server: None,
            api_key: Some("test-key".to_string()),
            api_key_is_placeholder: false,
            copy_credentials: false,
            env_vars: vec![],
            unrestricted: false,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig::default(),
            mcp_servers,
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
        };

        let result = agent.prepare_launch(config).await;
        assert!(result.is_ok());

        // Verify MCP config file was created
        let mcp_config_path = temp_home.path().join("mcp-config.json");
        assert!(mcp_config_path.exists());

        // Verify the config file content
        let config_content = fs::read_to_string(&mcp_config_path).unwrap();
        let config_json: serde_json::Value = serde_json::from_str(&config_content).unwrap();

        // Verify custom tools field is preserved (not overridden to ["*"])
        assert_eq!(
            config_json["mcpServers"]["custom-tools"]["tools"],
            serde_json::json!(["search", "read_file"]),
            "Custom tools field should be preserved"
        );
    }

    /// Verifies no MCP config file created when no servers configured.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_without_mcp_servers() {
        use crate::traits::AgentLaunchConfig;

        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        let config = AgentLaunchConfig {
            home_dir: temp_home.path().to_path_buf(),
            working_dir: temp_working.path().to_path_buf(),
            interactive: false,
            prompt: Some("Test prompt".to_string()),
            model: None,
            api_server: None,
            api_key: Some("test-key".to_string()),
            api_key_is_placeholder: false,
            copy_credentials: false,
            env_vars: vec![],
            unrestricted: false,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig::default(),
            mcp_servers: vec![], // No MCP servers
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
        };

        let result = agent.prepare_launch(config).await;
        assert!(result.is_ok());

        // Verify MCP config file was NOT created
        let mcp_config_path = temp_home.path().join("mcp-config.json");
        assert!(
            !mcp_config_path.exists(),
            "MCP config file should not exist when no servers configured"
        );

        // Verify the command does NOT include --additional-mcp-config
        let cmd = result.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(
            args.windows(2).any(|window| window[0] == "--stream" && window[1] == "off"),
            "Non-interactive Copilot launches should disable streaming for BYOK compatibility"
        );
        assert!(
            !args.contains(&"--additional-mcp-config".to_string()),
            "Command should not contain --additional-mcp-config flag when no MCP servers configured"
        );
    }

    /// Verifies interactive prompt launches use Copilot's TUI prompt flag and
    /// disable BYOK streaming without forcing prompt-mode automation flags.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_interactive_custom_provider_disables_streaming() {
        use crate::test_support::EnvVarGuard;

        let _provider_env = EnvVarGuard::remove("COPILOT_PROVIDER_BASE_URL");
        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        let mut config = interactive_copilot_launch_config(temp_home.path(), temp_working.path());
        config.api_server = Some("http://127.0.0.1:12345/v1".to_string());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(
            args.windows(2)
                .any(|window| window[0] == "--interactive" && window[1] == "Test prompt"),
            "Interactive Copilot launches should seed the regular TUI with --interactive <prompt>, got {args:?}"
        );
        assert!(
            args.windows(2).any(|window| window[0] == "--stream" && window[1] == "off"),
            "Interactive custom-provider Copilot launches should disable streaming for BYOK compatibility, got {args:?}"
        );
        assert!(
            !args.contains(&"--prompt".to_string()),
            "Interactive Copilot launches must not use prompt-mode -p/--prompt, got {args:?}"
        );
        assert!(
            !args.contains(&"--add-dir".to_string()),
            "Interactive Copilot launches should not add prompt-mode directory flags unless unrestricted/non-interactive requires them, got {args:?}"
        );
    }

    /// Verifies BYOK provider environment forwarded through the launch config
    /// disables streaming for interactive TUI sessions.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_interactive_custom_provider_launch_env_disables_streaming() {
        use crate::test_support::EnvVarGuard;

        let _provider_env = EnvVarGuard::remove("COPILOT_PROVIDER_BASE_URL");
        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        let mut config = interactive_copilot_launch_config(temp_home.path(), temp_working.path());
        config.env_vars.push((
            "COPILOT_PROVIDER_BASE_URL".to_string(),
            "http://127.0.0.1:12345/v1".to_string(),
        ));

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(
            args.windows(2).any(|window| window[0] == "--stream" && window[1] == "off"),
            "Interactive Copilot launches with provider env should disable streaming for BYOK compatibility, got {args:?}"
        );
    }

    /// Verifies inherited BYOK provider environment disables streaming for
    /// interactive TUI sessions.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_interactive_custom_provider_process_env_disables_streaming() {
        use crate::test_support::EnvVarGuard;

        let _provider_env =
            EnvVarGuard::set("COPILOT_PROVIDER_BASE_URL", "http://127.0.0.1:12345/v1");
        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        let config = interactive_copilot_launch_config(temp_home.path(), temp_working.path());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(
            args.windows(2).any(|window| window[0] == "--stream" && window[1] == "off"),
            "Interactive Copilot launches with inherited provider env should disable streaming for BYOK compatibility, got {args:?}"
        );
    }

    /// Verifies ordinary interactive Copilot sessions keep the CLI streaming
    /// default when no custom provider is configured.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_interactive_default_provider_keeps_streaming_default() {
        use crate::test_support::EnvVarGuard;

        let _provider_env = EnvVarGuard::remove("COPILOT_PROVIDER_BASE_URL");
        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        let config = interactive_copilot_launch_config(temp_home.path(), temp_working.path());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(
            args.windows(2)
                .any(|window| window[0] == "--interactive" && window[1] == "Test prompt"),
            "Interactive Copilot launches should seed the regular TUI with --interactive <prompt>, got {args:?}"
        );
        assert!(
            !args.windows(2).any(|window| window[0] == "--stream" && window[1] == "off"),
            "Default-provider interactive Copilot launches should keep the CLI streaming default, got {args:?}"
        );
    }

    /// Every launched Copilot command carries `--no-auto-update` so the CLI
    /// runs the provisioned version rather than silently self-updating into a
    /// user dir (observed: a 1.0.83 pin running 1.0.85). The flag is global
    /// and must precede the prompt/subcommand args.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_pins_version_with_no_auto_update() {
        let agent = CopilotAgent::new();
        let temp_home = tempfile::TempDir::new().unwrap();
        let temp_working = tempfile::TempDir::new().unwrap();

        // Non-interactive and interactive both go through prepare_launch.
        let mut config = interactive_copilot_launch_config(temp_home.path(), temp_working.path());
        config.interactive = false;
        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);
        // Copilot ships ONLY as an npm package, so `agent_command` node-wraps
        // it: the launch becomes `node <js-entry> --no-auto-update ...` and
        // every Copilot-level argument sits behind that prefix. A native
        // install has no prefix at all. Asserting on `args.first()` therefore
        // asserts a different thing on each install shape — it held wherever
        // `copilot` resolved to a native path and could never hold for an npm
        // install, which is how this test came to fail on Windows only.
        //
        // Derive the prefix from the resolver itself rather than hardcoding a
        // position, so the pin is checked against whatever shape the resolver
        // actually produces.
        let node_wrap_prefix =
            command_args(&crate::binary_resolver::agent_command(&agent.binary_path)).len();
        let copilot_args = &args[node_wrap_prefix..];
        assert_eq!(
            copilot_args.first().map(String::as_str),
            Some("--no-auto-update"),
            "--no-auto-update must be the first Copilot argument, before any subcommand or \
             prompt; node-wrap prefix was {node_wrap_prefix} arg(s), got {args:?}"
        );
    }

    // The helpers below serve only the `cfg(unix)` and Linux/macOS tests that
    // follow, so they are gated the same way their users are.

    /// What a planted link points at: the operator's own Copilot
    /// `config.json` (or any other file the link names).
    #[cfg(unix)]
    const OUTSIDE_CONFIG: &str = "{\n  \"theme\": \"the operator's own\"\n}\n";

    /// A skill the operator installed themselves, which a launch must leave
    /// as it is.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const OPERATORS_SKILL: &str = "---\nname: copilot-launch-skill\ndescription: theirs\n---\n";

    /// A Copilot launcher whose binary is harmless (`prepare_launch` never
    /// runs it).
    #[cfg(unix)]
    fn harmless_copilot() -> CopilotAgent {
        CopilotAgent {
            binary_path: "true".to_string(),
        }
    }

    /// The skill a launch installs.
    #[cfg(unix)]
    fn copilot_skill() -> crate::traits::SkillConfig {
        crate::traits::SkillConfig {
            name: "copilot-launch-skill".to_string(),
            content: "---\nname: copilot-launch-skill\ndescription: d\n---\nbody\n".to_string(),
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
    /// launcher's writes to wherever it points. The managed home is shared by
    /// the agent's sessions and writable by the agent, so an earlier session
    /// can leave such a link, and the launcher runs outside the agent's
    /// sandbox. A link at `~/.copilot` had the `config.json` rewrite (theme,
    /// trusted folders, session settings) land in the file the linked
    /// directory holds — the operator's real `~/.copilot/config.json`, say —
    /// and a link at `~/.copilot/skills` had the launch's skill installed in
    /// the directory it names. The launch is refused, and nothing behind the
    /// link is rewritten or created.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn copilot_refuses_a_link_planted_in_a_managed_home() {
        for planted in [".copilot", ".copilot/skills"] {
            let root = tempfile::TempDir::new().unwrap();
            let work = tempfile::TempDir::new().unwrap();
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            let link = home.join(planted);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("config.json"), OUTSIDE_CONFIG).unwrap();
            std::os::unix::fs::symlink(&outside, &link).unwrap();

            let mut config = interactive_copilot_launch_config(&home, work.path());
            config.skill_files = vec![copilot_skill()];
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let result = harmless_copilot().prepare_launch(config).await;

            assert_eq!(
                std::fs::read_to_string(outside.join("config.json")).unwrap(),
                OUTSIDE_CONFIG,
                "the launch rewrote the file behind the link planted at ~/{planted}"
            );
            assert_eq!(
                entries(&outside),
                ["config.json"],
                "the launch wrote behind the link planted at ~/{planted}"
            );
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal must name the link planted at ~/{planted}: {error}"
            );
        }
    }

    /// `~/.copilot/config.json` in a managed home is a symbolic link in
    /// normal use too: Copilot CLI's start-up migration moves the file out of
    /// the session home and leaves a link behind that resolves to the
    /// operator's own Copilot configuration (`crate::credentials::copy_files`
    /// skips copying onto it). The launcher read and rewrote whatever such a
    /// link names: the operator's real `config.json` (theme, trusted folders,
    /// session settings) through Copilot's own link, any file through a
    /// planted one. Copilot's own link is now left alone and the launch goes
    /// on, since refusing it would fail every launch after the first; any
    /// other link, to a file or to nothing, refuses the launch. The file
    /// behind the link keeps its bytes, and a dangling link's target is not
    /// created.
    ///
    /// `HOME` and `_AH_TEST_HOME` name a stand-in for the operator's home.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn copilot_never_writes_through_a_config_json_link_in_a_managed_home() {
        use crate::test_support::EnvVarGuard;

        let root = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let operator_home = root.path().join("operator-home");
        let operators_config = operator_home.join(".copilot/config.json");
        std::fs::create_dir_all(operators_config.parent().unwrap()).unwrap();
        std::fs::write(&operators_config, OUTSIDE_CONFIG).unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("config.json"), OUTSIDE_CONFIG).unwrap();
        let _operator_home_guard = EnvVarGuard::set_home(&operator_home);

        // Copilot's own link, to the operator's configuration: left alone.
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join(".copilot")).unwrap();
        std::os::unix::fs::symlink(&operators_config, home.join(".copilot/config.json")).unwrap();
        let config = interactive_copilot_launch_config(&home, work.path());
        assert!(
            config.uses_isolated_home(),
            "the temp home must stand for a managed home"
        );
        let result = harmless_copilot().prepare_launch(config).await;
        assert_eq!(
            std::fs::read_to_string(&operators_config).unwrap(),
            OUTSIDE_CONFIG,
            "the launch rewrote the operator's config.json through Copilot's own link"
        );
        result.expect("Copilot's own config.json link must not fail the launch");
        assert!(
            std::fs::symlink_metadata(home.join(".copilot/config.json"))
                .unwrap()
                .file_type()
                .is_symlink(),
            "Copilot's own config.json link must be left in place"
        );

        // Any other link, to a file or to nothing: refused.
        for (name, target) in [
            ("home-linked-to-a-file", outside.join("config.json")),
            ("home-linked-to-nothing", outside.join("absent.json")),
        ] {
            let home = root.path().join(name);
            std::fs::create_dir_all(home.join(".copilot")).unwrap();
            std::os::unix::fs::symlink(&target, home.join(".copilot/config.json")).unwrap();
            let config = interactive_copilot_launch_config(&home, work.path());
            assert!(config.uses_isolated_home());
            let result = harmless_copilot().prepare_launch(config).await;

            assert_eq!(
                std::fs::read_to_string(outside.join("config.json")).unwrap(),
                OUTSIDE_CONFIG,
                "the launch rewrote the file a planted config.json link names ({name})"
            );
            assert!(
                !outside.join("absent.json").exists(),
                "the launch created the file a dangling config.json link names ({name})"
            );
            let error =
                result.expect_err("a launch through a planted config.json link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal must name the link ({name}): {error}"
            );
        }
    }

    /// A host-home launch (`--home-isolation host`) runs in the operator's
    /// own home, where `$COPILOT_HOME/skills` is the operator's real
    /// `~/.copilot/skills`. The launcher used to install the launch's skills
    /// there: they outlived the session, loaded in every later Copilot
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
    async fn copilot_host_home_launch_installs_no_skill_in_the_operators_home() {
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
            let skill = copilot_skill();
            let skill_file =
                real_home.path().join(".copilot/skills").join(&skill.name).join("SKILL.md");
            if let Some(text) = existing {
                std::fs::create_dir_all(skill_file.parent().unwrap()).unwrap();
                std::fs::write(&skill_file, text).unwrap();
            }

            let mut config = interactive_copilot_launch_config(&launch_home, work.path());
            config.skill_files = vec![skill];
            assert!(
                !config.uses_isolated_home(),
                "the stand-in must count as the operator's own home"
            );
            let cmd = harmless_copilot().prepare_launch(config).await.unwrap();

            match existing {
                Some(text) => assert_eq!(
                    std::fs::read_to_string(&skill_file).unwrap(),
                    text,
                    "a host-home launch overwrote the operator's own Copilot skill"
                ),
                None => assert!(
                    entries(real_home.path()).is_empty(),
                    "a host-home launch installed a skill in the operator's ~/.copilot"
                ),
            }
            assert!(
                entries(redirected_home.path()).is_empty(),
                "a host-home launch wrote into the caller's HOME"
            );
            let copilot_home = launch_home.join(".copilot").to_string_lossy().into_owned();
            assert_eq!(
                command_envs(&cmd).get("COPILOT_HOME").map(String::as_str),
                Some(copilot_home.as_str()),
                "the launch must still run Copilot in the operator's own home"
            );
            let args = command_args(&cmd);
            let prompt = ["--interactive", "Test prompt"];
            assert!(
                args.windows(2).any(|pair| pair == prompt),
                "the prompt must still reach the agent: {args:?}"
            );
        }
    }

    /// The `mcp-config.json` a launch names with `--additional-mcp-config
    /// @<file>` is written into the launch home. In an Agent Harbor-managed
    /// home, which the agent's sessions share and the agent writes, a plain
    /// `std::fs::write` followed a symbolic link an earlier session left at
    /// that name: the launch, running outside the agent's sandbox with the
    /// operator's rights, wrote the MCP server definitions (commands,
    /// environment, headers) into whatever file the link names, or created
    /// the file a dangling link names. The launch is refused, and nothing
    /// behind the link is rewritten or created.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn copilot_never_writes_mcp_config_through_a_link_planted_in_a_managed_home() {
        // The file a planted link names: the operator's own configuration.
        const OUTSIDE: &str = "{\n  \"theme\": \"the operator's own\"\n}\n";

        // What the link at `~/mcp-config.json` names below `outside/`: a file
        // that exists, and one that does not.
        for names in ["config.json", "absent.json"] {
            let root = tempfile::TempDir::new().unwrap();
            let work = tempfile::TempDir::new().unwrap();
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            let outside_config = outside.join("config.json");
            std::fs::write(&outside_config, OUTSIDE).unwrap();
            std::os::unix::fs::symlink(outside.join(names), home.join("mcp-config.json")).unwrap();

            let mut config = interactive_copilot_launch_config(&home, work.path());
            config.mcp_servers = vec![ah_domain_types::McpServerConfig {
                name: "the-session-own-server".to_string(),
                transport_type: ah_domain_types::McpTransportType::Stdio,
                command: Some("true".to_string()),
                args: None,
                url: None,
                env: None,
                headers: None,
                timeout: None,
                tools: None,
            }];
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let agent = CopilotAgent {
                binary_path: "true".to_string(),
            };
            let result = agent.prepare_launch(config).await;

            assert_eq!(
                std::fs::read_to_string(&outside_config).unwrap(),
                OUTSIDE,
                "~/mcp-config.json -> outside/{names}: the launch rewrote the file behind the link"
            );
            let mut behind: Vec<String> = std::fs::read_dir(&outside)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            behind.sort();
            assert_eq!(
                behind,
                ["config.json"],
                "~/mcp-config.json -> outside/{names}: the launch created a file behind the link"
            );
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "~/mcp-config.json -> outside/{names}: the refusal must name the link: {error}"
            );
        }
    }
}
