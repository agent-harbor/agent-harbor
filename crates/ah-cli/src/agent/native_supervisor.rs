// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI supervisor for restart-based credential failover.

use ah_agents::native_failover::{
    CodexRateLimitTelemetry, NativeAgentAttemptResult, NativeAgentLauncher, NativeFailoverAccount,
    NativeFailoverAgent, NativeFailoverEvent, NativeSessionState, ResumeFailoverDecision,
    classify_claude_usage_limit, claude_native_session_state, codex_native_session_state,
    discover_claude_session_by_pid, discover_codex_session_from_open_files,
    infer_native_resume_session_id, latest_codex_rate_limit_telemetry,
};
use ah_agents::terminal_executor::{TerminalCommandExecutor, TerminalExecConfig};
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_domain_types::{AgentSoftware, AgentUiStyle, OutputFormat};
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::show_execution::{PredictionMode, ShowExecArgs};

const CODEX_EXHAUSTION_THRESHOLD_PERCENT: f64 = 100.0;
const NATIVE_NON_INTERACTIVE_RESUME_PROMPT: &str =
    "Continue the previous session from the last state.";
const SESSION_DISCOVERY_ATTEMPTS: usize = 50;
const SESSION_DISCOVERY_INTERVAL: Duration = Duration::from_millis(200);
const TERMINAL_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Convert an AH agent enum into the v1 native-failover family.
pub fn native_failover_agent(agent: AgentSoftware) -> Option<NativeFailoverAgent> {
    match agent {
        AgentSoftware::Claude => Some(NativeFailoverAgent::Claude),
        AgentSoftware::Codex => Some(NativeFailoverAgent::Codex),
        _ => None,
    }
}

/// Native restart failover is intentionally limited to native Claude/Codex
/// sessions backed by a stored account. Other modes keep their existing launch
/// path until their restart semantics are specified.
pub fn supports_native_restart_failover(
    agent: AgentSoftware,
    ui_style: AgentUiStyle,
    output_format: OutputFormat,
    _non_interactive: bool,
    sandbox: bool,
    llm_api_proxy_url: Option<&str>,
) -> bool {
    native_failover_agent(agent).is_some()
        && ui_style == AgentUiStyle::Native
        && output_format == OutputFormat::Text
        && !sandbox
        && llm_api_proxy_url.is_none()
}

/// Build first-party resume arguments for a transplanted native session.
pub fn native_resume_args(
    agent: AgentSoftware,
    session_id: &str,
    prompt: Option<&str>,
) -> Option<Vec<String>> {
    let mut args = match agent {
        AgentSoftware::Claude => vec!["--resume".to_string(), session_id.to_string()],
        AgentSoftware::Codex => vec!["resume".to_string(), session_id.to_string()],
        _ => return None,
    };

    if let Some(prompt) = prompt.filter(|prompt| !prompt.is_empty()) {
        args.push(prompt.to_string());
    }

    Some(args)
}

/// Apply a native resume decision to an already-prepared command argument list.
pub fn apply_resume_args(
    agent: AgentSoftware,
    args: Vec<String>,
    resume: &ResumeFailoverDecision,
    native_resume_prompt: Option<&str>,
) -> Result<Vec<String>> {
    match resume {
        ResumeFailoverDecision::NativeTransplant { copied_paths } => {
            let native_agent = native_failover_agent(agent)
                .ok_or_else(|| anyhow::anyhow!("{} does not support native resume", agent))?;
            let session_id = copied_paths
                .iter()
                .find_map(|path| infer_native_resume_session_id(native_agent, path))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "failed to infer native resume session id for {} from copied paths",
                        agent
                    )
                })?;
            Ok(apply_native_transplant_resume_args(
                agent,
                args,
                &session_id,
                native_resume_prompt,
            ))
        }
        ResumeFailoverDecision::PromptInjection { prompt, .. } => {
            Ok(apply_prompt_injection_resume_args(agent, args, prompt))
        }
    }
}

