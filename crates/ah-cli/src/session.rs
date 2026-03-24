// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! Session management commands for the Agent Harbor CLI.
//!
//! Sessions represent individual agent execution instances within a task.
//! Each task may have one or more sessions (e.g., arena mode spawns two).
//! These commands query the local SQLite database to provide session
//! visibility for external agents and humans alike.

use crate::table_utils::GridTable;
use ah_local_db::{Database, EventStore, SessionStore, TenantContext};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use tokio::time::{Duration, Instant, sleep};

/// Top-level session command group
#[derive(Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub subcommand: SessionCommands,
}

/// Session subcommands for querying and monitoring agent sessions.
#[derive(Subcommand)]
pub enum SessionCommands {
    /// List all sessions
    List(SessionListArgs),
    /// Show detailed status of a specific session
    Status(SessionStatusArgs),
    /// Wait for a session to reach one of the requested states
    Wait(SessionWaitArgs),
    /// Stream or display session logs
    Logs(SessionLogsArgs),
    /// Display session events from the database
    Events(SessionEventsArgs),
}

impl SessionArgs {
    /// Execute the session subcommand.
    pub async fn run(self, json: bool) -> Result<()> {
        match self.subcommand {
            SessionCommands::List(args) => args.run(json).await,
            SessionCommands::Status(args) => args.run(json).await,
            SessionCommands::Wait(args) => args.run(json).await,
            SessionCommands::Logs(args) => args.run(json).await,
            SessionCommands::Events(args) => args.run(json).await,
        }
    }
}

// ---------------------------------------------------------------------------
// ah session list
// ---------------------------------------------------------------------------

/// Arguments for listing sessions
#[derive(Args)]
pub struct SessionListArgs {
    /// Filter by task ID
    #[arg(long, value_name = "TASK_ID")]
    pub task_id: Option<String>,

    /// Filter by status (e.g. "running", "completed")
    #[arg(long, value_name = "STATUS")]
    pub status: Option<String>,

    /// Maximum number of sessions to return
    #[arg(long, default_value = "50")]
    pub limit: usize,
}

