// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI agent implementation.
//!
//! Grok Build is xAI's terminal coding agent with TUI, headless single-turn mode,
//! and ACP over stdio via `grok agent stdio`.
//!
//! - **Website**: <https://x.ai/>
//! - **Documentation**: Bundled user guide at `~/.grok/docs/user-guide/`
//!
//! ## Synthetic HOME
//!
//! Grok stores credentials and sessions under `GROK_HOME` (default `~/.grok`).
//! Agent Harbor maps `AgentLaunchConfig::home_dir` to the parent directory and
//! places Grok state in `home_dir/.grok/`, setting `GROK_HOME` accordingly.

use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use crate::{
    binary_resolver,
    credential_acquisition::{CredentialAcquirer, apply_login_env_overrides},
};
use ah_domain_types::OutputFormat;
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info};

#[cfg(test)]
const DEFAULT_GROK_MODEL_ID: &str = ah_domain_types::model_defaults::XAI;
const GROK_MAX_TURNS_ENV: &str = "AH_GROK_MAX_TURNS";
const PRODUCTION_CLI_CHAT_PROXY_BASE_URL: &str = "https://cli-chat-proxy.grok.com/v1";

/// Grok's state directory (`GROK_HOME`), relative to an Agent Harbor launch
/// home.
const GROK_DIR: &str = ".grok";
/// Grok's settings file, in `GROK_HOME`.
const GROK_CONFIG: &str = "config.toml";
/// Grok's login, in `GROK_HOME`.
const GROK_AUTH: &str = "auth.json";

/// Minimal `config.toml` for non-interactive synthetic HOME launches (M2 fixture).
pub const MINIMAL_CONFIG_TOML: &str = r#"[ui]
permission_mode = "always-approve"
yolo = true

[hints]
project_picker_disabled = true
"#;

/// Credential paths relative to `AgentLaunchConfig::home_dir`.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from(".grok/auth.json"),
        PathBuf::from(".grok/config.toml"),
    ]
}

/// Unified executor for xAI Grok Build CLI.
pub struct GrokAgent {
    binary_path: String,
}

impl GrokAgent {
    pub fn new() -> Self {
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Grok);
        info!(
            binary = %resolved.path,
            source = ?resolved.source,
            "Using Grok Build CLI binary"
        );

