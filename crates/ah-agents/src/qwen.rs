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

    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        let qwen_dir = config.home_dir.join(".qwen");
        tokio::fs::create_dir_all(&qwen_dir).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create Qwen config directory {:?}: {e}",
                qwen_dir
            ))
        })?;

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
                        debug!("Failed to copy Qwen credentials/config: {e}");
                    }
                }
            }
        }

        // Shared Agent Configuration's values for `settings.json`, merged over
        // this rewrite's automation keys; only a managed home's rewrite takes
        // them (`crate::agent_config::keyed_files`).
        let (session_settings, _) =
            crate::agent_config::keyed_files::split_launcher_settings(&config.agent_config_args);
        let session_settings = session_settings.filter(|_| config.uses_isolated_home());
        self.write_automation_settings(&qwen_dir, session_settings).await
    }

    async fn write_automation_settings(
        &self,
        qwen_dir: &Path,
        session_settings: Option<serde_json::Value>,
    ) -> AgentResult<()> {
        let settings_path = qwen_dir.join("settings.json");
        let mut settings = if settings_path.exists() {
            let content = tokio::fs::read_to_string(&settings_path).await.map_err(|e| {
                AgentError::ConfigurationError(format!(
                    "Failed to read Qwen settings {:?}: {e}",
                    settings_path
                ))
            })?;
            serde_json::from_str::<serde_json::Value>(&content).unwrap_or_else(|e| {
                warn!("Failed to parse existing Qwen settings, replacing automation keys: {e}");
                serde_json::json!({})
            })
        } else {
            serde_json::json!({})
        };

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

        merge_json_objects(&mut settings, automation);
        if let Some(session_settings) = session_settings {
            crate::agent_config::keyed_files::merge_over(&mut settings, session_settings);
        }

        let content = serde_json::to_string_pretty(&settings).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to serialize Qwen settings: {e}"))
        })?;
        tokio::fs::write(&settings_path, content).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write Qwen settings {:?}: {e}",
                settings_path
            ))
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
        // Last: the agent starts from a cleared environment plus the base
        // allowlist and what the launch set above (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, "qwen");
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
}
