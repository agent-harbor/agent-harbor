// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's AREQ and conversation tools: `ah agent areq …` and
//! `ah agent conversation …` (`specs/CLI/manager.md` § The Manager's
//! conversation and AREQ tools; `specs/Manager-Agent.md` `FM-AREQ41`..`FM-AREQ49`).
//!
//! `ah agent areq` works on the workspace directly: `list` and `show`
//! compute the ledger from the workspace's repositories and records (the
//! same `ah_areq_ledger` computation the server runs), and `propose`,
//! `track` and `withdraw` write `.ah/areqs` records, then ask the local
//! daemon to recompute so the proposal is in every session's sidebar when the
//! command returns. `ah agent conversation` goes through the daemon's REST
//! API, which keeps the conversation registry.
//!
//! The mutating commands run only in a session of the workspace's Manager:
//! `AH_SESSION_ID` names a session whose task carries the
//! `ah.manager.role` label. Anywhere else they are refused with exit status 2
//! ([`ManagerOnlyRefused`]). `list`, `show` and `history` are read-only and
//! allowed anywhere.

use std::path::{Path, PathBuf};

use ah_areq_ledger::ops::{self, Proposal, TrackChanges, record_key};
use ah_areq_ledger::{AreqFilter, LedgerPolicy, RolesSource, StageClock, WorkspaceReader, compute};
use ah_rest_api_contract::areq_ledger::{
    AreqEntry, AreqListResponse, AreqStage, Conversation, ConversationListResponse,
    ConversationOrigin, ConversationSummary, ConversationTurn, ConversationTurnsResponse,
    CreateConversationRequest, PostTurnRequest, SettleConversationRequest, TurnAuthor,
};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};

use crate::config::Config;
use crate::rest_cli::{RestTarget, RestTargetArgs, print_json, write_stdout_line};

/// The environment variable naming the session a command runs in.
const SESSION_ID_ENV: &str = "AH_SESSION_ID";
/// The task label that marks a Manager session (`ah-rest-server`'s
/// `manager_session::MANAGER_ROLE_LABEL`).
const MANAGER_ROLE_LABEL: &str = "ah.manager.role";
/// `AH_AREQ_LEDGER_WORKSPACE_ROOT`, as the server reads it.
const WORKSPACE_ROOT_ENV: &str = "AH_AREQ_LEDGER_WORKSPACE_ROOT";
/// The file that marks a `repro` workspace root.
const REPRO_WORKSPACE_MARKER: &str = "repro-workspace.toml";

/// A mutating Manager tool was run outside a Manager session. The CLI exits
/// with [`ManagerOnlyRefused::EXIT_STATUS`].
#[derive(Debug, thiserror::Error)]
#[error("`ah agent {command}` runs only in a session of the workspace's Manager: {reason}")]
pub struct ManagerOnlyRefused {
    pub command: String,
    pub reason: String,
}

impl ManagerOnlyRefused {
    /// `specs/CLI/manager.md`: "refused (exit 2, naming the reason)".
    pub const EXIT_STATUS: i32 = 2;
}

// ---------------------------------------------------------------------------
// ah agent areq
// ---------------------------------------------------------------------------

#[derive(Args, Clone, Debug)]
pub struct WorkspaceRootArg {
    /// The workspace root (default: `AH_AREQ_LEDGER_WORKSPACE_ROOT`, else the
    /// nearest directory above holding `repro-workspace.toml`)
    #[arg(long, value_name = "DIR")]
    pub workspace_root: Option<PathBuf>,
}

impl WorkspaceRootArg {
    fn resolve(&self) -> Result<PathBuf> {
        if let Some(root) = &self.workspace_root {
            return Ok(root.clone());
        }
        if let Some(root) = std::env::var_os(WORKSPACE_ROOT_ENV).filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(root));
        }
        let cwd = std::env::current_dir().context("the current directory")?;
        cwd.ancestors()
            .find(|dir| dir.join(REPRO_WORKSPACE_MARKER).is_file())
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                anyhow!(
                    "no workspace root: pass --workspace-root, set {WORKSPACE_ROOT_ENV}, or run inside a repro workspace"
                )
            })
    }
}

