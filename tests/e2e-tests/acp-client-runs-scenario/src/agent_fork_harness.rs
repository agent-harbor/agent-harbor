// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Harness for the EP10 fork tests (`tests/agent_fork.rs`): real agent
//! binaries against the scenario LLM mock, with every request the agents send
//! read back from the proxy's request log.
//!
//! Nothing here is mocked. The LLM is the scenario mock
//! (`tests/scenarios/agent-fork/agent_fork.yaml`, served by `llm-api-proxy
//! test-server`); the agents are the real `claude`, `codex`, `goose`,
//! `codex-acp`, `claude-code-acp` and `opencode` binaries from the dev shell. A missing
//! binary is a test-environment error, not a skip (the fail-fast convention of
//! [`crate::prerequisites`]): the fork matrix records which agents were
//! exercised, and a row that silently dropped out would read as coverage.
//!
//! Every run gets its own directory holding the agent's `HOME`, the parent's
//! working directory, the proxy's request log and each agent's stderr. It is
//! deleted when the test passes and kept, with its path in the error, when it
//! fails.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_agents::agent_fork::matrix::{WireFormat, cache_prefix_parts};
use ah_agents::agent_fork::{
    AcpHostConfig, CodexAppServerConfig, ProcessForkKind, ProcessForkSpec,
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use crate::agent_types::AgentType;
use crate::orchestrator::TestOrchestrator;

/// The parent's proxy credential: the `main_agent` role.
pub const PARENT_KEY: &str = "test-key-main_agent";

/// The model every Claude Code launch pins, so a resumed parent, a fork and
/// a reconstruction all ask for the same model (an unpinned resume adopts the
/// mock's reply model, which would change the prefix for a reason that has
/// nothing to do with forking).
pub const CLAUDE_MODEL: &str = "claude-sonnet-4-5";

/// The model Codex launches pin.
pub const CODEX_MODEL: &str = "gpt-5.1-codex";

/// How long one agent turn or fork may take.
pub const TURN_TIMEOUT: Duration = Duration::from_secs(150);

/// Environment variables scrubbed from every agent launch, so the developer's
/// own credentials, endpoints and config directories never reach a test
/// agent (and never route it past the mock).
const SCRUBBED_ENV: &[&str] = &[
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "OPENAI_HOST",
    "CODEX_API_KEY",
    "CODEX_HOME",
    "GOOSE_PROVIDER",
    "GOOSE_MODEL",
    "GOOSE_PATH_ROOT",
    "AH_HOME",
    "AH_SESSION_ID",
];

/// The credential a fork launched as its own process runs under.
pub fn fork_key(role: &str) -> String {
    format!("test-key-{role}")
}

/// The scenario every fork test plays.
pub fn agent_fork_scenario() -> PathBuf {
    crate::workspace_binaries::workspace_root()
        .join("tests")
        .join("scenarios")
        .join("agent-fork")
        .join("agent_fork.yaml")
}

/// Resolve an agent binary from `PATH`, failing (not skipping) when absent.
pub fn require_binary(name: &str) -> Result<PathBuf> {
    which::which(name).with_context(|| {
        format!(
            "`{name}` is not on PATH. The fork tests run real agent binaries and refuse to pass \
             without one; enter the dev shell (`nix develop`), which provides it"
        )
    })
}

/// `<program> --version`, reduced to its first `x.y.z`.
pub async fn agent_version(program: &Path) -> Result<String> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("{} --version", program.display()))?;
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|token| token.split('.').filter(|part| !part.is_empty()).count() == 3)
        .map(str::to_string)
        .with_context(|| format!("no version in {:?}", text.trim()))
}

/// One fork scenario run: a proxy playing the scenario for one agent family,
/// and a directory holding everything the run writes.
pub struct ForkRun {
    dir: tempfile::TempDir,
    orchestrator: TestOrchestrator,
    port: u16,
    request_log: PathBuf,
    /// The agent's `HOME`.
    pub home: PathBuf,
    /// The parent's working directory (canonical, as agents report it).
    pub work: PathBuf,
}

impl ForkRun {
    /// Start a proxy for `agent` playing [`agent_fork_scenario`].
    pub async fn start(label: &str, agent: AgentType) -> Result<Self> {
        Self::start_with(label, agent, agent_fork_scenario()).await
    }

