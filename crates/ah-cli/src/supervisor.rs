// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Long-horizon supervisor orchestration (local, file-backed).
//!
//! This is a minimal initial implementation of the `ah supervisor` CLI surface
//! described in `specs/Public/Long-Horizon-Task-Execution.md`.
//!
//! For now, a "supervisor session" is represented by a directory under:
//!   `.ah/supervisor/<session_id>/`
//! containing:
//! - `session.json`: durable session state
//! - `events.jsonl`: append-only session events (one JSON object per line)
//!
//! When `ah supervisor start` is provided a `--command`, we execute that command
//! with stdout/stderr redirected to `.ah/output/<session_id>.log` and update the
//! session state with PID and exit code.

#![allow(clippy::disallowed_methods)] // Human-oriented CLI output is intentional.

use ah_repo::VcsRepo;
use ah_status_lint::{parser::StatusFile, rules};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;
use tokio::time::{Duration, Instant};
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Subcommand, Debug, Clone)]
pub enum SupervisorCommands {
    /// Start a supervisor session for a .status.org plan
    Start(SupervisorStartArgs),
    /// Show status of a supervisor session
    Status(SupervisorStatusArgs),
    /// Inject guidance or decisions into a session
    Intervene(SupervisorInterveneArgs),
    /// Run the supervisor monitor loop for a session (internal)
    #[command(hide = true)]
    RunSession(SupervisorRunSessionArgs),
}

impl SupervisorCommands {
    pub async fn run(self, repo: Option<&str>) -> Result<()> {
        match self {
            Self::Start(args) => args.run(repo).await,
            Self::Status(args) => args.run(repo).await,
            Self::Intervene(args) => args.run(repo).await,
            Self::RunSession(args) => args.run(repo).await,
        }
    }
}

#[derive(Args, Debug, Clone)]
#[command(about = "Start a supervisor session to execute a development plan")]
pub struct SupervisorStartArgs {
    /// Start from this milestone (default: :current_milestone: if present; else first incomplete)
    #[arg(long)]
    pub starting_milestone: Option<String>,

    /// Automatically advance milestones on success (recorded, not yet enforced)
    #[arg(long)]
    pub auto_advance: bool,

    /// Launch code review agents at milestone completion (recorded, not yet enforced)
    #[arg(long)]
    pub review_on_complete: bool,

    /// Maximum revision attempts before escalation (recorded, not yet enforced)
    #[arg(long, default_value_t = 3)]
    pub max_revisions: u32,

    /// Time before auto-escalating to human (recorded, not yet enforced)
    #[arg(long, default_value = "4h")]
    pub escalation_timeout: String,

    /// Implementation agent type (recorded, not yet enforced)
    #[arg(long, default_value = "claude-code")]
    pub agent: String,

    /// Validate plan without executing
    #[arg(long)]
    pub dry_run: bool,

    /// Spawn the command and return immediately (leave a running supervisor session on disk)
    #[arg(long)]
    pub detach: bool,

    /// Command to execute as the "implementation" run (stdout/stderr redirected to .ah/output)
    #[arg(long, value_name = "CMD")]
    pub command: Option<String>,

    /// Convenience: run a Harbor evaluation via `--harbor-bin run --config <FILE>`
    #[arg(long, value_name = "FILE", conflicts_with = "command")]
    pub harbor_config: Option<PathBuf>,

    /// Harbor runner to use with --harbor-config (default: bin/harbor-patched)
    #[arg(long, value_name = "PATH", default_value = "bin/harbor-patched")]
    pub harbor_bin: PathBuf,

    /// Path to the .status.org plan file
    #[arg(value_name = "PLAN_FILE")]
    pub plan_file: PathBuf,
}

#[derive(Args, Debug, Clone)]
#[command(about = "Run the supervisor monitor loop (internal)", hide = true)]
pub struct SupervisorRunSessionArgs {
    /// Supervisor session ID (e.g., sup-...)
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
}

#[derive(Args, Debug, Clone)]
#[command(about = "Show status for a supervisor session")]
pub struct SupervisorStatusArgs {
    /// Output as JSON
    #[arg(long)]
    pub json: bool,

    /// Include recent events and log tail
    #[arg(long)]
    pub verbose: bool,

    /// Supervisor session ID (e.g., sup-...)
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
}

#[derive(Args, Debug, Clone)]
#[command(about = "Inject guidance or make decisions in a supervisor session")]
pub struct SupervisorInterveneArgs {
    /// Supervisor session ID (e.g., sup-...)
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Inject a guidance message (recorded as an event)
    #[arg(long, value_name = "TEXT")]
    pub message: Option<String>,

    /// Force advance to next milestone (recorded as an event)
    #[arg(long)]
    pub advance: bool,

    /// Request revision of current milestone (recorded as an event)
    #[arg(long)]
    pub revise: bool,

    /// Escalate to human review (recorded as an event)
    #[arg(long)]
    pub escalate: bool,

    /// Pause supervisor execution (best-effort SIGSTOP to child PID)
    #[arg(long)]
    pub pause: bool,