#[derive(Subcommand, Clone, Debug)]
pub enum AreqCommands {
    /// Propose an AREQ distilled from the operator's words (FM-AREQ41, FM-AREQ43)
    Propose(ProposeArgs),
    /// Keep an AREQ's initiative, milestones and sessions current (FM-AREQ43)
    Track(TrackArgs),
    /// Retract your own proposal before the operator decides on it
    Withdraw(WithdrawArgs),
    /// The ledger: every AREQ and its stage (FM-AREQ40, FM-AREQ44)
    List(ListArgs),
    /// One AREQ of the ledger
    Show(ShowArgs),
}

#[derive(Args, Clone, Debug)]
pub struct ProposeArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The repository whose spec file will hold it
    #[arg(long)]
    pub repo: String,
    /// The governing spec file, relative to the repository
    #[arg(long, value_name = "PATH")]
    pub spec: String,
    /// The id namespace (default: the one most cards of the spec file use)
    #[arg(long, value_name = "NS")]
    pub namespace: Option<String>,
    #[arg(long)]
    pub title: String,
    /// The requirement's text (Markdown)
    #[arg(
        long,
        conflicts_with = "text_file",
        required_unless_present = "text_file"
    )]
    pub text: Option<String>,
    #[arg(long, value_name = "FILE")]
    pub text_file: Option<PathBuf>,
    /// The operator's words it came from, or a pointer to the turn
    #[arg(long)]
    pub origin: Option<String>,
    /// The conversation it was proposed in (default: the current one, if known)
    #[arg(long)]
    pub conversation: Option<String>,
    #[arg(long)]
    pub initiative: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct TrackArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// `<repo>:<ID>` or `proposal:<slug>`
    pub key: String,
    #[arg(long)]
    pub initiative: Option<String>,
    /// `<milestones file> (<ID>)`, repeatable
    #[arg(long = "milestone", value_name = "FILE#ID")]
    pub milestones: Vec<String>,
    /// A session alias or id, repeatable
    #[arg(long = "session", value_name = "ALIAS|ID")]
    pub sessions: Vec<String>,
    /// Remove the named values instead of adding them
    #[arg(long)]
    pub remove: bool,
}

#[derive(Args, Clone, Debug)]
pub struct WithdrawArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// `proposal:<slug>`
    pub key: String,
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ListArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    /// Only this stage (repeatable)
    #[arg(long = "stage", value_parser = parse_stage)]
    pub stages: Vec<AreqStage>,
    /// Only the undelivered inventory (FM-AREQ44)
    #[arg(long)]
    pub undelivered: bool,
    #[arg(long)]
    pub stuck: bool,
    #[arg(long)]
    pub repo: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ShowArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    pub key: String,
}

fn parse_stage(value: &str) -> Result<AreqStage, String> {
    AreqStage::parse(value).ok_or_else(|| {
        let names: Vec<&str> = AreqStage::ALL.iter().map(|s| s.as_str()).collect();
        format!("unknown stage `{value}`; one of {}", names.join(", "))
    })
}

/// Compute the ledger from the workspace, as the server does.
fn ledger_at(root: &Path) -> AreqListResponse {
    let input = WorkspaceReader::new(root, RolesSource::Repro).read();
    compute(
        &input,
        &LedgerPolicy::default(),
        &mut StageClock::default(),
        chrono::Utc::now(),
    )
}

/// Refuse a mutating command outside a Manager session.
async fn require_manager_session(
    command: &str,
    rest: &RestTargetArgs,
    config: &Config,
) -> Result<String> {
    let refuse = |reason: String| -> anyhow::Error {
        ManagerOnlyRefused {
            command: command.to_string(),
            reason,
        }
        .into()
    };
    let session_id = std::env::var(SESSION_ID_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| {
            refuse(format!(
                "{SESSION_ID_ENV} is not set, so this is not a session"
            ))
        })?;
    let target = rest.client_or_observe_local_daemon(config).await.map_err(|e| {
        refuse(format!(
            "could not reach the daemon to check the session: {e:#}"
        ))
    })?;
    let session = target
        .rest_client()
        .get_session(&session_id)
        .await
        .map_err(|e| refuse(format!("could not read session {session_id}: {e}")))?;
    if !session.task.labels.contains_key(MANAGER_ROLE_LABEL) {
        return Err(refuse(format!(
            "session {session_id} is not a Manager session"
        )));
    }
    Ok(session_id)
}

