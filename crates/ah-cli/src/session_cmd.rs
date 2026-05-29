// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use ah_rest_api_contract::SessionLogsResponse;
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateSessionMomentRequest, FilterQuery, ListSessionFilesQuery,
    ListSessionFsSnapshotsQuery, SessionBranchFromMomentRequest, SessionBranchRequest,
    SessionFileDiffQuery, SessionPromptRequest, SessionRecordingQuery, SessionSeekRequest,
    SessionSummarizeRequest,
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{
    RestTargetArgs, encode_path_segment_path, print_json, print_json_value, write_stdout,
    write_stdout_line,
};

#[derive(Subcommand)]
pub enum SessionCommands {
    /// List sessions from the REST server.
    List(SessionListArgs),
    /// Show one session from the REST server.
    Show(SessionShowArgs),
    /// Alias for `show`.
    Get(SessionShowArgs),
    /// Tail or fetch session logs.
    Logs(SessionLogsArgs),
    /// Alias for `logs`.
    Tail(SessionLogsArgs),
    /// Send a prompt to an existing REST session.
    Prompt(SessionPromptArgs),
    /// Pause a REST session.
    Pause(SessionControlArgs),
    /// Resume a REST session.
    Resume(SessionResumeArgs),
    /// Gracefully stop a REST session.
    Stop(SessionControlArgs),
    /// Force-cancel a REST session.
    Cancel(SessionControlArgs),
    /// List files modified in a session.
    Files(SessionFilesArgs),
    /// Preview one file from a session snapshot.
    File(SessionFileArgs),
    /// Show a whole-session or per-file diff.
    Diff(SessionDiffArgs),
    /// Get the session timeline.
    Timeline(SessionIdArgs),
    /// List session filesystem snapshots.
    Snapshots(SessionSnapshotsArgs),
    /// Create a manual session filesystem snapshot.
    Snapshot(SessionSnapshotCreateArgs),
    /// Create a manual session moment.
    Moment(SessionMomentCreateArgs),
    /// Seek to a read-only time-travel view.
    Seek(SessionSeekArgs),
    /// Fork a session from a persisted snapshot or moment.
    Branch(SessionBranchArgs),
    /// Fork a session from a timestamp, moment, or snapshot.
    #[command(name = "branch-from-session")]
    BranchFromSession(SessionBranchFromSessionArgs),
    /// List child branches in the session DAG.
    Branches(SessionIdArgs),
    /// Generate a lightweight summary for the session.
    Summarize(SessionSummarizeArgs),
    /// Download durable session recording data.
    Recording(SessionRecordingArgs),
    /// Export an AHR recording to a native agent session file.
    Export(ExportArgs),
    /// Import a native agent session file into AHR format.
    Import(ImportArgs),
    /// Local AHR resume placeholder retained under an explicit name.
    #[command(name = "resume-ahr")]
    ResumeAhr(ResumeAhrArgs),
}

#[derive(Args)]
pub struct SessionListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long)]
    pub agent: Option<String>,
    #[arg(long = "project-id")]
    pub project_id: Option<String>,
    #[arg(long = "tenant-id")]
    pub tenant_id: Option<String>,
    #[arg(long = "task")]
    pub task_id: Option<String>,
}

#[derive(Args, Clone)]
pub struct SessionShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
}

#[derive(Args, Clone)]
pub struct SessionControlArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Args, Clone)]
pub struct SessionResumeArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    /// Optional message to send after resuming. Planned server-side behavior:
    /// the current endpoint only resumes; use `ah session prompt` for a message.
    #[arg(long)]
    pub message: Option<String>,
}

#[derive(Args, Clone)]
pub struct SessionIdArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
}

#[derive(Args, Clone)]
pub struct SessionLogsArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub tail: Option<u32>,
    #[arg(short = 'f', long)]
    pub follow: bool,
}

#[derive(Args)]
pub struct SessionPromptArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long = "message", conflicts_with = "message_file")]
    pub message: Option<String>,
    #[arg(long = "message-file", conflicts_with = "message")]
    pub message_file: Option<PathBuf>,
}

#[derive(Args)]
pub struct SessionFilesArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long)]
    pub path: Option<String>,
    #[arg(long = "snapshot")]
    pub snapshot_id: Option<String>,
    #[arg(long)]
    pub page: Option<usize>,
    #[arg(long = "per-page")]
    pub per_page: Option<usize>,
}

#[derive(Args)]
pub struct SessionFileArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    pub path: String,
    #[arg(long = "snapshot")]
    pub snapshot_id: Option<String>,
}

#[derive(Args)]
pub struct SessionDiffArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    pub path: Option<String>,
    #[arg(long = "snapshot")]
    pub snapshot_id: Option<String>,
    #[arg(long)]
    pub context: Option<usize>,
}

