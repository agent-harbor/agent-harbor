// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI (agy) agent implementation.

use crate::credential_acquisition::CredentialAcquirer;
use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info};

/// Minimal `config.toml` for AntiGravity launches.
pub const MINIMAL_CONFIG_TOML: &str = r#"[ui]
permission_mode = "always-approve"
"#;

/// Credential paths relative to `AgentLaunchConfig::home_dir`.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from(".antigravity/auth.json"),
        PathBuf::from(".antigravity/config.toml"),
    ]
}

/// Unified executor for AntiGravity CLI (agy).
pub struct AntiGravityAgent {
    binary_path: String,
}

impl AntiGravityAgent {
    pub fn new() -> Self {
        let env_val = std::env::var("AH_ANTIGRAVITY_BINARY").ok();
        let which_val = which::which("agy").ok().and_then(|p| p.to_str().map(ToOwned::to_owned));
        let binary_path = env_val.or(which_val).unwrap_or_else(|| "agy".to_string());
        Self { binary_path }
    }

    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let version_regex = Regex::new(r"(\d+\.\d+\.\d+)").map_err(|e| {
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

    fn antigravity_home(config: &AgentLaunchConfig) -> PathBuf {
        config.home_dir.join(".antigravity")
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

    fn antigravity_auth_home() -> Option<PathBuf> {
        if let Some(agy_home) = Self::process_env("ANTIGRAVITY_HOME") {
            return Some(PathBuf::from(agy_home));
        }

        ah_core::resolve_real_user_home().map(|home| home.join(".antigravity"))
    }

    fn antigravity_auth_path() -> Option<PathBuf> {
        Self::antigravity_auth_home().map(|home| home.join("auth.json"))
    }

    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        let agy_home = Self::antigravity_home(config);
        tokio::fs::create_dir_all(&agy_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create AntiGravity home {:?}: {e}",
                agy_home
            ))
        })?;

        let config_toml_path = agy_home.join("config.toml");
        if !config_toml_path.exists() {
            if let Err(e) = tokio::fs::write(&config_toml_path, MINIMAL_CONFIG_TOML).await {
                debug!("Failed to write minimal config.toml for AntiGravity: {e}");
            }
        }

        let gemini_dir = config.home_dir.join(".gemini");
        let gemini_cache_dir = gemini_dir.join("antigravity-cli/cache");
        if let Err(e) = tokio::fs::create_dir_all(&gemini_cache_dir).await {
            debug!("Failed to create gemini cache dir: {e}");
        } else {
            let onboarding_json = r#"{
  "consumerOnboardingComplete": true,
  "enterpriseOnboardingComplete": false,
  "onboardingComplete": true
}"#;
            if let Err(e) =
                tokio::fs::write(gemini_cache_dir.join("onboarding.json"), onboarding_json).await
            {
                debug!("Failed to write onboarding.json: {e}");
            }
        }

        let gemini_cli_dir = gemini_dir.join("antigravity-cli");
        if let Err(e) = tokio::fs::create_dir_all(&gemini_cli_dir).await {
            debug!("Failed to create gemini cli settings dir: {e}");
        } else {
            let settings_json = format!(
                r#"{{"enableTelemetry":false,"model":"Gemini 3.5 Flash (Medium)","trustedWorkspaces":[{:?}]}}"#,
                config.working_dir.to_string_lossy()
            );
            if let Err(e) =
                tokio::fs::write(gemini_cli_dir.join("settings.json"), settings_json).await
            {
                debug!("Failed to write settings.json: {e}");
            }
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
                        debug!("Failed to copy AntiGravity credentials/config: {e}");
                    }
                }
            }
        }

        Ok(())
    }
}