impl SessionListArgs {
    /// List sessions.
    ///
    /// Routes through the TUI control socket when a dashboard is running,
    /// falling back to direct SQLite queries otherwise.
    pub async fn run(self, json: bool) -> Result<()> {
        // Try the control socket first for live dashboard consistency.
        if let Some(result) = crate::tui_bridge::session_list(self.task_id.as_deref()).await {
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else if let Some(arr) = result.as_array() {
                if arr.is_empty() {
                    println!("No sessions found.");
                } else {
                    let table = GridTable::new()
                        .title("Sessions")
                        .headers(vec!["ID", "Task", "Status", "Agent", "Started"])
                        .compact(true);

                    let table = arr.iter().fold(table, |t, s| {
                        let id = s["id"].as_str().unwrap_or("-");
                        let short_id = if id.len() > 8 { &id[..8] } else { id };
                        let tid = s["task_id"].as_str().unwrap_or("-");
                        let task_short = if tid.len() > 8 { &tid[..8] } else { tid };
                        let status = s["status"].as_str().unwrap_or("-");
                        let agent = s["agent_id"].as_str().unwrap_or("-");
                        let started = s["started_at"].as_str().unwrap_or("-");
                        t.row(vec![
                            short_id.to_string(),
                            task_short.to_string(),
                            status.to_string(),
                            agent.to_string(),
                            started.to_string(),
                        ])
                    });

                    print!("{}", table.render());
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
            return Ok(());
        }

        // Fallback: direct database query (no TUI running)
        let db = Database::open_default().await?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        let mut sessions = if let Some(ref task_id) = self.task_id {
            let tid = ah_local_db::TaskId(task_id.clone());
            session_store.list_by_task(&tid).await?
        } else {
            session_store.list().await?
        };

        // Apply status filter (the DB query doesn't filter by status directly)
        if let Some(ref status) = self.status {
            sessions.retain(|s| s.status == *status);
        }

        // Apply limit
        sessions.truncate(self.limit);

        if json {
            let items: Vec<serde_json::Value> = sessions
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "id": s.id,
                        "task_id": s.task_id,
                        "status": s.status,
                        "agent_id": s.agent_id,
                        "workspace_path": s.workspace_path,
                        "log_path": s.log_path,
                        "pid_agent": s.pid_agent,
                        "mux_session": s.mux_session,
                        "mux_window": s.mux_window,
                        "started_at": s.started_at,
                        "ended_at": s.ended_at,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&items)?);
        } else if sessions.is_empty() {
            println!("No sessions found.");
        } else {
            let table = GridTable::new()
                .title("Sessions")
                .headers(vec!["ID", "Task", "Status", "Agent", "Started"])
                .compact(true);

            let table = sessions.iter().fold(table, |t, s| {
                let short_id = if s.id.len() > 8 { &s.id[..8] } else { &s.id };
                let task_short = s
                    .task_id
                    .as_deref()
                    .map(|t| if t.len() > 8 { &t[..8] } else { t })
                    .unwrap_or("-");
                let agent = s.agent_id.map(|a| a.to_string()).unwrap_or_else(|| "-".to_string());
                t.row(vec![
                    short_id.to_string(),
                    task_short.to_string(),
                    s.status.clone(),
                    agent,
                    s.started_at.clone(),
                ])
            });

            print!("{}", table.render());
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ah session status
// ---------------------------------------------------------------------------

/// Arguments for showing detailed session status
#[derive(Args)]
pub struct SessionStatusArgs {
    /// Session ID to inspect
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
}

/// Arguments for waiting on a session state transition.
#[derive(Args)]
pub struct SessionWaitArgs {
    /// Session ID to observe
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Desired session status; may be specified multiple times.
    ///
    /// Defaults to terminal states (`stopped`, `completed`, `failed`,
    /// `cancelled`) when omitted.
    #[arg(long = "for-status", value_name = "STATUS")]
    pub for_status: Vec<String>,

    /// Maximum time to wait before failing
    #[arg(long, default_value = "300")]
    pub timeout_secs: u64,

    /// Poll interval in milliseconds
    #[arg(long, default_value = "500")]
    pub poll_ms: u64,
}

impl SessionStatusArgs {
    /// Show detailed status of a specific session.
    ///
    /// Routes through the TUI control socket when a dashboard is running,
    /// falling back to direct SQLite queries otherwise.
    pub async fn run(self, json: bool) -> Result<()> {
        // Try the control socket first for live dashboard consistency.
        if let Some(result) = crate::tui_bridge::session_status(&self.session_id).await {
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                // Pretty-print the session details from the JSON response
                let id = result["id"].as_str().unwrap_or(&self.session_id);
                println!("Session: {}", id);
                if let Some(tid) = result["task_id"].as_str() {
                    println!("  Task:         {}", tid);
                }
                if let Some(status) = result["status"].as_str() {
                    println!("  Status:       {}", status);
                }
                if let Some(ws) = result["workspace_path"].as_str() {
                    println!("  Workspace:    {}", ws);
                }
                if let Some(log) = result["log_path"].as_str() {
                    println!("  Log:          {}", log);
                }
                if let Some(pid) = result["pid_agent"].as_i64() {
                    println!("  Agent PID:    {}", pid);
                }
                if let Some(mux) = result["multiplexer_kind"].as_str() {
                    println!("  Multiplexer:  {}", mux);
                }
                if let Some(ms) = result["mux_session"].as_str() {
                    println!("  Mux session:  {}", ms);
                }
                if let Some(mw) = result["mux_window"].as_i64() {
                    println!("  Mux window:   {}", mw);
                }
                if let Some(started) = result["started_at"].as_str() {
                    println!("  Started:      {}", started);
                }
                if let Some(ended) = result["ended_at"].as_str() {
                    println!("  Ended:        {}", ended);
                }
            }
            return Ok(());
        }

        // Fallback: direct database query (no TUI running)
        let db = Database::open_default().await?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        let session = session_store
            .get(&self.session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Session '{}' not found", self.session_id))?;

        if json {
            let obj = serde_json::json!({
                "id": session.id,
                "task_id": session.task_id,
                "status": session.status,
                "agent_id": session.agent_id,
                "runtime_id": session.runtime_id,
                "workspace_path": session.workspace_path,
                "log_path": session.log_path,
                "pid_agent": session.pid_agent,
                "multiplexer_kind": session.multiplexer_kind,
                "mux_session": session.mux_session,
                "mux_window": session.mux_window,
                "pane_left": session.pane_left,
                "pane_right": session.pane_right,
                "started_at": session.started_at,
                "ended_at": session.ended_at,
                "agent_config": session.agent_config,
                "runtime_config": session.runtime_config,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
        } else {
            println!("Session: {}", session.id);
            if let Some(ref tid) = session.task_id {
                println!("  Task:         {}", tid);
            }
            println!("  Status:       {}", session.status);
            if let Some(ws) = &session.workspace_path {
                println!("  Workspace:    {}", ws);
            }
            if let Some(log) = &session.log_path {
                println!("  Log:          {}", log);
            }
            if let Some(pid) = session.pid_agent {
                println!("  Agent PID:    {}", pid);
            }
            if let Some(ref mux) = session.multiplexer_kind {
                println!("  Multiplexer:  {}", mux);
            }
            if let Some(ref ms) = session.mux_session {
                println!("  Mux session:  {}", ms);
            }
            if let Some(mw) = session.mux_window {
                println!("  Mux window:   {}", mw);
            }
            println!("  Started:      {}", session.started_at);
            if let Some(ref ended) = session.ended_at {
                println!("  Ended:        {}", ended);
            }
        }

        Ok(())
    }
}

impl SessionWaitArgs {
    /// Wait for a session to reach one of the desired statuses.
    #[allow(clippy::disallowed_methods)] // CLI command prints to stdout
    pub async fn run(self, json: bool) -> Result<()> {
        let using_default_statuses = self.for_status.is_empty();
        let desired_statuses = if using_default_statuses {
            vec![
                "stopped".to_string(),
                "completed".to_string(),
                "failed".to_string(),
                "cancelled".to_string(),
            ]
        } else {
            self.for_status
        };

        let db = Database::open_default().await?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let deadline = Instant::now() + Duration::from_secs(self.timeout_secs);
        let poll_interval = Duration::from_millis(self.poll_ms.max(50));

        loop {
            if let Some(session) = session_store.get(&self.session_id).await? {
                let status_match = desired_statuses.iter().any(|status| status == &session.status);
                let terminal_match = using_default_statuses && session.ended_at.is_some();
                if status_match || terminal_match {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "matched": true,
                                "session": {
                                    "id": session.id,
                                    "task_id": session.task_id,
                                    "status": session.status,
                                    "agent_id": session.agent_id,
                                    "runtime_id": session.runtime_id,
                                    "workspace_path": session.workspace_path,
                                    "log_path": session.log_path,
                                    "pid_agent": session.pid_agent,
                                    "multiplexer_kind": session.multiplexer_kind,
                                    "mux_session": session.mux_session,
                                    "mux_window": session.mux_window,
                                    "pane_left": session.pane_left,
                                    "pane_right": session.pane_right,
                                    "started_at": session.started_at,
                                    "ended_at": session.ended_at,
                                },
                                "for_status": desired_statuses,
                            }))?
                        );
                    } else {
                        println!("Session {} reached status {}", session.id, session.status);
                    }
                    return Ok(());
                }
            }

            if Instant::now() >= deadline {
                anyhow::bail!(
                    "Timed out waiting for session '{}' to reach one of: {}",
                    self.session_id,
                    desired_statuses.join(", ")
                );
            }

            sleep(poll_interval).await;
        }
    }
}