    /// Resume paused supervisor (best-effort SIGCONT to child PID)
    #[arg(long)]
    pub resume: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SessionStatus {
    Created,
    Running,
    Paused,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SupervisorSession {
    supervisor_session_id: String,
    status: SessionStatus,
    plan_file: String,
    repo_root: String,
    starting_milestone: String,
    auto_advance: bool,
    review_on_complete: bool,
    max_revisions: u32,
    escalation_timeout: String,
    agent: String,

    command_argv: Option<Vec<String>>,
    command_log: Option<String>,
    child_pid: Option<u32>,
    #[serde(default)]
    child_pgid: Option<i32>,
    exit_code: Option<i32>,

    #[serde(default)]
    supervisor_pid: Option<u32>,

    harbor: Option<HarborRunInfo>,

    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HarborRunInfo {
    harbor_bin: String,
    harbor_config: String,
    jobs_dir: String,
    job_name: String,
}

#[derive(Debug)]
struct ParsedPlan {
    title: Option<String>,
    next_steps: Option<String>,
    current_milestone: Option<String>,
}

impl SupervisorStartArgs {
    pub async fn run(self, repo: Option<&str>) -> Result<()> {
        let plan_path = self
            .plan_file
            .canonicalize()
            .with_context(|| format!("plan file does not exist: {}", self.plan_file.display()))?;

        let repo_root = resolve_repo_root(repo, &plan_path)
            .with_context(|| format!("failed to resolve repo root for {}", plan_path.display()))?;

        let plan = parse_and_validate_plan(&plan_path)?;
        let starting_milestone =
            resolve_starting_milestone(&plan_path, &plan, self.starting_milestone.as_deref())?;

        let command_plan = resolve_command_plan(&repo_root, &self)?;

        if self.dry_run {
            println!(
                "OK (dry-run)\n  plan: {}\n  title: {}\n  starting_milestone: {}\n  next_steps: {}\n  command: {}",
                plan_path.display(),
                plan.title.as_deref().unwrap_or("<missing #+TITLE>"),
                starting_milestone,
                plan.next_steps.as_deref().unwrap_or("<missing :next_steps:>"),
                command_plan.as_ref().map(|p| p.display()).unwrap_or_else(|| "<none>".into()),
            );
            return Ok(());
        }

        let session_id = new_session_id();
        let session_dir = supervisor_session_dir(&repo_root, &session_id);
        fs::create_dir_all(&session_dir)
            .with_context(|| format!("create session dir {}", session_dir.display()))?;

        let output_dir = repo_root.join(".ah").join("output");
        fs::create_dir_all(&output_dir)
            .with_context(|| format!("create output dir {}", output_dir.display()))?;
        let log_path = output_dir.join(format!("{session_id}.log"));

        let plan_rel = display_path_relative_to_repo(&repo_root, &plan_path);

        let (argv, harbor_info) = match command_plan.as_ref() {
            Some(plan) => {
                let (argv, harbor_info) = plan.to_argv(&repo_root)?;
                (Some(argv), harbor_info)
            }
            None => (None, None),
        };

        let mut session = SupervisorSession {
            supervisor_session_id: session_id.clone(),
            status: SessionStatus::Created,
            plan_file: plan_rel,
            repo_root: repo_root.display().to_string(),
            starting_milestone: starting_milestone.clone(),
            auto_advance: self.auto_advance,
            review_on_complete: self.review_on_complete,
            max_revisions: self.max_revisions,
            escalation_timeout: self.escalation_timeout,
            agent: self.agent,
            command_argv: argv,
            command_log: Some(display_path_relative_to_repo(&repo_root, &log_path)),
            child_pid: None,
            child_pgid: None,
            exit_code: None,
            supervisor_pid: None,
            harbor: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            finished_at: None,
        };

        session.harbor = harbor_info;

        let session_path = session_dir.join("session.json");
        let events_path = session_dir.join("events.jsonl");
        write_session(&session_path, &session)?;
        append_event(
            &events_path,
            "session_created",
            json!({ "starting_milestone": starting_milestone }),
        )?;

        if session.command_argv.is_none() {
            println!("Started supervisor session {session_id} (no command executed)");
            println!("Session state: {}", session_path.display());
            println!(
                "Log file (if/when a command is run): {}",
                log_path.display()
            );
            return Ok(());
        };

        println!("Started supervisor session {session_id}");
        println!("Log: {}", log_path.display());

        if self.detach {
            let supervisor_pid = spawn_supervisor_daemon(&repo_root, &session_id, &events_path)
                .context("spawn supervisor daemon")?;

            session.supervisor_pid = Some(supervisor_pid);
            session.status = SessionStatus::Running;
            session.updated_at = Utc::now();
            write_session(&session_path, &session)?;

            append_event(
                &events_path,
                "supervisor_detached",
                json!({ "pid": supervisor_pid }),
            )?;
            println!("Detached supervisor session {session_id} (pid={supervisor_pid})");
            return Ok(());
        }

        SupervisorRunSessionArgs {
            session_id: session_id.clone(),
        }
        .run(repo_root.to_str())
        .await?;

        Ok(())
    }
}

impl SupervisorRunSessionArgs {
    pub async fn run(self, repo: Option<&str>) -> Result<()> {
        let repo_root = resolve_repo_root(repo, &std::env::current_dir().context("get CWD")?)?;
        let session_dir = supervisor_session_dir(&repo_root, &self.session_id);
        let session_path = session_dir.join("session.json");
        let events_path = session_dir.join("events.jsonl");

        let mut session = read_session(&session_path)
            .with_context(|| format!("read session {}", session_path.display()))?;

        session.supervisor_pid = Some(std::process::id());
        session.updated_at = Utc::now();
        write_session(&session_path, &session)?;
        append_event(
            &events_path,
            "supervisor_started",
            json!({ "pid": session.supervisor_pid }),
        )?;

        let log_path = match session.command_log.as_deref() {
            Some(path) => resolve_optional_path(&repo_root, path)?,
            None => repo_root
                .join(".ah")
                .join("output")
                .join(format!("{}.log", session.supervisor_session_id)),
        };

        let argv = session.command_argv.clone().context("missing command argv in session.json")?;

        if argv.is_empty() {
            bail!("command argv is empty");
        }

        // Spawn child if needed.
        //
        // If a child PID already exists, do not respawn the command even if the PID is no longer
        // running: a previous run may have completed (or crashed) and should be handled as an
        // "orphaned completion" instead.
        let mut child = match session.child_pid {
            Some(pid) if is_pid_running(pid) => None,
            Some(_) => None,
            None => {
                fs::create_dir_all(log_path.parent().context("log path missing parent directory")?)
                    .with_context(|| format!("create log dir {}", log_path.display()))?;

                let mut log_file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(&log_path)
                    .with_context(|| format!("open log file {}", log_path.display()))?;

                writeln!(
                    log_file,
                    "[{}] supervisor_session_id={} starting command: {}",
                    Utc::now().to_rfc3339(),
                    session.supervisor_session_id,
                    argv.join(" ")
                )
                .ok();

                let mut cmd = Command::new(&argv[0]);
                cmd.args(&argv[1..])
                    .current_dir(&repo_root)
                    .env("AH_SUPERVISOR_SESSION_ID", &session.supervisor_session_id)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(
                        log_file.try_clone().context("clone log file handle for stdout")?,
                    ))
                    .stderr(Stdio::from(log_file));

                #[cfg(unix)]
                unsafe {
                    cmd.pre_exec(|| {
                        // Put the child into its own process group so we can signal/kill it safely.
                        if libc::setpgid(0, 0) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }

                let child = cmd.spawn().with_context(|| format!("spawn command: {}", argv[0]))?;

                let pid = child.id().context("child process has no PID")?;

                session.child_pid = Some(pid);
                #[cfg(unix)]
                {
                    session.child_pgid = Some(pid as i32);
                }
                session.status = SessionStatus::Running;
                session.updated_at = Utc::now();
                write_session(&session_path, &session)?;

                info!(
                    session_id = %session.supervisor_session_id,
                    pid = pid,
                    argv = ?argv,
                    "started supervisor child"
                );

                append_event(
                    &events_path,
                    "command_start",
                    json!({ "argv": argv, "log_path": log_path.display().to_string(), "pid": pid }),
                )?;

                Some(child)
            }
        };

        let mut cursor = EventCursor::new();
        let mut last_log_size = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        let mut last_harbor_trials: Option<u64> = None;
        let mut last_progress_at = Instant::now();
        let mut stall_reported = false;

        // Basic anti-halting: detect lack of output/progress and emit an evidence bundle.
        let stall_timeout = Duration::from_secs(15 * 60);

        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            let exited = if let Some(c) = child.as_mut() {
                tokio::select! {
                    exit = c.wait() => Some(exit.context("wait for child process")?),
                    _ = tick.tick() => None,
                }
            } else {
                tick.tick().await;
                None
            };

            // Handle periodic monitoring / interventions.
            let mut session_latest = read_session(&session_path).unwrap_or(session.clone());

            if let Some(exit) = exited {
                let exit_code = exit.code();
                let success = exit.success();

                session_latest.exit_code = exit_code;
                session_latest.updated_at = Utc::now();
                session_latest.finished_at = Some(Utc::now());
                session_latest.status = if success {
                    SessionStatus::Completed
                } else {
                    SessionStatus::Failed
                };
                write_session(&session_path, &session_latest)?;

                append_event(
                    &events_path,
                    "command_end",
                    json!({ "success": success, "exit_code": exit_code }),
                )?;

                if success {
                    println!(
                        "Completed (exit=0) session {}",
                        session_latest.supervisor_session_id
                    );
                } else {
                    println!(
                        "Failed (exit={}) session {}",
                        exit_code.map(|c| c.to_string()).unwrap_or_else(|| "<signal>".into()),
                        session_latest.supervisor_session_id
                    );
                }

                break;
            }

            if child.is_none()
                && session_latest.child_pid.is_some()
                && !session_latest.child_pid.map(is_pid_running).unwrap_or(false)
                && session_latest.status == SessionStatus::Running
            {
                // We are not the parent of the child process (adopted session), so we cannot
                // reliably obtain an exit code. Mark as completed with an unknown exit code.
                session_latest.updated_at = Utc::now();
                session_latest.finished_at = Some(Utc::now());
                session_latest.status = SessionStatus::Completed;
                write_session(&session_path, &session_latest)?;
                append_event(
                    &events_path,
                    "command_end_orphaned",
                    json!({ "pid": session_latest.child_pid }),
                )
                .ok();
                println!(
                    "Completed (exit=unknown) session {}",
                    session_latest.supervisor_session_id
                );
                break;
            }

            // Apply pending intervention events.
            if let Err(e) = apply_interventions(
                &repo_root,
                &events_path,
                &mut cursor,
                &mut session_latest,
                &session_path,
            )
            .await
            {
                warn!(error = %e, "failed to apply interventions");
            }

            // Progress tracking: Harbor job summary.
            if let Some(harbor) = session_latest.harbor.as_ref() {
                if let Ok(summary) = load_harbor_job_summary(&repo_root, harbor) {
                    let n_trials = summary.n_trials;
                    if n_trials.is_some() && n_trials != last_harbor_trials {
                        last_harbor_trials = n_trials;
                        last_progress_at = Instant::now();
                        stall_reported = false;
                        let _ = append_event(
                            &events_path,
                            "harbor_progress",
                            json!({
                                "n_trials": summary.n_trials,
                                "n_errors": summary.n_errors,
                                "mean": summary.mean,
                                "passed": summary.passed,
                                "failed": summary.failed,
                                "finished_at": summary.finished_at,
                            }),
                        );
                    }
                }
            }

            // Progress tracking: command log growth.
            if let Ok(meta) = fs::metadata(&log_path) {
                let size = meta.len();
                if size > last_log_size {
                    last_log_size = size;
                    last_progress_at = Instant::now();
                    stall_reported = false;
                }
            }

            // Basic stall detection.
            if !stall_reported
                && session_latest.status == SessionStatus::Running
                && Instant::now().duration_since(last_progress_at) > stall_timeout
                && session_latest.child_pid.map(is_pid_running).unwrap_or(false)
            {
                stall_reported = true;
                if let Ok(bundle) = write_stall_evidence_bundle(
                    &repo_root,
                    &session_latest.supervisor_session_id,
                    &log_path,
                    session_latest.harbor.as_ref(),
                ) {
                    let _ = append_event(
                        &events_path,
                        "stall_detected",
                        json!({
                            "no_progress_for_secs": stall_timeout.as_secs(),
                            "evidence_dir": bundle.display().to_string(),
                        }),
                    );
                    warn!(
                        session_id = %session_latest.supervisor_session_id,
                        evidence_dir = %bundle.display(),
                        "no progress detected for {}s; wrote evidence bundle",
                        stall_timeout.as_secs()
                    );
                }
            }
        }

        Ok(())
    }
}

impl SupervisorStatusArgs {
    pub async fn run(self, repo: Option<&str>) -> Result<()> {
        let repo_root = resolve_repo_root(repo, &std::env::current_dir().context("get CWD")?)?;
        let session_dir = supervisor_session_dir(&repo_root, &self.session_id);
        let session_path = session_dir.join("session.json");
        let events_path = session_dir.join("events.jsonl");

        let session = read_session(&session_path)
            .with_context(|| format!("read session {}", session_path.display()))?;

        let plan_path = resolve_plan_path(&repo_root, &session.plan_file)?;
        let plan = parse_and_validate_plan(&plan_path).ok();
        let log_path = session
            .command_log
            .as_deref()
            .and_then(|p| resolve_optional_path(&repo_root, p).ok());

        let child_running = session.child_pid.map(is_pid_running).unwrap_or(false);
        let supervisor_running = session.supervisor_pid.map(is_pid_running).unwrap_or(false);

        let mut report = json!({
            "supervisor_session_id": session.supervisor_session_id,
            "status": session.status,
            "plan_file": session.plan_file,
            "starting_milestone": session.starting_milestone,
            "auto_advance": session.auto_advance,
            "review_on_complete": session.review_on_complete,
            "max_revisions": session.max_revisions,
            "escalation_timeout": session.escalation_timeout,
            "agent": session.agent,
            "command_argv": session.command_argv,
            "supervisor_pid": session.supervisor_pid,
            "supervisor_running": supervisor_running,
            "child_pid": session.child_pid,
            "child_pgid": session.child_pgid,
            "child_running": child_running,
            "exit_code": session.exit_code,
            "created_at": session.created_at,
            "updated_at": session.updated_at,
            "finished_at": session.finished_at,
        });

        if let Some(plan) = plan.as_ref() {
            report["plan"] = json!({
                "title": plan.title,
                "current_milestone": plan.current_milestone,
                "next_steps": plan.next_steps,
            });
        }

        if self.verbose {
            report["events_tail"] = json!(read_events_tail(&events_path, 50).unwrap_or_default());

            if let Some(path) = &log_path {
                report["log_tail"] =
                    json!(tail_file_lines(path, 50, 256 * 1024).unwrap_or_default());
                report["log_path"] = json!(path.display().to_string());
                report["log_size_bytes"] = json!(fs::metadata(path).map(|m| m.len()).unwrap_or(0));
            }
        }

        if let Some(harbor) = &session.harbor {
            let summary = load_harbor_job_summary(&repo_root, harbor).ok();
            report["harbor"] = json!({
                "harbor_bin": harbor.harbor_bin,
                "harbor_config": harbor.harbor_config,
                "jobs_dir": harbor.jobs_dir,
                "job_name": harbor.job_name,
                "job_dir": harbor_job_dir(&repo_root, harbor).display().to_string(),
                "summary": summary,
            });
        }

        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }

        println!("Supervisor session: {}", self.session_id);
        println!("Status: {:?}", session.status);
        println!("Plan: {}", plan_path.display());
        if let Some(plan) = plan.as_ref() {
            if let Some(m) = plan.current_milestone.as_deref() {
                println!("Current milestone: {m}");
            }
            if let Some(ns) = plan.next_steps.as_deref() {
                println!("Next steps: {ns}");
            }
        }
        if let Some(pid) = session.child_pid {
            println!("Child PID: {pid} (running={child_running})");
        }
        if let Some(path) = log_path {
            println!("Log: {}", path.display());
        }
        if let Some(harbor) = &session.harbor {
            if let Ok(summary) = load_harbor_job_summary(&repo_root, harbor) {
                if let Some(mean) = summary.mean {
                    println!("Harbor mean: {mean:.4}");
                }
                if let (Some(passed), Some(failed)) = (summary.passed, summary.failed) {
                    println!("Harbor outcomes: passed={passed} failed={failed}");
                }
                if let Some(n_errors) = summary.n_errors {
                    if n_errors > 0 {
                        println!("Harbor infra errors: {n_errors}");
                    }
                }
            }
        }
        if self.verbose {
            let tail = read_events_tail(&events_path, 10).unwrap_or_default();
            if !tail.is_empty() {
                println!("\nRecent events:");
                for line in tail {
                    println!("  {line}");
                }
            }
        }

        Ok(())
    }
}

impl SupervisorInterveneArgs {
    pub async fn run(self, repo: Option<&str>) -> Result<()> {
        let repo_root = resolve_repo_root(repo, &std::env::current_dir().context("get CWD")?)?;
        let session_dir = supervisor_session_dir(&repo_root, &self.session_id);
        let session_path = session_dir.join("session.json");
        let events_path = session_dir.join("events.jsonl");

        let mut session = read_session(&session_path)
            .with_context(|| format!("read session {}", session_path.display()))?;

        let supervisor_running = session.supervisor_pid.map(is_pid_running).unwrap_or(false);

        let mut any_action = false;

        if let Some(message) = self.message {
            append_event(
                &events_path,
                "inject_guidance",
                json!({ "message": message }),
            )?;
            any_action = true;
        }
        if self.advance {
            append_event(&events_path, "advance", json!({}))?;
            any_action = true;
        }
        if self.revise {
            append_event(&events_path, "revise", json!({}))?;
            any_action = true;
        }
        if self.escalate {
            append_event(&events_path, "escalate", json!({}))?;
            any_action = true;
        }

        if self.pause {
            any_action = true;
            if supervisor_running {
                append_event(&events_path, "pause_requested", json!({}))?;
            } else {
                apply_pause_now(&mut session, &session_path, &events_path)?;
            }
        }

        if self.resume {
            any_action = true;
            if supervisor_running {
                append_event(&events_path, "resume_requested", json!({}))?;
            } else {
                apply_resume_now(&mut session, &session_path, &events_path)?;
            }
        }

        if !any_action {
            bail!("no intervention action specified (try --message, --pause, --resume, etc.)");
        }

        println!("OK: recorded intervention for {}", self.session_id);
        Ok(())
    }
}

fn new_session_id() -> String {
    format!("sup-{}", Uuid::new_v4().simple())
}

#[derive(Debug, Clone)]
enum CommandPlan {
    Raw {
        command: String,
    },
    Harbor {
        harbor_bin: PathBuf,
        config_path: PathBuf,
    },
}

impl CommandPlan {
    fn display(&self) -> String {
        match self {
            Self::Raw { command } => command.clone(),
            Self::Harbor {
                harbor_bin,
                config_path,
            } => format!(
                "{} run --config {}",
                harbor_bin.display(),
                config_path.display()
            ),
        }
    }

    fn to_argv(&self, repo_root: &Path) -> Result<(Vec<String>, Option<HarborRunInfo>)> {
        match self {
            Self::Raw { command } => {
                let argv = shell_words::split(command)
                    .with_context(|| format!("failed to parse --command: {command:?}"))?;
                if argv.is_empty() {
                    bail!("--command produced an empty argv");
                }
                Ok((argv, None))
            }
            Self::Harbor {
                harbor_bin,
                config_path,
            } => {
                let harbor_bin = resolve_executable(repo_root, harbor_bin);
                let config_path = resolve_path_under_repo(repo_root, config_path);

                let cfg_info = read_harbor_config(&config_path)?;
                let argv = vec![
                    harbor_bin.display().to_string(),
                    "run".to_string(),
                    "--config".to_string(),
                    config_path.display().to_string(),
                ];

                Ok((
                    argv,
                    Some(HarborRunInfo {
                        harbor_bin: display_path_relative_to_repo(repo_root, &harbor_bin),
                        harbor_config: display_path_relative_to_repo(repo_root, &config_path),
                        jobs_dir: cfg_info.jobs_dir,
                        job_name: cfg_info.job_name,
                    }),
                ))
            }
        }
    }
}

fn supervisor_session_dir(repo_root: &Path, session_id: &str) -> PathBuf {
    repo_root.join(".ah").join("supervisor").join(session_id)
}

fn resolve_command_plan(
    _repo_root: &Path,
    args: &SupervisorStartArgs,
) -> Result<Option<CommandPlan>> {
    if let Some(command) = args.command.as_deref() {
        return Ok(Some(CommandPlan::Raw {
            command: command.to_string(),
        }));
    }
    if let Some(cfg) = args.harbor_config.as_ref() {
        return Ok(Some(CommandPlan::Harbor {
            harbor_bin: args.harbor_bin.clone(),
            config_path: cfg.clone(),
        }));
    }
    Ok(None)
}

fn resolve_repo_root(repo: Option<&str>, path_hint: &Path) -> Result<PathBuf> {
    if let Some(repo) = repo {
        return PathBuf::from(repo)
            .canonicalize()
            .with_context(|| format!("canonicalize --repo {}", repo));
    }

    VcsRepo::new(path_hint)
        .map(|r| r.root().to_path_buf())
        .map_err(|e| anyhow::anyhow!(e))
}

fn parse_and_validate_plan(plan_path: &Path) -> Result<ParsedPlan> {
    let content =
        fs::read_to_string(plan_path).with_context(|| format!("read {}", plan_path.display()))?;

    let status_file = StatusFile::parse(&content, plan_path)?;
    let lint = rules::lint(&status_file, plan_path, false, false);
    if !lint.errors.is_empty() {
        let mut msg = format!(
            "plan file failed linting with {} error(s):",
            lint.errors.len()
        );
        for e in lint.errors.iter().take(20) {
            let line = e.line.map(|l| format!("line {l}: ")).unwrap_or_default();
            msg.push_str(&format!("\n  - {line}{}", e.message));
        }
        if lint.errors.len() > 20 {
            msg.push_str("\n  - (more errors omitted)");
        }
        bail!(msg);
    }

    let title = status_file.title.clone();
    let doc = status_file.find_section("Document");
    let next_steps = doc.and_then(|s| s.properties.get("next_steps")).map(|p| p.value.clone());
    let current_milestone =
        doc.and_then(|s| s.properties.get("current_milestone")).map(|p| p.value.clone());
    Ok(ParsedPlan {
        title,
        next_steps,
        current_milestone,
    })
}

fn resolve_starting_milestone(
    plan_path: &Path,
    plan: &ParsedPlan,
    override_id: Option<&str>,
) -> Result<String> {
    if let Some(id) = override_id {
        ensure_milestone_exists(plan_path, id)?;
        return Ok(id.to_string());
    }

    if let Some(id) = plan.current_milestone.as_deref() {
        if milestone_exists(plan_path, id)? {
            return Ok(id.to_string());
        }
    }

    first_incomplete_milestone(plan_path)
}

fn first_incomplete_milestone(plan_path: &Path) -> Result<String> {
    let content =
        fs::read_to_string(plan_path).with_context(|| format!("read {}", plan_path.display()))?;
    let status_file = StatusFile::parse(&content, plan_path)?;
    let milestones =
        status_file.find_section("Milestones").context("missing * Milestones section")?;

    for milestone in &milestones.subsections {
        let id = milestone_id_from_title(&milestone.title);
        let status = milestone
            .properties
            .get("status")
            .map(|p| p.value.as_str())
            .unwrap_or("planned");
        if status != "completed" {
            if let Some(id) = id {
                return Ok(id);
            }
        }
    }

    bail!("no incomplete milestones found in {}", plan_path.display());
}

fn milestone_id_from_title(title: &str) -> Option<String> {
    // Typical format: "M0: Something"
    let trimmed = title.trim();
    let mut parts = trimmed.splitn(2, ':');
    let first = parts.next()?.trim();
    if first.starts_with('M') && first[1..].chars().all(|c| c.is_ascii_digit()) {
        return Some(first.to_string());
    }
    None
}

fn milestone_exists(plan_path: &Path, milestone_id: &str) -> Result<bool> {
    let content =
        fs::read_to_string(plan_path).with_context(|| format!("read {}", plan_path.display()))?;
    let status_file = StatusFile::parse(&content, plan_path)?;
    let milestones = match status_file.find_section("Milestones") {
        Some(m) => m,
        None => return Ok(false),
    };

    Ok(milestones
        .subsections
        .iter()
        .any(|m| milestone_id_from_title(&m.title).as_deref() == Some(milestone_id)))
}

fn ensure_milestone_exists(plan_path: &Path, milestone_id: &str) -> Result<()> {
    if milestone_exists(plan_path, milestone_id)? {
        return Ok(());
    }
    bail!(
        "milestone {milestone_id} not found in {}",
        plan_path.display()
    );
}

fn write_session(path: &Path, session: &SupervisorSession) -> Result<()> {
    let parent = path.parent().context("session path missing parent")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("create session parent dir {}", parent.display()))?;

    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create temp file in {}", parent.display()))?;
    serde_json::to_writer_pretty(&mut tmp, session).context("serialize session")?;
    tmp.flush().ok();
    tmp.persist(path)
        .map_err(|e| anyhow::anyhow!(e))
        .with_context(|| format!("persist session to {}", path.display()))?;
    Ok(())
}

fn read_session(path: &Path) -> Result<SupervisorSession> {
    let data = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&data).context("parse session.json")
}

