// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native-agent credential failover primitives.
//!
//! This module contains the provider-specific, process-supervisor independent
//! pieces for restart-based credential failover: limit classification, Codex
//! telemetry parsing, and native session state transplant helpers.

use crate::traits::{AgentError, AgentResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Claude usage-limit signals accepted for credential failover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeUsageLimit {
    Session,
    Weekly,
    Opus,
    RequestRejected429,
    RateLimited,
    CreditBalanceLow,
}

/// Classify Claude Code output as a credential failover trigger.
///
/// Native Claude API throttles are eligible because the next stored credential
/// may have independent request capacity even when the current account is being
/// temporarily rate limited.
pub fn classify_claude_usage_limit(message: &str) -> Option<ClaudeUsageLimit> {
    let normalized = message.trim();
    let lowercase = normalized.to_ascii_lowercase();
    if normalized.contains("You've hit your session limit") {
        return Some(ClaudeUsageLimit::Session);
    }
    if normalized.contains("You've hit your weekly limit") {
        return Some(ClaudeUsageLimit::Weekly);
    }
    if normalized.contains("You've hit your Opus limit") {
        return Some(ClaudeUsageLimit::Opus);
    }
    if normalized.contains("You've hit your limit") {
        return Some(ClaudeUsageLimit::RateLimited);
    }
    if normalized.contains("API Error: Request rejected (429)") {
        return Some(ClaudeUsageLimit::RequestRejected429);
    }
    if normalized.contains("API Error: Server is temporarily limiting requests")
        || lowercase.contains("rate limit")
        || lowercase.contains("rate-limit")
        || lowercase.contains("rate_limit")
        || lowercase.contains("too many requests")
    {
        return Some(ClaudeUsageLimit::RateLimited);
    }
    if normalized.contains("Credit balance is too low") {
        return Some(ClaudeUsageLimit::CreditBalanceLow);
    }
    None
}

/// A Codex rate-limit window extracted from native rollout telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexRateLimitWindow {
    pub used_percent: f64,
    pub window_minutes: Option<u64>,
    pub resets_at: Option<i64>,
}

/// Codex credits telemetry extracted from native rollout telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexCreditsTelemetry {
    pub has_credits: Option<bool>,
    pub unlimited: Option<bool>,
    pub balance: Option<f64>,
}

/// Codex usage telemetry extracted from a `token_count` rollout event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexRateLimitTelemetry {
    pub primary: Option<CodexRateLimitWindow>,
    pub secondary: Option<CodexRateLimitWindow>,
    pub credits: Option<CodexCreditsTelemetry>,
    pub plan_type: Option<String>,
}

impl CodexRateLimitTelemetry {
    /// Returns true when native telemetry indicates the account is exhausted.
    pub fn is_exhausted(&self, threshold_percent: f64) -> bool {
        let window_exhausted = self
            .primary
            .as_ref()
            .is_some_and(|window| window.used_percent >= threshold_percent)
            || self
                .secondary
                .as_ref()
                .is_some_and(|window| window.used_percent >= threshold_percent);

        let credits_exhausted = self.credits.as_ref().is_some_and(|credits| {
            credits.unlimited == Some(false)
                && credits.has_credits == Some(true)
                && credits.balance.is_some_and(|balance| balance <= 0.0)
        });

        window_exhausted || credits_exhausted
    }
}

/// Parse a single Codex rollout JSONL line containing `token_count.rate_limits`.
pub fn parse_codex_rate_limit_line(line: &str) -> AgentResult<Option<CodexRateLimitTelemetry>> {
    let value: serde_json::Value = serde_json::from_str(line).map_err(|error| {
        AgentError::OutputParsingFailed(format!("Invalid Codex rollout JSONL line: {error}"))
    })?;

    if value.pointer("/payload/type").and_then(|kind| kind.as_str()) != Some("token_count") {
        return Ok(None);
    }

    let Some(rate_limits) = value.pointer("/payload/rate_limits") else {
        return Ok(None);
    };

    Ok(Some(CodexRateLimitTelemetry {
        primary: parse_codex_window(rate_limits.get("primary")),
        secondary: parse_codex_window(rate_limits.get("secondary")),
        credits: parse_codex_credits(rate_limits.get("credits")),
        plan_type: rate_limits.get("plan_type").and_then(|value| value.as_str()).map(str::to_owned),
    }))
}