#[derive(Args)]
pub struct SessionSnapshotsArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub branchable: Option<bool>,
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Args)]
pub struct SessionSnapshotCreateArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub label: Option<String>,
    #[arg(long)]
    pub description: Option<String>,
}

#[derive(Args)]
pub struct SessionMomentCreateArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub label: Option<String>,
    #[arg(long)]
    pub description: Option<String>,
    #[arg(long = "type")]
    pub type_: Option<String>,
}

#[derive(Args)]
pub struct SessionSeekArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub ts: Option<f64>,
    #[arg(long = "fs-snapshot")]
    pub fs_snapshot_id: Option<String>,
    #[arg(long = "snapshot")]
    pub snapshot_id: Option<String>,
    #[arg(long = "moment")]
    pub moment_id: Option<String>,
    #[arg(long = "mount-readonly")]
    pub mount_readonly: Option<bool>,
    #[arg(long = "pause-player")]
    pub pause_player: Option<bool>,
}

#[derive(Args)]
pub struct SessionBranchArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long = "snapshot")]
    pub snapshot_id: Option<String>,
    #[arg(long = "moment")]
    pub moment_id: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "message")]
    pub injected_message: Option<String>,
}

#[derive(Args)]
pub struct SessionBranchFromSessionArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long = "ts")]
    pub from_ts: Option<f64>,
    #[arg(long = "fs-snapshot")]
    pub fs_snapshot_id: Option<String>,
    #[arg(long = "snapshot")]
    pub snapshot_id: Option<String>,
    #[arg(long = "moment")]
    pub moment_id: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "message")]
    pub injected_message: Option<String>,
    #[arg(long = "auto-summarize")]
    pub auto_summarize: Option<bool>,
}

#[derive(Args)]
pub struct SessionSummarizeArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub prompt: Option<String>,
    #[arg(long = "max-length")]
    pub max_length: Option<usize>,
    #[arg(long)]
    pub style: Option<String>,
}

#[derive(Args)]
pub struct SessionRecordingArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long = "start-time")]
    pub start_time: Option<f64>,
    #[arg(long = "end-time")]
    pub end_time: Option<f64>,
}

#[derive(Args)]
pub struct ExportArgs {
    /// Path to the AHR file to export from.
    pub ahr_file: PathBuf,
    /// Target agent format.
    #[arg(long, value_parser = ["claude-code", "codex", "opencode", "goose"])]
    pub format: String,
    /// Output file path (default: stdout or auto-generated).
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Args)]
pub struct ImportArgs {
    /// Path to the native session file to import.
    pub session_file: PathBuf,
    /// Agent type (auto-detected if omitted).
    #[arg(long)]
    pub agent: Option<String>,
    /// Output AHR file path.
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Args)]
pub struct ResumeAhrArgs {
    /// Path to the AHR file containing the session to resume.
    pub ahr_file: PathBuf,
    /// Agent to resume in (may differ from original).
    #[arg(long, value_parser = ["claude-code", "codex", "opencode", "goose"])]
    pub agent: String,
    /// Prompt to send after resuming.
    #[arg(long)]
    pub prompt: Option<String>,
}