        Self {
            binary_path: resolved.path,
        }
    }

    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let version_regex = Regex::new(r"(\d+\.\d+\.\d+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {e}"))
        })?;

        let commit_regex = Regex::new(r"\(([0-9a-f]+)\)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {e}"))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            let commit = commit_regex.captures(output).map(|c| c[1].to_string());
            Ok(AgentVersion {
                version: caps[1].to_string(),
                commit,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {output}"
            )))
        }
    }

    pub(crate) fn session_grok_home(home_dir: &Path) -> PathBuf {
        home_dir.join(GROK_DIR)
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

    /// `key` from this launch's own environment, else the process's. A key
    /// the launch environment sets blank is unset for the launch (that is how
    /// `ah agent start` keeps an ambient key from displacing a selected
    /// account), so the process value is not consulted for it.
    fn config_or_process_env(config: &AgentLaunchConfig, key: &str) -> Option<String> {
        if config.env_vars.iter().any(|(candidate, _)| candidate == key) {
            return Self::config_env(config, key);
        }
        Self::process_env(key)
    }

    /// Resolve the Grok state directory used for credential discovery.
    ///
    /// Honors `GROK_HOME` when set; otherwise falls back to `~/.grok` under the
    /// real user home (via [`ah_core::resolve_real_user_home`]).
    fn grok_auth_home() -> Option<PathBuf> {
        if let Some(grok_home) = Self::process_env("GROK_HOME") {
            return Some(PathBuf::from(grok_home));
        }

        ah_core::resolve_real_user_home().map(|home| home.join(".grok"))
    }

    fn grok_auth_path() -> Option<PathBuf> {
        Self::grok_auth_home().map(|home| home.join("auth.json"))
    }

    fn process_env_api_key_with_source() -> Option<(&'static str, String)> {
        Self::process_env("XAI_API_KEY")
            .map(|api_key| ("XAI_API_KEY", api_key))
            .or_else(|| {
                Self::process_env("GROK_CODE_XAI_API_KEY")
                    .map(|api_key| ("GROK_CODE_XAI_API_KEY", api_key))
            })
    }

    async fn read_auth_json_at(auth_path: &Path) -> AgentResult<serde_json::Value> {
        let content = tokio::fs::read_to_string(auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read Grok auth.json at {:?}: {e}",
                auth_path
            ))
        })?;

        serde_json::from_str(&content).map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to parse Grok auth.json: {e}"))
        })
    }

    fn api_key_credentials(api_key: &str, source_env: &str) -> serde_json::Value {
        serde_json::json!({
            "api_key": api_key,
            "credential_source": source_env,
        })
    }

    async fn write_env_api_key_auth(
        grok_home: &Path,
        source_env: &str,
        api_key: &str,
    ) -> AgentResult<()> {
        tokio::fs::create_dir_all(grok_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Grok home {:?}: {e}",
                grok_home
            ))
        })?;
        // A login's HOME is a directory of its own, new for this login
        // (`crate::credential_acquisition::run_acquisition`): its `GROK_HOME`
        // is the root.
        Self::write_minimal_config(grok_home, Path::new(""))?;

        let auth_path = grok_home.join("auth.json");
        let bytes = serde_json::to_vec_pretty(&Self::api_key_credentials(api_key, source_env))
            .map_err(|e| {
                AgentError::CredentialCopyFailed(format!(
                    "Failed to serialize Grok API key credentials: {e}"
                ))
            })?;
        tokio::fs::write(&auth_path, bytes).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to write Grok auth.json at {:?}: {e}",
                auth_path
            ))
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&auth_path, std::fs::Permissions::from_mode(0o600))
                .await
                .map_err(|e| {
                    AgentError::CredentialCopyFailed(format!(
                        "Failed to set permissions on Grok auth.json {:?}: {e}",
                        auth_path
                    ))
                })?;
        }

        Ok(())
    }

    fn spawn_success_child() -> AgentResult<Child> {
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").arg("exit").arg("/B").arg("0");
            cmd
        };

        #[cfg(not(windows))]
        let mut cmd = Command::new("true");

        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        cmd.spawn().map_err(AgentError::ProcessSpawnFailed)
    }

    /// Extract a bearer/API credential from Grok `auth.json` content.
    ///
    /// Grok stores provider-scoped OAuth/OIDC entries under keys such as
    /// `https://auth.x.ai::<client-id>`. Each entry may expose the active access
    /// token as `key`, `access_token`, or `api_key`.
    fn extract_token_from_auth(auth_json: &str) -> AgentResult<Option<String>> {
        let json: serde_json::Value = serde_json::from_str(auth_json).map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to parse Grok auth.json: {e}"))
        })?;

        for field in ["api_key", "access_token", "key"] {
            if let Some(token) = json.get(field).and_then(|v| v.as_str()) {
                if !token.trim().is_empty() {
                    return Ok(Some(token.to_string()));
                }
            }
        }

        let Some(entries) = json.as_object() else {
            return Ok(None);
        };

        for entry in entries.values() {
            for field in ["api_key", "key", "access_token"] {
                if let Some(token) = entry.get(field).and_then(|v| v.as_str()) {
                    if !token.trim().is_empty() {
                        return Ok(Some(token.to_string()));
                    }
                }
            }
        }

        Ok(None)
    }

    pub(crate) fn proxy_base_url(config: &AgentLaunchConfig) -> Option<String> {
        config
            .api_server
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| Self::config_or_process_env(config, "GROK_CLI_CHAT_PROXY_BASE_URL"))
            .or_else(|| Self::config_or_process_env(config, "GROK_MODELS_BASE_URL"))
            .or_else(|| Self::config_or_process_env(config, "GROK_API_BASE_URL"))
            .or_else(|| Self::transparent_capture_api_key_base_url(config))
    }

    pub(crate) fn xai_api_key(config: &AgentLaunchConfig) -> Option<String> {
        config
            .credential_for_var_in_roles(&[crate::llm_credentials::XAI_API_KEY_ROLE], "XAI_API_KEY")
            .or_else(|| {
                config
                    .api_key
                    .is_none()
                    .then(|| Self::config_or_process_env(config, "XAI_API_KEY"))
                    .flatten()
            })
            .or_else(|| Self::config_or_process_env(config, "GROK_CODE_XAI_API_KEY"))
    }

    /// The base URL of an API-key Grok launch under transparent capture:
    /// the CLI chat proxy origin, which is a capture route.
    ///
    /// Reached only when no base URL was configured (see
    /// [`Self::proxy_base_url`]), so the launch has no endpoint of its own.
    /// Whether capture runs is the shared decision
    /// ([`crate::request_capture::transparent_request_capture_enabled`]);
    /// `ah agent start` tells the adapter whether monitoring is on through
    /// `AH_MONITORING` in the launch environment.
    fn transparent_capture_api_key_base_url(config: &AgentLaunchConfig) -> Option<String> {
        let env = |key: &str| Self::config_or_process_env(config, key);
        let capture_enabled = crate::request_capture::transparent_request_capture_enabled(
            crate::request_capture::CaptureLaunch {
                monitoring_enabled: env("AH_MONITORING").as_deref().map(str::trim) != Some("0"),
                ..Default::default()
            },
            env,
        );
        if capture_enabled && Self::xai_api_key(config).is_some() {
            Some(PRODUCTION_CLI_CHAT_PROXY_BASE_URL.to_string())
        } else {
            None
        }
    }

    /// Create `GROK_HOME`'s `config.toml` with [`MINIMAL_CONFIG_TOML`] unless
    /// a file is already there (a prepared home keeps its own).
    ///
    /// `GROK_HOME` is `grok_dir` below `root` (empty when `GROK_HOME` is
    /// `root` itself), and `root` is the trusted directory the write is
    /// confined to: a launch's managed home, or an Agent Harbor-owned
    /// `GROK_HOME`. Grok writes there itself while the launcher runs outside
    /// its sandbox, so the file is created exclusively and without following
    /// a link ([`crate::managed_home_files::write_if_absent`]): a symbolic
    /// link planted at `config.toml`, or between it and `root`, refuses the
    /// launch. A dangling one used to be followed (`exists()` is false for
    /// it), creating the automation settings (`permission_mode =
    /// "always-approve"`, `yolo = true`) wherever it pointed.
    fn write_minimal_config(root: &Path, grok_dir: &Path) -> AgentResult<()> {
        crate::managed_home_files::write_if_absent(
            root,
            &grok_dir.join(GROK_CONFIG),
            MINIMAL_CONFIG_TOML.as_bytes(),
        )?;
        Ok(())
    }

    /// `config.toml`'s text, from the bytes
    /// [`crate::managed_home_files::update`] hands over (`None`: there is no
    /// file yet, which reads as empty).
    fn config_text<'a>(current: Option<&'a [u8]>, config_path: &Path) -> Result<&'a str, String> {
        let Some(bytes) = current else {
            return Ok("");
        };
        std::str::from_utf8(bytes)
            .map_err(|e| format!("Failed to read Grok config {config_path:?}: {e}"))
    }

    fn ensure_toml_table<'a>(table: &'a mut toml::Table, key: &str) -> &'a mut toml::Table {
        let value = table
            .entry(key.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !value.is_table() {
            *value = toml::Value::Table(toml::Table::new());
        }
        value.as_table_mut().expect("value was forced to a table")
    }

    fn proxy_model_ids(config: &AgentLaunchConfig) -> Vec<String> {
        let mut ids = vec![ah_domain_types::model_defaults::provider_model("xai")];
        if let Some(model) =
            config.model.as_deref().map(str::trim).filter(|model| !model.is_empty())
        {
            if !ids.iter().any(|id| id == model) {
                ids.push(model.to_string());
            }
        }
        ids
    }

    /// Point `GROK_HOME`'s `config.toml` at the launch's proxy, when it has
    /// one: `[endpoints] models_base_url`, and a `[model.<id>]` table for each
    /// model it serves; every other key is kept. `GROK_HOME` is `grok_dir`
    /// below the trusted `root` ([`Self::write_minimal_config`]), and the file
    /// is rewritten through [`crate::managed_home_files::update`], which
    /// refuses a symbolic link at it or on the way instead of rewriting
    /// whatever file the link names.
    fn write_proxy_model_config(
        root: &Path,
        grok_dir: &Path,
        config: &AgentLaunchConfig,
    ) -> AgentResult<()> {
        let Some(proxy) = Self::proxy_base_url(config) else {
            return Ok(());
        };

        let relative = grok_dir.join(GROK_CONFIG);
        let config_path = root.join(&relative);
        crate::managed_home_files::update(root, &relative, |current| {
            let content = Self::config_text(current, &config_path)?;
            let content = if content.trim().is_empty() {
                MINIMAL_CONFIG_TOML
            } else {
                content
            };
            let mut table: toml::Table = toml::from_str(content)
                .map_err(|e| format!("Failed to parse Grok config {config_path:?}: {e}"))?;

            let endpoints = Self::ensure_toml_table(&mut table, "endpoints");
            endpoints.insert(
                "models_base_url".to_string(),
                toml::Value::String(proxy.clone()),
            );

            let models = Self::ensure_toml_table(&mut table, "model");
            for model_id in Self::proxy_model_ids(config) {
                let model = Self::ensure_toml_table(models, &model_id);
                model.insert("model".to_string(), toml::Value::String(model_id));
                model.insert("base_url".to_string(), toml::Value::String(proxy.clone()));
                model.insert(
                    "api_backend".to_string(),
                    toml::Value::String("responses".to_string()),
                );
                model.insert(
                    "env_key".to_string(),
                    toml::Value::String("XAI_API_KEY".to_string()),
                );
            }

            toml::to_string_pretty(&table)
                .map(String::into_bytes)
                .map_err(|e| format!("Failed to serialize Grok config {config_path:?}: {e}"))
        })?;
        Ok(())
    }

    /// Prepare an isolated Grok state directory under a session HOME.
    ///
    /// Grok defaults to `~/.grok`; Agent Harbor instead uses
    /// `session_home/.grok` and exports that path as `GROK_HOME`. The helper is
    /// shared by native Grok launches and the generic ACP wrapper so both paths
    /// get the same automation config and credential projection.
    ///
    /// `session_home` is an Agent Harbor-managed home: shared by the agent's
    /// sessions and writable by the agent, while this runs outside the
    /// agent's sandbox. So `.grok` and the files in it are written through
    /// [`crate::managed_home_files`] with `session_home` as the trusted root:
    /// a symbolic link planted at `.grok`, or at a file in it, refuses the
    /// launch instead of carrying the automation settings, or the operator's
    /// login, wherever it points.
    pub async fn prepare_session_grok_home(
        session_home: &Path,
        copy_credentials: bool,
    ) -> AgentResult<PathBuf> {
        let grok_dir = Path::new(GROK_DIR);
        crate::managed_home_files::create_dir(session_home, grok_dir)?;
        Self::write_minimal_config(session_home, grok_dir)?;

        if copy_credentials {
            if let Some(auth_src) = Self::grok_auth_path() {
                Self::project_auth(session_home, &auth_src).await?;
            }
        }

        Ok(Self::session_grok_home(session_home))
    }

    /// Copy the operator's Grok login (`auth_src`) into the `GROK_HOME` of
    /// the managed `session_home`, mode `0600`, unless a login is already
    /// there (the session's own, or an earlier launch's copy), which is kept.
    ///
    /// The copy is created through
    /// [`crate::managed_home_files::write_if_absent`]: a destination that is
    /// — or lies behind — a symbolic link refuses the launch, and nothing is
    /// written there. The copy used to follow it (`exists()` is false for a
    /// dangling link), writing the operator's login wherever it pointed.
    async fn project_auth(session_home: &Path, auth_src: &Path) -> AgentResult<()> {
        let relative = Path::new(GROK_DIR).join(GROK_AUTH);
        let auth_dst = session_home.join(&relative);
        // A regular file at the name is a login already there. A link is
        // not taken for one (`symlink_metadata` does not follow it): it is
        // refused below.
        let present = std::fs::symlink_metadata(&auth_dst).is_ok_and(|meta| meta.is_file());
        if present || auth_dst.as_path() == auth_src || !auth_src.is_file() {
            return Ok(());
        }
        let copy_failed = |e: String| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to copy Grok auth.json from {:?} to {:?}: {e}",
                auth_src, auth_dst
            ))
        };
        let bytes = tokio::fs::read(auth_src).await.map_err(|e| copy_failed(e.to_string()))?;
        crate::managed_home_files::write_if_absent(session_home, &relative, &bytes)
            .map_err(|e| copy_failed(e.to_string()))?;
        Ok(())
    }

    pub async fn prepare_session_grok_home_for_launch(
        config: &AgentLaunchConfig,
    ) -> AgentResult<PathBuf> {
        // In a host-home launch, a `GROK_HOME` named in this launch's own
        // environment is where Grok runs (it is applied to the command after
        // `apply_common_env`'s), so it is the one prepared: `ah agent start`
        // names the AH-owned projection home of a stored account there, which
        // keeps the launch configuration out of the caller's `~/.grok`. An
        // isolated launch always prepares its session home, which replaces
        // any stale `GROK_HOME` (the ACP path relies on that).
        //
        // A host-home launch without one runs in the caller's own `~/.grok`,
        // which Agent Harbor never writes (specs/3rd-Party-Agents/
        // Grok-Build.md: "AH does not mutate the user's real `~/.grok/`
        // directly"). Its endpoint reaches Grok through the
        // `GROK_*_BASE_URL` variables `apply_common_env` sets, which end with
        // the process; written into `config.toml` it outlived the launch,
        // broke every later plain `grok` (a `--llm-api` loopback port nothing
        // listens on any more) and travelled into the sessions that link or
        // copy that file. `--always-approve` is a command-line flag already;
        // the remaining automation settings are the user's own there.
        //
        // Grok writes its home itself while the launcher runs outside its
        // sandbox, so every write below is confined to a trusted root
        // (`crate::managed_home_files`), and a symbolic link planted on the
        // way or at the file refuses the launch instead of carrying the write
        // wherever it points. An isolated launch's root is its managed home,
        // `GROK_HOME` being its `.grok`, so a link planted at `.grok` itself
        // is refused too. The AH-owned `GROK_HOME` a host-home launch names is
        // Agent Harbor's own choice, which makes it the root: it is created
        // (following a link to it, as a managed home is), and what lies
        // inside it is checked.
        let host_home = !config.uses_isolated_home();
        let launch_grok_home = host_home.then(|| Self::config_env(config, "GROK_HOME")).flatten();
        if host_home && launch_grok_home.is_none() {
            return Ok(Self::session_grok_home(&config.home_dir));
        }
        let grok_home = match launch_grok_home {
            Some(grok_home) => {
                let grok_home = PathBuf::from(grok_home);
                tokio::fs::create_dir_all(&grok_home).await.map_err(|e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to create Grok home {:?}: {e}",
                        grok_home
                    ))
                })?;
                Self::write_minimal_config(&grok_home, Path::new(""))?;
                Self::write_proxy_model_config(&grok_home, Path::new(""), config)?;
                grok_home
            }
            None => {
                let home = config.home_dir.as_path();
                let grok_home =
                    Self::prepare_session_grok_home(home, config.copy_credentials).await?;
                let grok_dir = Path::new(GROK_DIR);
                Self::write_proxy_model_config(home, grok_dir, config)?;
                Self::merge_session_settings(home, grok_dir, config)?;
                grok_home
            }
        };
        Ok(grok_home)
    }

    /// Merge Shared Agent Configuration's values for `config.toml` over the
    /// launch's rewrite of it (`crate::agent_config::keyed_files`): only in
    /// the session's own managed `GROK_HOME`, never the user's. `GROK_HOME`
    /// is `grok_dir` below the managed home `root`, and the file is rewritten
    /// through [`crate::managed_home_files::update`], which refuses a symbolic
    /// link at it or on the way instead of rewriting whatever file it names.
    fn merge_session_settings(
        root: &Path,
        grok_dir: &Path,
        config: &AgentLaunchConfig,
    ) -> AgentResult<()> {
        use crate::agent_config::keyed_files::{KeyedFormat, merge_over, parse, render};
        let (Some(settings), _) =
            crate::agent_config::keyed_files::split_launcher_settings(&config.agent_config_args)
        else {
            return Ok(());
        };
        let relative = grok_dir.join(GROK_CONFIG);
        let config_path = root.join(&relative);
        crate::managed_home_files::update(root, &relative, |current| {
            let content = Self::config_text(current, &config_path)?;
            let mut document = parse(content, KeyedFormat::Toml)
                .map_err(|e| format!("Failed to parse Grok config {config_path:?}: {e}"))?;
            merge_over(&mut document, settings);
            render(&document, KeyedFormat::Toml)
                .map(String::into_bytes)
                .map_err(|e| format!("Failed to serialize Grok config {config_path:?}: {e}"))
        })?;
        Ok(())
    }

    fn uses_acp_stdio(config: &AgentLaunchConfig) -> bool {
        config.acp_stdio_command.is_some()
            || config
                .acp_binary
                .as_ref()
                .is_some_and(|binary| binary.file_name().is_some_and(|name| name == "grok"))
    }

    fn apply_common_env(cmd: &mut Command, config: &AgentLaunchConfig, grok_home: &Path) {
        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        cmd.env("GROK_HOME", grok_home);
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        // The OS cwd AND `$PWD`: grok-cli is a Node CLI and can resolve its
        // project root from `$PWD`. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(cmd, &config.working_dir);

        if let Some(proxy) = Self::proxy_base_url(config) {
            cmd.env("GROK_CLI_CHAT_PROXY_BASE_URL", &proxy);
            cmd.env("GROK_API_BASE_URL", &proxy);
            cmd.env("GROK_MODELS_BASE_URL", &proxy);
        }

        if let Some(api_key) = Self::xai_api_key(config) {
            cmd.env("XAI_API_KEY", api_key);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }
    }

    fn apply_noninteractive_stdio(cmd: &mut Command) {
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
    }

    fn apply_automation_flags(cmd: &mut Command, config: &AgentLaunchConfig) {
        // The operator's own `--always-approve` after `--` is appended later;
        // emitting ours as well would repeat the flag
        // (specs/CLI/direct-launchers.md §"Permission posture").
        if (config.unrestricted || config.output_config.non_interactive || !config.interactive)
            && !crate::passthrough_args::contains_option(
                &config.passthrough_args,
                &crate::passthrough_args::ALWAYS_APPROVE,
            )
        {
            cmd.arg("--always-approve");
        }
    }

    /// The session's explicit turn limit (`AH_GROK_MAX_TURNS`, a REST
    /// session's `max_turns` setting), when it sets one and
    /// `agent-config.max-turns` does not (that one arrives as `--max-turns`
    /// among the agent-config arguments). Unset, no limit is passed and Grok
    /// keeps its own default: the launch mode never sets a value of its own
    /// (Session-Settings.md § Delivery of session settings).
    fn explicit_max_turns(config: &AgentLaunchConfig) -> Option<u32> {
        if config.agent_config_args.iter().any(|arg| arg == "--max-turns") {
            return None;
        }
        Self::config_or_process_env(config, GROK_MAX_TURNS_ENV)
            .and_then(|value| value.parse::<u32>().ok().filter(|turns| *turns > 0))
    }

    fn apply_acp_proxy_flags(cmd: &mut Command, config: &AgentLaunchConfig) {
        if let Some(proxy) = Self::proxy_base_url(config) {
            cmd.arg("--cli-chat-proxy-base-url").arg(&proxy);
            cmd.arg("--xai-api-base-url").arg(proxy);
        }
    }

    fn output_format_arg(format: OutputFormat) -> &'static str {
        match format {
            OutputFormat::Json => "json",
            OutputFormat::StreamJson => "streaming-json",
            OutputFormat::Text | OutputFormat::BasicText => "plain",
        }
    }
}