// ---------------------------------------------------------------------------
// ah session logs
// ---------------------------------------------------------------------------

/// Arguments for viewing session logs
#[derive(Args)]
pub struct SessionLogsArgs {
    /// Session ID to view logs for
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Number of lines to show from the end (like `tail -n`)
    #[arg(long, short = 'n', default_value = "100")]
    pub lines: usize,

    /// Follow the log file for new output (like `tail -f`)
    #[arg(long, short = 'f')]
    pub follow: bool,
}

impl SessionLogsArgs {
    /// Display or follow the log file for a session.
    ///
    /// Reads the `log_path` from the session record and outputs the last N
    /// lines. When `--follow` is active, uses `tail -f` for real-time output.
    pub async fn run(self, json: bool) -> Result<()> {
        let db = Database::open_default().await?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        let session = session_store
            .get(&self.session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Session '{}' not found", self.session_id))?;

        let log_path = session
            .log_path
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Session '{}' has no log file", self.session_id))?;

        let path = std::path::Path::new(log_path);
        if !path.exists() {
            if json {
                let obj = serde_json::json!({
                    "error": true,
                    "message": format!("Log file not found: {}", log_path),
                });
                println!("{}", serde_json::to_string_pretty(&obj)?);
                std::process::exit(1);
            }
            anyhow::bail!("Log file not found: {}", log_path);
        }

        if json {
            // In JSON mode, read the last N lines and return them as an array
            let content =
                tokio::fs::read_to_string(path).await.context("Failed to read log file")?;
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(self.lines);
            let tail: Vec<&str> = lines[start..].to_vec();
            let obj = serde_json::json!({
                "session_id": self.session_id,
                "log_path": log_path,
                "lines": tail,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
        } else if self.follow {
            // Use tail -f for following (interactive)
            let mut cmd = std::process::Command::new("tail")
                .args(["-n", &self.lines.to_string(), "-f", log_path])
                .spawn()
                .context("Failed to spawn tail -f")?;
            cmd.wait().context("tail -f exited unexpectedly")?;
        } else {
            // Read last N lines
            let content =
                tokio::fs::read_to_string(path).await.context("Failed to read log file")?;
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(self.lines);
            for line in &lines[start..] {
                println!("{}", line);
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ah session events
// ---------------------------------------------------------------------------

/// Arguments for viewing session events from the database.
#[derive(Args)]
pub struct SessionEventsArgs {
    /// Session ID to view events for
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Filter by event type (e.g. "status", "log", "tool_use", "thought")
    #[arg(long, value_name = "TYPE")]
    pub type_filter: Option<String>,

    /// Maximum number of events to return
    #[arg(long, default_value = "200")]
    pub limit: i64,

    /// Number of events to skip (for pagination)
    #[arg(long, default_value = "0")]
    pub offset: i64,
}

impl SessionEventsArgs {
    /// Display events for a session from the local database.
    ///
    /// Events are stored in the `events` table and include lifecycle
    /// transitions, tool executions, log entries, and other session-level
    /// occurrences. Results are ordered by timestamp ascending.
    #[allow(clippy::disallowed_methods)] // CLI command prints to stdout
    pub async fn run(self, json: bool) -> Result<()> {
        let db = Database::open_default().await?;
        let tenant_ctx = TenantContext::default();
        let event_store = EventStore::new(db.pool(), &tenant_ctx);

        let events = event_store
            .list_by_session(
                &self.session_id,
                self.type_filter.as_deref(),
                self.limit,
                self.offset,
            )
            .await
            .context("Failed to query events")?;

        if json {
            let items: Vec<serde_json::Value> = events
                .iter()
                .map(|e| {
                    let mut obj = serde_json::json!({
                        "id": e.id,
                        "session_id": e.session_id,
                        "ts": e.ts,
                        "type": e.type_,
                    });
                    // Parse data as JSON if possible, otherwise include as string
                    if let Some(ref data) = e.data {
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data) {
                            obj["data"] = parsed;
                        } else {
                            obj["data"] = serde_json::Value::String(data.clone());
                        }
                    }
                    obj
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&items)?);
        } else if events.is_empty() {
            println!("No events found for session '{}'.", self.session_id);
        } else {
            let table = GridTable::new()
                .title(format!("Events for session {}", &self.session_id))
                .headers(vec!["ID", "Time", "Type", "Data"])
                .compact(true);

            let table = events.iter().fold(table, |t, e| {
                let data_display = e
                    .data
                    .as_deref()
                    .map(|d| {
                        if d.len() > 60 {
                            format!("{}...", &d[..57])
                        } else {
                            d.to_string()
                        }
                    })
                    .unwrap_or_else(|| "-".to_string());
                t.row(vec![
                    e.id.to_string(),
                    e.ts.clone(),
                    e.type_.clone(),
                    data_display,
                ])
            });

            print!("{}", table.render());
        }

        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use clap::Parser;

    /// Tests CLI parsing for `ah session list` with defaults.
    #[test]
    fn test_session_list_cli_parsing_defaults() {
        let cli = crate::Cli::try_parse_from(["ah", "session", "list"]).unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::List(list_args) => {
                    assert_eq!(list_args.task_id, None);
                    assert_eq!(list_args.status, None);
                    assert_eq!(list_args.limit, 50);
                }
                _ => panic!("Expected List subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session list --task-id abc --status running`.
    #[test]
    fn test_session_list_cli_parsing_with_filters() {
        let cli = crate::Cli::try_parse_from([
            "ah",
            "session",
            "list",
            "--task-id",
            "abc-123",
            "--status",
            "running",
            "--limit",
            "10",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::List(list_args) => {
                    assert_eq!(list_args.task_id.as_deref(), Some("abc-123"));
                    assert_eq!(list_args.status.as_deref(), Some("running"));
                    assert_eq!(list_args.limit, 10);
                }
                _ => panic!("Expected List subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session status <session_id>`.
    #[test]
    fn test_session_status_cli_parsing() {
        let cli = crate::Cli::try_parse_from(["ah", "session", "status", "sess-xyz"]).unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::Status(status_args) => {
                    assert_eq!(status_args.session_id, "sess-xyz");
                }
                _ => panic!("Expected Status subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session wait <session_id>` defaults.
    #[test]
    fn test_session_wait_cli_parsing_defaults() {
        let cli = crate::Cli::try_parse_from(["ah", "session", "wait", "sess-xyz"]).unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::Wait(wait_args) => {
                    assert_eq!(wait_args.session_id, "sess-xyz");
                    assert!(wait_args.for_status.is_empty());
                    assert_eq!(wait_args.timeout_secs, 300);
                    assert_eq!(wait_args.poll_ms, 500);
                }
                _ => panic!("Expected Wait subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session wait <id> --for-status ...`.
    #[test]
    fn test_session_wait_cli_parsing_with_filters() {
        let cli = crate::Cli::try_parse_from([
            "ah",
            "session",
            "wait",
            "sess-xyz",
            "--for-status",
            "running",
            "--for-status",
            "paused",
            "--timeout-secs",
            "42",
            "--poll-ms",
            "250",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::Wait(wait_args) => {
                    assert_eq!(wait_args.session_id, "sess-xyz");
                    assert_eq!(wait_args.for_status, vec!["running", "paused"]);
                    assert_eq!(wait_args.timeout_secs, 42);
                    assert_eq!(wait_args.poll_ms, 250);
                }
                _ => panic!("Expected Wait subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session logs <session_id> --lines 50 --follow`.
    #[test]
    fn test_session_logs_cli_parsing() {
        let cli = crate::Cli::try_parse_from([
            "ah", "session", "logs", "sess-xyz", "--lines", "50", "--follow",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::Logs(logs_args) => {
                    assert_eq!(logs_args.session_id, "sess-xyz");
                    assert_eq!(logs_args.lines, 50);
                    assert!(logs_args.follow);
                }
                _ => panic!("Expected Logs subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session events <session_id>` with defaults.
    #[test]
    fn test_session_events_cli_parsing_defaults() {
        let cli = crate::Cli::try_parse_from(["ah", "session", "events", "sess-xyz"]).unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::Events(events_args) => {
                    assert_eq!(events_args.session_id, "sess-xyz");
                    assert_eq!(events_args.type_filter, None);
                    assert_eq!(events_args.limit, 200);
                    assert_eq!(events_args.offset, 0);
                }
                _ => panic!("Expected Events subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah session events <id> --type-filter status --limit 10`.
    #[test]
    fn test_session_events_cli_parsing_with_filters() {
        let cli = crate::Cli::try_parse_from([
            "ah",
            "session",
            "events",
            "sess-xyz",
            "--type-filter",
            "status",
            "--limit",
            "10",
            "--offset",
            "5",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Session(args) => match args.subcommand {
                super::SessionCommands::Events(events_args) => {
                    assert_eq!(events_args.session_id, "sess-xyz");
                    assert_eq!(events_args.type_filter.as_deref(), Some("status"));
                    assert_eq!(events_args.limit, 10);
                    assert_eq!(events_args.offset, 5);
                }
                _ => panic!("Expected Events subcommand, got different variant"),
            },
            _ => panic!("Expected Session command, got different variant"),
        }
    }
}