fn apply_native_transplant_resume_args(
    agent: AgentSoftware,
    mut args: Vec<String>,
    session_id: &str,
    prompt: Option<&str>,
) -> Vec<String> {
    match agent {
        AgentSoftware::Claude => {
            args.extend(native_resume_args(agent, session_id, prompt).unwrap_or_default());
            args
        }
        AgentSoftware::Codex => {
            let mut resume_args = native_resume_args(agent, session_id, prompt).unwrap_or_default();
            resume_args.extend(args);
            resume_args
        }
        _ => args,
    }
}

fn apply_prompt_injection_resume_args(
    agent: AgentSoftware,
    mut args: Vec<String>,
    prompt: &str,
) -> Vec<String> {
    match agent {
        AgentSoftware::Claude | AgentSoftware::Codex => {
            args.push(prompt.to_string());
            args
        }
        _ => args,
    }
}

/// Supervisor that launches native agent CLIs through the PTY recorder and
/// reports usage-limit attempts back to the generic failover loop.
pub struct NativeCliSupervisor {
    agent_software: AgentSoftware,
    native_agent: NativeFailoverAgent,
    executor: Box<dyn AgentExecutor>,
    base_config: AgentLaunchConfig,
    terminal_config: TerminalExecConfig,
    stream_to_terminal: bool,
    codex_rate_limit_telemetry: Vec<(String, CodexRateLimitTelemetry)>,
    ah_session_id: Option<String>,
}

impl NativeCliSupervisor {
    pub fn new(
        agent_software: AgentSoftware,
        executor: Box<dyn AgentExecutor>,
        base_config: AgentLaunchConfig,
        stream_to_terminal: bool,
    ) -> Result<Self> {
        let native_agent = native_failover_agent(agent_software).ok_or_else(|| {
            anyhow::anyhow!("{} does not support native failover", agent_software)
        })?;
        let (pty_cols, pty_rows) = native_terminal_size();
        Ok(Self {
            agent_software,
            native_agent,
            executor,
            terminal_config: TerminalExecConfig {
                session_socket_dir: ah_agents::default_session_socket_dir(),
                sandbox_config: None,
                default_cwd: Some(base_config.working_dir.clone()),
                // Keep enough session backlog for the follower to receive the
                // initial full-screen frame even when the native agent paints it
                // before the follower task has attached. Terminal auto-responses
                // are filtered at the follower boundary, so this can be non-zero
                // without replaying Ghostty/device reports as prompt text.
                output_byte_limit: Some(256 * 1024),
                session_socket_grace_period: Duration::from_secs(5),
                pty_cols,
                pty_rows,
            },
            base_config,
            stream_to_terminal,
            codex_rate_limit_telemetry: Vec::new(),
            ah_session_id: None,
        })
    }

    pub fn set_ah_session_id(&mut self, session_id: Option<String>) {
        self.ah_session_id = session_id;
    }

    pub fn codex_rate_limit_telemetry(&self) -> &[(String, CodexRateLimitTelemetry)] {
        &self.codex_rate_limit_telemetry
    }

    async fn prepare_attempt_command(
        &self,
        account: &NativeFailoverAccount,
        resume: Option<&ResumeFailoverDecision>,
    ) -> Result<PreparedNativeCommand> {
        if let Some(ResumeFailoverDecision::NativeTransplant { copied_paths }) = resume {
            if let Err(error) = crate::agent::resume::record_failover_lineage(
                self.agent_software,
                &account.label,
                &account.home,
                copied_paths,
            )
            .await
            {
                debug!(
                    account = %account.label,
                    error = %error,
                    "failed to update native session lineage before resume"
                );
            }
        }

        let mut config = self.base_config.clone();
        config.home_dir = account.home.clone();
        config.copy_credentials = false;

        if matches!(
            resume,
            Some(ResumeFailoverDecision::NativeTransplant { .. })
        ) {
            config.prompt = None;
        }
        if matches!(resume, Some(ResumeFailoverDecision::PromptInjection { .. })) {
            config.prompt = None;
        }

        let cmd = self.executor.prepare_launch(config).await?;
        let std_cmd = cmd.as_std();
        let program = std_cmd.get_program().to_string_lossy().to_string();
        let mut args: Vec<String> =
            std_cmd.get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        if let Some(resume) = resume {
            let native_resume_prompt =
                if matches!(resume, ResumeFailoverDecision::NativeTransplant { .. }) {
                    Some(NATIVE_NON_INTERACTIVE_RESUME_PROMPT)
                } else {
                    None
                };
            args = apply_resume_args(self.agent_software, args, resume, native_resume_prompt)?;
        }

        let env = std_cmd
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
        let cwd = std_cmd.get_current_dir().map(Path::to_path_buf);

        Ok(PreparedNativeCommand {
            program,
            args,
            env,
            cwd,
        })
    }