pub async fn handle_session_command(
    cmd: SessionCommands,
    config: &Config,
    json: bool,
) -> Result<()> {
    match cmd {
        SessionCommands::List(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .list_sessions(Some(&FilterQuery {
                    status: args.status,
                    agent: args.agent,
                    project_id: args.project_id,
                    tenant_id: args.tenant_id,
                    task_id: args.task_id,
                }))
                .await?;
            if json {
                print_json(&response)
            } else {
                for session in response.items {
                    write_stdout_line(format!("{}\t{:?}", session.id, session.status))?;
                }
                Ok(())
            }
        }
        SessionCommands::Show(args) | SessionCommands::Get(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target.rest_client().get_session(&args.session_id).await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(format!("{}\t{:?}", response.id, response.status))
            }
        }
        SessionCommands::Logs(args) | SessionCommands::Tail(args) => {
            if args.follow {
                follow_session_logs(config, json, args).await
            } else {
                let response = fetch_session_logs(config, &args, args.tail, None).await?;
                print_session_logs_response(json, response)
            }
        }
        SessionCommands::Prompt(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let prompt = read_prompt(args.message, args.message_file.as_ref())?;
            let response = target
                .rest_client()
                .prompt_session(&args.session_id, &SessionPromptRequest { prompt })
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(if response.accepted {
                    "accepted"
                } else {
                    "rejected"
                })
            }
        }
        SessionCommands::Pause(args) => post_session_control(config, json, args, "pause").await,
        SessionCommands::Stop(args) => post_session_control(config, json, args, "stop").await,
        SessionCommands::Cancel(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response =
                target.delete_empty_ok(&format!("/api/v1/sessions/{}", args.session_id)).await?;
            if json {
                print_json_value(response)
            } else {
                write_stdout_line(format!("cancelled {}", args.session_id))
            }
        }
        SessionCommands::Resume(args) => {
            if args.message.is_some() {
                bail!(
                    "session resume --message is planned; use `ah session prompt {}` after resume",
                    args.session_id
                );
            }
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .post_empty(&format!("/api/v1/sessions/{}/resume", args.session_id))
                .await?;
            if json {
                print_json_value(response)
            } else {
                write_stdout_line(format!("resumed {}", args.session_id))
            }
        }
        SessionCommands::Files(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .list_session_files(
                    &args.session_id,
                    Some(&ListSessionFilesQuery {
                        status: args.status,
                        path: args.path,
                        snapshot_id: args.snapshot_id,
                        page: args.page,
                        per_page: args.per_page,
                    }),
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                for item in response.items {
                    write_stdout_line(format!("{}\t{}", item.status, item.path))?;
                }
                Ok(())
            }
        }
        SessionCommands::File(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let raw = target
                .get_raw(&session_file_content_path(
                    &args.session_id,
                    &args.path,
                    args.snapshot_id.as_deref(),
                ))
                .await?;
            if json {
                print_json(&serde_json::json!({
                    "sessionId": args.session_id,
                    "path": args.path,
                    "status": raw.status.as_u16(),
                    "contentType": raw.content_type,
                    "sizeBytes": raw.bytes.len(),
                    "text": String::from_utf8(raw.bytes).ok(),
                }))
            } else {
                write_stdout(String::from_utf8_lossy(&raw.bytes))
            }
        }
        SessionCommands::Diff(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            if let Some(path) = args.path {
                let response = target
                    .rest_client()
                    .diff_session_file(
                        &args.session_id,
                        &path,
                        Some(&SessionFileDiffQuery {
                            snapshot_id: args.snapshot_id,
                            context: args.context,
                        }),
                    )
                    .await?;
                if json {
                    print_json(&response)
                } else {
                    write_stdout(response.diff)
                }
            } else {
                let response = target.rest_client().diff_session(&args.session_id).await?;
                if json {
                    print_json(&response)
                } else {
                    write_stdout(response.diff)
                }
            }
        }
        SessionCommands::Timeline(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target.rest_client().get_session_timeline(&args.session_id).await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(format!(
                    "{}\t{} moments\t{} snapshots",
                    response.session_id,
                    response.moments.len(),
                    response.fs_snapshots.len()
                ))
            }
        }
        SessionCommands::Snapshots(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .list_session_fs_snapshots(
                    &args.session_id,
                    Some(&ListSessionFsSnapshotsQuery {
                        branchable: args.branchable,
                        limit: args.limit,
                    }),
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                for snapshot in response.snapshots {
                    write_stdout_line(format!("{}\t{}", snapshot.id, snapshot.label))?;
                }
                Ok(())
            }
        }
        SessionCommands::Snapshot(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .create_session_fs_snapshot(
                    &args.session_id,
                    &CreateSessionFsSnapshotRequest {
                        label: args.label,
                        description: args.description,
                    },
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(response.id)
            }
        }
        SessionCommands::Moment(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .create_session_moment(
                    &args.session_id,
                    &CreateSessionMomentRequest {
                        label: args.label,
                        description: args.description,
                        type_: args.type_,
                    },
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(response.id)
            }
        }
        SessionCommands::Seek(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .seek_session(
                    &args.session_id,
                    &SessionSeekRequest {
                        ts: args.ts,
                        fs_snapshot_id: args.fs_snapshot_id,
                        snapshot_id: args.snapshot_id,
                        moment_id: args.moment_id,
                        mount_readonly: args.mount_readonly,
                        pause_player: args.pause_player,
                    },
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(response.mount_path)
            }
        }
        SessionCommands::Branch(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .branch_session(
                    &args.session_id,
                    &SessionBranchRequest {
                        snapshot_id: args.snapshot_id,
                        moment_id: args.moment_id,
                        name: args.name,
                        injected_message: args.injected_message,
                    },
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(response.id)
            }
        }
        SessionCommands::BranchFromSession(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .branch_session_from_moment(
                    &args.session_id,
                    &SessionBranchFromMomentRequest {
                        from_ts: args.from_ts,
                        fs_snapshot_id: args.fs_snapshot_id,
                        snapshot_id: args.snapshot_id,
                        moment_id: args.moment_id,
                        name: args.name,
                        injected_message: args.injected_message,
                        auto_summarize: args.auto_summarize,
                    },
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(response.branch.id)
            }
        }
        SessionCommands::Branches(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target.rest_client().list_session_branches(&args.session_id).await?;
            if json {
                print_json(&response)
            } else {
                for branch in response.branches {
                    write_stdout_line(format!("{}\t{:?}", branch.id, branch.status))?;
                }
                Ok(())
            }
        }
        SessionCommands::Summarize(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .summarize_session(
                    &args.session_id,
                    &SessionSummarizeRequest {
                        prompt: args.prompt,
                        max_length: args.max_length,
                        style: args.style,
                    },
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(response.summary)
            }
        }
        SessionCommands::Recording(args) => {
            let target = args.rest.client_or_local_daemon(config)?;
            let response = target
                .rest_client()
                .download_session_recording(
                    &args.session_id,
                    Some(&SessionRecordingQuery {
                        start_time: args.start_time,
                        end_time: args.end_time,
                    }),
                )
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout_line(format!("{} events", response.events.len()))
            }
        }
        SessionCommands::Export(args) => {
            tracing::info!(
                "Exporting {} to {} format",
                args.ahr_file.display(),
                args.format
            );
            if let Some(output) = &args.output {
                tracing::info!("Output: {}", output.display());
            }
            tracing::info!("planned: native session export is not implemented");
            Ok(())
        }
        SessionCommands::Import(args) => {
            tracing::info!("Importing {}", args.session_file.display());
            if let Some(agent) = &args.agent {
                tracing::info!("Agent type: {}", agent);
            } else {
                tracing::info!("Agent type: auto-detect");
            }
            tracing::info!("planned: native session import is not implemented");
            Ok(())
        }
        SessionCommands::ResumeAhr(args) => {
            tracing::info!(
                "Resuming {} in {} agent",
                args.ahr_file.display(),
                args.agent
            );
            if let Some(prompt) = &args.prompt {
                tracing::info!("Continuation prompt: {}", prompt);
            }
            tracing::info!("planned: local AHR resume is not implemented");
            Ok(())
        }
    }
}