/// Parse the newest Codex telemetry event from a rollout file.
pub async fn latest_codex_rate_limit_telemetry(
    rollout_path: &Path,
) -> AgentResult<Option<CodexRateLimitTelemetry>> {
    let content = tokio::fs::read_to_string(rollout_path).await.map_err(|error| {
        AgentError::SessionExportFailed(format!(
            "Failed to read Codex rollout {}: {error}",
            rollout_path.display()
        ))
    })?;

    let mut latest = None;
    for line in content.lines() {
        if let Some(telemetry) = parse_codex_rate_limit_line(line)? {
            latest = Some(telemetry);
        }
    }

    Ok(latest)
}

fn parse_codex_window(value: Option<&serde_json::Value>) -> Option<CodexRateLimitWindow> {
    let value = value?;
    Some(CodexRateLimitWindow {
        used_percent: value.get("used_percent")?.as_f64()?,
        window_minutes: value.get("window_minutes").and_then(|value| value.as_u64()),
        resets_at: value.get("resets_at").and_then(|value| value.as_i64()),
    })
}

fn parse_codex_credits(value: Option<&serde_json::Value>) -> Option<CodexCreditsTelemetry> {
    let value = value?;
    Some(CodexCreditsTelemetry {
        has_credits: value.get("has_credits").and_then(|value| value.as_bool()),
        unlimited: value.get("unlimited").and_then(|value| value.as_bool()),
        balance: value.get("balance").and_then(|value| value.as_f64()),
    })
}

/// Native session state that can be copied into a new credential home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSessionState {
    pub transcript: PathBuf,
    pub companions: Vec<PathBuf>,
}

/// Agent family supported by v1 native restart failover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeFailoverAgent {
    Claude,
    Codex,
}

/// Account candidate available for same-agent native restart failover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFailoverAccount {
    pub label: String,
    pub agent: NativeFailoverAgent,
    pub home: PathBuf,
    pub exhausted: bool,
}

/// Request handled by the native restart failover coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFailoverRequest {
    pub agent: NativeFailoverAgent,
    pub exhausted_account: String,
    pub exhausted_home: PathBuf,
    pub attempted_accounts: Vec<String>,
    pub session_state: NativeSessionState,
    pub accounts: Vec<NativeFailoverAccount>,
}

/// Result of planning and preparing a same-agent native restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFailoverPlan {
    pub exhausted_account: String,
    pub next_account: NativeFailoverAccount,
    pub attempted_accounts: Vec<String>,
    pub resume: ResumeFailoverDecision,
}

/// Event emitted by the native failover restart loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeFailoverEvent {
    Started {
        account: String,
    },
    UsageLimitDetected {
        account: String,
    },
    NativeResumePrepared {
        exhausted_account: String,
        next_account: String,
        copied_paths: Vec<PathBuf>,
    },
    PromptInjectionPrepared {
        exhausted_account: String,
        next_account: String,
        transcript_path: PathBuf,
    },
    Restarting {
        from_account: String,
        to_account: String,
    },
    Completed {
        account: String,
        exit_code: i32,
    },
}

/// Result of a single native-agent attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeAgentAttemptResult {
    Completed { exit_code: i32 },
    UsageLimited { session_state: NativeSessionState },
}

/// Launcher abstraction used by the restart loop.
#[async_trait]
pub trait NativeAgentLauncher {
    async fn run_native_agent(
        &mut self,
        account: &NativeFailoverAccount,
        resume: Option<&ResumeFailoverDecision>,
    ) -> AgentResult<NativeAgentAttemptResult>;

    /// Observe failover-loop events as they occur.
    fn on_native_failover_event(&mut self, _event: &NativeFailoverEvent) {}
}

/// Final outcome from automatic native restart failover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFailoverRun {
    pub final_account: String,
    pub exit_code: i32,
    pub events: Vec<NativeFailoverEvent>,
}

/// Infer the native resume session id from a transplanted transcript path.
pub fn infer_native_resume_session_id(
    agent: NativeFailoverAgent,
    transcript_path: &Path,
) -> Option<String> {
    match agent {
        NativeFailoverAgent::Claude => {
            transcript_path.file_stem().and_then(|value| value.to_str()).map(str::to_owned)
        }
        NativeFailoverAgent::Codex => codex_session_id_from_rollout_path(transcript_path),
    }
}