fn append_event(events_path: &Path, kind: &str, data: serde_json::Value) -> Result<()> {
    if let Some(parent) = events_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create events dir {}", parent.display()))?;
    }
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(events_path)
        .with_context(|| format!("open {}", events_path.display()))?;

    let event = json!({
        "ts": Utc::now(),
        "kind": kind,
        "data": data,
    });
    writeln!(f, "{}", serde_json::to_string(&event)?).ok();
    Ok(())
}

fn read_events_tail(events_path: &Path, max_lines: usize) -> Result<Vec<String>> {
    if !events_path.exists() {
        return Ok(Vec::new());
    }
    tail_file_lines(events_path, max_lines, 256 * 1024)
}

fn tail_file_lines(path: &Path, max_lines: usize, max_bytes: usize) -> Result<Vec<String>> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let read_len = std::cmp::min(len, max_bytes as u64);

    if read_len == 0 {
        return Ok(Vec::new());
    }

    if read_len < len {
        file.seek(SeekFrom::End(-(read_len as i64)))
            .with_context(|| format!("seek {}", path.display()))?;
    }

    let mut buf = vec![0u8; read_len as usize];
    file.read_exact(&mut buf).with_context(|| format!("read {}", path.display()))?;

    let mut text = String::from_utf8_lossy(&buf).to_string();
    if read_len < len {
        if let Some(pos) = text.find('\n') {
            text = text[(pos + 1)..].to_string();
        } else {
            text.clear();
        }
    }

    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.len() > max_lines {
        lines = lines.split_off(lines.len() - max_lines);
    }
    Ok(lines)
}