    /// Start a proxy for `agent` playing `scenario`.
    pub async fn start_with(label: &str, agent: AgentType, scenario: PathBuf) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix(&format!("ah-agent-fork-{label}-"))
            .tempdir()
            .context("create run directory")?;
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        for path in [&home, &work] {
            std::fs::create_dir_all(path)?;
        }
        let work = dunce::canonicalize(&work)?;
        let home = dunce::canonicalize(&home)?;
        let request_log = dir.path().join("proxy-requests.json");
        let mut orchestrator = TestOrchestrator::new()
            .with_working_dir(dir.path())
            .with_spawn_timeout(Duration::from_secs(30))
            .with_health_check_timeout(Duration::from_secs(15));
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(scenario, 0, agent, None, Some(&request_log))
            .await
            .context("spawn the LLM API Proxy")?;
        let port = proxy.port();
        Ok(Self {
            dir,
            orchestrator,
            port,
            request_log,
            home,
            work,
        })
    }

    /// The run directory.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// A log file path in the run directory.
    pub fn log(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.log"))
    }

    /// The proxy's base URL.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Every request the proxy served so far, oldest first.
    pub fn captured(&self) -> Result<Vec<Captured>> {
        read_request_log(&self.request_log)
    }

    /// Stop the proxy. On success the run directory is deleted; call
    /// [`Self::keep`] first to keep it.
    pub async fn finish(mut self) -> Result<()> {
        self.orchestrator.cleanup().await
    }

    /// Stop the proxy and keep the run directory, returning its path.
    pub async fn keep(mut self) -> PathBuf {
        let _ = self.orchestrator.cleanup().await;
        self.dir.keep()
    }

    // ---- agent configurations -------------------------------------------

    /// Claude Code's CLI against this run.
    ///
    /// The binary is `$AH_TEST_CLAUDE` when set (a Claude Code version other
    /// than the dev shell's, as `AH_TEST_AGY` names agy), else `claude` on
    /// `PATH`.
    pub fn claude_cli(&self) -> Result<ClaudeCli> {
        let program = match std::env::var_os("AH_TEST_CLAUDE") {
            Some(path) => PathBuf::from(path),
            None => require_binary("claude")?,
        };
        Ok(ClaudeCli {
            program,
            home: self.home.clone(),
            work: self.work.clone(),
            base_url: self.base_url(),
            stderr_log: self.log("claude-stderr"),
        })
    }

    /// Codex's CLI against this run.
    pub fn codex_cli(&self) -> Result<CodexCli> {
        Ok(CodexCli {
            program: require_binary("codex")?,
            home: self.home.clone(),
            work: self.work.clone(),
            base_url: format!("{}/v1", self.base_url()),
            stderr_log: self.log("codex-stderr"),
        })
    }

    /// A Codex app-server against this run, unloading released threads at
    /// once (`thread_unload_delay_secs=0`) so a release can be observed.
    pub fn codex_app_server(&self) -> Result<CodexAppServerConfig> {
        let codex = self.codex_cli()?;
        let mut app_server_args = codex.provider_args();
        app_server_args.extend(["-c".to_string(), "thread_unload_delay_secs=0".to_string()]);
        Ok(CodexAppServerConfig {
            program: codex.program.clone(),
            leading_args: Vec::new(),
            app_server_args,
            env: codex.env(PARENT_KEY),
            env_remove: scrubbed(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("codex-app-server-stderr")),
            request_timeout: TURN_TIMEOUT,
        })
    }

    /// goose over ACP against this run.
    pub fn goose_acp(&self) -> Result<AcpHostConfig> {
        let mut env: Vec<(String, String)> =
            ah_core::agent_paths::goose_isolated_home_env(&self.home)
                .into_iter()
                .map(|(key, value)| (key.to_string(), value.display().to_string()))
                .collect();
        env.extend([
            ("GOOSE_PROVIDER".to_string(), "openai".to_string()),
            ("GOOSE_MODEL".to_string(), "gpt-4o".to_string()),
            ("OPENAI_HOST".to_string(), self.base_url()),
            ("OPENAI_API_KEY".to_string(), PARENT_KEY.to_string()),
        ]);
        Ok(AcpHostConfig {
            program: require_binary("goose")?,
            args: vec!["acp".to_string()],
            env,
            env_remove: scrubbed().into_iter().map(Into::into).collect(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("goose-stderr")),
            request_timeout: TURN_TIMEOUT,
        })
    }

    /// codex-acp (the ACP adapter around Codex) against this run.
    pub fn codex_acp(&self) -> Result<AcpHostConfig> {
        let codex = self.codex_cli()?;
        Ok(AcpHostConfig {
            program: require_binary("codex-acp")?,
            args: codex.provider_args(),
            env: codex.env(PARENT_KEY),
            env_remove: scrubbed().into_iter().map(Into::into).collect(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("codex-acp-stderr")),
            request_timeout: TURN_TIMEOUT,
        })
    }

    /// opencode over ACP (`opencode acp`) against this run.
    ///
    /// The provider configuration is the one every OpenCode ACP test uses
    /// ([`crate::config_gen::generate_opencode_config_with_options`]), with
    /// its API key replaced by the parent's credential so the scenario routes
    /// the parent's requests to `main_agent`. Its config, data and state
    /// directories are the run's `HOME`, so its session database is the
    /// run's own.
    pub fn opencode_acp(&self) -> Result<AcpHostConfig> {
        let options = crate::config_gen::ConfigOptions::new()
            .with_proxy_port(self.port)
            .with_session_id("agent-fork")
            .with_api_style(AgentType::OpenCode.preferred_api_style());
        let config_path =
            crate::config_gen::generate_opencode_config_with_options(self.dir(), &options)?;
        let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path)?)
            .context("read the generated OpenCode config")?;
        let providers = config
            .get_mut("provider")
            .and_then(Value::as_object_mut)
            .context("the OpenCode config declares a provider")?;
        for provider in providers.values_mut() {
            provider["options"]["apiKey"] = Value::String(PARENT_KEY.to_string());
        }
        std::fs::write(&config_path, serde_json::to_vec_pretty(&config)?)?;

        let mut env = vec![
            ("HOME".to_string(), self.home.display().to_string()),
            ("USERPROFILE".to_string(), self.home.display().to_string()),
        ];
        for (key, dir) in [
            ("XDG_CONFIG_HOME", ".config"),
            ("XDG_DATA_HOME", ".local/share"),
            ("XDG_STATE_HOME", ".local/state"),
            ("XDG_CACHE_HOME", ".cache"),
        ] {
            let path = self.home.join(dir);
            std::fs::create_dir_all(&path)?;
            env.push((key.to_string(), path.display().to_string()));
        }
        env.extend(crate::config_gen::opencode_test_env(&config_path));
        Ok(AcpHostConfig {
            program: require_binary("opencode")?,
            args: vec!["acp".to_string()],
            env,
            env_remove: scrubbed().into_iter().map(Into::into).collect(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("opencode-stderr")),
            request_timeout: TURN_TIMEOUT,
        })
    }

    /// `agy acp` (Antigravity's ACP server, 1.5.5 on) against this run.
    ///
    /// - **Binary.** `$AH_TEST_AGY` when set, else `agy` on `PATH`. The dev
    ///   shell pins agy 1.2.3, which has no `acp` subcommand.
    /// - **Endpoint.** Its Cloud Code traffic goes to this run's proxy
    ///   (`--cloud_code_endpoint`), which serves those routes.
    /// - **Credential.** A run-local OAuth file whose access token is the
    ///   parent's proxy credential, so the scenario routes by key.
    /// - **Hermetic.** agy also checks the token against Google's userinfo
    ///   endpoint, and tolerates its failure. Every other host goes to a
    ///   closed local port, so nothing leaves the machine.
    ///
    /// The language server's port is in the `agy-acp.log` the run writes
    /// ([`ah_agents::agent_fork::agy::AgyLanguageServer::from_log`]).
    pub fn agy_acp(&self) -> Result<AcpHostConfig> {
        let program = match std::env::var_os("AH_TEST_AGY") {
            Some(path) => PathBuf::from(path),
            None => require_binary("agy")?,
        };
        let token = self
            .home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        std::fs::create_dir_all(token.parent().context("the token path has a parent")?)?;
        std::fs::write(
            &token,
            serde_json::to_vec_pretty(&serde_json::json!({
                "auth_method": "consumer",
                "token": {
                    "access_token": PARENT_KEY,
                    "token_type": "Bearer",
                    "refresh_token": "agent-harbor-test-refresh-token",
                    "expiry": "2099-01-01T00:00:00Z"
                }
            }))?,
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600))?;
        }
        let mut env = vec![
            ("HOME".to_string(), self.home.display().to_string()),
            ("USERPROFILE".to_string(), self.home.display().to_string()),
            // Port 9 (discard) is closed: any host but the local proxy fails.
            ("HTTPS_PROXY".to_string(), "http://127.0.0.1:9".to_string()),
            ("HTTP_PROXY".to_string(), "http://127.0.0.1:9".to_string()),
            ("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string()),
        ];
        for (key, dir) in [
            ("XDG_CONFIG_HOME", ".config"),
            ("XDG_DATA_HOME", ".local/share"),
            ("XDG_STATE_HOME", ".local/state"),
            ("XDG_CACHE_HOME", ".cache"),
        ] {
            let path = self.home.join(dir);
            std::fs::create_dir_all(&path)?;
            env.push((key.to_string(), path.display().to_string()));
        }
        Ok(AcpHostConfig {
            program,
            args: vec![
                "acp".to_string(),
                "--cloud_code_endpoint".to_string(),
                self.base_url(),
                "--disable-telemetry".to_string(),
                "--dangerously-skip-permissions".to_string(),
                "--log-file".to_string(),
                self.agy_log().display().to_string(),
            ],
            env,
            env_remove: scrubbed().into_iter().map(Into::into).collect(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("agy-acp-stderr")),
            request_timeout: TURN_TIMEOUT,
        })
    }

    /// The log `agy acp` writes, which names its language server's port.
    pub fn agy_log(&self) -> PathBuf {
        self.dir().join("agy-acp.log")
    }

    /// claude-code-acp (the ACP adapter around Claude Code) against this run.
    pub fn claude_code_acp(&self) -> Result<AcpHostConfig> {
        let claude = self.claude_cli()?;
        Ok(AcpHostConfig {
            program: require_binary("claude-code-acp")?,
            args: Vec::new(),
            env: claude.env(PARENT_KEY),
            env_remove: scrubbed().into_iter().map(Into::into).collect(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("claude-code-acp-stderr")),
            request_timeout: TURN_TIMEOUT,
        })
    }
}