fn codex_session_id_from_rollout_path(path: &Path) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    let without_prefix = file_name.strip_prefix("rollout-")?;
    let without_suffix = without_prefix.strip_suffix(".jsonl")?;
    let mut parts = without_suffix.splitn(6, '-');
    for _ in 0..5 {
        parts.next()?;
    }
    parts.next().filter(|session_id| !session_id.is_empty()).map(str::to_owned)
}

/// Error returned when no same-agent credential can be attempted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFailoverExhausted {
    pub exhausted_account: String,
    pub attempted_accounts: Vec<String>,
    pub available_same_agent_accounts: Vec<String>,
}

/// Claude native session state discovered from `~/.claude/sessions/<pid>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeNativeSessionRef {
    pub pid: u32,
    pub session_id: String,
    pub cwd: PathBuf,
    pub process_metadata: PathBuf,
    pub transcript: PathBuf,
    pub companions: Vec<PathBuf>,
}

/// Codex native session state discovered from the supervised process open files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexNativeSessionRef {
    pub pid: u32,
    pub session_id: Option<String>,
    pub cwd: Option<PathBuf>,
    pub rollout_path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeProcessSessionFile {
    session_id: String,
    cwd: PathBuf,
}

/// Discover a Claude session by supervised process pid.
pub async fn discover_claude_session_by_pid(
    claude_home: &Path,
    pid: u32,
) -> AgentResult<ClaudeNativeSessionRef> {
    let process_metadata = claude_home.join(".claude").join("sessions").join(format!("{pid}.json"));
    let content = tokio::fs::read_to_string(&process_metadata).await.map_err(|error| {
        AgentError::SessionExportFailed(format!(
            "Failed to read Claude process metadata {}: {error}",
            process_metadata.display()
        ))
    })?;
    let metadata: ClaudeProcessSessionFile = serde_json::from_str(&content).map_err(|error| {
        AgentError::OutputParsingFailed(format!(
            "Invalid Claude process metadata {}: {error}",
            process_metadata.display()
        ))
    })?;

    let cwd_slug = encode_claude_project_path(&metadata.cwd);
    let transcript = claude_home
        .join(".claude")
        .join("projects")
        .join(cwd_slug)
        .join(format!("{}.jsonl", metadata.session_id));
    let companions = claude_companion_paths(claude_home, &metadata.session_id);

    Ok(ClaudeNativeSessionRef {
        pid,
        session_id: metadata.session_id,
        cwd: metadata.cwd,
        process_metadata,
        transcript,
        companions,
    })
}

/// Convert a discovered Claude session into transplantable native state.
pub fn claude_native_session_state(session_ref: &ClaudeNativeSessionRef) -> NativeSessionState {
    let mut companions = Vec::with_capacity(1 + session_ref.companions.len());
    companions.push(session_ref.process_metadata.clone());
    companions.extend(session_ref.companions.clone());

    NativeSessionState {
        transcript: session_ref.transcript.clone(),
        companions,
    }
}

/// Discover the Codex rollout path held open by the supervised process.
pub async fn discover_codex_session_from_open_files<I, P>(
    codex_home: &Path,
    pid: u32,
    open_files: I,
) -> AgentResult<CodexNativeSessionRef>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let rollout_path = open_files
        .into_iter()
        .map(|path| path.as_ref().to_path_buf())
        .find(|path| is_codex_rollout_under_home(codex_home, path))
        .ok_or_else(|| {
            AgentError::SessionExportFailed(format!(
                "No Codex rollout JSONL open for supervised pid {pid} under {}",
                codex_home.display()
            ))
        })?;

    let (session_id, cwd) = read_codex_session_meta(&rollout_path).await?;
    Ok(CodexNativeSessionRef {
        pid,
        session_id,
        cwd,
        rollout_path,
    })
}

/// Convert a discovered Codex session into transplantable native state.
pub fn codex_native_session_state(session_ref: &CodexNativeSessionRef) -> NativeSessionState {
    NativeSessionState {
        transcript: session_ref.rollout_path.clone(),
        companions: Vec::new(),
    }
}