async fn fetch_session_logs(
    config: &Config,
    args: &SessionLogsArgs,
    tail: Option<u32>,
    since: Option<DateTime<Utc>>,
) -> Result<SessionLogsResponse> {
    let target = args.rest.client_or_local_daemon(config)?;
    let query = if tail.is_some() || since.is_some() {
        Some(ah_rest_api_contract::LogQuery {
            tail,
            level: None,
            since,
        })
    } else {
        None
    };
    target
        .rest_client()
        .get_session_logs(&args.session_id, query.as_ref())
        .await
        .map_err(Into::into)
}

fn print_session_logs_response(json: bool, response: SessionLogsResponse) -> Result<()> {
    if json {
        print_json(&response)
    } else {
        for entry in response.items {
            write_stdout_line(entry.message)?;
        }
        Ok(())
    }
}

async fn follow_session_logs(config: &Config, json: bool, args: SessionLogsArgs) -> Result<()> {
    if json {
        bail!("--json cannot be combined with ah session logs --follow");
    }

    let mut seen = BTreeSet::new();
    let mut since = None;
    loop {
        let response =
            fetch_session_logs(config, &args, args.tail.filter(|_| since.is_none()), since).await?;
        for entry in response.items {
            let key = format!(
                "{}|{}|{}",
                entry.ts.to_rfc3339(),
                entry.level,
                entry.message
            );
            since = Some(since.map_or(entry.ts, |current| current.max(entry.ts)));
            if seen.insert(key) {
                write_stdout_line(entry.message)?;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn post_session_control(
    config: &Config,
    json: bool,
    args: SessionControlArgs,
    operation: &str,
) -> Result<()> {
    let target = args.rest.client_or_local_daemon(config)?;
    let path = format!("/api/v1/sessions/{}/{}", args.session_id, operation);
    let response = if let Some(reason) = args.reason {
        target
            .post_json(
                &path,
                &ah_rest_api_contract::SessionControlRequest {
                    reason: Some(reason),
                },
            )
            .await?
    } else {
        target.post_empty(&path).await?
    };
    if json {
        print_json_value(response)
    } else {
        write_stdout_line(format!("{operation} {}", args.session_id))
    }
}

fn read_prompt(message: Option<String>, message_file: Option<&PathBuf>) -> Result<String> {
    let prompt = if let Some(message) = message {
        message
    } else if let Some(path) = message_file {
        std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?
    } else {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("failed to read prompt from stdin")?;
        buf
    };
    if prompt.trim().is_empty() {
        bail!("prompt cannot be empty");
    }
    Ok(prompt)
}

fn session_file_content_path(session_id: &str, path: &str, snapshot_id: Option<&str>) -> String {
    let mut url = format!(
        "/api/v1/sessions/{}/files/content/{}",
        session_id,
        encode_path_segment_path(path)
    );
    if let Some(snapshot_id) = snapshot_id {
        url.push_str("?snapshotId=");
        url.push_str(snapshot_id);
    }
    url
}
