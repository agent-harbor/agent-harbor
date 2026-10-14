// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Harness for the EP16 compaction tests (`tests/agent_compaction.rs`): real
//! agent binaries against the scenario LLM mock, driven through the same
//! substrate code Agent Harbor uses — a [`PtyRunningAgent`] for the terminal,
//! [`trigger_compaction`] for the trigger, the observer hooks of
//! `ah_agents::agent_compaction::launch` and the
//! [`ScreenSignalScanner`] for observation, and the Codex app-server host.
//!
//! Nothing is mocked but the LLM. The LLM is the scenario mock
//! (`tests/scenarios/agent-compaction/*.yaml`, served by `llm-api-proxy
//! test-server`), whose `compaction: true` roles answer the agents'
//! compactions; the agents are the real `claude`, `codex` and `gemini` from
//! the dev shell. A missing binary is a test-environment error, not a skip
//! ([`require_binary`]).
//!
//! Every run gets its own directory holding the agent's `HOME`, its working
//! directory, the proxy's request log, the observer log the agent's hooks
//! append to, and a transcript of the agent's terminal. It is deleted when the
//! test passes and kept, with its path in the error, when it fails.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_agents::agent_compaction::launch::{
    CompactionLaunch, claude_hook_settings, codex_config_overrides, gemini_hook_settings,
    merge_settings,
};
use ah_agents::agent_compaction::observer::{
    HookLogTailer, ObservedRequest, is_compaction_request,
};
use ah_agents::agent_compaction::{CompactionSignal, ScreenSignalScanner, trigger_compaction};
use ah_agents::agent_fork::{CodexAppServerConfig, CodexAppServerHost};
use ah_agents::pty_running_agent::PtyRunningAgent;
use ah_domain_types::{TokenUsage, TokenUsageSource};
use ah_running_agent::{AgentInput, CommandRedirect, RunningAgent};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::task::JoinHandle;

pub use crate::agent_fork_harness::{agent_version, require_binary};
use crate::agent_types::AgentType;
use crate::orchestrator::TestOrchestrator;

/// The conversation's proxy credential: the `main_agent` role.
pub const MAIN_KEY: &str = "test-key-main_agent";

/// The compaction instructions every test carries. They name what the
/// Coordinator's would: references instead of recollection.
pub const INSTRUCTIONS: &str = "EP16-COMPACT-INSTRUCTIONS: keep issue filenames and commit SHAs \
                                as references, and re-read them on wakeup.";

/// The part of [`INSTRUCTIONS`] a request is searched for.
pub const INSTRUCTIONS_MARKER: &str = "EP16-COMPACT-INSTRUCTIONS";

/// The model Claude Code launches pin.
pub const CLAUDE_MODEL: &str = "claude-sonnet-4-5";
/// The model Codex launches pin.
pub const CODEX_MODEL: &str = "gpt-5.1-codex";
/// The model Gemini CLI launches pin.
pub const GEMINI_MODEL: &str = "gemini-2.5-flash";

/// How long one turn or one compaction may take.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a TUI is given to settle after it rendered a reply, before the
/// next keystroke. The composers re-mount after a turn; typing into one that
/// is still re-mounting loses the keystrokes.
const SETTLE: Duration = Duration::from_millis(1500);

/// Variables that would route an agent past the mock or into the developer's
/// own state; set empty in every launch (a PTY launch inherits this process's
/// environment, and an empty value reads as unset to every agent here).
const SCRUBBED_ENV: &[&str] = &[
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_CHILD_SESSION",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_GENAI_USE_GCA",
    "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "AH_HOME",
    "AH_SESSION_ID",
];

/// A scenario of this suite.
pub fn scenario(name: &str) -> PathBuf {
    crate::workspace_binaries::workspace_root()
        .join("tests")
        .join("scenarios")
        .join("agent-compaction")
        .join(format!("{name}.yaml"))
}

/// One compaction scenario run: a proxy playing a scenario, and a directory
/// holding everything the run writes.
pub struct CompactionRun {
    dir: tempfile::TempDir,
    orchestrator: TestOrchestrator,
    port: u16,
    request_log: PathBuf,
    /// The agent's `HOME`.
    pub home: PathBuf,
    /// The agent's working directory (canonical, as agents report it).
    pub work: PathBuf,
    /// The log the agent's observer hooks append to.
    pub observer_log: PathBuf,
}