fn encode_claude_project_path(path: &Path) -> String {
    path.to_string_lossy().replace(['\\', '/', ':'], "-")
}

fn claude_companion_paths(claude_home: &Path, session_id: &str) -> Vec<PathBuf> {
    let claude_dir = claude_home.join(".claude");
    vec![
        claude_dir.join("session-env").join(session_id),
        claude_dir.join("file-history").join(session_id),
        claude_dir.join("todos").join(format!("{session_id}-agent-{session_id}.json")),
        claude_dir.join("tasks").join(session_id),
    ]
}

fn is_codex_rollout_under_home(codex_home: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(codex_home) else {
        return false;
    };
    let normalized = relative.to_string_lossy().replace('\\', "/");
    normalized.starts_with(".codex/sessions/")
        && normalized.contains("/rollout-")
        && normalized.ends_with(".jsonl")
}

async fn read_codex_session_meta(
    rollout_path: &Path,
) -> AgentResult<(Option<String>, Option<PathBuf>)> {
    let content = tokio::fs::read_to_string(rollout_path).await.map_err(|error| {
        AgentError::SessionExportFailed(format!(
            "Failed to read Codex rollout {}: {error}",
            rollout_path.display()
        ))
    })?;
    let Some(first_line) = content.lines().next() else {
        return Ok((None, None));
    };
    let value: serde_json::Value = serde_json::from_str(first_line).map_err(|error| {
        AgentError::OutputParsingFailed(format!(
            "Invalid Codex session_meta line in {}: {error}",
            rollout_path.display()
        ))
    })?;

    if value.get("type").and_then(|kind| kind.as_str()) != Some("session_meta") {
        return Ok((None, None));
    }

    let payload = value.get("payload");
    let meta = payload.and_then(|payload| payload.get("meta"));
    let session_id = meta
        .and_then(|meta| meta.get("id"))
        .or_else(|| payload.and_then(|payload| payload.get("id")))
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let cwd = meta
        .and_then(|meta| meta.get("cwd"))
        .or_else(|| payload.and_then(|payload| payload.get("cwd")))
        .and_then(|value| value.as_str())
        .map(PathBuf::from);

    Ok((session_id, cwd))
}

/// Result of selecting a resume path for native-agent restart failover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeFailoverDecision {
    NativeTransplant {
        copied_paths: Vec<PathBuf>,
    },
    PromptInjection {
        prompt: String,
        transcript_path: PathBuf,
    },
}

/// Recoverable failure details when both resume strategies fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverableFailoverError {
    pub exhausted_account: String,
    pub next_account: String,
    pub transplant_error: String,
    pub prompt_injection_error: String,
    pub preserved_paths: Vec<PathBuf>,
}

/// Build the full-transcript prompt used only after native resume fails.
pub async fn build_prompt_injection_resume_prompt(transcript_path: &Path) -> AgentResult<String> {
    let transcript = tokio::fs::read_to_string(transcript_path).await.map_err(|error| {
        AgentError::SessionImportFailed(format!(
            "Failed to read transcript for prompt-injection fallback {}: {error}",
            transcript_path.display()
        ))
    })?;

    Ok(format!(
        "Continue the previous Agent Harbor session using the complete transcript below. Do not summarize it; treat it as the prior conversation and continue from the last state.\n\n{transcript}"
    ))
}

/// Choose the restart resume strategy, falling back to prompt injection only
/// when native session transplant/resume failed.
pub async fn decide_restart_resume(
    state: &NativeSessionState,
    source_home: &Path,
    destination_home: &Path,
    exhausted_account: &str,
    next_account: &str,
) -> Result<ResumeFailoverDecision, RecoverableFailoverError> {
    let mut preserved_paths = vec![state.transcript.clone()];
    preserved_paths.extend(state.companions.clone());

    match transplant_session_state(state, source_home, destination_home).await {
        Ok(copied_paths) => Ok(ResumeFailoverDecision::NativeTransplant { copied_paths }),
        Err(transplant_error) => {
            match build_prompt_injection_resume_prompt(&state.transcript).await {
                Ok(prompt) => Ok(ResumeFailoverDecision::PromptInjection {
                    prompt,
                    transcript_path: state.transcript.clone(),
                }),
                Err(prompt_injection_error) => Err(RecoverableFailoverError {
                    exhausted_account: exhausted_account.to_string(),
                    next_account: next_account.to_string(),
                    transplant_error: transplant_error.to_string(),
                    prompt_injection_error: prompt_injection_error.to_string(),
                    preserved_paths,
                }),
            }
        }
    }
}