/// Ask the daemon to recompute, so a write is in the ledger when the command
/// returns. A daemon that cannot be reached still sees the record at its
/// next periodic recomputation, so this only warns.
async fn refresh_daemon(rest: &RestTargetArgs, config: &Config) {
    let refreshed = async {
        let target = rest.client_or_observe_local_daemon(config).await?;
        target
            .rest_client()
            .get_json::<AreqListResponse>("/api/v1/areqs?refresh=true&stage=proposed")
            .await
            .map_err(anyhow::Error::from)
    };
    if let Err(error) = refreshed.await {
        tracing::warn!(error = %format!("{error:#}"), "the daemon will see the record at its next recomputation");
    }
}

fn entry_line(entry: &AreqEntry) -> String {
    let id = entry.id.clone().unwrap_or_else(|| entry.key.clone());
    let stuck = if entry.stuck { " STUCK" } else { "" };
    format!(
        "{:<20} {:<24} {}{stuck}  [{}]",
        entry.stage.as_str(),
        id,
        entry.title,
        entry.repo
    )
}

fn show_record_result(json: bool, key: &str, verb: &str) -> Result<()> {
    if json {
        print_json(&serde_json::json!({ "key": key, "result": verb }))
    } else {
        write_stdout_line(format!("{verb} {key}"))
    }
}

pub async fn run_areq(command: AreqCommands, config: &Config, json: bool) -> Result<()> {
    match command {
        AreqCommands::List(args) => {
            let ledger = ledger_at(&args.root.resolve()?);
            let filter = AreqFilter {
                stages: args.stages,
                repo: args.repo,
                undelivered: args.undelivered,
                stuck: args.stuck,
                ..AreqFilter::default()
            };
            let ledger = filter.apply(&ledger);
            if json {
                return print_json(&ledger);
            }
            for error in &ledger.errors {
                write_stdout_line(format!(
                    "! {}: {}",
                    error.repo.as_deref().unwrap_or("records"),
                    error.message
                ))?;
            }
            for entry in &ledger.items {
                write_stdout_line(entry_line(entry))?;
            }
            Ok(())
        }
        AreqCommands::Show(args) => {
            let ledger = ledger_at(&args.root.resolve()?);
            let entry = ledger
                .items
                .iter()
                .find(|e| e.key == args.key || e.id.as_deref() == Some(args.key.as_str()))
                .ok_or_else(|| anyhow!("no AREQ `{}` in the ledger", args.key))?;
            if json {
                return print_json(entry);
            }
            write_stdout_line(entry_line(entry))?;
            write_stdout_line(format!("key: {}", entry.key))?;
            if let Some(spec) = &entry.spec_path {
                write_stdout_line(format!("spec: {}/{spec}", entry.repo))?;
            }
            for milestone in &entry.milestones {
                write_stdout_line(format!(
                    "milestone: {} ({}) {}",
                    milestone.file, milestone.id, milestone.status
                ))?;
            }
            if !entry.sessions.is_empty() {
                write_stdout_line(format!("sessions: {}", entry.sessions.join(", ")))?;
            }
            write_stdout_line("")?;
            write_stdout_line(&entry.text)
        }
        AreqCommands::Propose(args) => {
            let session = require_manager_session("areq propose", &args.rest, config).await?;
            let root = args.root.resolve()?;
            let text = match (&args.text, &args.text_file) {
                (Some(text), _) => text.clone(),
                (None, Some(file)) => std::fs::read_to_string(file)
                    .with_context(|| format!("reading {}", file.display()))?,
                (None, None) => bail!("give --text or --text-file"),
            };
            let record = ops::propose(
                &root,
                Proposal {
                    repo: args.repo,
                    spec: args.spec,
                    namespace: args.namespace,
                    title: args.title,
                    text,
                    origin: args.origin,
                    conversation: args.conversation,
                    proposed_by: Some(session),
                    initiative: args.initiative,
                },
                chrono::Utc::now(),
            )?;
            refresh_daemon(&args.rest, config).await;
            show_record_result(json, &record.key.ledger_key(), "proposed")
        }
        AreqCommands::Track(args) => {
            require_manager_session("areq track", &args.rest, config).await?;
            let root = args.root.resolve()?;
            let key = record_key(&args.key)?;
            ops::track(
                &root,
                &key,
                &TrackChanges {
                    initiative: args.initiative,
                    milestones: args.milestones,
                    sessions: args.sessions,
                    remove: args.remove,
                },
            )?;
            refresh_daemon(&args.rest, config).await;
            show_record_result(json, &args.key, "tracked")
        }
        AreqCommands::Withdraw(args) => {
            require_manager_session("areq withdraw", &args.rest, config).await?;
            let root = args.root.resolve()?;
            let key = record_key(&args.key)?;
            ops::withdraw(&root, &key, args.reason.as_deref(), chrono::Utc::now())?;
            refresh_daemon(&args.rest, config).await;
            show_record_result(json, &args.key, "withdrawn")
        }
    }
}