impl CompactionRun {
    /// Start a proxy for `agent` playing `scenario`.
    pub async fn start(label: &str, agent: AgentType, scenario: &Path) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix(&format!("ah-compaction-{label}-"))
            .tempdir()
            .context("create run directory")?;
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        for path in [&home, &work] {
            std::fs::create_dir_all(path)?;
        }
        let home = dunce::canonicalize(&home)?;
        let work = dunce::canonicalize(&work)?;
        let request_log = dir.path().join("proxy-requests.json");
        let observer_log = dir.path().join("compaction-hooks.log");
        let mut orchestrator = TestOrchestrator::new()
            .with_working_dir(dir.path())
            .with_spawn_timeout(Duration::from_secs(30))
            .with_health_check_timeout(Duration::from_secs(15));
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(
                scenario.to_path_buf(),
                0,
                agent,
                None,
                Some(&request_log),
            )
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
            observer_log,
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

    /// Every exchange the proxy served so far, in the order requested.
    pub fn exchanges(&self) -> Result<Vec<Exchange>> {
        read_exchanges(&self.request_log)
    }

    /// Every compaction signal the agent's hooks reported so far.
    pub fn hook_signals(&self) -> Result<Vec<CompactionSignal>> {
        Ok(HookLogTailer::new(&self.observer_log).poll()?)
    }