    async fn run_prepared_command(
        &mut self,
        account: &NativeFailoverAccount,
        command: PreparedNativeCommand,
    ) -> Result<NativeAgentAttemptResult> {
        let mut terminal_executor = TerminalCommandExecutor::new(self.terminal_config.clone());
        let (execution_id, socket_path) = terminal_executor
            .create_terminal(
                &command.program,
                &command.args,
                command.cwd.as_deref(),
                &command.env,
            )
            .await
            .context("failed to start native agent under PTY supervisor")?;

        let handle = terminal_executor
            .get_terminal(&execution_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("terminal handle disappeared after start"))?;
        let pid = handle
            .process_id
            .ok_or_else(|| anyhow::anyhow!("native PTY supervisor did not expose a process id"))?;

        let follower = if self.stream_to_terminal {
            Some(tokio::spawn(
                ShowExecArgs {
                    command: handle.command.clone(),
                    follow: false,
                    id: Some(execution_id.clone()),
                    session: None,
                    session_socket: Some(socket_path),
                    remote_via_daemon: false,
                    daemon_socket: None,
                    predict: PredictionMode::Auto,
                    predict_threshold_ms: 15,
                }
                .run(),
            ))
        } else {
            None
        };

        let mut discovered_state = self.discover_session_state_while_running(account, pid).await;
        let mut live_usage_limited = false;

        while terminal_executor.is_running(&execution_id).await {
            if discovered_state.is_none() {
                discovered_state = self.discover_session_state(account, pid).await.ok();
            }
            if self.native_agent == NativeFailoverAgent::Claude {
                let output = terminal_executor.get_output(&execution_id).await;
                if classify_claude_usage_limit(&output).is_some() {
                    live_usage_limited = true;
                    terminal_executor
                        .terminate(&execution_id)
                        .await
                        .context("failed to terminate Claude after live usage-limit detection")?;
                    break;
                }
            }
            tokio::time::sleep(TERMINAL_POLL_INTERVAL).await;
        }

        if live_usage_limited {
            wait_for_terminal_exit(&terminal_executor, &execution_id).await;
        }

        if let Some(follower) = follower {
            let _ = tokio::time::timeout(Duration::from_secs(2), follower).await;
        }

        let output = terminal_executor.get_output(&execution_id).await;
        let exit_code = terminal_executor
            .get_exit_status(&execution_id)
            .await
            .and_then(|status| status.code)
            .and_then(|code| i32::try_from(code).ok())
            .unwrap_or(1);
        terminal_executor.release(&execution_id).await;

        let codex_telemetry = if self.native_agent == NativeFailoverAgent::Codex {
            self.latest_codex_telemetry(account, discovered_state.as_ref()).await?
        } else {
            None
        };
        if let Some(telemetry) = codex_telemetry.clone() {
            self.codex_rate_limit_telemetry.push((account.label.clone(), telemetry));
        }

        let usage_limited = match self.native_agent {
            NativeFailoverAgent::Claude => {
                live_usage_limited || classify_claude_usage_limit(&output).is_some()
            }
            NativeFailoverAgent::Codex => codex_telemetry.as_ref().is_some_and(|telemetry| {
                telemetry.is_exhausted(CODEX_EXHAUSTION_THRESHOLD_PERCENT)
            }),
        };

        if usage_limited {
            let session_state = discovered_state.ok_or_else(|| {
                anyhow::anyhow!(
                    "usage limit detected for account '{}' but native session state was not discovered",
                    account.label
                )
            })?;
            Ok(NativeAgentAttemptResult::UsageLimited { session_state })
        } else {
            info!(
                account = %account.label,
                exit_code,
                "native agent attempt completed without failover trigger"
            );
            Ok(NativeAgentAttemptResult::Completed { exit_code })
        }
    }