impl Default for GrokAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for GrokAgent {
    fn name(&self) -> &'static str {
        "grok"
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
            "Preparing Grok launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        let grok_home = Self::prepare_session_grok_home_for_launch(&config).await?;
        // A resumed launch continues the session its fork seeded: carry it to
        // where `grok --resume <id>` looks, in the GROK_HOME and working
        // directory of this launch (`crate::resumed_session`).
        if let Some(source) = crate::resumed_session::seeded_session_file(&config)? {
            let source = source.as_path();
            // `apply_common_env` sets GROK_HOME, and only this launch's own
            // `env_vars` (applied after it) can name another.
            let effective_grok_home = config
                .env_vars
                .iter()
                .rev()
                .find(|(key, _)| key == "GROK_HOME")
                .map(|(_, value)| PathBuf::from(value))
                .unwrap_or_else(|| grok_home.clone());
            let carried = crate::resumed_session::carry_grok_session(
                source,
                &effective_grok_home,
                &config.working_dir,
            )?;
            info!(
                session = %carried.display(),
                "Carried the resumed Grok session into its home"
            );
        }
        let non_interactive = config.output_config.non_interactive || !config.interactive;
        let acp_stdio = Self::uses_acp_stdio(&config);

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        Self::apply_common_env(&mut cmd, &config, &grok_home);