fn display_path_relative_to_repo(repo_root: &Path, path: &Path) -> String {
    path.strip_prefix(repo_root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

fn resolve_plan_path(repo_root: &Path, stored: &str) -> Result<PathBuf> {
    resolve_optional_path(repo_root, stored)
}

fn resolve_optional_path(repo_root: &Path, stored: &str) -> Result<PathBuf> {
    let p = PathBuf::from(stored);
    if p.is_absolute() {
        return Ok(p);
    }
    Ok(repo_root.join(p))
}

fn spawn_supervisor_daemon(repo_root: &Path, session_id: &str, events_path: &Path) -> Result<u32> {
    let exe = std::env::current_exe().context("get current exe")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.current_dir(repo_root)
        .arg("supervisor")
        .arg("run-session")
        .arg(session_id)
        .stdin(Stdio::null());

    let output_dir = repo_root.join(".ah").join("output");
    fs::create_dir_all(&output_dir)
        .with_context(|| format!("create output dir {}", output_dir.display()))?;
    let supervisor_log_path = output_dir.join(format!("{session_id}.supervisor.log"));
    let log_file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&supervisor_log_path)
        .with_context(|| format!("open {}", supervisor_log_path.display()))?;

    cmd.stdout(Stdio::from(
        log_file.try_clone().context("clone supervisor log handle for stdout")?,
    ))
    .stderr(Stdio::from(log_file));

    let child = cmd.spawn().context("spawn supervisor daemon")?;
    append_event(
        events_path,
        "supervisor_spawned",
        json!({ "pid": child.id(), "log": supervisor_log_path.display().to_string() }),
    )
    .ok();
    Ok(child.id())
}

struct EventCursor {
    offset: u64,
}

impl EventCursor {
    fn new() -> Self {
        Self { offset: 0 }
    }
}

#[derive(Debug, Deserialize)]
struct SessionEvent {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    _data: serde_json::Value,
}

async fn apply_interventions(
    _repo_root: &Path,
    events_path: &Path,
    cursor: &mut EventCursor,
    session: &mut SupervisorSession,
    session_path: &Path,
) -> Result<()> {
    let events = read_new_events(events_path, cursor)?;
    for ev in events {
        match ev.kind.as_str() {
            "pause_requested" | "pause" => {
                apply_pause_now(session, session_path, events_path)?;
            }
            "resume_requested" | "resume" => {
                apply_resume_now(session, session_path, events_path)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_new_events(events_path: &Path, cursor: &mut EventCursor) -> Result<Vec<SessionEvent>> {
    if !events_path.exists() {
        return Ok(Vec::new());
    }

    let mut f = fs::File::open(events_path)
        .with_context(|| format!("open events {}", events_path.display()))?;
    f.seek(SeekFrom::Start(cursor.offset))
        .with_context(|| format!("seek events {}", events_path.display()))?;

    let mut buf = String::new();
    f.read_to_string(&mut buf)
        .with_context(|| format!("read events {}", events_path.display()))?;
    cursor.offset = f.stream_position().unwrap_or(cursor.offset);

    let mut out = Vec::new();
    for line in buf.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionEvent>(line) {
            Ok(ev) => out.push(ev),
            Err(_) => continue,
        }
    }
    Ok(out)
}

fn apply_pause_now(
    session: &mut SupervisorSession,
    session_path: &Path,
    events_path: &Path,
) -> Result<()> {
    if session.status != SessionStatus::Running {
        warn!("session is not running; cannot pause");
        return Ok(());
    }
    let Some(pid) = session.child_pid else {
        warn!("no child PID recorded; cannot pause");
        return Ok(());
    };

    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let target = session.child_pgid.unwrap_or(pid as i32);
        // Negative PID targets the process group on Unix.
        kill(Pid::from_raw(-target), Signal::SIGSTOP)
            .or_else(|_| kill(Pid::from_raw(pid as i32), Signal::SIGSTOP))
            .with_context(|| format!("SIGSTOP pid={pid} pgid={target}"))?;
        session.status = SessionStatus::Paused;
        session.updated_at = Utc::now();
        write_session(session_path, session)?;
        append_event(
            events_path,
            "pause_applied",
            json!({ "pid": pid, "pgid": target }),
        )
        .ok();
        Ok(())
    }

    #[cfg(not(unix))]
    {
        warn!("pause is not supported on this platform");
        Ok(())
    }
}

fn apply_resume_now(
    session: &mut SupervisorSession,
    session_path: &Path,
    events_path: &Path,
) -> Result<()> {
    if session.status != SessionStatus::Paused {
        warn!("session is not paused; cannot resume");
        return Ok(());
    }
    let Some(pid) = session.child_pid else {
        warn!("no child PID recorded; cannot resume");
        return Ok(());
    };

    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let target = session.child_pgid.unwrap_or(pid as i32);
        kill(Pid::from_raw(-target), Signal::SIGCONT)
            .or_else(|_| kill(Pid::from_raw(pid as i32), Signal::SIGCONT))
            .with_context(|| format!("SIGCONT pid={pid} pgid={target}"))?;
        session.status = SessionStatus::Running;
        session.updated_at = Utc::now();
        write_session(session_path, session)?;
        append_event(
            events_path,
            "resume_applied",
            json!({ "pid": pid, "pgid": target }),
        )
        .ok();
        Ok(())
    }

    #[cfg(not(unix))]
    {
        warn!("resume is not supported on this platform");
        Ok(())
    }
}

fn write_stall_evidence_bundle(
    repo_root: &Path,
    session_id: &str,
    log_path: &Path,
    harbor: Option<&HarborRunInfo>,
) -> Result<PathBuf> {
    let base = repo_root.join(".ah").join("diagnostics").join(session_id);
    let ts = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let dir = base.join(ts);
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;

    // Log tail.
    let tail = tail_file_lines(log_path, 200, 512 * 1024).unwrap_or_default();
    fs::write(dir.join("command-log-tail.txt"), tail.join("\n"))
        .with_context(|| "write command-log-tail.txt")?;

    // Best-effort ps snapshot.
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("ps")
            .arg("-eo")
            .arg("pid,ppid,pgid,stat,etime,cmd")
            .output()
        {
            let mut text = String::new();
            text.push_str(&String::from_utf8_lossy(&out.stdout));
            if !out.stderr.is_empty() {
                text.push_str("\n# stderr:\n");
                text.push_str(&String::from_utf8_lossy(&out.stderr));
            }
            let _ = fs::write(dir.join("ps.txt"), text);
        }
    }

    // Harbor pointers (copy result.json if present).
    if let Some(h) = harbor {
        let job_dir = harbor_job_dir(repo_root, h);
        let _ = fs::write(
            dir.join("harbor-job-dir.txt"),
            job_dir.display().to_string(),
        );
        let result = job_dir.join("result.json");
        if result.exists() {
            let _ = fs::copy(&result, dir.join("harbor-result.json"));
        }
    }

    Ok(dir)
}

#[cfg(unix)]
fn is_pid_running(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(code) if code == libc::ESRCH => false,
        Some(code) if code == libc::EPERM => true,
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_pid_running(_pid: u32) -> bool {
    false
}

fn resolve_path_under_repo(repo_root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    repo_root.join(path)
}

fn resolve_executable(repo_root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    // Allow plain command names like `harbor` or `true` to resolve via PATH.
    if path.components().count() == 1 {
        return path.to_path_buf();
    }
    repo_root.join(path)
}

#[derive(Debug, Deserialize)]
struct HarborConfig {
    job_name: String,
    #[serde(default = "default_jobs_dir")]
    jobs_dir: String,
}

fn default_jobs_dir() -> String {
    "jobs".to_string()
}

fn read_harbor_config(path: &Path) -> Result<HarborConfig> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse Harbor config {}", path.display()))
}

fn harbor_job_dir(repo_root: &Path, harbor: &HarborRunInfo) -> PathBuf {
    let jobs_dir = PathBuf::from(&harbor.jobs_dir);
    let jobs_dir = if jobs_dir.is_absolute() {
        jobs_dir
    } else {
        repo_root.join(jobs_dir)
    };
    jobs_dir.join(&harbor.job_name)
}

#[derive(Debug, Serialize)]
struct HarborJobSummary {
    job_dir: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    mean: Option<f64>,
    n_trials: Option<u64>,
    n_errors: Option<u64>,
    passed: Option<usize>,
    failed: Option<usize>,
}

fn load_harbor_job_summary(repo_root: &Path, harbor: &HarborRunInfo) -> Result<HarborJobSummary> {
    let job_dir = harbor_job_dir(repo_root, harbor);
    let result_path = job_dir.join("result.json");
    let config_path = job_dir.join("config.json");

    if !result_path.exists() {
        bail!("missing {}", result_path.display());
    }

    let result: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&result_path)
            .with_context(|| format!("read {}", result_path.display()))?,
    )
    .with_context(|| format!("parse {}", result_path.display()))?;

    let _cfg: Option<serde_json::Value> = if config_path.exists() {
        serde_json::from_str(
            &fs::read_to_string(&config_path)
                .with_context(|| format!("read {}", config_path.display()))?,
        )
        .ok()
    } else {
        None
    };

    let started_at = result.get("started_at").and_then(|v| v.as_str()).map(|s| s.to_string());
    let finished_at = result.get("finished_at").and_then(|v| v.as_str()).map(|s| s.to_string());

    let stats = result.get("stats").and_then(|v| v.as_object());
    let evals = stats.and_then(|s| s.get("evals")).and_then(|v| v.as_object());
    let (eval_key, eval_stats) = evals
        .and_then(|m| m.iter().next())
        .map(|(k, v)| (k.clone(), v.clone()))
        .unwrap_or_else(|| ("".to_string(), serde_json::Value::Null));

    let mean = eval_stats
        .get("metrics")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|m| m.get("mean"))
        .and_then(|v| v.as_f64());

    let n_trials = eval_stats.get("n_trials").and_then(|v| v.as_u64());
    let n_errors = eval_stats.get("n_errors").and_then(|v| v.as_u64());

    let reward_stats = eval_stats
        .get("reward_stats")
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("reward"))
        .and_then(|v| v.as_object());

    let passed = reward_stats
        .and_then(|r| r.get("1.0"))
        .and_then(|v| v.as_array())
        .map(|a| a.len());
    let failed = reward_stats
        .and_then(|r| r.get("0.0"))
        .and_then(|v| v.as_array())
        .map(|a| a.len());

    if eval_key.is_empty() {
        warn!("Harbor result missing stats.evals; summary will be partial");
    }

    Ok(HarborJobSummary {
        job_dir: job_dir.display().to_string(),
        started_at,
        finished_at,
        mean,
        n_trials,
        n_errors,
        passed,
        failed,
    })
}