    async fn discover_session_state_while_running(
        &self,
        account: &NativeFailoverAccount,
        pid: u32,
    ) -> Option<NativeSessionState> {
        for _ in 0..SESSION_DISCOVERY_ATTEMPTS {
            match self.discover_session_state(account, pid).await {
                Ok(state) => return Some(state),
                Err(error) => {
                    debug!(
                        account = %account.label,
                        pid,
                        error = %error,
                        "native session state not available yet"
                    );
                    tokio::time::sleep(SESSION_DISCOVERY_INTERVAL).await;
                }
            }
        }
        None
    }

    async fn discover_session_state(
        &self,
        account: &NativeFailoverAccount,
        pid: u32,
    ) -> Result<NativeSessionState> {
        match self.native_agent {
            NativeFailoverAgent::Claude => {
                let session_ref = discover_claude_session_by_pid(&account.home, pid).await?;
                if let Err(error) = crate::agent::resume::record_initial_lineage(
                    self.agent_software,
                    &account.label,
                    &account.home,
                    &session_ref.session_id,
                    &session_ref.transcript,
                    Some(&session_ref.cwd),
                    self.ah_session_id.as_deref(),
                )
                .await
                {
                    debug!(
                        account = %account.label,
                        session_id = %session_ref.session_id,
                        error = %error,
                        "failed to record Claude native session lineage"
                    );
                }
                Ok(claude_native_session_state(&session_ref))
            }
            NativeFailoverAgent::Codex => {
                let open_files = list_open_files_for_pid(pid).await?;
                let session_ref =
                    discover_codex_session_from_open_files(&account.home, pid, open_files).await?;
                if let Some(session_id) = &session_ref.session_id {
                    if let Err(error) = crate::agent::resume::record_initial_lineage(
                        self.agent_software,
                        &account.label,
                        &account.home,
                        session_id,
                        &session_ref.rollout_path,
                        session_ref.cwd.as_deref(),
                        self.ah_session_id.as_deref(),
                    )
                    .await
                    {
                        debug!(
                            account = %account.label,
                            session_id = %session_id,
                            error = %error,
                            "failed to record Codex native session lineage"
                        );
                    }
                }
                Ok(codex_native_session_state(&session_ref))
            }
        }
    }

    async fn latest_codex_telemetry(
        &self,
        account: &NativeFailoverAccount,
        state: Option<&NativeSessionState>,
    ) -> Result<Option<CodexRateLimitTelemetry>> {
        let Some(state) = state else {
            debug!(
                account = %account.label,
                "Codex session state unavailable; no runtime rate-limit telemetry captured"
            );
            return Ok(None);
        };
        latest_codex_rate_limit_telemetry(&state.transcript)
            .await
            .map_err(anyhow::Error::new)
    }
}

async fn wait_for_terminal_exit(terminal_executor: &TerminalCommandExecutor, execution_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if !terminal_executor.is_running(execution_id).await {
            return;
        }
        tokio::time::sleep(TERMINAL_POLL_INTERVAL).await;
    }
    warn!(
        execution_id = %execution_id,
        "terminal did not exit promptly after usage-limit termination request"
    );
}

fn native_terminal_size() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((120, 40))
}

#[async_trait]
impl NativeAgentLauncher for NativeCliSupervisor {
    async fn run_native_agent(
        &mut self,
        account: &NativeFailoverAccount,
        resume: Option<&ResumeFailoverDecision>,
    ) -> ah_agents::traits::AgentResult<NativeAgentAttemptResult> {
        let command = self
            .prepare_attempt_command(account, resume)
            .await
            .map_err(ah_agents::traits::AgentError::Other)?;
        self.run_prepared_command(account, command)
            .await
            .map_err(ah_agents::traits::AgentError::Other)
    }