// ---------------------------------------------------------------------------
// ah agent conversation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum StartReason {
    Event,
    Schedule,
    Split,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum StateFilter {
    Active,
    Settled,
    Hidden,
    All,
}

#[derive(Subcommand, Clone, Debug)]
pub enum ConversationCommands {
    /// Start a conversation with the operator (FM-AREQ45)
    Start {
        #[command(flatten)]
        rest: RestTargetArgs,
        #[arg(long)]
        title: String,
        #[arg(long, value_enum, default_value = "event")]
        reason: StartReason,
        /// The conversation a split comes from (required with --reason split)
        #[arg(long)]
        split_from: Option<String>,
        /// Why it starts (the event, or the scheduled task)
        #[arg(long)]
        why: Option<String>,
        #[arg(
            long,
            conflicts_with = "message_file",
            required_unless_present = "message_file"
        )]
        message: Option<String>,
        #[arg(long, value_name = "FILE")]
        message_file: Option<PathBuf>,
    },
    /// Post the Manager's reply in a conversation
    Reply {
        #[command(flatten)]
        rest: RestTargetArgs,
        conversation: String,
        #[arg(
            long,
            conflicts_with = "message_file",
            required_unless_present = "message_file"
        )]
        message: Option<String>,
        #[arg(long, value_name = "FILE")]
        message_file: Option<PathBuf>,
    },
    /// Settle a conversation: it sinks and later hides (FM-AREQ46)
    Settle {
        #[command(flatten)]
        rest: RestTargetArgs,
        conversation: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Make a settled conversation active again
    Reopen {
        #[command(flatten)]
        rest: RestTargetArgs,
        conversation: String,
    },
    /// The conversations
    List {
        #[command(flatten)]
        rest: RestTargetArgs,
        #[arg(long, value_enum)]
        state: Option<StateFilter>,
    },
    /// A conversation's turns, oldest first (FM-AREQ47)
    History {
        #[command(flatten)]
        rest: RestTargetArgs,
        conversation: String,
        /// Only the last N turns
        #[arg(long)]
        turns: Option<usize>,
        /// Only turns at or after this RFC 3339 time
        #[arg(long)]
        since: Option<chrono::DateTime<chrono::Utc>>,
    },
}

fn message_text(message: Option<String>, file: Option<PathBuf>) -> Result<String> {
    match (message, file) {
        (Some(message), _) => Ok(message),
        (None, Some(file)) => {
            std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))
        }
        (None, None) => bail!("give --message or --message-file"),
    }
}

fn summary_line(summary: &ConversationSummary) -> String {
    let unread = if summary.unread { "*" } else { " " };
    let state = match summary.state {
        ah_rest_api_contract::areq_ledger::ConversationState::Active => "active",
        ah_rest_api_contract::areq_ledger::ConversationState::Settled => "settled",
        ah_rest_api_contract::areq_ledger::ConversationState::Hidden => "hidden",
    };
    format!("{unread} {:<38} {state:<8} {}", summary.id, summary.title)
}

fn turn_line(turn: &ConversationTurn) -> String {
    let author = match turn.author {
        TurnAuthor::Operator => "operator",
        TurnAuthor::Manager => "manager",
        TurnAuthor::System => "system",
    };
    let fork = turn
        .fork_session_id
        .as_deref()
        .map(|s| format!(" (fork {s})"))
        .unwrap_or_default();
    format!(
        "#{} {} {author}{fork}:\n{}\n",
        turn.seq,
        turn.at.to_rfc3339(),
        turn.text
    )
}

