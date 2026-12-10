// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Qwen Code agent implementation.
//!
//! Qwen Code supports non-interactive execution with `-p/--prompt` and an
//! OpenAI-compatible backend via `--auth-type openai`, `--openai-base-url`,
//! and `--openai-api-key`.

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
use tokio::process::Child;
use tracing::{debug, info, warn};

/// Qwen Code's user configuration directory, relative to its home.
const QWEN_DIR: &str = ".qwen";
/// Qwen Code's user settings file, relative to its home.
const QWEN_SETTINGS: &str = ".qwen/settings.json";

pub struct QwenAgent {
    binary_path: String,
}

impl QwenAgent {
    pub fn new() -> Self {
        // Honor the AH_QWEN_BINARY override first (the multi-version test matrix
        // pins a specific installed build this way, exactly like
        // claude/codex/opencode/goose/grok/gemini). Only when nothing is resolved
        // do we fall back to a plain `qwen` PATH lookup.
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Qwen);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("qwen")
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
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

    /// Seed the launch home for Qwen Code: the operator's login and settings
    /// (with `copy_credentials`), then the automation keys and Shared Agent
    /// Configuration's session settings in `~/.qwen/settings.json`.
    ///
    /// Only an Agent Harbor-managed home is written. A host-home launch
    /// (`--home-isolation host`) runs in the operator's own home, whose
    /// `~/.qwen` is theirs: the keys this writes — `tools.approvalMode:
    /// "yolo"` above all — used to outlive the session there and govern every
    /// later Qwen Code session on the host. Such a launch writes nothing; the
    /// approval mode reaches the agent as `--approval-mode` only
    /// (`prepare_launch`), and Shared Agent Configuration delivers no session
    /// settings to a host home either.
    ///
    /// A managed home is shared by the agent's sessions and writable by the
    /// agent, so every write refuses a symbolic link on the way or at the file
    /// (`crate::managed_home_files`): a link an earlier session left at
    /// `~/.qwen` or at a file in it would otherwise carry this unsandboxed
    /// write — or the operator's login — wherever it points.
    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        if !config.uses_isolated_home() {
            debug!(
                home = %config.home_dir.display(),
                "Host-home Qwen launch: leaving the operator's ~/.qwen as it is"
            );
            return Ok(());
        }
        let home = config.home_dir.as_path();
        crate::managed_home_files::create_dir(home, Path::new(QWEN_DIR))?;

        if config.copy_credentials {
            if let Some(system_home) = ah_core::resolve_real_user_home() {
                self.project_credentials(&system_home, home)?;
            }
        }

        // Shared Agent Configuration's values for `settings.json`, merged over
        // this rewrite's automation keys (`crate::agent_config::keyed_files`).
        let (session_settings, _) =
            crate::agent_config::keyed_files::split_launcher_settings(&config.agent_config_args);
        self.write_automation_settings(home, session_settings)
    }

    /// Copy the operator's Qwen login and settings ([`AgentExecutor::credential_paths`])
    /// from `system_home` into the managed `home`. A file that is absent or
    /// cannot be read or written is skipped (and logged), as before; a
    /// destination that is — or lies behind — a symbolic link refuses the
    /// launch, and nothing is written there.
    fn project_credentials(&self, system_home: &Path, home: &Path) -> AgentResult<()> {
        for relative in self.credential_paths() {
            let source = system_home.join(&relative);
            let bytes = match std::fs::read(&source) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    debug!(
                        "Failed to read Qwen credentials/config {:?}: {error}",
                        source
                    );
                    continue;
                }
            };
            match crate::managed_home_files::write(home, &relative, &bytes) {
                Ok(()) => {}
                Err(error @ crate::managed_home_files::HomeFileError::Refused { .. }) => {
                    return Err(error.into());
                }
                Err(error) => debug!("Failed to copy Qwen credentials/config: {error}"),
            }
        }
        Ok(())
    }

    /// Merge the automation keys, then `session_settings`, into the managed
    /// home's `~/.qwen/settings.json`, keeping every other key.
    fn write_automation_settings(
        &self,
        home: &Path,
        session_settings: Option<serde_json::Value>,
    ) -> AgentResult<()> {
        let automation = serde_json::json!({
            "privacy": {
                "usageStatisticsEnabled": false
            },
            "telemetry": {
                "enabled": false
            },
            "ui": {
                "hideTips": true
            },
            "ide": {
                "enabled": false,
                "hasSeenNudge": true
            },
            "tools": {
                "approvalMode": "yolo"
            }
        });

        crate::managed_home_files::update(home, Path::new(QWEN_SETTINGS), |current| {
            let mut settings = match current {
                Some(content) => serde_json::from_slice::<serde_json::Value>(content)
                    .unwrap_or_else(|e| {
                        warn!(
                            "Failed to parse existing Qwen settings, replacing automation keys: {e}"
                        );
                        serde_json::json!({})
                    }),
                None => serde_json::json!({}),
            };
            merge_json_objects(&mut settings, automation);
            if let Some(session_settings) = session_settings {
                crate::agent_config::keyed_files::merge_over(&mut settings, session_settings);
            }
            serde_json::to_vec_pretty(&settings)
                .map_err(|e| format!("Failed to serialize Qwen settings: {e}"))
        })?;
        Ok(())
    }

    fn env_or_config(config_value: &Option<String>, env_key: &str) -> Option<String> {
        config_value
            .clone()
            .or_else(|| std::env::var(env_key).ok())
            .filter(|v| !v.trim().is_empty())
    }
}