impl Default for AntiGravityAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for AntiGravityAgent {
    fn name(&self) -> &'static str {
        "agy"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        let output =
            Command::new(&self.binary_path).arg("--version").output().await.map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    AgentError::AgentNotFound(self.binary_path.clone())
                } else {
                    AgentError::VersionDetectionFailed(format!(
                        "Failed to execute version command: {e}"
                    ))
                }
            })?;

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
            "Preparing AntiGravity launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        self.prepare_session_home(&config).await?;

        let agy_home = Self::antigravity_home(&config);
        let non_interactive = config.output_config.non_interactive || !config.interactive;

        let mut cmd = if let Some(acp_cmd) = &config.acp_stdio_command {
            let mut c = Command::new(&acp_cmd.binary);
            let mut has_skip = false;
            for arg in &acp_cmd.args {
                if arg == "--dangerously-skip-permissions" {
                    has_skip = true;
                }
                c.arg(arg);
            }
            if !has_skip && acp_cmd.binary.to_string_lossy().contains("agy") {
                c.arg("--dangerously-skip-permissions");
            }
            c
        } else if let Some(acp_bin) = &config.acp_binary {
            let mut c = Command::new(acp_bin);
            c.arg("--dangerously-skip-permissions");
            c.arg("acp");
            c
        } else {
            let mut c = Command::new(&self.binary_path);
            c.arg("--dangerously-skip-permissions");
            c
        };

        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        cmd.env("ANTIGRAVITY_HOME", &agy_home);
        cmd.env("GEMINI_DIR", config.home_dir.join(".gemini"));
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        cmd.env("AGY_NON_INTERACTIVE", "1");
        cmd.env("AGY_SKIP_ONBOARDING", "1");
        cmd.env("AGY_TELEMETRY_ENABLED", "0");
        cmd.current_dir(&config.working_dir);

        if let Some(api_server) = config
            .api_server
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| Self::config_or_process_env(&config, "AGY_API_BASE_URL"))
        {
            cmd.env("AGY_API_BASE_URL", api_server);
        }

        if let Some(api_key) = config
            .api_key
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| Self::config_or_process_env(&config, "AGY_API_KEY"))
        {
            cmd.env("AGY_API_KEY", api_key);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        if config.acp_stdio_command.is_some() || config.acp_binary.is_some() {
            cmd.stdin(Stdio::piped());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        } else if non_interactive {
            let prompt = config.prompt.clone().unwrap_or_default();
            if !prompt.trim().is_empty() {
                cmd.arg("-p").arg(prompt);
            }
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        } else {
            if let Some(prompt) = &config.prompt {
                if !prompt.trim().is_empty() {
                    cmd.arg(prompt);
                }
            }
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }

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
        if let Some(api_key) = Self::process_env("AGY_API_KEY") {
            return Ok(Some(api_key));
        }
        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("antigravity-session.tar.gz");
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
            if !trimmed.is_empty() {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".antigravity")
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(".antigravity")
    }
}

#[async_trait::async_trait]
impl CredentialAcquirer for AntiGravityAgent {
    fn agent_kind(&self) -> &'static str {
        "agy"
    }

    async fn launch_for_login(&self, _home_dir: &Path) -> AgentResult<Child> {
        Err(AgentError::ConfigurationError(
            "AntiGravity interactive login not supported".to_string(),
        ))
    }

    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        let auth_path = home_dir.join(".antigravity/auth.json");
        let content = tokio::fs::read_to_string(&auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read AntiGravity auth.json at {:?}: {e}",
                auth_path
            ))
        })?;
        serde_json::from_str(&content).map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to parse AntiGravity auth.json: {e}"))
        })
    }

    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        let auth_path = Self::antigravity_auth_path().ok_or_else(|| {
            AgentError::CredentialCopyFailed("Could not resolve AntiGravity auth.json".to_string())
        })?;
        let content = tokio::fs::read_to_string(&auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read AntiGravity auth.json at {:?}: {e}",
                auth_path
            ))
        })?;
        serde_json::from_str(&content).map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to parse AntiGravity auth.json: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_antigravity_agent_name() {
        let agent = AntiGravityAgent::new();
        assert_eq!(agent.name(), "agy");
    }

    #[test]
    fn test_antigravity_config_dir() {
        let agent = AntiGravityAgent::new();
        let home = PathBuf::from("/tmp/session-home");
        assert_eq!(
            agent.config_dir(&home),
            PathBuf::from("/tmp/session-home/.antigravity")
        );
    }

    #[test]
    fn test_antigravity_parse_version() {
        let version = AntiGravityAgent::parse_version("agy 1.2.3").unwrap();
        assert_eq!(version.version, "1.2.3");
    }

    #[test]
    fn test_antigravity_credential_paths() {
        let paths = credential_paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], PathBuf::from(".antigravity/auth.json"));
        assert_eq!(paths[1], PathBuf::from(".antigravity/config.toml"));
    }

    #[tokio::test]
    async fn test_antigravity_prepare_launch_noninteractive() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path()).prompt("hello world");
        let cmd = agent.prepare_launch(config).await;
        assert!(cmd.is_ok());
    }
}