/// Select the next eligible same-agent account and prepare its native resume
/// state. This function is intentionally process-supervisor independent: the
/// TUI or `ah agent start` caller is responsible for terminating the old agent
/// and spawning the native CLI with `next_account.home`.
pub async fn plan_native_restart_failover(
    request: NativeFailoverRequest,
) -> Result<NativeFailoverPlan, NativeFailoverExhaustedOrRecoverable> {
    let attempted = attempted_account_set(&request);
    let same_agent_accounts = request
        .accounts
        .iter()
        .filter(|account| account.agent == request.agent)
        .map(|account| account.label.clone())
        .collect::<Vec<_>>();

    let Some(next_account) = request
        .accounts
        .iter()
        .find(|account| {
            account.agent == request.agent
                && !account.exhausted
                && !attempted.contains(&account.label)
        })
        .cloned()
    else {
        return Err(NativeFailoverExhaustedOrRecoverable::Exhausted(
            NativeFailoverExhausted {
                exhausted_account: request.exhausted_account,
                attempted_accounts: attempted.into_iter().collect(),
                available_same_agent_accounts: same_agent_accounts,
            },
        ));
    };

    let resume = decide_restart_resume(
        &request.session_state,
        &request.exhausted_home,
        &next_account.home,
        &request.exhausted_account,
        &next_account.label,
    )
    .await
    .map_err(NativeFailoverExhaustedOrRecoverable::Recoverable)?;

    let mut attempted_accounts = request.attempted_accounts;
    if !attempted_accounts.contains(&request.exhausted_account) {
        attempted_accounts.push(request.exhausted_account.clone());
    }
    attempted_accounts.push(next_account.label.clone());

    Ok(NativeFailoverPlan {
        exhausted_account: request.exhausted_account,
        next_account,
        attempted_accounts,
        resume,
    })
}

/// Coordinator error: either no candidate remains, or a candidate was selected
/// but both resume strategies failed in a recoverable way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeFailoverExhaustedOrRecoverable {
    Exhausted(NativeFailoverExhausted),
    Recoverable(RecoverableFailoverError),
}

/// Run a native agent with automatic same-agent restart failover.
///
/// The launcher owns process-specific behavior: spawning the native CLI,
/// detecting the provider-specific limit signal, and discovering native session
/// state for the exhausted process. This loop owns account sequencing, native
/// resume preparation, and event ordering.
pub async fn run_native_restart_failover<L>(
    agent: NativeFailoverAgent,
    initial_account: NativeFailoverAccount,
    accounts: Vec<NativeFailoverAccount>,
    launcher: &mut L,
) -> Result<NativeFailoverRun, NativeFailoverExhaustedOrRecoverable>
where
    L: NativeAgentLauncher + Send,
{
    let mut current_account = initial_account;
    let mut attempted_accounts = Vec::new();
    let mut resume = None;
    let mut events = Vec::new();

    loop {
        events.push(NativeFailoverEvent::Started {
            account: current_account.label.clone(),
        });
        launcher.on_native_failover_event(events.last().expect("event just pushed"));
        let attempt = launcher.run_native_agent(&current_account, resume.as_ref()).await.map_err(
            |error| {
                NativeFailoverExhaustedOrRecoverable::Recoverable(RecoverableFailoverError {
                    exhausted_account: current_account.label.clone(),
                    next_account: current_account.label.clone(),
                    transplant_error: "native agent launch failed before resume planning"
                        .to_string(),
                    prompt_injection_error: error.to_string(),
                    preserved_paths: Vec::new(),
                })
            },
        )?;

        match attempt {
            NativeAgentAttemptResult::Completed { exit_code } => {
                events.push(NativeFailoverEvent::Completed {
                    account: current_account.label.clone(),
                    exit_code,
                });
                launcher.on_native_failover_event(events.last().expect("event just pushed"));
                return Ok(NativeFailoverRun {
                    final_account: current_account.label,
                    exit_code,
                    events,
                });
            }
            NativeAgentAttemptResult::UsageLimited { session_state } => {
                events.push(NativeFailoverEvent::UsageLimitDetected {
                    account: current_account.label.clone(),
                });
                launcher.on_native_failover_event(events.last().expect("event just pushed"));
                let plan = plan_native_restart_failover(NativeFailoverRequest {
                    agent,
                    exhausted_account: current_account.label.clone(),
                    exhausted_home: current_account.home.clone(),
                    attempted_accounts: attempted_accounts.clone(),
                    session_state,
                    accounts: accounts.clone(),
                })
                .await?;

                match &plan.resume {
                    ResumeFailoverDecision::NativeTransplant { copied_paths } => {
                        events.push(NativeFailoverEvent::NativeResumePrepared {
                            exhausted_account: plan.exhausted_account.clone(),
                            next_account: plan.next_account.label.clone(),
                            copied_paths: copied_paths.clone(),
                        });
                        launcher
                            .on_native_failover_event(events.last().expect("event just pushed"));
                    }
                    ResumeFailoverDecision::PromptInjection {
                        transcript_path, ..
                    } => {
                        events.push(NativeFailoverEvent::PromptInjectionPrepared {
                            exhausted_account: plan.exhausted_account.clone(),
                            next_account: plan.next_account.label.clone(),
                            transcript_path: transcript_path.clone(),
                        });
                        launcher
                            .on_native_failover_event(events.last().expect("event just pushed"));
                    }
                }

                events.push(NativeFailoverEvent::Restarting {
                    from_account: current_account.label.clone(),
                    to_account: plan.next_account.label.clone(),
                });
                launcher.on_native_failover_event(events.last().expect("event just pushed"));
                attempted_accounts = plan.attempted_accounts;
                current_account = plan.next_account;
                resume = Some(plan.resume);
            }
        }
    }
}