        if acp_stdio {
            cmd.arg("agent");
            cmd.arg("--no-leader");
            Self::apply_automation_flags(&mut cmd, &config);

            if let Some(model) = config.model.clone().filter(|value| !value.trim().is_empty()) {
                cmd.arg("-m").arg(model);
            }

            Self::apply_acp_proxy_flags(&mut cmd, &config);

            // Shared Agent Configuration's launch arguments
            // (`crate::agent_config`). An ACP launch's plan carries only the
            // flags `grok agent` takes (`--reasoning-effort`; it has no
            // `--deny`), so they belong here, before the transport.
            cmd.args(
                crate::agent_config::keyed_files::split_launcher_settings(
                    &config.agent_config_args,
                )
                .1,
            );
            // Operator options belong to `grok agent`, so they precede its
            // transport subcommand.
            crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

            if let Some(acp_cmd) = &config.acp_stdio_command {
                for arg in &acp_cmd.args {
                    cmd.arg(arg);
                }
            } else {
                cmd.arg("stdio");
            }

            Self::apply_noninteractive_stdio(&mut cmd);
        } else if non_interactive {
            let prompt = config.prompt.clone().unwrap_or_default();
            if prompt.trim().is_empty() {
                return Err(AgentError::ConfigurationError(
                    "Grok non-interactive launch requires a prompt".to_string(),
                ));
            }

            cmd.arg("-p").arg(prompt);
            cmd.arg("--cwd").arg(&config.working_dir);
            // The launch mode never changes a setting's value
            // (specs/Shared-Agent-Configuration/Session-Settings.md
            // § Delivery of session settings): memory follows
            // `agent-config.auto-memory` alone (delivered as `GROK_MEMORY`)
            // and subagents follow `subagent-delegation` alone, so a headless
            // launch passes neither `--no-memory` nor `--no-subagents` of its
            // own; unset, Grok keeps its default. The turn limit follows
            // `agent-config.max-turns` (or a session's explicit limit) the
            // same way: none is passed unless one is set.
            if let Some(turns) = Self::explicit_max_turns(&config) {
                cmd.arg("--max-turns").arg(turns.to_string());
            }
            cmd.arg("--output-format")
                .arg(Self::output_format_arg(config.output_config.output_format));
            Self::apply_automation_flags(&mut cmd, &config);

            if let Some(model) = config.model.clone().filter(|value| !value.trim().is_empty()) {
                cmd.arg("-m").arg(model);
            }

            // Shared Agent Configuration's launch arguments
            // (`crate::agent_config`: `--reasoning-effort`, `--deny`), before
            // the operator's own. `grok agent` (ACP, above) has no `--deny`,
            // so they are passed to the TUI and headless launches only.
            cmd.args(
                crate::agent_config::keyed_files::split_launcher_settings(
                    &config.agent_config_args,
                )
                .1,
            );
            // The operator's arguments after `--`, verbatim.
            crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

            Self::apply_noninteractive_stdio(&mut cmd);
        } else {
            if let Some(prompt) = &config.prompt {
                if !prompt.trim().is_empty() {
                    cmd.arg(prompt);
                }
            }

            cmd.arg("--cwd").arg(&config.working_dir);

            if matches!(config.output_config.output_format, OutputFormat::BasicText) {
                cmd.arg("--no-alt-screen");
            }

            // Shared Agent Configuration's launch arguments
            // (`crate::agent_config`: `--reasoning-effort`, `--deny`), before
            // the operator's own. `grok agent` (ACP, above) has no `--deny`,
            // so they are passed to the TUI and headless launches only.
            cmd.args(
                crate::agent_config::keyed_files::split_launcher_settings(
                    &config.agent_config_args,
                )
                .1,
            );
            // The operator's arguments after `--`, verbatim.
            crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }

        debug!("Grok command prepared successfully");
        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::Grok,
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
        Ok(child)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        if let Some((source, api_key)) = Self::process_env_api_key_with_source() {
            debug!("Found Grok API key in {source} environment variable");
            return Ok(Some(api_key));
        }

        if let Some(auth_path) = Self::grok_auth_path() {
            match tokio::fs::read_to_string(&auth_path).await {
                Ok(content) => match Self::extract_token_from_auth(&content) {
                    Ok(Some(token)) => {
                        debug!("Found Grok credential in {:?}", auth_path);
                        return Ok(Some(token));
                    }
                    Ok(None) => {
                        debug!("No credential token fields found in {:?}", auth_path);
                    }
                    Err(e) => {
                        debug!("Failed to parse Grok auth.json at {:?}: {e}", auth_path);
                    }
                },
                Err(e) => {
                    debug!("Grok auth.json not readable at {:?}: {e}", auth_path);
                }
            }
        }

        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("grok-session.tar.gz");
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

            if trimmed.contains("tool_call") || trimmed.contains("toolCallId") {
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
        home.join(".grok")
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(".grok")
    }
}

/// Credential acquisition for Grok Build CLI.
///
/// Native and web re-authentication both run `grok login` in an isolated HOME.
/// When no browser override is being applied, `XAI_API_KEY` or the legacy
/// `GROK_CODE_XAI_API_KEY` can seed deterministic API-key credentials without
/// launching an interactive browser.
#[async_trait::async_trait]
impl CredentialAcquirer for GrokAgent {
    fn agent_kind(&self) -> &'static str {
        "grok"
    }

    async fn launch_for_login(&self, home_dir: &Path) -> AgentResult<Child> {
        self.launch_for_login_with_env(home_dir, &[]).await
    }

    async fn launch_for_login_with_env(
        &self,
        home_dir: &Path,
        env_overrides: &[(String, String)],
    ) -> AgentResult<Child> {
        if env_overrides.is_empty() {
            if let Some((source, api_key)) = Self::process_env_api_key_with_source() {
                let grok_home = home_dir.join(".grok");
                Self::write_env_api_key_auth(&grok_home, source, &api_key).await?;
                return Self::spawn_success_child();
            }
        }

        info!(
            "Launching Grok Build login flow with isolated HOME: {:?}",
            home_dir
        );

        let grok_home = home_dir.join(".grok");
        tokio::fs::create_dir_all(&grok_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Grok home {:?}: {e}",
                grok_home
            ))
        })?;
        Self::write_minimal_config(home_dir, Path::new(GROK_DIR))?;

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        cmd.arg("login");
        cmd.env("HOME", home_dir);
        cmd.env("USERPROFILE", home_dir);
        cmd.env("GROK_HOME", &grok_home);
        apply_login_env_overrides(&mut cmd, env_overrides);
        // cwd and `$PWD` together — see the note on Claude's login path and
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, home_dir);
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })
    }

    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        let auth_path = home_dir.join(".grok/auth.json");
        match Self::read_auth_json_at(&auth_path).await {
            Ok(credentials) => Ok(credentials),
            Err(error) => {
                if let Some((source, api_key)) = Self::process_env_api_key_with_source() {
                    Ok(Self::api_key_credentials(&api_key, source))
                } else {
                    Err(error)
                }
            }
        }
    }

    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        if let Some(auth_path) = Self::grok_auth_path() {
            match Self::read_auth_json_at(&auth_path).await {
                Ok(credentials) => return Ok(credentials),
                Err(error) => {
                    if Self::process_env_api_key_with_source().is_none() {
                        return Err(error);
                    }
                }
            }
        }

        if let Some((source, api_key)) = Self::process_env_api_key_with_source() {
            return Ok(Self::api_key_credentials(&api_key, source));
        }

        Err(AgentError::CredentialCopyFailed(
            "Could not read Grok credentials from GROK_HOME/auth.json, ~/.grok/auth.json, \
             XAI_API_KEY, or GROK_CODE_XAI_API_KEY"
                .to_string(),
        ))
    }
}