fn scrubbed() -> Vec<String> {
    SCRUBBED_ENV.iter().map(|key| key.to_string()).collect()
}

/// Claude Code's CLI, run headless (`-p`) in the parent's directory.
#[derive(Debug, Clone)]
pub struct ClaudeCli {
    /// The `claude` binary.
    pub program: PathBuf,
    /// `HOME`.
    pub home: PathBuf,
    /// The working directory.
    pub work: PathBuf,
    /// The proxy URL.
    pub base_url: String,
    /// Where stderr goes.
    pub stderr_log: PathBuf,
}

impl ClaudeCli {
    /// The environment for a launch under `key`.
    pub fn env(&self, key: &str) -> Vec<(String, String)> {
        vec![
            ("HOME".into(), self.home.display().to_string()),
            ("USERPROFILE".into(), self.home.display().to_string()),
            ("ANTHROPIC_BASE_URL".into(), self.base_url.clone()),
            ("ANTHROPIC_API_KEY".into(), key.into()),
            // Pins the model for launches that take no `--model` (the ACP
            // adapter). Without it a resumed or forked session adopts the
            // model the mock reports in its replies, which is not the one the
            // parent asked for.
            ("ANTHROPIC_MODEL".into(), CLAUDE_MODEL.into()),
            // The telemetry call blocks a headless launch for minutes.
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
                "1".into(),
            ),
            ("DISABLE_AUTOUPDATER".into(), "1".into()),
        ]
    }

    /// The transcript Claude Code keeps for `session_id` in this directory.
    pub fn transcript(&self, session_id: &str) -> PathBuf {
        ah_core::agent_paths::claude_project_session_path(&self.home, &self.work, session_id)
    }

    /// Run one parent turn (`--session-id` for the first, `--resume` after),
    /// returning the answer.
    pub async fn turn(&self, session_id: &str, first: bool, text: &str) -> Result<String> {
        self.print(
            if first { "--session-id" } else { "--resume" },
            session_id,
            PARENT_KEY,
            text,
        )
        .await
    }

    /// Resume `session_id` under `key` for one turn (used to launch a
    /// reconstructed fork, which is resumed by its own ID).
    pub async fn resume_as(&self, session_id: &str, key: &str, text: &str) -> Result<String> {
        self.print("--resume", session_id, key, text).await
    }

    async fn print(
        &self,
        session_flag: &str,
        session_id: &str,
        key: &str,
        text: &str,
    ) -> Result<String> {
        let args = vec![
            "-p".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
            "--model".to_string(),
            CLAUDE_MODEL.to_string(),
            session_flag.to_string(),
            session_id.to_string(),
        ];
        let stdout = run_with_stdin(
            &self.program,
            &args,
            &self.env(key),
            &self.work,
            text,
            &self.stderr_log,
        )
        .await?;
        let value: Value = serde_json::from_str(stdout.trim())
            .with_context(|| format!("claude printed no JSON: {stdout:?}"))?;
        if value.get("is_error").and_then(Value::as_bool) == Some(true) {
            bail!("claude turn failed: {value}");
        }
        value
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_string)
            .with_context(|| format!("claude result has no text: {value}"))
    }

    /// A process fork of `parent` under `key`.
    pub fn fork_spec(
        &self,
        parent: &str,
        key: &str,
        question: &str,
        resume_session_at: Option<String>,
    ) -> ProcessForkSpec {
        ProcessForkSpec {
            kind: ProcessForkKind::ClaudeCode { resume_session_at },
            program: self.program.clone(),
            agent_args: vec!["--model".to_string(), CLAUDE_MODEL.to_string()],
            parent_native_session_id: parent.to_string(),
            working_dir: self.work.clone(),
            env: self.env(key),
            env_remove: scrubbed(),
            question: question.to_string(),
            timeout: TURN_TIMEOUT,
            stderr_log: Some(self.stderr_log.clone()),
        }
    }
}