async fn target(rest: &RestTargetArgs, config: &Config) -> Result<RestTarget> {
    rest.client_or_observe_local_daemon(config).await
}

pub async fn run_conversation(
    command: ConversationCommands,
    config: &Config,
    json: bool,
) -> Result<()> {
    const BASE: &str = "/api/v1/manager/conversations";
    match command {
        ConversationCommands::Start {
            rest,
            title,
            reason,
            split_from,
            why,
            message,
            message_file,
        } => {
            require_manager_session("conversation start", &rest, config).await?;
            let origin = match reason {
                StartReason::Event => ConversationOrigin::Event,
                StartReason::Schedule => ConversationOrigin::Schedule,
                StartReason::Split => ConversationOrigin::Split,
            };
            let request = CreateConversationRequest {
                message: message_text(message, message_file)?,
                title: Some(title),
                origin: Some(origin),
                split_from,
                origin_reason: why,
            };
            let created: Conversation =
                target(&rest, config).await?.rest_client().post_json(BASE, &request).await?;
            if json {
                print_json(&created)
            } else {
                write_stdout_line(&created.summary.id)
            }
        }
        ConversationCommands::Reply {
            rest,
            conversation,
            message,
            message_file,
        } => {
            let session = require_manager_session("conversation reply", &rest, config).await?;
            let request = PostTurnRequest {
                text: message_text(message, message_file)?,
                author: Some(TurnAuthor::Manager),
                fork_session_id: Some(session),
            };
            let turn: ConversationTurn = target(&rest, config)
                .await?
                .rest_client()
                .post_json(&format!("{BASE}/{conversation}/turns"), &request)
                .await?;
            if json {
                print_json(&turn)
            } else {
                write_stdout_line(format!("turn {}", turn.seq))
            }
        }
        ConversationCommands::Settle {
            rest,
            conversation,
            note,
        } => {
            require_manager_session("conversation settle", &rest, config).await?;
            let summary: ConversationSummary = target(&rest, config)
                .await?
                .rest_client()
                .post_json(
                    &format!("{BASE}/{conversation}/settle"),
                    &SettleConversationRequest { note },
                )
                .await?;
            if json {
                print_json(&summary)
            } else {
                write_stdout_line(summary_line(&summary))
            }
        }
        ConversationCommands::Reopen { rest, conversation } => {
            require_manager_session("conversation reopen", &rest, config).await?;
            let summary: ConversationSummary = target(&rest, config)
                .await?
                .rest_client()
                .post_json(
                    &format!("{BASE}/{conversation}/reopen"),
                    &serde_json::json!({}),
                )
                .await?;
            if json {
                print_json(&summary)
            } else {
                write_stdout_line(summary_line(&summary))
            }
        }
        ConversationCommands::List { rest, state } => {
            let query = match state {
                None => String::new(),
                Some(StateFilter::Active) => "?state=active".into(),
                Some(StateFilter::Settled) => "?state=settled".into(),
                Some(StateFilter::Hidden) => "?state=hidden".into(),
                Some(StateFilter::All) => "?state=all".into(),
            };
            let list: ConversationListResponse = target(&rest, config)
                .await?
                .rest_client()
                .get_json(&format!("{BASE}{query}"))
                .await?;
            if json {
                return print_json(&list);
            }
            for item in &list.items {
                write_stdout_line(summary_line(item))?;
            }
            Ok(())
        }
        ConversationCommands::History {
            rest,
            conversation,
            turns,
            since,
        } => {
            let mut query = Vec::new();
            if let Some(turns) = turns {
                query.push(format!("last={turns}"));
            }
            if let Some(since) = since {
                query.push(format!(
                    "since={}",
                    since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                ));
            }
            let path = if query.is_empty() {
                format!("{BASE}/{conversation}/turns")
            } else {
                format!("{BASE}/{conversation}/turns?{}", query.join("&"))
            };
            let response: ConversationTurnsResponse =
                target(&rest, config).await?.rest_client().get_json(&path).await?;
            if json {
                return print_json(&response);
            }
            for turn in &response.items {
                write_stdout_line(turn_line(turn))?;
            }
            Ok(())
        }
    }
}
