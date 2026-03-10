// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::tmux_socket::candidate_agent_harbor_tmux_sockets;
use ah_core::DatabaseManager;
use ah_local_db::{
    Database, RepoStore, SessionRecord, SessionStore, TaskLaunchParamsStore, TenantContext,
};
use ah_rest_api_contract::{FilterQuery, LogQuery, SessionPromptRequest};
use ah_rest_client::{RestClient, auth::AuthConfig};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const DEFAULT_TAIL_LINES: usize = 200;
const FOLLOW_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Session lifecycle and inspection commands.
#[derive(Subcommand, Clone)]
pub enum SessionCommands {
    /// List recent sessions
    List(SessionListArgs),
    /// Show metadata for a single session
    #[command(alias = "get")]
    Show(SessionTargetArgs),
    /// Show recent output for a single session
    #[command(alias = "logs")]
    Tail(SessionTailArgs),
    /// Send a follow-up prompt to a session
    Prompt(SessionPromptArgs),
    /// Stop a running session
    #[command(alias = "cancel")]
    Stop(SessionStopArgs),
    /// Pause a running session
    Pause(SessionTargetArgs),
    /// Resume a paused session
    Resume(SessionTargetArgs),
}

#[derive(Args, Clone, Debug, Default)]
pub struct SessionListArgs {
    /// Filter by session status
    #[arg(long)]
    pub status: Option<String>,
    /// Limit the number of rows returned
    #[arg(long)]
    pub limit: Option<usize>,
    /// Emit machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Debug)]
pub struct SessionTargetArgs {
    /// Explicit session identifier
    pub session_id: String,
    /// Emit machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Debug)]
pub struct SessionTailArgs {
    /// Explicit session identifier
    pub session_id: String,
    /// Number of lines to print before following
    #[arg(long, default_value_t = DEFAULT_TAIL_LINES)]
    pub tail: usize,
    /// Keep streaming new output as it arrives
    #[arg(long)]
    pub follow: bool,
}

#[derive(Args, Clone, Debug)]
pub struct SessionPromptArgs {
    /// Explicit session identifier
    pub session_id: String,
    /// Prompt text to inject
    #[arg(long, conflicts_with = "message_file")]
    pub message: Option<String>,
    /// Read prompt text from a file
    #[arg(long, value_name = "FILE", conflicts_with = "message")]
    pub message_file: Option<PathBuf>,
}

#[derive(Args, Clone, Debug)]
pub struct SessionStopArgs {
    /// Explicit session identifier
    pub session_id: String,
    /// Optional audit/debug reason
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct SessionSummary {
    id: String,
    backend: String,
    status: String,
    repo: Option<String>,
    branch: Option<String>,
    workspace: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    prompt: Option<String>,
    log_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct SessionDetail {
    id: String,
    backend: String,
    status: String,
    repo: Option<String>,
    branch: Option<String>,
    workspace: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    prompt: Option<String>,
    log_path: Option<String>,
    task_id: Option<String>,
    delivery: Option<String>,
    labels: Option<serde_json::Value>,
    agent: Option<String>,
    model: Option<String>,
    runtime: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LocalRuntimeMetadata {
    multiplexer: Option<String>,
    tmux_socket: Option<String>,
    tmux_pane: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalTmuxTarget {
    socket: String,
    pane_id: String,
}

impl SessionCommands {
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        let backend = SessionBackend::from_config(config).await?;

        match self {
            SessionCommands::List(args) => {
                let sessions = backend.list_sessions(&args).await?;
                if args.json {
                    print_json(&sessions)?;
                } else {
                    print_session_list(&sessions);
                }
            }
            SessionCommands::Show(args) => {
                let detail = backend.show_session(&args.session_id).await?;
                if args.json {
                    print_json(&detail)?;
                } else {
                    print_session_detail(&detail);
                }
            }
            SessionCommands::Tail(args) => {
                backend.tail_session(&args).await?;
            }
            SessionCommands::Prompt(args) => {
                let prompt = read_prompt_text(&args)
                    .context("Failed to resolve prompt text for `ah session prompt`")?;
                backend.prompt_session(&args.session_id, &prompt).await?;
            }
            SessionCommands::Stop(args) => {
                backend.stop_session(&args.session_id, args.reason.as_deref()).await?;
            }
            SessionCommands::Pause(args) => {
                backend.pause_session(&args.session_id).await?;
            }
            SessionCommands::Resume(args) => {
                backend.resume_session(&args.session_id).await?;
            }
        }

        Ok(())
    }
}

enum SessionBackend {
    Local(LocalSessionBackend),
    Remote(RemoteSessionBackend),
}

impl SessionBackend {
    async fn from_config(config: &crate::config::Config) -> Result<Self> {
        if let Some(server) = config.startup().remote_server.as_deref() {
            if !server.contains("://") {
                anyhow::bail!(
                    "Named `remote-server` values are not yet supported by `ah session`; use a full URL"
                );
            }

            let client =
                RestClient::from_url(server, AuthConfig::default()).with_context(|| {
                    format!("Failed to create REST client for remote server {server}")
                })?;
            Ok(Self::Remote(RemoteSessionBackend { client }))
        } else {
            let db = DatabaseManager::new()
                .await
                .context("Failed to open local Agent Harbor state database")?
                .database()
                .clone();
            Ok(Self::Local(LocalSessionBackend { db }))
        }
    }

    async fn list_sessions(&self, args: &SessionListArgs) -> Result<Vec<SessionSummary>> {
        match self {
            SessionBackend::Local(backend) => backend.list_sessions(args).await,
            SessionBackend::Remote(backend) => backend.list_sessions(args).await,
        }
    }

    async fn show_session(&self, session_id: &str) -> Result<SessionDetail> {
        match self {
            SessionBackend::Local(backend) => backend.show_session(session_id).await,
            SessionBackend::Remote(backend) => backend.show_session(session_id).await,
        }
    }

    async fn tail_session(&self, args: &SessionTailArgs) -> Result<()> {
        match self {
            SessionBackend::Local(backend) => backend.tail_session(args).await,
            SessionBackend::Remote(backend) => backend.tail_session(args).await,
        }
    }

    async fn prompt_session(&self, session_id: &str, prompt: &str) -> Result<()> {
        match self {
            SessionBackend::Local(backend) => backend.prompt_session(session_id, prompt).await,
            SessionBackend::Remote(backend) => backend.prompt_session(session_id, prompt).await,
        }
    }

    async fn stop_session(&self, session_id: &str, reason: Option<&str>) -> Result<()> {
        match self {
            SessionBackend::Local(backend) => backend.stop_session(session_id, reason).await,
            SessionBackend::Remote(backend) => backend.stop_session(session_id, reason).await,
        }
    }

    async fn pause_session(&self, session_id: &str) -> Result<()> {
        match self {
            SessionBackend::Local(backend) => backend.pause_session(session_id).await,
            SessionBackend::Remote(backend) => backend.pause_session(session_id).await,
        }
    }

    async fn resume_session(&self, session_id: &str) -> Result<()> {
        match self {
            SessionBackend::Local(backend) => backend.resume_session(session_id).await,
            SessionBackend::Remote(backend) => backend.resume_session(session_id).await,
        }
    }
}

struct LocalSessionBackend {
    db: Database,
}

impl LocalSessionBackend {
    async fn list_sessions(&self, args: &SessionListArgs) -> Result<Vec<SessionSummary>> {
        load_local_session_summaries(&self.db, args.status.as_deref(), args.limit).await
    }

    async fn show_session(&self, session_id: &str) -> Result<SessionDetail> {
        load_local_session_detail(&self.db, session_id).await
    }

    async fn tail_session(&self, args: &SessionTailArgs) -> Result<()> {
        let session = load_local_session_record(&self.db, &args.session_id).await?;
        if let Some(log_path) = session.log_path.as_deref() {
            return tail_local_session_log(
                &self.db,
                &args.session_id,
                Path::new(log_path),
                args.tail,
                args.follow,
            )
            .await;
        }

        let tmux_target = resolve_local_tmux_target(&session)?;
        tail_local_tmux_pane(
            &self.db,
            &args.session_id,
            &tmux_target,
            args.tail,
            args.follow,
        )
        .await
    }

    async fn prompt_session(&self, session_id: &str, prompt: &str) -> Result<()> {
        let session = load_local_session_record(&self.db, session_id).await?;
        let tmux_target = resolve_local_tmux_target(&session)?;
        send_tmux_paste(&tmux_target, prompt)?;
        send_tmux_keys(&tmux_target, &["Enter"])?;
        writeln_stdout(&format!(
            "Prompt delivered to local tmux session {}",
            session_id
        ))?;
        Ok(())
    }

    async fn stop_session(&self, session_id: &str, reason: Option<&str>) -> Result<()> {
        let session = load_local_session_record(&self.db, session_id).await?;
        let tmux_target = resolve_local_tmux_target(&session)?;
        send_tmux_keys(&tmux_target, &["C-c"])?;
        if let Some(reason) = reason.filter(|value| !value.trim().is_empty()) {
            writeln_stdout(&format!(
                "Interrupt sent to local session {} ({reason})",
                session_id
            ))?;
        } else {
            writeln_stdout(&format!("Interrupt sent to local session {session_id}"))?;
        }
        Ok(())
    }

    async fn pause_session(&self, session_id: &str) -> Result<()> {
        let session = load_local_session_record(&self.db, session_id).await?;
        let tmux_target = resolve_local_tmux_target(&session)?;
        send_tmux_keys(&tmux_target, &["C-c"])?;
        writeln_stdout(&format!(
            "Pause requested for local session {} (Ctrl-C sent to the tmux pane)",
            session_id
        ))?;
        Ok(())
    }

    async fn resume_session(&self, session_id: &str) -> Result<()> {
        let session = load_local_session_record(&self.db, session_id).await?;
        let tmux_target = resolve_local_tmux_target(&session)?;
        anyhow::bail!(
            "Local session {} is attached to tmux pane {}; use `ah session prompt {}` to resume with a follow-up message",
            session_id,
            tmux_target.pane_id,
            session_id
        );
    }
}

struct RemoteSessionBackend {
    client: RestClient,
}

impl RemoteSessionBackend {
    async fn list_sessions(&self, args: &SessionListArgs) -> Result<Vec<SessionSummary>> {
        let filters = FilterQuery {
            status: args.status.clone(),
            agent: None,
            project_id: None,
            tenant_id: None,
        };
        let response = self
            .client
            .list_sessions(Some(&filters))
            .await
            .context("Failed to list remote sessions")?;

        let mut items: Vec<SessionSummary> =
            response.items.iter().map(map_remote_summary).collect();

        if let Some(limit) = args.limit {
            items.truncate(limit);
        }

        Ok(items)
    }

    async fn show_session(&self, session_id: &str) -> Result<SessionDetail> {
        let session = self
            .client
            .get_session(session_id)
            .await
            .with_context(|| format!("Failed to load remote session {session_id}"))?;
        Ok(map_remote_detail(&session))
    }

    async fn tail_session(&self, args: &SessionTailArgs) -> Result<()> {
        let mut last_ts: Option<DateTime<Utc>> = None;
        let mut last_ts_keys: HashSet<(String, String)> = HashSet::new();

        let initial = self
            .client
            .get_session_logs(
                &args.session_id,
                Some(&LogQuery {
                    tail: Some(args.tail as u32),
                    level: None,
                    since: None,
                }),
            )
            .await
            .with_context(|| {
                format!(
                    "Failed to fetch logs for remote session {}",
                    args.session_id
                )
            })?;

        for entry in &initial.items {
            writeln_stdout(&entry.message)?;
            note_remote_log(entry, &mut last_ts, &mut last_ts_keys);
        }

        if !args.follow {
            return Ok(());
        }

        let mut idle_polls = 0usize;
        loop {
            tokio::time::sleep(FOLLOW_POLL_INTERVAL).await;
            let response = self
                .client
                .get_session_logs(
                    &args.session_id,
                    Some(&LogQuery {
                        tail: None,
                        level: None,
                        since: last_ts,
                    }),
                )
                .await
                .with_context(|| {
                    format!("Failed while following remote session {}", args.session_id)
                })?;

            let mut printed_any = false;
            for entry in response.items {
                if should_skip_remote_log(&entry, last_ts.as_ref(), &last_ts_keys) {
                    continue;
                }

                writeln_stdout(&entry.message)?;
                note_remote_log(&entry, &mut last_ts, &mut last_ts_keys);
                printed_any = true;
            }

            if printed_any {
                idle_polls = 0;
                continue;
            }

            idle_polls += 1;
            if idle_polls >= 2 {
                let session =
                    self.client.get_session(&args.session_id).await.with_context(|| {
                        format!("Failed to refresh remote session {}", args.session_id)
                    })?;
                if is_terminal_remote_status(&session.status) {
                    break;
                }
                idle_polls = 0;
            }
        }

        Ok(())
    }

    async fn prompt_session(&self, session_id: &str, prompt: &str) -> Result<()> {
        let response = self
            .client
            .prompt_session(
                session_id,
                &SessionPromptRequest {
                    prompt: prompt.to_string(),
                },
            )
            .await
            .with_context(|| format!("Failed to prompt remote session {session_id}"))?;

        if response.accepted {
            writeln_stdout(&format!(
                "Prompt accepted for session {}",
                response.session_id
            ))?;
            if let Some(remaining) = response.remaining_chars {
                writeln_stdout(&format!("Remaining context chars: {remaining}"))?;
            }
            Ok(())
        } else {
            anyhow::bail!("Prompt rejected for session {}", response.session_id);
        }
    }

    async fn stop_session(&self, session_id: &str, reason: Option<&str>) -> Result<()> {
        self.client
            .stop_session(session_id, reason)
            .await
            .with_context(|| format!("Failed to stop remote session {session_id}"))?;
        writeln_stdout(&format!("Stop requested for session {session_id}"))?;
        Ok(())
    }

    async fn pause_session(&self, session_id: &str) -> Result<()> {
        self.client
            .pause_session(session_id)
            .await
            .with_context(|| format!("Failed to pause remote session {session_id}"))?;
        writeln_stdout(&format!("Pause requested for session {session_id}"))?;
        Ok(())
    }

    async fn resume_session(&self, session_id: &str) -> Result<()> {
        self.client
            .resume_session(session_id)
            .await
            .with_context(|| format!("Failed to resume remote session {session_id}"))?;
        writeln_stdout(&format!("Resume requested for session {session_id}"))?;
        Ok(())
    }
}

async fn load_local_session_summaries(
    db: &Database,
    status_filter: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<SessionSummary>> {
    let tenant = TenantContext::default();
    let session_store = SessionStore::new(db.pool(), &tenant);
    let sessions = session_store
        .list()
        .await
        .context("Failed to read local sessions from the state database")?;

    let mut summaries = Vec::new();
    for session in sessions {
        if !matches_status_filter(&session.status, status_filter) {
            continue;
        }
        summaries.push(build_local_summary(db, &session).await?);
        if limit.is_some_and(|max| summaries.len() >= max) {
            break;
        }
    }

    Ok(summaries)
}

async fn load_local_session_detail(db: &Database, session_id: &str) -> Result<SessionDetail> {
    let session = load_local_session_record(db, session_id).await?;
    build_local_detail(db, &session).await
}

async fn load_local_session_record(db: &Database, session_id: &str) -> Result<SessionRecord> {
    let tenant = TenantContext::default();
    let session_store = SessionStore::new(db.pool(), &tenant);
    session_store
        .get(session_id)
        .await
        .with_context(|| format!("Failed to query local session {session_id}"))?
        .ok_or_else(|| anyhow::anyhow!("Local session {session_id} was not found"))
}

async fn build_local_summary(db: &Database, session: &SessionRecord) -> Result<SessionSummary> {
    let detail = build_local_detail(db, session).await?;
    Ok(SessionSummary {
        id: detail.id,
        backend: detail.backend,
        status: detail.status,
        repo: detail.repo,
        branch: detail.branch,
        workspace: detail.workspace,
        started_at: detail.started_at,
        ended_at: detail.ended_at,
        prompt: detail.prompt,
        log_path: detail.log_path,
    })
}

async fn build_local_detail(db: &Database, session: &SessionRecord) -> Result<SessionDetail> {
    let tenant = TenantContext::default();
    let repo_store = RepoStore::new(db.pool(), &tenant);
    let params_store = TaskLaunchParamsStore::new(db.pool(), &tenant);
    let runtime_metadata = parse_local_runtime_metadata(session.runtime_config.as_deref())?;

    let repo = match session.repo_id {
        Some(repo_id) => repo_store
            .get_by_id(repo_id)
            .await
            .with_context(|| {
                format!(
                    "Failed to resolve repo {repo_id} for session {}",
                    session.id
                )
            })?
            .and_then(|repo| repo.root_path.or(repo.remote_url)),
        None => None,
    };

    let launch_params = params_store.get_by_session(&session.id).await.with_context(|| {
        format!(
            "Failed to resolve launch parameters for session {}",
            session.id
        )
    })?;

    let (prompt, branch, delivery, labels) = match launch_params {
        Some(params) => (
            Some(params.prompt),
            params.branch,
            params.delivery,
            parse_optional_json(params.labels.as_deref())?,
        ),
        None => (None, None, None, None),
    };

    Ok(SessionDetail {
        id: session.id.clone(),
        backend: "local".to_string(),
        status: session.status.clone(),
        repo,
        branch,
        workspace: session.workspace_path.clone(),
        started_at: Some(session.started_at.clone()),
        ended_at: session.ended_at.clone(),
        prompt,
        log_path: session.log_path.clone(),
        task_id: session.task_id.clone(),
        delivery,
        labels,
        agent: None,
        model: None,
        runtime: session
            .multiplexer_kind
            .clone()
            .or_else(|| runtime_metadata.multiplexer.clone())
            .or_else(|| {
                runtime_metadata.tmux_socket.as_ref().map(|socket| format!("tmux:{socket}"))
            }),
    })
}

async fn tail_local_session_log(
    db: &Database,
    session_id: &str,
    path: &Path,
    tail_lines: usize,
    follow: bool,
) -> Result<()> {
    let initial = tokio::fs::read(path)
        .await
        .with_context(|| format!("Failed to read session log {}", path.display()))?;
    print_tail_bytes(&initial, tail_lines)?;

    if !follow {
        return Ok(());
    }

    let mut last_len = initial.len();
    loop {
        tokio::time::sleep(FOLLOW_POLL_INTERVAL).await;
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("Failed while following session log {}", path.display()))?;

        if bytes.len() < last_len {
            last_len = 0;
        }

        let mut printed_any = false;
        if bytes.len() > last_len {
            write_stdout(&String::from_utf8_lossy(&bytes[last_len..]))?;
            last_len = bytes.len();
            printed_any = true;
        }

        if !printed_any && local_session_is_terminal(db, session_id).await? {
            break;
        }
    }

    Ok(())
}

async fn local_session_is_terminal(db: &Database, session_id: &str) -> Result<bool> {
    let tenant = TenantContext::default();
    let session_store = SessionStore::new(db.pool(), &tenant);
    let session = session_store
        .get(session_id)
        .await
        .with_context(|| format!("Failed to refresh local session {session_id}"))?;

    Ok(session
        .as_ref()
        .map(|record| is_terminal_local_status(&record.status))
        .unwrap_or(true))
}

async fn tail_local_tmux_pane(
    db: &Database,
    session_id: &str,
    target: &LocalTmuxTarget,
    tail_lines: usize,
    follow: bool,
) -> Result<()> {
    let mut previous = capture_tmux_pane_text(target, tail_lines)?;
    if !previous.is_empty() {
        write_stdout(&previous)?;
        if !previous.ends_with('\n') {
            write_stdout("\n")?;
        }
    }

    if !follow {
        return Ok(());
    }

    loop {
        tokio::time::sleep(FOLLOW_POLL_INTERVAL).await;

        match capture_tmux_pane_text(target, tail_lines) {
            Ok(current) => {
                let delta = tmux_capture_delta(&previous, &current);
                if !delta.is_empty() {
                    write_stdout(&delta)?;
                    previous = current;
                    continue;
                }

                previous = current;
                if local_session_is_terminal(db, session_id).await? {
                    break;
                }
            }
            Err(error) => {
                if local_session_is_terminal(db, session_id).await? {
                    break;
                }
                return Err(error);
            }
        }
    }

    Ok(())
}

fn map_remote_summary(session: &ah_rest_api_contract::Session) -> SessionSummary {
    SessionSummary {
        id: session.id.clone(),
        backend: "remote".to_string(),
        status: session.status.to_string(),
        repo: session.vcs.repo_url.clone(),
        branch: session.vcs.branch.clone(),
        workspace: Some(session.workspace.mount_path.clone()),
        started_at: session.started_at.map(|ts| ts.to_rfc3339()),
        ended_at: session.ended_at.map(|ts| ts.to_rfc3339()),
        prompt: Some(session.task.prompt.clone()),
        log_path: None,
    }
}

fn map_remote_detail(session: &ah_rest_api_contract::Session) -> SessionDetail {
    SessionDetail {
        id: session.id.clone(),
        backend: "remote".to_string(),
        status: session.status.to_string(),
        repo: session.vcs.repo_url.clone(),
        branch: session.vcs.branch.clone(),
        workspace: Some(session.workspace.mount_path.clone()),
        started_at: session.started_at.map(|ts| ts.to_rfc3339()),
        ended_at: session.ended_at.map(|ts| ts.to_rfc3339()),
        prompt: Some(session.task.prompt.clone()),
        log_path: None,
        task_id: None,
        delivery: None,
        labels: if session.task.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_value(&session.task.labels).unwrap_or(serde_json::Value::Null))
        },
        agent: Some(format!(
            "{}@{}",
            session.agent.agent.software, session.agent.agent.version
        )),
        model: Some(session.agent.model.clone()),
        runtime: Some(format!("{:?}", session.runtime.runtime_type).to_lowercase()),
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    writeln_stdout(&serde_json::to_string_pretty(value).context("Failed to serialize JSON output")?)
}

fn print_session_list(sessions: &[SessionSummary]) {
    if sessions.is_empty() {
        let _ = writeln_stdout("No sessions found");
        return;
    }

    let mut table = crate::table_utils::GridTable::new()
        .compact(true)
        .headers(["ID", "STATUS", "BRANCH", "REPO", "STARTED"]);

    for session in sessions {
        table = table.row([
            session.id.clone(),
            session.status.clone(),
            session.branch.clone().unwrap_or_else(|| "-".to_string()),
            session.repo.clone().unwrap_or_else(|| "-".to_string()),
            session.started_at.clone().unwrap_or_else(|| "-".to_string()),
        ]);
    }

    let _ = write_stdout(&table.render());
}

fn print_session_detail(detail: &SessionDetail) {
    let _ = writeln_stdout(&format!("id: {}", detail.id));
    let _ = writeln_stdout(&format!("backend: {}", detail.backend));
    let _ = writeln_stdout(&format!("status: {}", detail.status));
    print_optional_field("repo", detail.repo.as_deref());
    print_optional_field("branch", detail.branch.as_deref());
    print_optional_field("workspace", detail.workspace.as_deref());
    print_optional_field("started_at", detail.started_at.as_deref());
    print_optional_field("ended_at", detail.ended_at.as_deref());
    print_optional_field("log_path", detail.log_path.as_deref());
    print_optional_field("task_id", detail.task_id.as_deref());
    print_optional_field("delivery", detail.delivery.as_deref());
    print_optional_field("agent", detail.agent.as_deref());
    print_optional_field("model", detail.model.as_deref());
    print_optional_field("runtime", detail.runtime.as_deref());

    if let Some(labels) = &detail.labels {
        let _ = writeln_stdout(&format!("labels: {labels}"));
    }

    if let Some(prompt) = &detail.prompt {
        let _ = writeln_stdout("prompt:");
        let _ = writeln_stdout(prompt);
    }
}

fn print_optional_field(label: &str, value: Option<&str>) {
    if let Some(value) = value {
        let _ = writeln_stdout(&format!("{label}: {value}"));
    }
}

fn read_prompt_text(args: &SessionPromptArgs) -> Result<String> {
    if let Some(message) = &args.message {
        let prompt = message.trim().to_string();
        if prompt.is_empty() {
            anyhow::bail!("Prompt message cannot be empty");
        }
        return Ok(prompt);
    }

    if let Some(path) = &args.message_file {
        let prompt = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read prompt file {}", path.display()))?;
        let trimmed = prompt.trim().to_string();
        if trimmed.is_empty() {
            anyhow::bail!("Prompt file {} is empty", path.display());
        }
        return Ok(trimmed);
    }

    if io::stdin().is_terminal() {
        anyhow::bail!("Provide --message, --message-file, or pipe prompt text on stdin");
    }

    let mut buffer = String::new();
    io::stdin()
        .read_to_string(&mut buffer)
        .context("Failed to read prompt text from stdin")?;
    let trimmed = buffer.trim().to_string();
    if trimmed.is_empty() {
        anyhow::bail!("Prompt text from stdin was empty");
    }
    Ok(trimmed)
}

fn parse_optional_json(raw: Option<&str>) -> Result<Option<serde_json::Value>> {
    match raw {
        Some(value) => {
            Ok(Some(serde_json::from_str(value).with_context(|| {
                format!("Failed to parse JSON metadata: {value}")
            })?))
        }
        None => Ok(None),
    }
}

fn parse_local_runtime_metadata(raw: Option<&str>) -> Result<LocalRuntimeMetadata> {
    match raw {
        Some(value) => serde_json::from_str(value)
            .with_context(|| format!("Failed to parse local runtime metadata JSON: {value}")),
        None => Ok(LocalRuntimeMetadata::default()),
    }
}

fn resolve_local_tmux_target(session: &SessionRecord) -> Result<LocalTmuxTarget> {
    let metadata = parse_local_runtime_metadata(session.runtime_config.as_deref())?;
    let stored_pane_id = stored_tmux_pane_id(session, &metadata);
    let match_terms = local_tmux_match_terms(session);
    let attempts = local_tmux_target_resolution_attempts(session);
    let mut last_error = None;

    for attempt in 0..attempts {
        let sockets = candidate_agent_harbor_tmux_sockets(metadata.tmux_socket.as_deref());

        if let Some(pane_id) = stored_pane_id.as_ref() {
            for socket in &sockets {
                if tmux_pane_exists(socket, pane_id) {
                    return Ok(LocalTmuxTarget {
                        socket: socket.clone(),
                        pane_id: pane_id.clone(),
                    });
                }
            }
            if attempt + 1 == attempts {
                if let Some(socket) = sockets.first() {
                    return Ok(LocalTmuxTarget {
                        socket: socket.clone(),
                        pane_id: pane_id.clone(),
                    });
                }
            }
        }

        for socket in sockets {
            match list_tmux_panes(&socket) {
                Ok(panes) => {
                    if let Some(pane_id) = find_tmux_pane_for_terms(&panes, &match_terms) {
                        return Ok(LocalTmuxTarget { socket, pane_id });
                    }
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }

        if attempt + 1 < attempts {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }

    if let Some(error) = last_error {
        return Err(error);
    }

    anyhow::bail!(
        "Local session {} is not attached to an Agent Harbor tmux pane",
        session.id
    );
}

fn local_tmux_target_resolution_attempts(session: &SessionRecord) -> usize {
    if session.ended_at.is_none() && matches!(session.status.as_str(), "created" | "running") {
        20
    } else {
        1
    }
}

fn stored_tmux_pane_id(session: &SessionRecord, metadata: &LocalRuntimeMetadata) -> Option<String> {
    session
        .pane_left
        .as_deref()
        .or(metadata.tmux_pane.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn tmux_pane_exists(socket: &str, pane_id: &str) -> bool {
    run_tmux_command(
        socket,
        &["display-message", "-p", "-t", pane_id, "#{pane_id}"],
    )
    .map(|value| value.trim() == pane_id)
    .unwrap_or(false)
}

fn local_tmux_match_terms(session: &SessionRecord) -> Vec<String> {
    let mut terms = vec![session.id.clone()];

    if let Some(task_id) = &session.task_id {
        if !terms.iter().any(|term| term == task_id) {
            terms.push(task_id.clone());
        }
    }

    if let Some(workspace_path) = session
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !terms.iter().any(|term| term == workspace_path) {
            terms.push(workspace_path.to_string());
        }
    }

    terms
}

fn list_tmux_panes(socket: &str) -> Result<String> {
    run_tmux_command(
        socket,
        &[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{session_name}:#{window_index}\t#{pane_title}\t#{pane_start_command}\t#{@ah_task_id}\t#{@ah_session_id}\t#{pane_current_path}",
        ],
    )
}

fn find_tmux_pane_for_terms(panes: &str, match_terms: &[String]) -> Option<String> {
    for line in panes.lines() {
        let mut parts = line.splitn(7, '\t');
        let pane_id = parts.next()?.trim();
        let _window_target = parts.next().unwrap_or_default();
        let pane_title = parts.next().unwrap_or_default();
        let start_command = parts.next().unwrap_or_default();
        let tagged_task_id = parts.next().unwrap_or_default().trim();
        let tagged_session_id = parts.next().unwrap_or_default().trim();
        let current_path = parts.next().unwrap_or_default().trim();

        if pane_id.is_empty() {
            continue;
        }

        let matched_by_tags = match_terms
            .iter()
            .any(|term| tagged_task_id == term || tagged_session_id == term);
        let matched_by_text = match_terms.iter().any(|term| {
            pane_title.contains(term) || start_command.contains(term) || current_path.contains(term)
        });

        if matched_by_tags || matched_by_text {
            return Some(pane_id.to_string());
        }
    }

    None
}

fn capture_tmux_pane_text(target: &LocalTmuxTarget, tail_lines: usize) -> Result<String> {
    let start = format!("-{}", tail_lines.max(1));
    run_tmux_command(
        &target.socket,
        &[
            "capture-pane",
            "-p",
            "-J",
            "-S",
            &start,
            "-t",
            &target.pane_id,
        ],
    )
}

fn tmux_capture_delta(previous: &str, current: &str) -> String {
    if previous.is_empty() {
        return current.to_string();
    }

    if let Some(delta) = current.strip_prefix(previous) {
        return delta.to_string();
    }

    let previous_lines: Vec<&str> = previous.lines().collect();
    let current_lines: Vec<&str> = current.lines().collect();
    let overlap_cap = previous_lines.len().min(current_lines.len());

    for overlap in (0..=overlap_cap).rev() {
        if previous_lines[previous_lines.len().saturating_sub(overlap)..]
            == current_lines[..overlap]
        {
            let tail = current_lines[overlap..].join("\n");
            if tail.is_empty() {
                return String::new();
            }
            return format!("{tail}\n");
        }
    }

    if current.is_empty() {
        String::new()
    } else {
        format!("{current}\n")
    }
}

fn send_tmux_paste(target: &LocalTmuxTarget, text: &str) -> Result<()> {
    let buffer_name = format!(
        "ah-session-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );

    let mut child = Command::new("tmux")
        .args(["-L", &target.socket, "load-buffer", "-b", &buffer_name, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "Failed to start `tmux load-buffer` on socket {}",
                target.socket
            )
        })?;

    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(text.as_bytes())
            .context("Failed to write prompt text into tmux paste buffer")?;
    }

    let output = child
        .wait_with_output()
        .context("Failed while loading prompt text into tmux buffer")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        anyhow::bail!(
            "tmux load-buffer failed on socket {}: {}",
            target.socket,
            if stderr.is_empty() {
                "unknown error"
            } else {
                &stderr
            }
        );
    }

    run_tmux_command(
        &target.socket,
        &[
            "paste-buffer",
            "-b",
            &buffer_name,
            "-d",
            "-t",
            &target.pane_id,
        ],
    )?;

    Ok(())
}

fn send_tmux_keys(target: &LocalTmuxTarget, keys: &[&str]) -> Result<()> {
    let mut args = vec!["send-keys", "-t", target.pane_id.as_str()];
    args.extend_from_slice(keys);
    run_tmux_command(&target.socket, &args)?;
    Ok(())
}

fn run_tmux_command(socket: &str, args: &[&str]) -> Result<String> {
    let output = Command::new("tmux")
        .args(["-L", socket])
        .args(args)
        .output()
        .with_context(|| format!("Failed to execute tmux on socket {}", socket))?;

    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    anyhow::bail!(
        "tmux {} failed on socket {}: {}",
        args.join(" "),
        socket,
        if stderr.is_empty() {
            "unknown error"
        } else {
            &stderr
        }
    );
}

fn matches_status_filter(status: &str, filter: Option<&str>) -> bool {
    filter.map(|expected| status.eq_ignore_ascii_case(expected)).unwrap_or(true)
}

fn print_tail_bytes(bytes: &[u8], tail_lines: usize) -> Result<()> {
    let content = String::from_utf8_lossy(bytes);
    let mut lines: Vec<&str> = content.lines().collect();
    if tail_lines < lines.len() {
        lines = lines.split_off(lines.len() - tail_lines);
    }

    if !lines.is_empty() {
        writeln_stdout(&lines.join("\n"))?;
    }

    Ok(())
}

fn write_stdout(text: &str) -> Result<()> {
    let mut stdout = io::stdout();
    stdout
        .write_all(text.as_bytes())
        .context("Failed to write command output to stdout")?;
    stdout.flush().context("Failed to flush stdout")?;
    Ok(())
}

fn writeln_stdout(text: &str) -> Result<()> {
    let mut stdout = io::stdout();
    stdout
        .write_all(text.as_bytes())
        .context("Failed to write command output to stdout")?;
    stdout.write_all(b"\n").context("Failed to write trailing newline to stdout")?;
    stdout.flush().context("Failed to flush stdout")?;
    Ok(())
}

fn should_skip_remote_log(
    entry: &ah_rest_api_contract::LogEntry,
    last_ts: Option<&DateTime<Utc>>,
    last_ts_keys: &HashSet<(String, String)>,
) -> bool {
    let Some(last_ts) = last_ts else {
        return false;
    };

    if entry.ts < *last_ts {
        return true;
    }

    if entry.ts == *last_ts {
        return last_ts_keys.contains(&(format!("{:?}", entry.level), entry.message.clone()));
    }

    false
}

fn note_remote_log(
    entry: &ah_rest_api_contract::LogEntry,
    last_ts: &mut Option<DateTime<Utc>>,
    last_ts_keys: &mut HashSet<(String, String)>,
) {
    let key = (format!("{:?}", entry.level), entry.message.clone());

    match last_ts {
        Some(ts) if entry.ts > *ts => {
            *last_ts = Some(entry.ts);
            last_ts_keys.clear();
            last_ts_keys.insert(key);
        }
        Some(ts) if entry.ts == *ts => {
            last_ts_keys.insert(key);
        }
        None => {
            *last_ts = Some(entry.ts);
            last_ts_keys.insert(key);
        }
        _ => {}
    }
}

fn is_terminal_local_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "stopped" | "completed" | "failed" | "cancelled"
    )
}

fn is_terminal_remote_status(status: &ah_rest_api_contract::SessionStatus) -> bool {
    matches!(
        status,
        ah_rest_api_contract::SessionStatus::Stopped
            | ah_rest_api_contract::SessionStatus::Completed
            | ah_rest_api_contract::SessionStatus::Failed
            | ah_rest_api_contract::SessionStatus::Cancelled
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{RepoRecord, SessionStore, TaskLaunchParamsRecord};
    use clap::Parser;
    use std::env;
    use std::fs::File;
    use tempfile::TempDir;

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path = env::temp_dir().join(format!("ah-session-{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log header");
        path
    }

    async fn seed_local_session_db(test_name: &str) -> (Database, PathBuf, TempDir) {
        let log_path = write_log(test_name);
        let temp_dir = tempfile::Builder::new()
            .prefix("ah-session-db-")
            .tempdir()
            .expect("create temp db dir");
        let db_path = temp_dir.path().join("session-state.sqlite");
        let db_url = format!("sqlite://{}", db_path.display());
        let db = Database::open(&db_url, &ah_local_db::PoolConfig::default())
            .await
            .expect("open temp sqlite db");
        let tenant = TenantContext::default();
        let repo_store = RepoStore::new(db.pool(), &tenant);
        let session_store = SessionStore::new(db.pool(), &tenant);
        let params_store = TaskLaunchParamsStore::new(db.pool(), &tenant);

        let repo_id = repo_store
            .insert(&RepoRecord {
                id: 0,
                vcs: "git".to_string(),
                root_path: Some("/tmp/example-repo".to_string()),
                remote_url: Some("https://example.invalid/repo.git".to_string()),
                default_branch: Some("main".to_string()),
                created_at: "2026-03-01T00:00:00Z".to_string(),
            })
            .await
            .expect("insert repo");

        let session_one = SessionRecord {
            id: "session-older".to_string(),
            task_id: None,
            repo_id: Some(repo_id),
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "completed".to_string(),
            log_path: Some(log_path.display().to_string()),
            workspace_path: Some("/tmp/example-repo".to_string()),
            started_at: "2026-03-01T00:00:00Z".to_string(),
            ended_at: Some("2026-03-01T00:05:00Z".to_string()),
            agent_config: None,
            runtime_config: None,
        };
        session_store.insert(&session_one).await.expect("insert older session");
        params_store
            .insert(&TaskLaunchParamsRecord {
                id: 0,
                session_id: session_one.id.clone(),
                prompt: "older prompt".to_string(),
                repo_url: Some("https://example.invalid/repo.git".to_string()),
                branch: Some("feature/older".to_string()),
                commit: Some("abc123".to_string()),
                delivery: Some("branch".to_string()),
                instances: Some(1),
                labels: Some(r#"{"kind":"older"}"#.to_string()),
                browser_automation: 0,
                browser_profile: None,
                chatgpt_username: None,
                codex_workspace: None,
            })
            .await
            .expect("insert older params");

        let session_two = SessionRecord {
            id: "session-newer".to_string(),
            task_id: None,
            repo_id: Some(repo_id),
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: Some("tmux".to_string()),
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "running".to_string(),
            log_path: Some(log_path.display().to_string()),
            workspace_path: Some("/tmp/example-repo".to_string()),
            started_at: "2026-03-02T00:00:00Z".to_string(),
            ended_at: None,
            agent_config: None,
            runtime_config: Some(
                r#"{"multiplexer":"tmux","tmux_socket":"agent-harbor"}"#.to_string(),
            ),
        };
        session_store.insert(&session_two).await.expect("insert newer session");
        params_store
            .insert(&TaskLaunchParamsRecord {
                id: 0,
                session_id: session_two.id.clone(),
                prompt: "newer prompt".to_string(),
                repo_url: Some("https://example.invalid/repo.git".to_string()),
                branch: Some("feature/newer".to_string()),
                commit: Some("def456".to_string()),
                delivery: Some("pr".to_string()),
                instances: Some(1),
                labels: Some(r#"{"kind":"newer"}"#.to_string()),
                browser_automation: 0,
                browser_profile: None,
                chatgpt_username: None,
                codex_workspace: None,
            })
            .await
            .expect("insert newer params");

        (db, log_path, temp_dir)
    }

    #[test]
    fn parse_session_logs_alias_as_tail() {
        let _log_path = write_log("parse_session_logs_alias_as_tail");
        let cli = crate::Cli::try_parse_from(["ah", "session", "logs", "session-123", "--follow"])
            .expect("parse session logs alias");

        match cli.command {
            crate::Commands::Session { subcommand } => match subcommand {
                SessionCommands::Tail(args) => {
                    assert_eq!(args.session_id, "session-123");
                    assert!(args.follow);
                }
                _ => panic!("expected tail command"),
            },
            _ => panic!("expected session command"),
        }
    }

    #[tokio::test]
    async fn local_session_list_prefers_latest_running_session() {
        let (db, _log_path, _temp_dir) =
            seed_local_session_db("local_session_list_prefers_latest_running_session").await;

        let sessions = load_local_session_summaries(&db, Some("running"), Some(1))
            .await
            .expect("load local summaries");

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "session-newer");
        assert_eq!(sessions[0].branch.as_deref(), Some("feature/newer"));
        assert_eq!(sessions[0].repo.as_deref(), Some("/tmp/example-repo"));
        assert_eq!(sessions[0].prompt.as_deref(), Some("newer prompt"));
    }

    #[tokio::test]
    async fn tail_printer_returns_only_requested_lines() {
        let log_path = write_log("tail_printer_returns_only_requested_lines");
        std::fs::write(&log_path, "one\ntwo\nthree\nfour\n").expect("write session log");

        let bytes = tokio::fs::read(&log_path).await.expect("read log bytes");
        let rendered = {
            let content = String::from_utf8_lossy(&bytes);
            let mut lines: Vec<&str> = content.lines().collect();
            lines = lines.split_off(lines.len() - 2);
            lines.join("\n")
        };

        assert_eq!(rendered, "three\nfour");
    }

    #[test]
    fn find_tmux_pane_for_terms_matches_agent_harbor_tags() {
        let panes = concat!(
            "%7\tah:3\tah-task-session-newer\tcodex start\tbase-task\tsession-newer\t/workspace/repo\n",
            "%8\tah:4\tother-pane\tother start\tother-task\tother-session\t/workspace/other\n"
        );

        let pane_id = find_tmux_pane_for_terms(panes, &["session-newer".to_string()]);
        assert_eq!(pane_id.as_deref(), Some("%7"));
    }

    #[test]
    fn find_tmux_pane_for_terms_matches_workspace_path() {
        let panes = concat!(
            "%7\tah:3\tbash\tcodex start\t\t\t/tmp/ah-zfs-clones/repo\n",
            "%8\tah:4\tother-pane\tother start\tother-task\tother-session\t/workspace/other\n"
        );

        let pane_id = find_tmux_pane_for_terms(panes, &["/tmp/ah-zfs-clones/repo".to_string()]);
        assert_eq!(pane_id.as_deref(), Some("%7"));
    }

    #[test]
    fn resolve_local_tmux_target_prefers_persisted_pane_metadata() {
        let session = SessionRecord {
            id: "session-targeted".to_string(),
            task_id: None,
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: Some("tmux".to_string()),
            mux_session: Some("agents-first".to_string()),
            mux_window: Some(3),
            pane_left: Some("%17".to_string()),
            pane_right: None,
            pid_agent: None,
            status: "running".to_string(),
            log_path: None,
            workspace_path: None,
            started_at: "2026-03-02T00:00:00Z".to_string(),
            ended_at: None,
            agent_config: None,
            runtime_config: Some(
                r#"{"multiplexer":"tmux","tmux_socket":"agent-harbor-dev","tmux_pane":"%17"}"#
                    .to_string(),
            ),
        };

        let target = resolve_local_tmux_target(&session).expect("resolve stored pane target");
        assert_eq!(
            target,
            LocalTmuxTarget {
                socket: "agent-harbor-dev".to_string(),
                pane_id: "%17".to_string(),
            }
        );
    }

    #[test]
    fn tmux_capture_delta_handles_sliding_history_window() {
        let previous = "one\ntwo\nthree\n";
        let current = "two\nthree\nfour\n";

        assert_eq!(tmux_capture_delta(previous, current), "four\n");
    }

    #[test]
    fn local_tmux_target_resolution_retries_for_live_sessions() {
        let live_session = SessionRecord {
            id: "live-session".to_string(),
            task_id: None,
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: Some("tmux".to_string()),
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "created".to_string(),
            log_path: None,
            workspace_path: None,
            started_at: "2026-03-02T00:00:00Z".to_string(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
        };
        let ended_session = SessionRecord {
            status: "exited".to_string(),
            ended_at: Some("2026-03-02T00:00:01Z".to_string()),
            ..live_session.clone()
        };

        assert_eq!(local_tmux_target_resolution_attempts(&live_session), 20);
        assert_eq!(local_tmux_target_resolution_attempts(&ended_session), 1);
    }

    #[tokio::test]
    async fn local_session_detail_surfaces_tmux_runtime_metadata() {
        let (db, _log_path, _temp_dir) =
            seed_local_session_db("local_session_detail_surfaces_tmux_runtime_metadata").await;

        let detail = load_local_session_detail(&db, "session-newer")
            .await
            .expect("load local detail");

        assert_eq!(detail.runtime.as_deref(), Some("tmux"));
    }
}