/// Codex's CLI, run headless (`codex exec`) in the parent's directory.
#[derive(Debug, Clone)]
pub struct CodexCli {
    /// The `codex` binary.
    pub program: PathBuf,
    /// `HOME`; `CODEX_HOME` is `HOME/.codex`.
    pub home: PathBuf,
    /// The working directory.
    pub work: PathBuf,
    /// The proxy's `/v1` URL.
    pub base_url: String,
    /// Where stderr goes.
    pub stderr_log: PathBuf,
}

impl CodexCli {
    /// `-c` overrides routing Codex to the proxy with a pinned model.
    pub fn provider_args(&self) -> Vec<String> {
        vec![
            "-c".to_string(),
            format!(
                "model_providers.ah={{ name = \"ah\", base_url = \"{}\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
                self.base_url
            ),
            "-c".to_string(),
            "model_provider=\"ah\"".to_string(),
            "-c".to_string(),
            format!("model=\"{CODEX_MODEL}\""),
        ]
    }

    /// `provider_args` plus what `codex exec` needs outside a Git repository.
    pub fn exec_args(&self) -> Vec<String> {
        let mut args = self.provider_args();
        args.push("--skip-git-repo-check".to_string());
        args
    }

    /// The environment for a launch under `key`.
    pub fn env(&self, key: &str) -> Vec<(String, String)> {
        let codex_home = self.home.join(".codex");
        // codex-core refuses to start with a CODEX_HOME that does not exist.
        let _ = std::fs::create_dir_all(&codex_home);
        vec![
            ("HOME".into(), self.home.display().to_string()),
            ("USERPROFILE".into(), self.home.display().to_string()),
            ("CODEX_HOME".into(), codex_home.display().to_string()),
            ("OPENAI_API_KEY".into(), key.into()),
        ]
    }