    fn on_native_failover_event(&mut self, event: &NativeFailoverEvent) {
        match event {
            NativeFailoverEvent::UsageLimitDetected { account } => {
                write_failover_status(&format!(
                    "{} usage limit hit for {account}; preparing credential failover",
                    self.agent_software.display_name()
                ));
            }
            NativeFailoverEvent::Restarting {
                from_account,
                to_account,
            } => {
                write_failover_status(&format!(
                    "{} limit hit for {from_account}; continuing with {to_account}",
                    self.agent_software.display_name()
                ));
            }
            _ => {}
        }
    }
}

fn write_failover_status(message: &str) {
    use std::io::Write as _;

    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(message.as_bytes());
    let _ = stderr.write_all(b"\n");
    let _ = stderr.flush();
}

struct PreparedNativeCommand {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    cwd: Option<PathBuf>,
}

/// List regular file paths currently open by a process.
///
/// macOS v1 uses `lsof`. Linux has the same fallback and can later switch to
/// `/proc/<pid>/fd` without changing the session-discovery contract.
pub async fn list_open_files_for_pid(pid: u32) -> Result<Vec<PathBuf>> {
    let output = tokio::process::Command::new("lsof")
        .arg("-Fn")
        .arg("-p")
        .arg(pid.to_string())
        .output()
        .await
        .context("failed to execute lsof for native session discovery")?;

    if !output.status.success() {
        warn!(
            pid,
            status = ?output.status.code(),
            "lsof did not return open files for native process"
        );
        return Ok(Vec::new());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_lsof_name_output(&stdout))
}

pub fn parse_lsof_name_output(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .filter(|path| path.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_supervisor_supports_native_claude_codex_without_proxy() {
        assert!(supports_native_restart_failover(
            AgentSoftware::Claude,
            AgentUiStyle::Native,
            OutputFormat::Text,
            false,
            false,
            None
        ));
        assert!(supports_native_restart_failover(
            AgentSoftware::Codex,
            AgentUiStyle::Native,
            OutputFormat::Text,
            false,
            false,
            None
        ));
        assert!(supports_native_restart_failover(
            AgentSoftware::Claude,
            AgentUiStyle::Native,
            OutputFormat::Text,
            true,
            false,
            None
        ));
        assert!(!supports_native_restart_failover(
            AgentSoftware::Claude,
            AgentUiStyle::Native,
            OutputFormat::Text,
            false,
            false,
            Some("http://127.0.0.1:3000")
        ));
        assert!(!supports_native_restart_failover(
            AgentSoftware::Gemini,
            AgentUiStyle::Native,
            OutputFormat::Text,
            false,
            false,
            None
        ));
    }

    #[test]
    fn resume_args_are_applied_to_native_commands() {
        let claude = apply_native_transplant_resume_args(
            AgentSoftware::Claude,
            vec!["--model".to_string(), "opus".to_string()],
            "claude-session",
            Some(NATIVE_NON_INTERACTIVE_RESUME_PROMPT),
        );
        assert_eq!(
            claude,
            vec![
                "--model",
                "opus",
                "--resume",
                "claude-session",
                NATIVE_NON_INTERACTIVE_RESUME_PROMPT
            ]
        );

        let codex = apply_native_transplant_resume_args(
            AgentSoftware::Codex,
            vec!["--model".to_string(), "gpt-5.2-codex".to_string()],
            "codex-session",
            None,
        );
        assert_eq!(
            codex,
            vec!["resume", "codex-session", "--model", "gpt-5.2-codex"]
        );

        let non_interactive_claude = apply_native_transplant_resume_args(
            AgentSoftware::Claude,
            vec!["--print".to_string()],
            "claude-session",
            Some(NATIVE_NON_INTERACTIVE_RESUME_PROMPT),
        );
        assert_eq!(
            non_interactive_claude,
            vec![
                "--print",
                "--resume",
                "claude-session",
                NATIVE_NON_INTERACTIVE_RESUME_PROMPT
            ]
        );
    }

    #[test]
    fn lsof_name_output_parser_keeps_absolute_paths() {
        let paths = parse_lsof_name_output("p123\nfcwd\nn/tmp/project\nf4\nn/dev/ttys001\n");
        assert_eq!(
            paths,
            vec![PathBuf::from("/tmp/project"), PathBuf::from("/dev/ttys001")]
        );
    }
}