fn attempted_account_set(request: &NativeFailoverRequest) -> HashSet<String> {
    let mut attempted = request.attempted_accounts.iter().cloned().collect::<HashSet<_>>();
    attempted.insert(request.exhausted_account.clone());
    attempted
}

/// Copy native session state under a new home while preserving paths relative to
/// the original home.
pub async fn transplant_session_state(
    state: &NativeSessionState,
    source_home: &Path,
    destination_home: &Path,
) -> AgentResult<Vec<PathBuf>> {
    let mut copied = Vec::new();
    copy_session_path(
        &state.transcript,
        source_home,
        destination_home,
        &mut copied,
    )
    .await?;

    for companion in &state.companions {
        if companion.exists() {
            copy_session_path(companion, source_home, destination_home, &mut copied).await?;
        }
    }

    Ok(copied)
}

async fn copy_session_path(
    source_path: &Path,
    source_home: &Path,
    destination_home: &Path,
    copied: &mut Vec<PathBuf>,
) -> AgentResult<()> {
    let relative = source_path.strip_prefix(source_home).map_err(|_| {
        AgentError::SessionImportFailed(format!(
            "Session path {} is outside source home {}",
            source_path.display(),
            source_home.display()
        ))
    })?;
    let destination_path = destination_home.join(relative);

    let metadata = tokio::fs::metadata(source_path).await.map_err(|error| {
        AgentError::SessionImportFailed(format!(
            "Failed to stat session path {}: {error}",
            source_path.display()
        ))
    })?;

    if metadata.is_dir() {
        copy_dir_recursive(source_path, &destination_path, copied).await
    } else {
        if let Some(parent) = destination_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::copy(source_path, &destination_path).await?;
        copied.push(destination_path);
        Ok(())
    }
}

async fn copy_dir_recursive(
    source_dir: &Path,
    destination_dir: &Path,
    copied: &mut Vec<PathBuf>,
) -> AgentResult<()> {
    tokio::fs::create_dir_all(destination_dir).await?;
    let mut entries = tokio::fs::read_dir(source_dir).await?;

    while let Some(entry) = entries.next_entry().await? {
        let source_path = entry.path();
        let destination_path = destination_dir.join(entry.file_name());
        let metadata = entry.metadata().await?;
        if metadata.is_dir() {
            Box::pin(copy_dir_recursive(&source_path, &destination_path, copied)).await?;
        } else {
            if let Some(parent) = destination_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::copy(&source_path, &destination_path).await?;
            copied.push(destination_path);
        }
    }

    Ok(())
}