    /// Wait until the hooks reported at least `count` compaction ends.
    pub async fn wait_for_hook_ends(&self, count: usize) -> Result<Vec<CompactionSignal>> {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let signals = self.hook_signals()?;
            let ends =
                signals.iter().filter(|s| matches!(s, CompactionSignal::Ended { .. })).count();
            if ends >= count {
                return Ok(signals);
            }
            if tokio::time::Instant::now() >= deadline {
                bail!(
                    "the hooks reported {ends} compaction ends, expected {count}: {signals:?} \
                     (observer log {})",
                    self.observer_log.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The compaction launch configuration, with `instructions` where the
    /// agent takes them at launch.
    pub fn compaction_launch(&self, instructions: Option<&str>) -> CompactionLaunch {
        let launch = CompactionLaunch::new(&self.observer_log);
        match instructions {
            Some(text) => launch.with_instructions(text),
            None => launch,
        }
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

    // ---- agent launches ------------------------------------------------

    fn scrubbed_env() -> Vec<(String, String)> {
        SCRUBBED_ENV.iter().map(|key| (key.to_string(), String::new())).collect()
    }

    /// Claude Code's TUI, observed by its `PreCompact`/`PostCompact` hooks.
    /// `extra_env` adds to (and overrides) the launch environment.
    pub async fn launch_claude(&self, extra_env: &[(&str, &str)]) -> Result<TuiAgent> {
        let program = require_binary("claude")?;
        let version = agent_version(&program).await?;
        let config_dir = self.home.join(".claude");
        std::fs::create_dir_all(&config_dir)?;
        crate::native_tui_harness::write_claude_onboarding_skip(
            &config_dir,
            &self.work,
            MAIN_KEY,
            &version,
        )
        .context("seed Claude Code's onboarding state")?;
        let mut settings = serde_json::json!({});
        merge_settings(&mut settings, &claude_hook_settings(&self.observer_log));
        std::fs::write(
            config_dir.join("settings.json"),
            serde_json::to_vec_pretty(&settings)?,
        )?;

        let mut env = Self::scrubbed_env();
        env.extend(
            [
                ("HOME", self.home.display().to_string()),
                ("USERPROFILE", self.home.display().to_string()),
                ("CLAUDE_CONFIG_DIR", config_dir.display().to_string()),
                ("ANTHROPIC_BASE_URL", self.base_url()),
                ("ANTHROPIC_API_KEY", MAIN_KEY.to_string()),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
                ("DISABLE_AUTOUPDATER", "1".to_string()),
            ]
            .map(|(k, v)| (k.to_string(), v)),
        );
        env.extend(extra_env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let args = ["--dangerously-skip-permissions", "--model", CLAUDE_MODEL].map(str::to_string);
        TuiAgent::launch(
            ah_core::AgentType::ClaudeCode,
            &program,
            &args,
            &env,
            &self.work,
            &self.log("claude-terminal"),
            "bypass permissions",
        )
        .await
    }

    /// `-c` overrides routing Codex to the proxy through a custom provider,
    /// on which Codex compacts locally.
    pub fn codex_local_provider_args(&self) -> Vec<String> {
        vec![
            "-c".to_string(),
            format!(
                "model_providers.ah={{ name = \"ah\", base_url = \"{}/v1\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
                self.base_url()
            ),
            "-c".to_string(),
            "model_provider=\"ah\"".to_string(),
            "-c".to_string(),
            format!("model=\"{CODEX_MODEL}\""),
        ]
    }

    /// `-c` overrides routing Codex's built-in OpenAI provider to the proxy,
    /// on which Codex compacts remotely. The provider authenticates from
    /// `auth.json` ([`Self::codex_login_with_api_key`]).
    pub fn codex_openai_provider_args(&self) -> Vec<String> {
        vec![
            "-c".to_string(),
            format!("openai_base_url=\"{}/v1\"", self.base_url()),
            "-c".to_string(),
            "model_provider=\"openai\"".to_string(),
            "-c".to_string(),
            format!("model=\"{CODEX_MODEL}\""),
        ]
    }

    /// `CODEX_HOME`, created, with the working directory trusted.
    fn codex_home(&self) -> Result<PathBuf> {
        let codex_home = self.home.join(".codex");
        std::fs::create_dir_all(&codex_home)?;
        let mut trust = toml::map::Map::new();
        trust.insert("trust_level".into(), toml::Value::String("trusted".into()));
        let mut projects = toml::map::Map::new();
        projects.insert(self.work.display().to_string(), toml::Value::Table(trust));
        let mut root = toml::map::Map::new();
        root.insert("projects".into(), toml::Value::Table(projects));
        std::fs::write(
            codex_home.join("config.toml"),
            toml::to_string(&toml::Value::Table(root))?,
        )?;
        Ok(codex_home)
    }

    fn codex_env(&self, codex_home: &Path) -> Vec<(String, String)> {
        let mut env = Self::scrubbed_env();
        env.extend(
            [
                ("HOME", self.home.display().to_string()),
                ("USERPROFILE", self.home.display().to_string()),
                ("CODEX_HOME", codex_home.display().to_string()),
                ("OPENAI_API_KEY", MAIN_KEY.to_string()),
            ]
            .map(|(k, v)| (k.to_string(), v)),
        );
        env
    }

    /// Store [`MAIN_KEY`] as Codex's API-key login (`codex login
    /// --with-api-key`), which the built-in OpenAI provider authenticates
    /// with.
    pub async fn codex_login_with_api_key(&self) -> Result<()> {
        let program = require_binary("codex")?;
        let codex_home = self.codex_home()?;
        let mut command = tokio::process::Command::new(&program);
        command
            .args(["login", "--with-api-key"])
            .envs(self.codex_env(&codex_home))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(self.log("codex-login"))?);
        let mut child = command.spawn().context("spawn codex login")?;
        use tokio::io::AsyncWriteExt as _;
        let mut stdin = child.stdin.take().context("codex login stdin")?;
        stdin.write_all(MAIN_KEY.as_bytes()).await?;
        drop(stdin);
        let status = tokio::time::timeout(Duration::from_secs(60), child.wait()).await??;
        if !status.success() {
            bail!(
                "codex login --with-api-key failed: {status} (see {})",
                self.log("codex-login").display()
            );
        }
        Ok(())
    }

    /// Codex's TUI on `provider_args`, with the compaction overrides of
    /// `launch` and `extra_args`.
    pub async fn launch_codex(
        &self,
        provider_args: Vec<String>,
        launch: &CompactionLaunch,
        extra_args: &[&str],
    ) -> Result<TuiAgent> {
        let program = require_binary("codex")?;
        let codex_home = self.codex_home()?;
        let mut args = provider_args;
        args.extend(codex_config_overrides(launch));
        args.extend(extra_args.iter().map(|arg| arg.to_string()));
        args.extend(
            [
                "--ask-for-approval",
                "never",
                "--sandbox",
                "danger-full-access",
                "--no-alt-screen",
            ]
            .map(str::to_string),
        );
        TuiAgent::launch(
            ah_core::AgentType::Codex,
            &program,
            &args,
            &self.codex_env(&codex_home),
            &self.work,
            &self.log("codex-terminal"),
            "OpenAI Codex",
        )
        .await
    }

    /// A Codex app-server on `provider_args`, with the compaction overrides
    /// of `launch` and `extra_args`. Returns the server and the full argument
    /// list it was started with.
    pub async fn launch_codex_app_server(
        &self,
        provider_args: Vec<String>,
        launch: &CompactionLaunch,
        extra_args: &[&str],
    ) -> Result<(CodexAppServerHost, Vec<String>)> {
        let program = require_binary("codex")?;
        let codex_home = self.codex_home()?;
        let mut args = provider_args;
        args.extend(codex_config_overrides(launch));
        args.extend(extra_args.iter().map(|arg| arg.to_string()));
        let host = CodexAppServerHost::start(CodexAppServerConfig {
            program,
            leading_args: Vec::new(),
            app_server_args: args.clone(),
            env: self.codex_env(&codex_home),
            env_remove: Vec::new(),
            working_dir: self.work.clone(),
            stderr_log: Some(self.log("codex-app-server-stderr")),
            request_timeout: STEP_TIMEOUT,
        })
        .await?;
        Ok((host, args))
    }

    /// Gemini CLI's TUI, observed by its `PreCompress` hook and its
    /// compression notices. `extra_settings` merge into its settings.
    pub async fn launch_gemini(&self, extra_settings: Value) -> Result<TuiAgent> {
        let program = require_binary("gemini")?;
        let gemini_dir = self.home.join(".gemini");
        std::fs::create_dir_all(&gemini_dir)?;
        let mut settings = serde_json::json!({
            "general": {"disableAutoUpdate": true, "disableUpdateNag": true},
            "ide": {"enabled": false, "hasSeenNudge": true},
            "ui": {"hideTips": true},
            "security": {"auth": {"selectedType": "gemini-api-key"}},
        });
        merge_settings(&mut settings, &gemini_hook_settings(&self.observer_log));
        merge_settings(&mut settings, &extra_settings);
        std::fs::write(
            gemini_dir.join("settings.json"),
            serde_json::to_vec_pretty(&settings)?,
        )?;

        let mut env = Self::scrubbed_env();
        env.extend(
            [
                ("HOME", self.home.display().to_string()),
                ("USERPROFILE", self.home.display().to_string()),
                // A home override, to which Gemini CLI appends `.gemini`.
                ("GEMINI_CLI_HOME", self.home.display().to_string()),
                ("GEMINI_API_KEY", MAIN_KEY.to_string()),
                ("GEMINI_DEFAULT_AUTH_TYPE", "gemini-api-key".to_string()),
                ("GOOGLE_GEMINI_BASE_URL", self.base_url()),
                ("GEMINI_CLI_TRUST_WORKSPACE", "true".to_string()),
                ("NO_PROXY", "127.0.0.1,localhost".to_string()),
                ("no_proxy", "127.0.0.1,localhost".to_string()),
            ]
            .map(|(k, v)| (k.to_string(), v)),
        );
        let args = ["--yolo", "--model", GEMINI_MODEL].map(str::to_string);
        TuiAgent::launch(
            ah_core::AgentType::Gemini,
            &program,
            &args,
            &env,
            &self.work,
            &self.log("gemini-terminal"),
            "Type your message",
        )
        .await
    }
}

/// A real agent's TUI in a PTY Agent Harbor owns.
pub struct TuiAgent {
    agent: ah_core::AgentType,
    running: Arc<PtyRunningAgent>,
    transcript: Arc<Mutex<String>>,
    /// The emulated screen as last drawn. Ink TUIs (Claude Code, Gemini CLI)
    /// redraw only the cells that changed, so text that replaces similar text
    /// never appears whole in the byte stream; the screen shows it whole.
    screen: Arc<Mutex<String>>,
    notices: Arc<Mutex<Vec<CompactionSignal>>>,
    pump: JoinHandle<()>,
    transcript_log: PathBuf,
}

/// The PTY geometry `PtyRunningAgent::spawn_in` opens.
const PTY_ROWS: u16 = 24;
const PTY_COLS: u16 = 80;

impl TuiAgent {
    /// Spawn `program` in a PTY in `work`, pump its output into a transcript
    /// (ANSI-stripped, appended to `transcript_log`), answer its
    /// cursor-position queries from a terminal emulator, and wait until
    /// `ready_marker` is on screen.
    pub async fn launch(
        agent: ah_core::AgentType,
        program: &Path,
        args: &[String],
        env: &[(String, String)],
        work: &Path,
        transcript_log: &Path,
        ready_marker: &str,
    ) -> Result<Self> {
        let running = Arc::new(PtyRunningAgent::spawn_in(
            format!("ep16-{}", uuid::Uuid::new_v4().simple()),
            program,
            args,
            env,
            CommandRedirect::Local,
            Some(work),
        )?);
        let mut output = running.subscribe_output();
        let transcript = Arc::new(Mutex::new(String::new()));
        let screen = Arc::new(Mutex::new(String::new()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let pump = {
            let running = Arc::clone(&running);
            let transcript = Arc::clone(&transcript);
            let screen = Arc::clone(&screen);
            let notices = Arc::clone(&notices);
            let log_path = transcript_log.to_path_buf();
            tokio::spawn(async move {
                let mut parser = vt100::Parser::new(PTY_ROWS, PTY_COLS, 0);
                let mut scanner = ScreenSignalScanner::new();
                let mut log = std::fs::File::create(&log_path).ok();
                // The raw bytes too: what the agent drew, escapes and all.
                let mut raw = std::fs::File::create(log_path.with_extension("raw")).ok();
                loop {
                    let chunk = match output.recv().await {
                        Ok(chunk) => chunk,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    parser.process(&chunk);
                    *screen.lock().expect("screen lock") = parser.screen().contents();
                    // crossterm (Codex) asks where the cursor is (DSR 6) and
                    // waits for the answer a terminal would give.
                    if chunk.windows(4).any(|w| w == b"\x1b[6n") {
                        let (row, col) = parser.screen().cursor_position();
                        let reply = format!("\x1b[{};{}R", row + 1, col + 1).into_bytes();
                        let _ = running.send_input(AgentInput::Keystrokes(reply)).await;
                    }
                    if let Some(raw) = raw.as_mut() {
                        use std::io::Write as _;
                        let _ = raw.write_all(&chunk);
                    }
                    let text = strip_terminal(&chunk);
                    if let Some(log) = log.as_mut() {
                        use std::io::Write as _;
                        let _ = log.write_all(text.as_bytes());
                    }
                    transcript.lock().expect("transcript lock").push_str(&text);
                    let found = scanner.feed(&chunk);
                    if !found.is_empty() {
                        notices.lock().expect("notices lock").extend(found);
                    }
                }
            })
        };
        let tui = Self {
            agent,
            running,
            transcript,
            screen,
            notices,
            pump,
            transcript_log: transcript_log.to_path_buf(),
        };
        tui.wait_for_text(ready_marker, Duration::from_secs(60))
            .await
            .context("the agent's TUI did not come up")?;
        tokio::time::sleep(SETTLE).await;
        Ok(tui)
    }

    /// The agent.
    pub fn agent(&self) -> &ah_core::AgentType {
        &self.agent
    }

    /// The running agent, for driving it directly.
    pub fn running(&self) -> &PtyRunningAgent {
        &self.running
    }

    /// Everything the agent printed, escape sequences removed.
    pub fn transcript(&self) -> String {
        self.transcript.lock().expect("transcript lock").clone()
    }

    /// Wait until `text` appears in the transcript after byte `from`, or on
    /// the screen.
    async fn wait_for_text_after(&self, text: &str, from: usize, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            {
                let transcript = self.transcript.lock().expect("transcript lock");
                if transcript.get(from..).is_some_and(|tail| tail.contains(text)) {
                    return Ok(());
                }
            }
            if self.screen.lock().expect("screen lock").contains(text) {
                return Ok(());
            }
            if !self.running.is_running().await {
                bail!(
                    "the agent exited waiting for {text:?} (transcript {})",
                    self.transcript_log.display()
                );
            }
            if tokio::time::Instant::now() >= deadline {
                bail!(
                    "{text:?} did not appear within {timeout:?} (transcript {})",
                    self.transcript_log.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Wait until `text` appears anywhere in the transcript.
    pub async fn wait_for_text(&self, text: &str, timeout: Duration) -> Result<()> {
        self.wait_for_text_after(text, 0, timeout).await
    }

    /// Submit `prompt` and wait for `answer` to be rendered.
    pub async fn turn(&self, prompt: &str, answer: &str) -> Result<()> {
        let from = self.transcript.lock().expect("transcript lock").len();
        tracing::info!(agent = ?self.agent, prompt, "submitting a turn");
        self.submit(prompt).await?;
        self.wait_for_text_after(answer, from, STEP_TIMEOUT)
            .await
            .with_context(|| format!("turn {prompt:?}"))?;
        tracing::info!(agent = ?self.agent, answer, "answer rendered");
        tokio::time::sleep(SETTLE).await;
        Ok(())
    }

    /// Type `text` into the composer and submit it, as the agent's composer
    /// needs ([`ah_agents::agent_compaction::trigger::keystroke_plan`]).
    pub async fn submit(&self, text: &str) -> Result<()> {
        for step in ah_agents::agent_compaction::trigger::keystroke_plan(&self.agent, text) {
            tokio::time::timeout(
                Duration::from_secs(10),
                self.running.send_input(AgentInput::Keystrokes(step.bytes)),
            )
            .await
            .context("the agent's terminal did not accept input within 10s")?
            .context("write to the agent's terminal")?;
            if !step.pause_after.is_zero() {
                tokio::time::sleep(step.pause_after).await;
            }
        }
        Ok(())
    }

    /// The substrate's trigger: type the agent's compaction command, with
    /// `instructions` where it takes them, into the session's terminal.
    pub async fn trigger_compaction(&self, instructions: Option<&str>) -> Result<()> {
        trigger_compaction(self.running.as_ref(), &self.agent, instructions)
            .await
            .context("trigger the compaction")
    }

    /// The compaction ends the agent printed (Gemini CLI's notices).
    pub fn screen_signals(&self) -> Vec<CompactionSignal> {
        self.notices.lock().expect("notices lock").clone()
    }

    /// Wait until the screen shows at least `count` compaction notices.
    pub async fn wait_for_screen_ends(&self, count: usize) -> Result<Vec<CompactionSignal>> {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let signals = self.screen_signals();
            if signals.len() >= count {
                tokio::time::sleep(SETTLE).await;
                return Ok(signals);
            }
            if tokio::time::Instant::now() >= deadline {
                bail!(
                    "the screen showed {} compaction notices, expected {count} (transcript {})",
                    signals.len(),
                    self.transcript_log.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stop the agent.
    pub async fn stop(self) -> Result<()> {
        let result = self.running.stop().await.context("stop the agent");
        self.pump.abort();
        result
    }
}

/// Remove escape sequences and carriage returns from terminal output.
fn strip_terminal(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            out.push(' ');
        } else if c == '\r' {
            continue;
        } else {
            out.push(c);
        }
    }
    out
}

/// One request the proxy served, with its response.
#[derive(Debug, Clone)]
pub struct Exchange {
    /// The proxy's request ID.
    pub request_id: String,
    /// The path the proxy logged.
    pub path: Option<String>,
    /// The credential the request arrived with.
    pub api_key: Option<String>,
    /// The request body.
    pub body: Value,
    /// When the proxy received it.
    pub requested_at: Option<DateTime<Utc>>,
    /// The remote compaction the proxy recorded it as, if any.
    pub remote_compaction: Option<String>,
    /// The assistant text of the response, reassembled from its stream.
    pub response_text: String,
    /// The response's raw body (JSON payload or SSE).
    pub response_raw: String,
}

impl Exchange {
    /// The whole request body as text.
    pub fn request_text(&self) -> String {
        self.body.to_string()
    }

    /// The typed usage the response reported, through EP14's normaliser.
    pub fn usage(&self) -> Option<TokenUsage> {
        let dialect = ah_llm_cost::UsageDialect::from_path(self.path.as_deref().unwrap_or(""));
        ah_llm_cost::response_usage(self.response_raw.as_bytes()).map(|usage| {
            ah_llm_cost::normalize_usage(dialect, &usage, TokenUsageSource::ProxyResponse)
        })
    }
}

/// The session's provider requests with their usage, for
/// [`ah_agents::agent_compaction::observer::attach_context_tokens`], each
/// classified by [`is_compaction_request`] for `agent` launched with
/// `launch_instructions`.
pub fn observed_requests(
    exchanges: &[Exchange],
    agent: &ah_core::AgentType,
    launch_instructions: Option<&str>,
) -> Vec<ObservedRequest> {
    exchanges
        .iter()
        .filter_map(|exchange| {
            Some(ObservedRequest {
                started_at: exchange.requested_at?,
                usage: exchange.usage()?,
                compaction: is_compaction_request(
                    agent,
                    exchange.path.as_deref(),
                    &exchange.body,
                    launch_instructions,
                ),
            })
        })
        .collect()
}

/// The first exchange whose response carries `marker`.
pub fn answered_with<'a>(exchanges: &'a [Exchange], marker: &str) -> Result<&'a Exchange> {
    exchanges
        .iter()
        .find(|exchange| exchange.response_text.contains(marker))
        .with_context(|| {
            format!(
                "no response carried {marker:?} ({} exchanges; responses: {:?})",
                exchanges.len(),
                exchanges.iter().map(|e| e.response_text.clone()).collect::<Vec<_>>()
            )
        })
}

/// The first exchange after `after` (by log order) whose request carries
/// `marker` in a user message.
pub fn next_asking<'a>(
    exchanges: &'a [Exchange],
    after: &Exchange,
    marker: &str,
) -> Result<&'a Exchange> {
    let start = exchanges
        .iter()
        .position(|exchange| exchange.request_id == after.request_id)
        .context("the reference exchange is not in the log")?;
    exchanges[start + 1..]
        .iter()
        .find(|exchange| exchange.request_text().contains(marker))
        .with_context(|| format!("no request after {} asks {marker:?}", after.request_id))
}

/// Read the proxy's request log (requests and their responses).
pub fn read_exchanges(path: &Path) -> Result<Vec<Exchange>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("read the proxy request log"),
    };
    let mut out: Vec<Exchange> = Vec::new();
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
                out.push(Exchange {
                    request_id: request_id.to_string(),
                    path: entry.get("path").and_then(Value::as_str).map(str::to_string),
                    api_key: entry.get("api_key").and_then(Value::as_str).map(str::to_string),
                    body: entry.get("body").cloned().unwrap_or(Value::Null),
                    requested_at: timestamp,
                    remote_compaction: entry
                        .get("remote_compaction")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    response_text: String::new(),
                    response_raw: String::new(),
                });
            }
            Some("response") => {
                if let Some(exchange) = out.iter_mut().find(|seen| seen.request_id == request_id) {
                    let raw = match entry.get("sse_data").and_then(Value::as_str) {
                        Some(sse) => sse.to_string(),
                        None => entry.get("response").map(Value::to_string).unwrap_or_default(),
                    };
                    exchange.response_text = assistant_text(&raw);
                    exchange.response_raw = raw;
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The assistant text of a response, whatever its dialect: the concatenated
/// streamed deltas (Anthropic `text_delta`, Responses `output_text.delta`,
/// Chat `choices[].delta.content`), or a non-streamed body's text, or a
/// compaction item's `encrypted_content`.
fn assistant_text(raw: &str) -> String {
    let mut documents: Vec<Value> = Vec::new();
    if let Ok(document) = serde_json::from_str::<Value>(raw) {
        documents.push(document);
    } else {
        for line in raw.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                if let Ok(document) = serde_json::from_str::<Value>(data.trim()) {
                    documents.push(document);
                }
            }
        }
    }
    let mut text = String::new();
    for document in &documents {
        collect_text(document, &mut text);
    }
    text
}

fn collect_text(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                match (key.as_str(), child) {
                    ("text" | "delta" | "content" | "encrypted_content", Value::String(s)) => {
                        out.push_str(s)
                    }
                    _ => collect_text(child, out),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_text(item, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_text_reassembles_streams() {
        let anthropic = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"SUMM\"}}\n\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ARY-1\"}}\n\n";
        assert!(assistant_text(anthropic).contains("SUMMARY-1"));
        let compaction =
            r#"{"output":[{"type":"compaction","encrypted_content":"REMOTE-SUMMARY"}]}"#;
        assert!(assistant_text(compaction).contains("REMOTE-SUMMARY"));
        assert_eq!(
            strip_terminal(b"\x1b[31mAN\x1b]0;t\x07SWER\r\n"),
            " AN SWER\n"
        );
    }
}