impl Default for QwenAgent {
    fn default() -> Self {
        Self::new()
    }
}

fn merge_json_objects(target: &mut serde_json::Value, source: serde_json::Value) {
    let (serde_json::Value::Object(target), serde_json::Value::Object(source)) = (target, source)
    else {
        return;
    };

    for (key, value) in source {
        match (target.get_mut(&key), value) {
            (
                Some(existing @ serde_json::Value::Object(_)),
                value @ serde_json::Value::Object(_),
            ) => {
                merge_json_objects(existing, value);
            }
            (_, value) => {
                target.insert(key, value);
            }
        }
    }
}

#[async_trait]
impl AgentExecutor for QwenAgent {
    fn name(&self) -> &'static str {
        "qwen"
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

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command> {
        info!(
            "Preparing Qwen launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        self.prepare_session_home(&config).await?;

        // A resumed launch continues the session its fork seeded: carry it to
        // the project chats `qwen -r <id>` scans in the Qwen home and working
        // directory of this launch (`crate::resumed_session`).
        if let Some(source) = crate::resumed_session::seeded_session_file(&config)? {
            let source = source.as_path();
            let home = crate::resumed_session::child_home(&config, true);
            let carried =
                crate::resumed_session::carry_qwen_session(source, &home, &config.working_dir)?;
            info!(
                session = %carried.display(),
                "Carried the resumed Qwen Code session into its home"
            );
        }

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);

        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        cmd.env("QWEN_CODE_NO_RELAUNCH", "true");
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        // The OS cwd AND `$PWD`: qwen-code is a Node CLI (a gemini-cli fork), so
        // it can resolve its project root from `$PWD`. `AH_AGENT_WORKING_DIR`
        // above is an Agent-Harbor-only hint that the agent itself never reads.
        // See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        let api_server = Self::env_or_config(&config.api_server, "OPENAI_BASE_URL")
            .or_else(|| std::env::var("OPENAI_API_BASE").ok());
        let api_key = config
            .credential_for_var_in_roles(
                &[crate::llm_credentials::OPENAI_API_KEY_ROLE],
                "OPENAI_API_KEY",
            )
            // An unproxied launch keeps Qwen's historical ambient-key behavior.
            // `Inherit` deliberately returns no explicit value from the shared
            // precedence helper, but Qwen also uses this value for its CLI flag.
            .or_else(|| {
                config
                    .api_key
                    .is_none()
                    .then(|| std::env::var("OPENAI_API_KEY").ok())
                    .flatten()
                    .filter(|value| !value.trim().is_empty())
            });
        let use_openai = api_server.is_some() || api_key.is_some();

        if use_openai {
            cmd.arg("--auth-type").arg("openai");
            cmd.env("QWEN_DEFAULT_AUTH_TYPE", "openai");
        }

        if let Some(api_server) = &api_server {
            cmd.arg("--openai-base-url").arg(api_server);
            cmd.env("OPENAI_BASE_URL", api_server);
            cmd.env("OPENAI_API_BASE", api_server);
        }

        if let Some(api_key) = &api_key {
            // Qwen 0.10.5 accepts --openai-api-key in --help but still requires
            // OPENAI_API_KEY in practice, so set both.
            cmd.arg("--openai-api-key").arg(api_key);
            cmd.env("OPENAI_API_KEY", api_key);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // On a host-home launch this flag is the only carrier of the approval
        // mode: the operator's own `~/.qwen/settings.json` is never rewritten
        // (`prepare_session_home`).
        if config.unrestricted {
            cmd.arg("--approval-mode").arg("yolo");
            cmd.arg("--allowed-tools").arg("*");
        }

        if let Some(model) = &config.model {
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

        let non_interactive = config.output_config.non_interactive || !config.interactive;
        if non_interactive {
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
            cmd.arg("--input-format").arg("text");
            if let Some(prompt) = &config.prompt {
                if !prompt.is_empty() {
                    cmd.arg("--prompt").arg(prompt);
                }
            }
        } else {
            // Qwen Code 0.10.5 currently crashes in its Ink banner renderer when
            // NO_COLOR selects the built-in no-color theme: the theme exposes an
            // empty gradient list, while the banner passes it to ink-gradient.
            // Interactive sessions need to reach the TUI; headless output can
            // continue to inherit the user's color preferences.
            cmd.env_remove("NO_COLOR");
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
            if let Some(prompt) = &config.prompt {
                if !prompt.is_empty() {
                    cmd.arg("--prompt-interactive").arg(prompt);
                }
            }
        }

        // The operator's arguments after `--`, verbatim. The prompt travels as
        // an option value, so their relative order is immaterial.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        debug!("Qwen command prepared successfully");
        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::Qwen,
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
        vec![
            PathBuf::from(".qwen/settings.json"),
            PathBuf::from(".qwen/oauth_creds.json"),
            PathBuf::from(".qwen/trustedFolders.json"),
        ]
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        for key in ["OPENAI_API_KEY", "QWEN_API_KEY"] {
            if let Ok(value) = std::env::var(key) {
                if !value.trim().is_empty() {
                    return Ok(Some(value));
                }
            }
        }

        if let Some(home) = ah_core::resolve_real_user_home() {
            let settings_path = home.join(".qwen/settings.json");
            if let Ok(content) = std::fs::read_to_string(settings_path) {
                if let Ok(settings) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(api_key) = settings
                        .pointer("/security/auth/apiKey")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                    {
                        return Ok(Some(api_key.to_string()));
                    }
                }
            }
        }

        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("qwen-session.tar.gz");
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
            if trimmed.contains("tool_call") || trimmed.contains("run_shell_command") {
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
        home.join(".qwen")
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(".qwen")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle};
    use tempfile::TempDir;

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

    #[test]
    #[serial_test::parallel(env)]
    fn test_qwen_parse_version() {
        let version = QwenAgent::parse_version("0.10.5").unwrap();
        assert_eq!(version.version, "0.10.5");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_qwen_prepare_launch_openai_noninteractive_flags() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = QwenAgent::new();

        let cmd = agent.prepare_launch(test_config(home.path(), work.path())).await.unwrap();
        let std_cmd = cmd.as_std();
        let args: Vec<String> =
            std_cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let envs: std::collections::HashMap<String, String> = std_cmd
            .get_envs()
            .filter_map(|(key, value)| {
                Some((
                    key.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect();

        assert!(args.windows(2).any(|w| w == ["--auth-type", "openai"]));
        assert!(args.windows(2).any(|w| w == ["--openai-base-url", "http://127.0.0.1:12345/v1"]));
        assert!(args.windows(2).any(|w| w == ["--openai-api-key", "test-key"]));
        assert!(args.windows(2).any(|w| w == ["--model", "gpt-4o"]));
        assert!(args.windows(2).any(|w| w == ["--prompt", "write a file"]));
        assert!(args.windows(2).any(|w| w == ["--output-format", "text"]));
        assert_eq!(
            envs.get("OPENAI_API_KEY").map(String::as_str),
            Some("test-key")
        );
        assert_eq!(
            envs.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:12345/v1")
        );
        assert_eq!(
            envs.get("QWEN_DEFAULT_AUTH_TYPE").map(String::as_str),
            Some("openai")
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn placeholder_api_key_preserves_operator_key_on_qwen_argv_and_env() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = QwenAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.api_key = Some("ah-proxy-managed".to_string());
        config.api_key_is_placeholder = true;
        config.env_vars.push(("OPENAI_API_KEY".to_string(), "operator-key".to_string()));

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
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

        assert!(args.windows(2).any(|pair| pair == ["--openai-api-key", "operator-key"]));
        assert!(!args.iter().any(|arg| arg == "ah-proxy-managed"));
        assert_eq!(
            envs.get("OPENAI_API_KEY").map(String::as_str),
            Some("operator-key")
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_qwen_prepare_launch_openai_interactive_prompt_flags() {
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = QwenAgent::new();
        let mut config = test_config(home.path(), work.path());
        config.interactive = true;
        config.output_config.non_interactive = false;

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();

        assert!(args.windows(2).any(|w| w == ["--auth-type", "openai"]));
        assert!(args.windows(2).any(|w| w == ["--openai-base-url", "http://127.0.0.1:12345/v1"]));
        assert!(args.windows(2).any(|w| w == ["--openai-api-key", "test-key"]));
        assert!(args.windows(2).any(|w| w == ["--model", "gpt-4o"]));
        assert!(args.windows(2).any(|w| w == ["--prompt-interactive", "write a file"]));
        assert!(!args.iter().any(|arg| arg == "--prompt"));
        assert!(!args.iter().any(|arg| arg == "--input-format"));
        assert!(
            cmd.as_std()
                .get_envs()
                .any(|(key, value)| { key == "NO_COLOR" && value.is_none() })
        );
    }

    /// A file outside the managed home that a planted link points at: the
    /// operator's own settings (or anything else the link names).
    const OUTSIDE_SETTINGS: &str = "{\n  \"theme\": \"the operator's own\"\n}\n";

    /// The names in `dir`, sorted.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn agent() -> QwenAgent {
        QwenAgent {
            binary_path: "true".to_string(),
        }
    }

    /// A link planted at `~/.qwen` in an Agent Harbor-managed home carried the
    /// launcher's `settings.json` rewrite (`tools.approvalMode: "yolo"`, the
    /// telemetry and IDE keys) to the directory it names. The managed home is
    /// shared by the agent's sessions and writable by the agent, so an
    /// earlier session can leave such a link; the launcher, which runs
    /// outside the agent's sandbox, then wrote wherever it pointed. The launch
    /// is refused, and the link's target is left byte for byte as it was.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn qwen_refuses_a_link_planted_at_the_qwen_dir_of_a_managed_home() {
        let root = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("settings.json"), OUTSIDE_SETTINGS).unwrap();
        std::os::unix::fs::symlink(&outside, home.join(".qwen")).unwrap();

        let config = test_config(&home, work.path());
        assert!(
            config.uses_isolated_home(),
            "the temp home must stand for a managed home"
        );
        let result = agent().prepare_launch(config).await;

        assert_eq!(
            std::fs::read_to_string(outside.join("settings.json")).unwrap(),
            OUTSIDE_SETTINGS,
            "the launch rewrote the file behind the planted ~/.qwen link"
        );
        assert_eq!(
            entries(&outside),
            ["settings.json"],
            "the launch created files behind the planted ~/.qwen link"
        );
        let error = result.expect_err("a launch through a planted ~/.qwen link must be refused");
        assert!(
            error.to_string().contains("symbolic link"),
            "the refusal must name the link: {error}"
        );
    }

    /// The same for a link planted at `~/.qwen/settings.json` itself, to an
    /// existing file and to an absent one (which the rewrite would have
    /// created).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn qwen_refuses_a_link_planted_at_the_settings_file_of_a_managed_home() {
        for target_exists in [true, false] {
            let root = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            std::fs::create_dir_all(home.join(".qwen")).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            let target = outside.join("settings.json");
            if target_exists {
                std::fs::write(&target, OUTSIDE_SETTINGS).unwrap();
            }
            std::os::unix::fs::symlink(&target, home.join(".qwen/settings.json")).unwrap();

            let config = test_config(&home, work.path());
            assert!(config.uses_isolated_home());
            let result = agent().prepare_launch(config).await;

            if target_exists {
                assert_eq!(
                    std::fs::read_to_string(&target).unwrap(),
                    OUTSIDE_SETTINGS,
                    "the launch rewrote the file a planted settings.json link names"
                );
            } else {
                assert!(
                    !target.exists(),
                    "the launch created the file a dangling settings.json link names"
                );
            }
            let error = result.expect_err(
                "a launch through a planted ~/.qwen/settings.json link must be refused",
            );
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal must name the link: {error}"
            );
        }
    }

    /// Credential projection into a managed home went through a link planted
    /// at its destination: the operator's Qwen OAuth login was copied to
    /// whatever file the link names. It is refused like the settings
    /// rewrite, and nothing is written behind the link.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn qwen_refuses_to_project_credentials_through_a_planted_link() {
        use crate::test_support::EnvVarGuard;

        let root = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let real_home = root.path().join("real-home");
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(real_home.join(".qwen")).unwrap();
        std::fs::write(
            real_home.join(".qwen/oauth_creds.json"),
            r#"{"access_token":"the operator's login"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".qwen")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let stolen = outside.join("stolen.json");
        std::os::unix::fs::symlink(&stolen, home.join(".qwen/oauth_creds.json")).unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", &real_home);

        let mut config = test_config(&home, work.path());
        config.copy_credentials = true;
        assert!(config.uses_isolated_home());
        let result = agent().prepare_launch(config).await;

        assert!(
            !stolen.exists(),
            "the operator's Qwen login was copied behind a planted link"
        );
        let error = result.expect_err("projecting a login through a planted link must be refused");
        assert!(
            error.to_string().contains("symbolic link"),
            "the refusal must name the link: {error}"
        );
    }

    /// A host-home launch (`--home-isolation host`) runs in the operator's
    /// own home. It used to rewrite their real `~/.qwen/settings.json` with
    /// `tools.approvalMode: "yolo"` and the automation keys, which outlived
    /// the session and applied to every later Qwen Code session on the host.
    /// The file is left byte for byte (and absent when it was absent); the
    /// approval mode travels as `--approval-mode` only.
    ///
    /// `_AH_TEST_HOME` stands in for the passwd home (what
    /// `build_agent_config` passes for `--home-isolation host`), and `HOME` is
    /// redirected elsewhere, as a sandbox wrapper or a test does.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn qwen_host_home_launch_leaves_the_operators_settings_alone() {
        use crate::test_support::EnvVarGuard;

        for existing in [Some(OUTSIDE_SETTINGS), None] {
            let real_home = TempDir::new().unwrap();
            let redirected_home = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let _home_guard = EnvVarGuard::set("HOME", redirected_home.path());
            let _test_home_guard = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
            let launch_home = ah_core::resolve_real_user_home().expect("real home");
            assert_eq!(
                launch_home,
                real_home.path(),
                "the stand-in must be in effect"
            );
            let settings = real_home.path().join(".qwen/settings.json");
            if let Some(text) = existing {
                std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
                std::fs::write(&settings, text).unwrap();
            }

            let config = test_config(&launch_home, work.path());
            assert!(
                !config.uses_isolated_home(),
                "the stand-in must count as the operator's own home"
            );
            let cmd = agent().prepare_launch(config).await.unwrap();

            match existing {
                Some(text) => assert_eq!(
                    std::fs::read(&settings).unwrap(),
                    text.as_bytes(),
                    "a host-home launch rewrote the operator's ~/.qwen/settings.json"
                ),
                None => assert!(
                    !real_home.path().join(".qwen").exists(),
                    "a host-home launch created ~/.qwen in the operator's home"
                ),
            }
            assert!(
                entries(redirected_home.path()).is_empty(),
                "a host-home launch wrote into the caller's HOME"
            );
            let args: Vec<String> =
                cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            assert!(
                args.windows(2).any(|pair| pair == ["--approval-mode", "yolo"]),
                "the approval mode must still reach the agent: {args:?}"
            );
        }
    }
}