    /// Codex's rollout files (persisted threads) under `CODEX_HOME`.
    pub fn rollout_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        collect_files(&self.home.join(".codex").join("sessions"), &mut out);
        out
    }

    /// Run one parent turn; `thread` resumes it. Returns (thread, answer).
    pub async fn turn(&self, thread: Option<&str>, text: &str) -> Result<(String, String)> {
        let mut args = vec!["exec".to_string()];
        args.extend(self.exec_args());
        args.push("--json".to_string());
        if let Some(thread) = thread {
            args.extend(["resume".to_string(), thread.to_string()]);
        }
        args.push("-".to_string());
        let stdout = run_with_stdin(
            &self.program,
            &args,
            &self.env(PARENT_KEY),
            &self.work,
            text,
            &self.stderr_log,
        )
        .await?;
        let mut thread_id = None;
        let mut answer = None;
        for line in stdout.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            match event.get("type").and_then(Value::as_str) {
                Some("thread.started") => {
                    thread_id = event.get("thread_id").and_then(Value::as_str).map(str::to_string)
                }
                Some("item.completed")
                    if event.pointer("/item/type").and_then(Value::as_str)
                        == Some("agent_message") =>
                {
                    answer = event.pointer("/item/text").and_then(Value::as_str).map(str::to_string)
                }
                _ => {}
            }
        }
        Ok((
            thread_id.context("codex exec printed no thread id")?,
            answer.with_context(|| format!("codex exec printed no answer: {stdout:?}"))?,
        ))
    }

    /// A process fork of `parent` under `key`.
    pub fn fork_spec(
        &self,
        parent: &str,
        ephemeral: bool,
        key: &str,
        question: &str,
    ) -> ProcessForkSpec {
        ProcessForkSpec {
            kind: ProcessForkKind::Codex { ephemeral },
            program: self.program.clone(),
            agent_args: self.exec_args(),
            parent_native_session_id: parent.to_string(),
            working_dir: self.work.clone(),
            env: self.env(key),
            env_remove: scrubbed(),
            question: question.to_string(),
            timeout: TURN_TIMEOUT,
            stderr_log: Some(self.stderr_log.clone()),
        }
    }
}