#[cfg(all(test, feature = "grok-build"))]
mod tests {
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle};
    use std::collections::HashMap;
    use std::time::Duration;
    use tempfile::TempDir;

    fn test_config(home: &Path, work: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig {
            prompt: Some("Reply with exactly: adapter-ok".to_string()),
            home_dir: home.to_path_buf(),
            interactive: false,
            api_server: None,
            api_key: None,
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
            model: None,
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

    async fn seed_grok_home(home: &Path, include_auth: bool) -> AgentResult<()> {
        let grok_home = home.join(".grok");
        tokio::fs::create_dir_all(&grok_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to create grok home: {e}"))
        })?;
        tokio::fs::write(grok_home.join("config.toml"), MINIMAL_CONFIG_TOML)
            .await
            .map_err(|e| AgentError::ConfigCreationFailed(e.to_string()))?;

        if include_auth {
            if let Some(system_home) = ah_core::resolve_real_user_home() {
                let auth_src = system_home.join(".grok/auth.json");
                if auth_src.exists() {
                    tokio::fs::copy(&auth_src, grok_home.join("auth.json"))
                        .await
                        .map_err(|e| AgentError::CredentialCopyFailed(e.to_string()))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perms = std::fs::Permissions::from_mode(0o600);
                        tokio::fs::set_permissions(grok_home.join("auth.json"), perms)
                            .await
                            .map_err(|e| AgentError::CredentialCopyFailed(e.to_string()))?;
                    }
                }
            }
        }

        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_parse_version() {
        let version = GrokAgent::parse_version("grok 0.2.73 (9ff14c43bb)").unwrap();
        assert_eq!(version.version, "0.2.73");
        assert_eq!(version.commit.as_deref(), Some("9ff14c43bb"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_agent_name() {
        let agent = GrokAgent::new();
        assert_eq!(agent.name(), "grok");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_config_dir() {
        let agent = GrokAgent::new();
        let home = PathBuf::from("/tmp/session-home");
        assert_eq!(
            agent.config_dir(&home),
            PathBuf::from("/tmp/session-home/.grok")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_credential_paths() {
        let agent = GrokAgent::new();
        let paths = agent.credential_paths();

        assert!(paths.contains(&PathBuf::from(".grok/auth.json")));
        assert!(paths.contains(&PathBuf::from(".grok/config.toml")));
        assert_eq!(paths.len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_extract_token_from_oauth_entry() {
        let auth_json = include_str!("../tests/fixtures/grok/auth.json");
        let token = GrokAgent::extract_token_from_auth(auth_json).unwrap();
        assert_eq!(token.as_deref(), Some("grok-oauth-access-token-fixture"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_extract_token_from_api_key_entry() {
        let auth_json = r#"{"api_key": "xai-fixture-api-key"}"#;
        let token = GrokAgent::extract_token_from_auth(auth_json).unwrap();
        assert_eq!(token.as_deref(), Some("xai-fixture-api-key"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_acquirer_env_api_key_seeds_auth_json() {
        use crate::test_support::EnvVarGuard;

        let agent = GrokAgent::new();
        let home = TempDir::new().unwrap();
        let _xai_guard = EnvVarGuard::set("XAI_API_KEY", "xai-acquisition-env-key");
        let _legacy_xai_guard = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");

        let mut child = agent.launch_for_login(home.path()).await.unwrap();
        let status = child.wait().await.unwrap();
        assert!(status.success());

        let credentials = agent.extract_credentials(home.path()).await.unwrap();
        assert_eq!(
            credentials.get("api_key").and_then(serde_json::Value::as_str),
            Some("xai-acquisition-env-key")
        );
        assert_eq!(
            credentials.get("credential_source").and_then(serde_json::Value::as_str),
            Some("XAI_API_KEY")
        );
        assert!(home.path().join(".grok/auth.json").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_login_env_overrides_are_applied() {
        use crate::test_support::EnvVarGuard;

        let temp = TempDir::new().unwrap();
        let fake_grok = temp.path().join("grok-fixture");
        let capture_path = temp.path().join("login-capture.txt");
        ah_test_process_tree::write_executable_with_mode(
            &fake_grok,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$1" "$BROWSER" "$GROK_HOME" > '{}'
mkdir -p "$GROK_HOME"
printf '%s\n' '{{"key":"grok-web-login-token"}}' > "$GROK_HOME/auth.json"
exit 0
"#,
                capture_path.display()
            ),
            0o700,
        )
        .unwrap();

        let _binary_guard = EnvVarGuard::set("AH_GROK_BINARY", fake_grok.to_str().unwrap());
        let _xai_guard = EnvVarGuard::remove("XAI_API_KEY");
        let _legacy_xai_guard = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");
        let agent = GrokAgent::new();
        let home = TempDir::new().unwrap();
        let mut child = agent
            .launch_for_login_with_env(
                home.path(),
                &[("BROWSER".to_string(), "agent-harbor-browser".to_string())],
            )
            .await
            .unwrap();
        let status = child.wait().await.unwrap();
        assert!(status.success());

        let capture = std::fs::read_to_string(&capture_path).unwrap();
        assert!(capture.lines().any(|line| line == "login"));
        assert!(capture.lines().any(|line| line == "agent-harbor-browser"));
        assert!(capture.lines().any(|line| line == home.path().join(".grok").to_str().unwrap()));

        let credentials = agent.extract_credentials(home.path()).await.unwrap();
        assert_eq!(
            credentials.get("key").and_then(serde_json::Value::as_str),
            Some("grok-web-login-token")
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_get_user_api_key_from_env() {
        use crate::test_support::EnvVarGuard;

        let agent = GrokAgent::new();
        let temp_home = TempDir::new().unwrap();
        let _home_guard = crate::test_support::HomeGuard::new(temp_home.path());
        let _grok_home_guard = EnvVarGuard::remove("GROK_HOME");
        let _api_key_guard = EnvVarGuard::set("XAI_API_KEY", "xai-env-fixture-key");

        let result = agent.get_user_api_key().await.unwrap();
        assert_eq!(result.as_deref(), Some("xai-env-fixture-key"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_get_user_api_key_from_auth_json() {
        use crate::test_support::EnvVarGuard;

        let agent = GrokAgent::new();
        let temp_home = TempDir::new().unwrap();
        let grok_home = temp_home.path().join(".grok");
        tokio::fs::create_dir_all(&grok_home).await.unwrap();
        tokio::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grok/auth.json"),
            grok_home.join("auth.json"),
        )
        .await
        .unwrap();

        let _home_guard = crate::test_support::HomeGuard::new(temp_home.path());
        let _grok_home_guard = EnvVarGuard::remove("GROK_HOME");
        let _api_key_guard = EnvVarGuard::remove("XAI_API_KEY");

        let result = agent.get_user_api_key().await.unwrap();
        assert_eq!(result.as_deref(), Some("grok-oauth-access-token-fixture"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_get_user_api_key_env_takes_precedence() {
        use crate::test_support::EnvVarGuard;

        let agent = GrokAgent::new();
        let temp_home = TempDir::new().unwrap();
        let grok_home = temp_home.path().join(".grok");
        tokio::fs::create_dir_all(&grok_home).await.unwrap();
        tokio::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grok/auth.json"),
            grok_home.join("auth.json"),
        )
        .await
        .unwrap();

        let _home_guard = crate::test_support::HomeGuard::new(temp_home.path());
        let _grok_home_guard = EnvVarGuard::remove("GROK_HOME");
        let _api_key_guard = EnvVarGuard::set("XAI_API_KEY", "xai-env-priority-key");

        let result = agent.get_user_api_key().await.unwrap();
        assert_eq!(result.as_deref(), Some("xai-env-priority-key"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_get_user_api_key_respects_grok_home() {
        use crate::test_support::EnvVarGuard;

        let agent = GrokAgent::new();
        let temp_home = TempDir::new().unwrap();
        let grok_home = temp_home.path().join("custom-grok-home");
        tokio::fs::create_dir_all(&grok_home).await.unwrap();
        tokio::fs::write(
            grok_home.join("auth.json"),
            r#"{"access_token": "grok-home-override-token"}"#,
        )
        .await
        .unwrap();

        let _home_guard = crate::test_support::HomeGuard::new(temp_home.path().join("unused-home"));
        let _grok_home_guard = EnvVarGuard::set("GROK_HOME", grok_home.to_str().unwrap());
        let _api_key_guard = EnvVarGuard::remove("XAI_API_KEY");

        let result = agent.get_user_api_key().await.unwrap();
        assert_eq!(result.as_deref(), Some("grok-home-override-token"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_export_import_session_round_trip() {
        let agent = GrokAgent::new();
        let home = TempDir::new().unwrap();
        let grok_home = home.path().join(".grok");
        tokio::fs::create_dir_all(&grok_home).await.unwrap();
        tokio::fs::write(grok_home.join("config.toml"), MINIMAL_CONFIG_TOML)
            .await
            .unwrap();
        let session_dir = grok_home.join("sessions").join("fixture-session");
        tokio::fs::create_dir_all(&session_dir).await.unwrap();
        tokio::fs::write(session_dir.join("summary.json"), r#"{"title":"fixture"}"#)
            .await
            .unwrap();

        let archive = agent.export_session(home.path()).await.unwrap();
        assert!(archive.exists());

        let import_home = TempDir::new().unwrap();
        agent.import_session(&archive, import_home.path()).await.unwrap();

        let imported_config = import_home.path().join(".grok/config.toml");
        let imported_session =
            import_home.path().join(".grok/sessions/fixture-session/summary.json");
        assert!(imported_config.exists());
        assert!(imported_session.exists());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_prepare_launch_headless() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();

        let cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        let args = command_args(&cmd);
        let envs = command_envs(&cmd);

        assert!(args.windows(2).any(|w| w == ["-p", "Reply with exactly: adapter-ok"]));
        assert!(args.contains(&"--always-approve".to_string()));
        // The headless mode forces no memory or subagent setting: those
        // follow `auto-memory` and `subagent-delegation` alone.
        assert!(!args.contains(&"--no-memory".to_string()), "{args:?}");
        assert!(!args.contains(&"--no-subagents".to_string()), "{args:?}");
        assert!(!envs.contains_key("GROK_MEMORY"), "{envs:?}");
        // Nor a turn limit: unset, Grok keeps its own default.
        assert!(!args.contains(&"--max-turns".to_string()), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--output-format", "plain"]));
        assert!(args.windows(2).any(|w| w == ["--cwd", work.path().to_str().unwrap()]));
        assert_eq!(
            envs.get("GROK_HOME").map(String::as_str),
            Some(home.path().join(".grok").to_str().unwrap())
        );
        assert_eq!(
            envs.get("HOME").map(String::as_str),
            Some(home.path().to_str().unwrap())
        );

        let grok_config = home.path().join(".grok/config.toml");
        assert!(grok_config.exists());
        let config_content = tokio::fs::read_to_string(&grok_config).await.unwrap();
        assert!(config_content.contains("permission_mode = \"always-approve\""));
        assert!(config_content.contains("project_picker_disabled = true"));
    }

    /// SAC-M7: an ACP launch passes the agent-config arguments to
    /// `grok agent`, before its transport subcommand.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_acp_launch_passes_agent_config_args() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.prompt = None;
        config.acp_stdio_command = Some(ah_domain_types::AcpLaunchCommand {
            binary: PathBuf::from("grok"),
            args: vec!["stdio".to_string()],
        });
        config.agent_config_args = vec!["--reasoning-effort".to_string(), "high".to_string()];

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);
        assert_eq!(args.first().map(String::as_str), Some("agent"));
        let effort = args.iter().position(|arg| arg == "--reasoning-effort").expect("passed");
        assert_eq!(args[effort + 1], "high");
        assert_eq!(args.last().map(String::as_str), Some("stdio"));
    }

    /// SAC-M11's launch-mode rule: `agent-config.max-turns` and
    /// `subagent-delegation = false` reach a headless launch as their native
    /// flags exactly once, and the launcher adds no turn limit of its own
    /// beside the configured one (unset is
    /// `test_grok_prepare_launch_headless`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_headless_turn_limit_and_subagents_follow_agent_config() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();
        let mut config = test_config(home.path(), work.path()).env(GROK_MAX_TURNS_ENV, "12");
        config.agent_config_args = vec![
            "--max-turns".to_string(),
            "5".to_string(),
            "--no-subagents".to_string(),
        ];

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);
        assert_eq!(
            args.iter().filter(|arg| *arg == "--max-turns").count(),
            1,
            "{args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--max-turns", "5"]),
            "{args:?}"
        );
        assert_eq!(
            args.iter().filter(|arg| *arg == "--no-subagents").count(),
            1
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_prepare_launch_headless_uses_proxy_env() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let proxy_url = "http://127.0.0.1:43827/v1";
        let agent = GrokAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.api_server = Some(proxy_url.to_string());
        config.api_key = Some("xai-test-key".to_string());

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);
        let envs = command_envs(&cmd);

        assert!(args.windows(2).any(|w| w == ["-p", "Reply with exactly: adapter-ok"]));
        assert!(
            !args.iter().any(|arg| arg == "--xai-api-base-url"),
            "headless Grok launches route the local proxy through env vars, not ACP-only flags: {args:?}"
        );
        assert_eq!(
            envs.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_API_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("XAI_API_KEY").map(String::as_str),
            Some("xai-test-key")
        );

        let grok_config = home.path().join(".grok/config.toml");
        let config_content = tokio::fs::read_to_string(&grok_config).await.unwrap();
        let parsed: toml::Value = toml::from_str(&config_content).unwrap();
        assert_eq!(
            parsed
                .get("endpoints")
                .and_then(|value| value.get("models_base_url"))
                .and_then(toml::Value::as_str),
            Some(proxy_url)
        );
        assert_eq!(parsed["model"].as_table().unwrap().len(), 1);
        let model_id = DEFAULT_GROK_MODEL_ID;
        let model_config = parsed
            .get("model")
            .and_then(|value| value.get(model_id))
            .unwrap_or_else(|| panic!("missing model config for {model_id}"));
        assert_eq!(
            model_config.get("base_url").and_then(toml::Value::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            model_config.get("api_backend").and_then(toml::Value::as_str),
            Some("responses")
        );
        assert_eq!(
            model_config.get("env_key").and_then(toml::Value::as_str),
            Some("XAI_API_KEY")
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn placeholder_api_key_preserves_operator_key_in_grok_environment() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.api_server = Some("http://127.0.0.1:43827/v1".to_string());
        config.api_key = Some("ah-proxy-managed".to_string());
        config.api_key_is_placeholder = true;
        config.env_vars.push(("XAI_API_KEY".to_string(), "operator-key".to_string()));

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs = command_envs(&cmd);
        assert_eq!(
            envs.get("XAI_API_KEY").map(String::as_str),
            Some("operator-key")
        );
        assert!(envs.values().all(|value| value != "ah-proxy-managed"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_prepare_launch_transparent_capture_api_key_uses_production_proxy_env() {
        use crate::test_support::EnvVarGuard;

        let _capture_guard = EnvVarGuard::set("AH_REQUEST_CAPTURE", "required");
        let _xai_guard = EnvVarGuard::set("XAI_API_KEY", "xai-test-key");
        let _legacy_xai_guard = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");
        let _cli_proxy_guard = EnvVarGuard::remove("GROK_CLI_CHAT_PROXY_BASE_URL");
        let _models_proxy_guard = EnvVarGuard::remove("GROK_MODELS_BASE_URL");
        let _api_proxy_guard = EnvVarGuard::remove("GROK_API_BASE_URL");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();

        let cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        let envs = command_envs(&cmd);

        assert_eq!(
            envs.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(PRODUCTION_CLI_CHAT_PROXY_BASE_URL)
        );
        assert_eq!(
            envs.get("GROK_API_BASE_URL").map(String::as_str),
            Some(PRODUCTION_CLI_CHAT_PROXY_BASE_URL)
        );
        assert_eq!(
            envs.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(PRODUCTION_CLI_CHAT_PROXY_BASE_URL)
        );
        assert_eq!(
            envs.get("XAI_API_KEY").map(String::as_str),
            Some("xai-test-key")
        );

        let grok_config = home.path().join(".grok/config.toml");
        let config_content = tokio::fs::read_to_string(&grok_config).await.unwrap();
        let parsed: toml::Value = toml::from_str(&config_content).unwrap();
        assert_eq!(
            parsed
                .get("endpoints")
                .and_then(|value| value.get("models_base_url"))
                .and_then(toml::Value::as_str),
            Some(PRODUCTION_CLI_CHAT_PROXY_BASE_URL)
        );
        assert_eq!(
            parsed
                .get("model")
                .and_then(|value| value.get(DEFAULT_GROK_MODEL_ID))
                .and_then(|value| value.get("api_backend"))
                .and_then(toml::Value::as_str),
            Some("responses")
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_prepare_launch_transparent_capture_without_api_key_keeps_default_endpoints()
    {
        use crate::test_support::EnvVarGuard;

        let _capture_guard = EnvVarGuard::set("AH_REQUEST_CAPTURE", "required");
        let _xai_guard = EnvVarGuard::remove("XAI_API_KEY");
        let _legacy_xai_guard = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");
        let _cli_proxy_guard = EnvVarGuard::remove("GROK_CLI_CHAT_PROXY_BASE_URL");
        let _models_proxy_guard = EnvVarGuard::remove("GROK_MODELS_BASE_URL");
        let _api_proxy_guard = EnvVarGuard::remove("GROK_API_BASE_URL");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();

        let cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        let envs = command_envs(&cmd);

        assert!(
            !envs.contains_key("GROK_CLI_CHAT_PROXY_BASE_URL"),
            "OAuth/session-token transparent capture must not be forced into API-key endpoint mode"
        );
        assert!(!envs.contains_key("GROK_API_BASE_URL"));
        assert!(!envs.contains_key("GROK_MODELS_BASE_URL"));

        let grok_config = home.path().join(".grok/config.toml");
        let config_content = tokio::fs::read_to_string(&grok_config).await.unwrap();
        assert!(
            !config_content.contains("[endpoints]"),
            "default Grok endpoint config should stay untouched without an API key"
        );
    }

    /// The tree under `dir` as sorted `(relative path, content)` pairs.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn tree_snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap().display().to_string();
                if path.is_dir() {
                    out.push((format!("{relative}/"), Vec::new()));
                    walk(root, &path, out);
                } else {
                    out.push((relative, std::fs::read(&path).unwrap_or_default()));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// A host-home launch without an AH-owned `GROK_HOME` runs Grok in the
    /// caller's own `~/.grok` and must leave it exactly as it was: the
    /// `--llm-api` endpoint (here the loopback discard port the sandbox-mode
    /// matrix used, which polluted a developer's real `~/.grok/config.toml`)
    /// reaches Grok through its environment only. `_AH_TEST_HOME` stands in
    /// for the passwd home, so the stand-in is the "real home"; `HOME` is
    /// redirected elsewhere, as the matrix test did.
    #[tokio::test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[serial_test::serial(env)]
    async fn host_home_launch_never_writes_the_callers_grok_home() {
        use crate::test_support::EnvVarGuard;

        let user_config = "[models]\ndefault = \"grok-4.7\"\n\n[ui]\nyolo = false\n";
        let proxy_url = "http://127.0.0.1:9/v1";
        for seeded in [true, false] {
            let real_home = TempDir::new().unwrap();
            let redirected_home = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            if seeded {
                std::fs::create_dir_all(real_home.path().join(".grok")).unwrap();
                std::fs::write(real_home.path().join(".grok/config.toml"), user_config).unwrap();
            }
            let _home_guard = EnvVarGuard::set("HOME", redirected_home.path());
            let _test_home_guard = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
            let _grok_home_guard = EnvVarGuard::remove("GROK_HOME");
            let before = tree_snapshot(real_home.path());

            // What `build_agent_config` passes for `--home-isolation host`.
            let launch_home = ah_core::resolve_real_user_home().expect("real home");
            assert_eq!(
                launch_home,
                real_home.path(),
                "the stand-in must be in effect"
            );
            let mut config = test_config(&launch_home, work.path());
            config.api_server = Some(proxy_url.to_string());
            config.api_key = Some("xai-test-key".to_string());
            config.model = Some("grok-composer-2.5-fast".to_string());
            config.copy_credentials = true;
            assert!(!config.uses_isolated_home());

            let cmd = GrokAgent::new().prepare_launch(config).await.unwrap();
            let envs = command_envs(&cmd);

            assert_eq!(
                tree_snapshot(real_home.path()),
                before,
                "a host-home Grok launch wrote into the caller's home (seeded: {seeded})"
            );
            assert!(
                std::fs::read_dir(redirected_home.path()).unwrap().next().is_none(),
                "a host-home Grok launch wrote into the caller's HOME (seeded: {seeded})"
            );
            assert_eq!(
                envs.get("GROK_HOME").map(String::as_str),
                Some(real_home.path().join(".grok").to_str().unwrap())
            );
            for key in [
                "GROK_CLI_CHAT_PROXY_BASE_URL",
                "GROK_API_BASE_URL",
                "GROK_MODELS_BASE_URL",
            ] {
                assert_eq!(envs.get(key).map(String::as_str), Some(proxy_url), "{key}");
            }
            assert!(command_args(&cmd).contains(&"--always-approve".to_string()));
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_prepare_launch_headless_honors_max_turns_env() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();
        let config = test_config(home.path(), work.path()).env(GROK_MAX_TURNS_ENV, "12");

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);

        assert!(args.windows(2).any(|w| w == ["--max-turns", "12"]));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_grok_prepare_launch_headless_honors_max_turns_process_env() {
        use crate::test_support::EnvVarGuard;

        let _max_turns_guard = EnvVarGuard::set(GROK_MAX_TURNS_ENV, "12");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();

        let cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        let args = command_args(&cmd);

        assert!(args.windows(2).any(|w| w == ["--max-turns", "12"]));
    }

    /// Optional live integration: requires `grok` on PATH and seeded auth in the user home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[ignore = "live grok binary integration; run manually when grok is installed"]
    async fn test_grok_prepare_launch_headless_live() {
        if which::which("grok").is_err() {
            return;
        }

        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();

        seed_grok_home(home.path(), true).await.unwrap();
        let auth_path = home.path().join(".grok/auth.json");
        if !auth_path.exists() {
            return;
        }

        let mut child = agent
            .prepare_launch(test_config(home.path(), work.path()))
            .await
            .unwrap()
            .spawn()
            .expect("spawn grok");

        let status = tokio::time::timeout(Duration::from_secs(120), child.wait())
            .await
            .expect("grok should finish within 120s")
            .expect("wait for grok");
        assert!(
            status.success(),
            "grok headless launch should exit 0 with pre-seeded auth; status={status:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_prepare_launch_acp_stdio() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let proxy_url = "http://127.0.0.1:43827/v1";
        let agent = GrokAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.prompt = None;
        config.api_server = Some(proxy_url.to_string());
        config.api_key = Some("xai-test-key".to_string());
        config.acp_stdio_command = Some(ah_domain_types::AcpLaunchCommand {
            binary: PathBuf::from("grok"),
            args: vec!["stdio".to_string()],
        });

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args = command_args(&cmd);
        let envs = command_envs(&cmd);

        assert_eq!(args.first().map(String::as_str), Some("agent"));
        assert!(args.contains(&"--no-leader".to_string()));
        assert!(args.contains(&"--always-approve".to_string()));
        assert!(
            args.windows(2).any(|w| w == ["--cli-chat-proxy-base-url", proxy_url]),
            "expected Grok ACP CLI-chat proxy flag, got args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--xai-api-base-url", proxy_url]),
            "expected Grok ACP xAI API base URL flag, got args={args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some("stdio"));
        assert_eq!(
            envs.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_API_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("XAI_API_KEY").map(String::as_str),
            Some("xai-test-key")
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_grok_prepare_launch_rejects_noninteractive_without_prompt() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = GrokAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.prompt = None;

        let err = agent.prepare_launch(config).await.unwrap_err();
        assert!(matches!(err, AgentError::ConfigurationError(_)));
    }

    /// The operator's own Grok settings: a file outside the managed home that
    /// a planted link names (any other file of theirs would do as well).
    #[cfg(unix)]
    const OUTSIDE_CONFIG: &str = "[models]\ndefault = \"grok-4.7\"\n\n[ui]\nyolo = false\n";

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

    /// A Grok launcher with a harmless binary (preparing a launch runs none).
    #[cfg(unix)]
    fn agent() -> GrokAgent {
        GrokAgent {
            binary_path: "true".to_string(),
        }
    }

    /// A link planted in an Agent Harbor-managed home carried the launcher's
    /// writes of `~/.grok/config.toml` — the automation settings
    /// (`permission_mode = "always-approve"`, `yolo = true`) and the proxy's
    /// endpoint — to whatever it names: a link at `~/.grok` to a directory
    /// holding the operator's own `config.toml` (rewritten), or a dangling
    /// link at `~/.grok/config.toml` (created). The managed home is shared by
    /// the agent's sessions and writable by the agent, so an earlier session
    /// can leave such a link; the launcher runs outside the agent's sandbox.
    /// The launch is refused, and the link's target is left byte for byte as
    /// it was (and not created).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn grok_refuses_a_link_planted_in_a_managed_home() {
        for link_at_grok_dir in [true, false] {
            let root = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            let target = outside.join("config.toml");
            std::fs::create_dir_all(&outside).unwrap();
            if link_at_grok_dir {
                std::fs::create_dir_all(&home).unwrap();
                std::fs::write(&target, OUTSIDE_CONFIG).unwrap();
                std::os::unix::fs::symlink(&outside, home.join(".grok")).unwrap();
            } else {
                std::fs::create_dir_all(home.join(".grok")).unwrap();
                std::os::unix::fs::symlink(&target, home.join(".grok/config.toml")).unwrap();
            }

            // With an endpoint, so the launch rewrites an existing
            // `config.toml` as well as creating a missing one.
            let mut config = test_config(&home, work.path());
            config.api_server = Some("http://127.0.0.1:9/v1".to_string());
            config.api_key = Some("xai-test-key".to_string());
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let result = agent().prepare_launch(config).await;

            if link_at_grok_dir {
                assert_eq!(
                    std::fs::read_to_string(&target).unwrap(),
                    OUTSIDE_CONFIG,
                    "the launch rewrote the config.toml behind a link planted at ~/.grok"
                );
                assert_eq!(
                    entries(&outside),
                    ["config.toml"],
                    "the launch created files behind a link planted at ~/.grok"
                );
            } else {
                assert!(
                    !target.exists(),
                    "the launch created the file a dangling ~/.grok/config.toml link names"
                );
            }
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal must name the link: {error}"
            );
        }
    }

    /// Projecting the operator's Grok login into a managed home went through
    /// a link planted at its destination: a dangling `~/.grok/auth.json`
    /// link had the login copied to whatever file it names. It is refused
    /// like the settings writes, and nothing is written behind the link.
    /// `_AH_TEST_HOME` stands in for the operator's home the login is read
    /// from.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn grok_refuses_to_project_credentials_through_a_planted_link() {
        use crate::test_support::EnvVarGuard;

        let root = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let real_home = root.path().join("real-home");
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(real_home.join(".grok")).unwrap();
        std::fs::write(
            real_home.join(".grok/auth.json"),
            r#"{"api_key":"the operator's login"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".grok")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let stolen = outside.join("stolen.json");
        std::os::unix::fs::symlink(&stolen, home.join(".grok/auth.json")).unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", &real_home);
        let _grok_home = EnvVarGuard::remove("GROK_HOME");

        let mut config = test_config(&home, work.path());
        config.copy_credentials = true;
        assert!(config.uses_isolated_home());
        let result = agent().prepare_launch(config).await;

        assert!(
            !stolen.exists(),
            "the operator's Grok login was copied behind a planted link"
        );
        let error = result.expect_err("projecting a login through a planted link must be refused");
        assert!(
            error.to_string().contains("symbolic link"),
            "the refusal must name the link: {error}"
        );
    }

    /// A host-home launch (`--home-isolation host`) of a stored account runs
    /// Grok in the account's Agent Harbor-owned projection home, which
    /// `GROK_HOME` in the launch environment names, and writes the
    /// automation settings and the proxy's endpoint into its `config.toml`.
    /// Grok writes that directory itself, so a link can be planted there, and
    /// the launcher rewrote whatever file it named. The launch is refused,
    /// the file is left byte for byte as it was, and the operator's own home
    /// is not written either.
    ///
    /// `_AH_TEST_HOME` stands in for the passwd home and `HOME` is redirected
    /// elsewhere, as in `host_home_launch_never_writes_the_callers_grok_home`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn grok_refuses_a_link_planted_in_the_launch_grok_home() {
        use crate::test_support::EnvVarGuard;

        let real_home = TempDir::new().unwrap();
        let redirected_home = TempDir::new().unwrap();
        let projection = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let grok_home = projection.path().join(".grok");
        let target = outside.path().join("config.toml");
        std::fs::create_dir_all(&grok_home).unwrap();
        std::fs::write(&target, OUTSIDE_CONFIG).unwrap();
        std::os::unix::fs::symlink(&target, grok_home.join("config.toml")).unwrap();
        let _home_guard = EnvVarGuard::set("HOME", redirected_home.path());
        let _test_home_guard = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
        let launch_home = ah_core::resolve_real_user_home().expect("real home");

        let mut config = test_config(&launch_home, work.path())
            .env("GROK_HOME", grok_home.to_string_lossy().into_owned());
        config.api_server = Some("http://127.0.0.1:9/v1".to_string());
        config.api_key = Some("xai-test-key".to_string());
        assert!(
            !config.uses_isolated_home(),
            "the stand-in must count as the operator's own home"
        );
        let result = agent().prepare_launch(config).await;

        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            OUTSIDE_CONFIG,
            "the launch rewrote the file a link planted in its GROK_HOME names"
        );
        assert_eq!(entries(outside.path()), ["config.toml"]);
        assert!(
            entries(real_home.path()).is_empty(),
            "a host-home Grok launch wrote into the operator's home"
        );
        let error = result.expect_err("a launch through a planted link must be refused");
        assert!(
            error.to_string().contains("symbolic link"),
            "the refusal must name the link: {error}"
        );
    }
}
