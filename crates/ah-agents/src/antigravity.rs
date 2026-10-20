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

/// Root of everything `agy` persists, relative to a home directory.
///
/// `agy` shares Gemini's home: it stores nothing under `~/.antigravity`
/// (that directory does not exist in any installation). See
/// `docs/research/AntiGravity-Session-File-Format.md`.
pub const AGY_STATE_SUBDIR: &str = ".gemini/antigravity-cli";

/// Credential paths relative to `AgentLaunchConfig::home_dir`.
///
/// `antigravity-oauth-token` is a JSON object of the form
/// `{"auth_method":"consumer","token":{"access_token":"...",...}}` (the
/// other observed method is `gcp`). `config/config.json` carries the user
/// settings that keep a projected home from re-running onboarding.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from(".gemini/antigravity-cli/antigravity-oauth-token"),
        PathBuf::from(".gemini/config/config.json"),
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
        config.home_dir.join(AGY_STATE_SUBDIR)
    }

    fn session_log_file(config: &AgentLaunchConfig) -> PathBuf {
        let session_id = config
            .env_vars
            .iter()
            .rev()
            .find(|(key, _)| key == "AH_SESSION_ID")
            .and_then(|(_, value)| uuid::Uuid::parse_str(value.trim()).ok())
            .filter(|id| id.get_version() == Some(uuid::Version::Random));
        let file_name = session_id
            .map(|id| format!("agy-{id}.log"))
            .unwrap_or_else(|| "agy.log".to_owned());
        Self::antigravity_home(config).join(file_name)
    }

    fn process_env(key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|value| !value.trim().is_empty())
    }

    /// Root of `agy`'s state on the *host*, honouring `GEMINI_DIR`.
    ///
    /// `GEMINI_DIR` is the only override `agy` respects here; there is no
    /// `ANTIGRAVITY_HOME` (a `strings` sweep of the binary finds no such name).
    fn antigravity_auth_home() -> Option<PathBuf> {
        if let Some(gemini_dir) = Self::process_env("GEMINI_DIR") {
            return Some(PathBuf::from(gemini_dir).join("antigravity-cli"));
        }

        ah_core::resolve_real_user_home().map(|home| home.join(AGY_STATE_SUBDIR))
    }

    fn antigravity_auth_path() -> Option<PathBuf> {
        Self::antigravity_auth_home().map(|home| home.join("antigravity-oauth-token"))
    }

    /// Read and validate `antigravity-oauth-token`.
    ///
    /// The file carries a recognized auth method and an OAuth token object. A
    /// file that parses as JSON but does not carry a usable access token is
    /// rejected here rather than being stored as a credential that silently
    /// fails at launch.
    async fn read_oauth_token(auth_path: &Path) -> AgentResult<serde_json::Value> {
        let content = tokio::fs::read_to_string(auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read the AntiGravity OAuth token at {:?}: {e}",
                auth_path
            ))
        })?;

        let value: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to parse the AntiGravity OAuth token at {:?}: {e}",
                auth_path
            ))
        })?;

        if Self::oauth_access_token(&value).is_none() {
            return Err(AgentError::CredentialCopyFailed(format!(
                "AntiGravity OAuth token at {:?} must use auth_method `consumer` or `gcp` \
                 and contain a non-empty `token.access_token`; \
                 run `agy` once and sign in to populate it",
                auth_path
            )));
        }

        Ok(value)
    }

    fn oauth_access_token(value: &serde_json::Value) -> Option<&str> {
        let auth_method = value.get("auth_method")?.as_str()?;
        if !matches!(auth_method, "consumer" | "gcp") {
            return None;
        }

        value
            .get("token")?
            .get("access_token")?
            .as_str()
            .filter(|token| !token.trim().is_empty())
    }

    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        let agy_home = Self::antigravity_home(config);
        tokio::fs::create_dir_all(&agy_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create AntiGravity home {:?}: {e}",
                agy_home
            ))
        })?;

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
            // Persist the non-interactive policy in the task-scoped home so a
            // headless tool call cannot remain waiting for an approval prompt
            // that has no reader. Agent Harbor owns the process sandbox for the
            // complete agent tree, so AntiGravity's additional terminal policy
            // stays disabled rather than creating a second, conflicting policy
            // boundary around commands.
            let settings = serde_json::json!({
                "enableTelemetry": false,
                "enableTerminalSandbox": false,
                "model": config.model.clone().or_else(|| {
                    std::fs::read(gemini_cli_dir.join("settings.json")).ok()
                        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                        .and_then(|settings| settings["model"].as_str().map(str::to_owned))
                }).unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("antigravity")),
                "toolPermission": "always-proceed",
                "trustedWorkspaces": [config.working_dir.to_string_lossy()],
            });
            if let Err(e) = tokio::fs::write(
                gemini_cli_dir.join("settings.json"),
                serde_json::to_vec_pretty(&settings)
                    .expect("serializing a static AntiGravity settings object cannot fail"),
            )
            .await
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
        let output = Command::new(&self.binary_path)
            .arg("--version")
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| {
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

        let non_interactive = config.output_config.non_interactive || !config.interactive;

        // `agy` has no ACP mode. Its subcommand set is
        // {agent, agents, changelog, help, install, models, plugin, plugins,
        // update} — `agy acp` silently falls through to the interactive TUI,
        // which then blocks trying to open a TTY. Refuse explicitly rather than
        // hanging a caller that assumed ACP support.
        if config.acp_stdio_command.is_some() || config.acp_binary.is_some() {
            return Err(AgentError::ConfigurationError(
                "AntiGravity CLI (agy) does not implement ACP; launch it in headless \
                 (--print) or native TUI mode instead"
                    .to_string(),
            ));
        }

        let mut cmd = Command::new(&self.binary_path);
        cmd.arg("--dangerously-skip-permissions");
        // AH already confines this entire process tree according to the selected
        // sandbox profile. Disable AntiGravity's optional terminal containment
        // so there is one policy owner. Its internal command transport may still
        // use an exebox helper even when this vendor policy is disabled.
        cmd.arg("--sandbox=false");

        // The CLI otherwise prints only a generic termination message for
        // bootstrap and tool failures. Keep its detailed native log in the
        // task-scoped managed home so operators can diagnose a failed session
        // without exposing or mutating the user's global AntiGravity state.
        // Recorded launches use a session-specific name, preventing concurrent
        // workspaces in one projected home from interleaving ownership records.
        cmd.arg("--log-file").arg(Self::session_log_file(&config));

        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        // GEMINI_DIR is the real relocation knob; agy reads all of its state
        // (credentials, conversations, transcripts, project registry) beneath
        // it. There is no ANTIGRAVITY_HOME / AGY_* env surface.
        cmd.env("GEMINI_DIR", config.home_dir.join(".gemini"));
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        // The OS cwd AND `$PWD`: `agy` is an Electron/Node application. The
        // `--new-project` binding below is what actually selects the project, so
        // this is defence in depth rather than a live defect — but leaving the
        // two disagreeing is exactly the shape that bit OpenCode. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);
        // `agy` does not infer an active project or workspace from the process
        // cwd. `--new-project` binds this isolated session to a fresh project and
        // `--add-dir` registers its only workspace root. Without both, command
        // tools reject every Cwd and leave headless tool calls waiting forever.
        cmd.arg("--new-project").arg("--add-dir").arg(&config.working_dir);

        // Model selection is a flag, not an env var.
        if let Some(model) = config.model.as_deref().filter(|m| !m.trim().is_empty()) {
            cmd.arg("--model").arg(model);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // The operator's arguments after `--`, verbatim. The prompt below
        // travels as an option value, so their relative order is immaterial.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        if non_interactive {
            let prompt = config.prompt.clone().unwrap_or_default();
            if !prompt.trim().is_empty() {
                cmd.arg("--print").arg(prompt);
            }
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        } else {
            // `--prompt-interactive` seeds the TUI with an opening prompt and
            // then hands the session to the user, which is what a native-TUI
            // launch wants; a bare positional prompt is not accepted.
            if let Some(prompt) = &config.prompt {
                if !prompt.trim().is_empty() {
                    cmd.arg("--prompt-interactive").arg(prompt);
                }
            }
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }

        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::AntiGravity,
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

    /// `agy` authenticates through a stored OAuth token, not an API key.
    ///
    /// The binary exposes no `AGY_API_KEY` (the only `AGY_*` name it contains
    /// is `AGY_BUSINESS_PAYGO_TIER`), so the token file is the single source.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        let Some(auth_path) = Self::antigravity_auth_path() else {
            return Ok(None);
        };
        let Ok(content) = tokio::fs::read_to_string(&auth_path).await else {
            return Ok(None);
        };
        Ok(serde_json::from_str::<serde_json::Value>(&content)
            .ok()
            .and_then(|value| Self::oauth_access_token(&value).map(str::to_string)))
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
        home.join(".gemini").join("config")
    }

    /// Everything `agy` persists lives under `~/.gemini/antigravity-cli`:
    /// the OAuth token, `conversations/*.db`, `brain/<id>/…/transcript.jsonl`,
    /// and `history.jsonl`. Exporting the whole subtree keeps a session
    /// self-contained.
    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(AGY_STATE_SUBDIR)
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
        Self::read_oauth_token(&home_dir.join(AGY_STATE_SUBDIR).join("antigravity-oauth-token"))
            .await
    }

    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        let auth_path = Self::antigravity_auth_path().ok_or_else(|| {
            AgentError::CredentialCopyFailed(
                "Could not resolve the AntiGravity OAuth token path".to_string(),
            )
        })?;
        Self::read_oauth_token(&auth_path).await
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

    /// M5: the executor's identity and its state layout must agree with the
    /// agent registry, or `agent_by_name` resolves an executor that writes
    /// somewhere the watcher never looks.
    #[test]
    fn test_antigravity_executor_name() {
        let agent = AntiGravityAgent::new();
        assert_eq!(agent.name(), "agy");

        let home = PathBuf::from("/tmp/agy-home");
        assert_eq!(
            agent.state_dir(&home),
            home.join(".gemini").join("antigravity-cli"),
            "state must live under agy's real home, not ~/.antigravity"
        );
    }

    /// `agy` shares Gemini's home; it never creates `~/.antigravity`.
    #[test]
    fn test_antigravity_config_dir() {
        let agent = AntiGravityAgent::new();
        let home = PathBuf::from("/tmp/session-home");
        assert_eq!(
            agent.config_dir(&home),
            PathBuf::from("/tmp/session-home/.gemini/config")
        );
        assert_eq!(
            agent.state_dir(&home),
            PathBuf::from("/tmp/session-home/.gemini/antigravity-cli")
        );
    }

    #[test]
    fn test_antigravity_parse_version() {
        let version = AntiGravityAgent::parse_version("agy 1.2.3").unwrap();
        assert_eq!(version.version, "1.2.3");
    }

    /// Verifies credential discovery targets the OAuth token agy actually
    /// writes, not the `auth.json` an earlier revision assumed.
    #[test]
    fn test_agy_credential_paths() {
        let paths = credential_paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(
            paths[0],
            PathBuf::from(".gemini/antigravity-cli/antigravity-oauth-token")
        );
        assert_eq!(paths[1], PathBuf::from(".gemini/config/config.json"));
    }

    /// A token file must match the structured credential schema written by agy;
    /// accepting the older invented string shape would provision a credential
    /// that the real binary rejects at launch time.
    #[tokio::test]
    async fn test_agy_validates_structured_oauth_token() {
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/antigravity");
        std::fs::create_dir_all(&log_dir).unwrap();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let log_path = log_dir.join(format!(
            "oauth-token-validation-{}-{nonce}.log",
            std::process::id()
        ));
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("antigravity-oauth-token");
        let invalid_cases = [
            (
                "missing-auth-method",
                r#"{"token":{"access_token":"token"}}"#,
            ),
            (
                "unknown-auth-method",
                r#"{"auth_method":"oauth","token":{"access_token":"token"}}"#,
            ),
            ("missing-token", r#"{"auth_method":"consumer"}"#),
            (
                "string-token",
                r#"{"auth_method":"consumer","token":"token"}"#,
            ),
            (
                "missing-access-token",
                r#"{"auth_method":"consumer","token":{"refresh_token":"refresh"}}"#,
            ),
            (
                "empty-access-token",
                r#"{"auth_method":"consumer","token":{"access_token":"  \t"}}"#,
            ),
        ];
        let mut diagnostics = String::new();
        let mut outcomes = Vec::new();

        for (name, content) in invalid_cases {
            tokio::fs::write(&path, content).await.unwrap();
            let result = AntiGravityAgent::read_oauth_token(&path).await;
            diagnostics.push_str(&format!("case={name} result={result:?}\n"));
            outcomes.push((name, result));
        }

        tokio::fs::write(
            &path,
            r#"{"auth_method":"consumer","token":{"access_token":" valid-token ","token_type":"Bearer","refresh_token":"refresh","expiry":"2099-01-01T00:00:00Z"}}"#,
        )
        .await
        .unwrap();
        let valid = AntiGravityAgent::read_oauth_token(&path).await;
        diagnostics.push_str(&format!("case=valid result={valid:?}\n"));
        std::fs::write(&log_path, diagnostics).unwrap();

        for (name, outcome) in outcomes {
            let err = outcome.expect_err("invalid token must be rejected");
            assert!(
                err.to_string().contains("non-empty `token.access_token`"),
                "unexpected error for {name}: {err}; log={} size={} bytes",
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
        assert!(
            valid.is_ok(),
            "agy's structured token must be accepted; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            valid.as_ref().ok().and_then(AntiGravityAgent::oauth_access_token),
            Some(" valid-token "),
            "validated credential must expose its OAuth access token"
        );

        let gcp = serde_json::json!({
            "auth_method": "gcp",
            "token": { "access_token": "gcp-token" }
        });
        assert_eq!(
            AntiGravityAgent::oauth_access_token(&gcp),
            Some("gcp-token")
        );
    }

    /// agy has no ACP mode, so an ACP launch must fail fast instead of falling
    /// through to the interactive TUI and blocking on /dev/tty.
    #[tokio::test]
    async fn test_agy_rejects_acp_launch() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .prompt("hello")
            .acp_binary(PathBuf::from("agy"));

        let err = agent.prepare_launch(config).await.unwrap_err();
        assert!(
            err.to_string().contains("does not implement ACP"),
            "unexpected error: {err}"
        );
    }

    /// Headless launches must use agy's real flag (`--print`), register the
    /// session workspace, point GEMINI_DIR at the projected home, and carry no
    /// invented AGY_* environment.
    #[tokio::test]
    async fn test_agy_prepare_launch_noninteractive() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let workspace_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .working_dir(workspace_dir.path())
            .prompt("hello world")
            .model("gemini-3.6-flash-medium".to_string())
            .env("AH_SESSION_ID", "550e8400-e29b-41d4-a716-446655440000");

        let cmd = agent.prepare_launch(config).await.expect("prepare_launch");
        let std_cmd = cmd.as_std();

        let settings_path = temp_dir.path().join(AGY_STATE_SUBDIR).join("settings.json");
        let settings: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&settings_path).expect("read task-scoped AntiGravity settings"),
        )
        .expect("parse task-scoped AntiGravity settings");

        let args: Vec<String> =
            std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let envs: std::collections::HashMap<String, Option<String>> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/antigravity");
        std::fs::create_dir_all(&log_dir).expect("create AntiGravity launch test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "headless-launch-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            format!("args={args:#?}\nenvs={envs:#?}\nsettings={settings:#?}\n"),
        )
        .expect("write AntiGravity launch test log");
        let log_context = format!("log={}", log_path.display());

        assert!(args.contains(&"--print".to_string()), "{log_context}");
        assert!(
            args.contains(&"--sandbox=false".to_string()),
            "AH must remain the sole process-sandbox owner; {log_context}"
        );
        assert!(args.contains(&"hello world".to_string()), "{log_context}");
        assert!(args.contains(&"--model".to_string()), "{log_context}");
        assert!(
            args.contains(&"gemini-3.6-flash-medium".to_string()),
            "{log_context}"
        );
        assert!(
            args.contains(&"--new-project".to_string()),
            "the isolated session must be bound to a project; {log_context}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--add-dir" && Path::new(&pair[1]) == workspace_dir.path()
            }),
            "the session workspace must be registered explicitly; {log_context}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--log-file"
                    && Path::new(&pair[1])
                        == temp_dir
                            .path()
                            .join(AGY_STATE_SUBDIR)
                            .join("agy-550e8400-e29b-41d4-a716-446655440000.log")
            }),
            "native diagnostics must stay in the task-scoped home; {log_context}"
        );
        assert_eq!(
            envs.get("GEMINI_DIR").cloned().flatten(),
            Some(temp_dir.path().join(".gemini").to_string_lossy().into_owned()),
            "{log_context}"
        );
        assert_eq!(
            settings["toolPermission"], "always-proceed",
            "headless agy must not wait for an unreadable approval prompt; {log_context}"
        );
        assert_eq!(
            settings["enableTerminalSandbox"], false,
            "AH must disable AntiGravity's nested terminal sandbox; {log_context}"
        );
        assert_eq!(
            settings["trustedWorkspaces"],
            serde_json::json!([workspace_dir.path().to_string_lossy()]),
            "the trusted workspace must match the task workspace exactly; {log_context}"
        );
        for invented in ["AGY_API_KEY", "AGY_API_BASE_URL", "ANTIGRAVITY_HOME"] {
            assert!(
                !envs.contains_key(invented),
                "{invented} is not part of agy's environment surface; {log_context}"
            );
        }
    }
}