async fn run_with_stdin(
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    cwd: &Path,
    stdin_text: &str,
    stderr_log: &Path,
) -> Result<String> {
    let stderr = std::fs::OpenOptions::new().create(true).append(true).open(stderr_log)?;
    let mut command = Command::new(program);
    command.args(args);
    for key in SCRUBBED_ENV {
        command.env_remove(key);
    }
    command
        .envs(env.iter().cloned())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .kill_on_drop(true);
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut command, cwd);
    let mut child = command.spawn().with_context(|| format!("spawn {}", program.display()))?;
    let mut stdin = child.stdin.take().context("stdin")?;
    stdin.write_all(stdin_text.as_bytes()).await?;
    stdin.shutdown().await?;
    drop(stdin);
    let output = tokio::time::timeout(TURN_TIMEOUT, child.wait_with_output())
        .await
        .with_context(|| format!("{} timed out", program.display()))??;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() {
        bail!(
            "{} {:?} exited with {}; stdout: {stdout:?}; stderr: {}",
            program.display(),
            args,
            output.status,
            stderr_log.display()
        );
    }
    Ok(stdout)
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// One request the proxy served.
#[derive(Debug, Clone)]
pub struct Captured {
    /// The proxy's request ID.
    pub request_id: String,
    /// The credential the request arrived with.
    pub api_key: Option<String>,
    /// The request path.
    pub path: Option<String>,
    /// The request body.
    pub body: Value,
    /// When the proxy received it.
    pub requested_at: Option<DateTime<Utc>>,
    /// When the proxy answered it.
    pub responded_at: Option<DateTime<Utc>>,
    /// The request headers as the mock logged them (`LLM_API_PROXY_LOG_HEADERS`,
    /// on by default), `Null` when the log holds none.
    pub headers: Value,
}

impl Captured {
    /// The value of header `name` (case-insensitive), when the mock logged it.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.as_object()?.iter().find_map(|(key, value)| {
            key.eq_ignore_ascii_case(name).then(|| value.as_str()).flatten()
        })
    }

    /// The request's wire format.
    pub fn format(&self) -> WireFormat {
        WireFormat::detect(self.path.as_deref(), &self.body)
    }

    /// The canonical text of the request's last conversation item that is
    /// not a `system`-role entry.
    ///
    /// Claude Code (2.1.2xx, by default model) appends a `role: "system"`
    /// entry after the user message it sends, carrying its environment
    /// section; the user's words are in the item before it.
    pub fn last_item(&self) -> String {
        cache_prefix_parts(self.format(), &self.body)
            .iter()
            .rev()
            .find(|part| {
                serde_json::from_str::<Value>(&part.bytes)
                    .ok()
                    .and_then(|item| item.get("role").and_then(Value::as_str).map(str::to_string))
                    .as_deref()
                    != Some("system")
            })
            .map(|part| part.bytes.clone())
            .unwrap_or_default()
    }

    /// The whole body as text.
    pub fn text(&self) -> String {
        self.body.to_string()
    }

    /// Whether the request **asks** `marker`: a text block of its last
    /// non-system item starts with it.
    ///
    /// "Starts with", not "contains": agents send side requests that quote the
    /// conversation (goose titles a session with a request whose single user
    /// message lists every prompt so far), and those must not be mistaken for
    /// the turn that asked.
    pub fn asks(&self, marker: &str) -> bool {
        let Ok(item) = serde_json::from_str::<Value>(&self.last_item()) else {
            return false;
        };
        let mut texts = Vec::new();
        // Anthropic and OpenAI items carry `content`; Gemini items, `parts`.
        match item.get("content").or_else(|| item.get("parts")) {
            Some(Value::String(text)) => texts.push(text.clone()),
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        texts.push(text.to_string());
                    }
                }
            }
            _ => {}
        }
        texts.iter().any(|text| {
            let text = text.trim_start();
            // Antigravity wraps the user's words in `<USER_REQUEST>`.
            let text = text.strip_prefix("<USER_REQUEST>").map(str::trim_start).unwrap_or(text);
            text.starts_with(marker)
        })
    }

    /// Whether the request arrived under `key`.
    pub fn under(&self, key: &str) -> bool {
        self.api_key.as_deref() == Some(key)
    }
}

/// The last request whose last item carries `marker`.
pub fn last_asking<'a>(captured: &'a [Captured], marker: &str) -> Result<&'a Captured> {
    captured.iter().rev().find(|request| request.asks(marker)).with_context(|| {
        format!(
            "no captured request asks {marker:?} ({} captured)",
            captured.len()
        )
    })
}

/// The first request whose last item carries `marker`.
pub fn first_asking<'a>(captured: &'a [Captured], marker: &str) -> Result<&'a Captured> {
    captured.iter().find(|request| request.asks(marker)).with_context(|| {
        format!(
            "no captured request asks {marker:?} ({} captured)",
            captured.len()
        )
    })
}

/// Read the proxy's `--request-log`: a stream of pretty-printed JSON objects,
/// each request logged (twice, by the transport and by playback) and each
/// response logged once, all keyed by `request_id`.
pub fn read_request_log(path: &Path) -> Result<Vec<Captured>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("read the proxy request log"),
    };
    let mut out: Vec<Captured> = Vec::new();
    for entry in serde_json::Deserializer::from_str(&text).into_iter::<Value>() {
        let entry = entry.context("parse the proxy request log")?;
        let Some(request_id) = entry.get("request_id").and_then(Value::as_str) else {
            continue;
        };
        let timestamp = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
            .map(|ts| ts.with_timezone(&Utc));
        match entry.get("type").and_then(Value::as_str) {
            Some("request") => {
                if out.iter().any(|seen| seen.request_id == request_id) {
                    continue;
                }
                out.push(Captured {
                    request_id: request_id.to_string(),
                    api_key: entry.get("api_key").and_then(Value::as_str).map(str::to_string),
                    path: entry.get("path").and_then(Value::as_str).map(str::to_string),
                    body: entry.get("body").cloned().unwrap_or(Value::Null),
                    headers: entry.get("headers").cloned().unwrap_or(Value::Null),
                    requested_at: timestamp,
                    responded_at: None,
                });
            }
            Some("response") => {
                if let Some(request) = out.iter_mut().find(|seen| seen.request_id == request_id) {
                    request.responded_at = timestamp;
                }
            }
            _ => {}
        }
    }
    Ok(out)
}
