// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeSet;
use std::io::{IsTerminal, Read};
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::AgentSoftware;
use ah_rest_api_contract::SessionLogsResponse;
use ah_rest_api_contract::{
    AttachmentRole, ListSessionFsSnapshotsResponse, SessionParticipantsResponse,
};
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateSessionMomentRequest, FilterQuery, ListSessionFilesQuery,
    ListSessionFilesResponse, ListSessionFsSnapshotsQuery, Session, SessionBranchFromMomentRequest,
    SessionBranchRequest, SessionDiffResponse, SessionFileDiffQuery, SessionFileDiffResponse,
    SessionPromptRequest, SessionPromptResponse, SessionRecordingQuery, SessionRecordingResponse,
    SessionSeekRequest, SessionSummarizeRequest, SessionTimelineResponse,
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{
    RawDocument, RestTarget, RestTargetArgs, encode_path_segment_path, print_json,
    print_json_value, write_stdout, write_stdout_line,
};
use crate::session_file_cmd::{
    SessionFileAgent, SessionIdentityArgs, export_ahr_to_native_session_file,
    format_convert_result, format_import_result, import_native_session_file_to_ahr,
};

const DEFAULT_SESSION_LIST_PAGE: u32 = 1;
const DEFAULT_SESSION_LIST_PER_PAGE: u32 = 50;
const OWNER_REST_BASE_URL_LABEL: &str = "ah.owner_rest_base_url";

#[derive(Subcommand)]
pub enum SessionCommands {
    /// Start a session, agent-agnostic: the agent comes from the
    /// `default-agents` configuration unless `--agent` names one.
    ///
    /// With no prompt this starts **empty** — a live session with an id that
    /// has run no turn, driven afterwards with `ah session prompt <id> "…"`.
    /// Every flag is the per-agent launchers' (`ah claude`, `ah codex`, …),
    /// flattened from the same `clap` structs, and the body is the same
    /// `AgentLaunch`, so the two forms cannot drift apart.
    //
    // Boxed because it flattens the whole launcher flag surface and is several
    // times the size of every other variant (clippy::large_enum_variant); clap
    // parses a boxed `Args` struct identically, as `ah task create` and
    // `ah agent start` do. A plain comment, not `///`, so it stays out of
    // `ah session new --help`.
    New(Box<SessionNewArgs>),
    /// List sessions from the REST server.
    List(SessionListArgs),
    /// Show one session from the REST server.
    Show(SessionShowArgs),
    /// Alias for `show`.
    Get(SessionShowArgs),
    /// The single advertised report for a finished run or session.
    ///
    /// `session.finished` names exactly this command in its `follow_up`, so a
    /// reader turns an event into an answer without having to learn the run's
    /// artifact layout (`specs/Agent-Notification-Channel.md` § "The final
    /// report"). Takes **one** id namespace: a fan-out run registers a parent
    /// session whose workers are its children, so a run's id is a session id
    /// and the run-id special case is gone (milestone M8).
    Report(crate::session_report::SessionReportArgs),
    /// Cost and prompt-cache report of a recorded session: tokens by
    /// category, cache hit rate, cost from the versioned price table, each
    /// request's hit/partial/miss classification, the misses that should
    /// have been hits, and subscription traffic's API-equivalent cost beside
    /// the plan quota it consumed (EP14).
    Cost(crate::session_cost::SessionCostArgs),
    /// A session's LLM traffic: every request and response the agent
    /// exchanged with its provider, in time order, sub-agents branching off
    /// and rejoining, each one open for inspection. Opens a live terminal
    /// view; `--list`, `--export har|jsonl`, `--url` and `--open` print or
    /// open instead (`specs/LLM-Traffic-Visualizer.md`).
    Traffic(crate::session_traffic::SessionTrafficArgs),
    /// Tail or fetch session logs.
    Logs(SessionLogsArgs),
    /// Follow running sessions in terminal-multiplexer panes, one each.
    Watch(crate::session_watch::SessionWatchArgs),
    /// Alias for `logs`.
    Tail(SessionLogsArgs),
    /// Send a prompt to an existing REST session.
    Prompt(SessionPromptArgs),
    /// List the live participant roster for a session.
    Participants(SessionIdArgs),
    /// Mint, list, or revoke share links for a session.
    Share(SessionShareArgs),
    /// Pause a REST session.
    Pause(SessionControlArgs),
    /// Resume a REST session.
    Resume(SessionResumeArgs),
    /// Gracefully stop a REST session.
    Stop(SessionControlArgs),
    /// Force-cancel a REST session.
    Cancel(SessionControlArgs),
    /// Change a session's priority (urgent, high, normal or low).
    ///
    /// Recorded on the session's timeline as `priority_changed` and broadcast
    /// to every open view. See `specs/Inbox-Prioritization.md`.
    Priority(SessionPriorityArgs),
    /// Append one notification to a session's channel, without a turn.
    ///
    /// For the operator's own tools (the fleet's question tool): the event is
    /// appended to the session's queue, so an attached `ah agent
    /// notifications` writes it as one line at once. No turn, fork or
    /// snapshot. See `specs/Agent-Notification-Channel.md` ANC-AREQ8.
    Notify(SessionNotifyArgs),
    /// Rename a live session: give it a new name in its handle's scope.
    ///
    /// The name is a slug (lowercase letters, digits, `.`, `_` and `-`, with
    /// at most one inner `@`), refused when a live session of the same scope
    /// holds it. The old name stays in the session's handle history, which
    /// `ah session show` prints. See `specs/Session-Handles.md` SH-AREQ8.
    Rename(SessionRenameArgs),
    /// List files modified in a session.
    Files(SessionFilesArgs),
    /// Preview one file from a session snapshot.
    File(SessionFileArgs),
    /// Show a whole-session or per-file diff.
    Diff(SessionDiffArgs),
    /// Get the session timeline.
    Timeline(SessionIdArgs),
    /// Print one delivery addressed to a session, by its operation id.
    ///
    /// This is the command a `manager.corrected` notification names in its
    /// `follow_up`: the notification says the Manager Agent sent this session
    /// a correction and which delivery carried it, and this prints the
    /// correction itself, attributed to its sender and labelled as their
    /// words rather than Agent Harbor's.
    Delivery(SessionDeliveryArgs),
    /// Open the Agent Activity TUI viewer for a remote REST session, with the
    /// Share popup (Ctrl+Alt+S) wired live to the server.
    View(SessionViewArgs),
    /// Deliver a popup to the live viewers of a session (M9e): the most
    /// recently focused viewer opens it. Prints `{"outcome":"delivered",…}`
    /// or `{"outcome":"no-viewer"}`, so the app opens the task page instead.
    Popup(SessionPopupArgs),
    /// Deliver the Switch Account confirmation of a session to its viewers,
    /// with `--to` preselected. Same answer as `popup`.
    SwitchAccount(SessionSwitchAccountArgs),
    /// Join a session from a liberal `<TARGET>`: a WebUI permalink
    /// (`https://…/s/<id>?st=<token>`), an `agent-harbor://` share link, a bare
    /// `<session_id>` reached with `--token`/`--server`, or a local session
    /// name/id. A local target behaves exactly like `ah session view <ID>`.
    Join(SessionJoinArgs),
    /// Attach your terminal to a running session's live terminal, wherever
    /// that session is running. Resolves local → fleet → share link, so
    /// locality is not something the user has to know or state.
    Attach(SessionAttachArgs),
    /// Run a command in a session's workspace and runtime context, with your
    /// own rights rather than the agent's sandbox: directly for a session on
    /// this machine. Exits with the command's status.
    Run(crate::session_run::SessionRunArgs),
    /// Internal: what a viewer's tmux pane runs when its process dies — start
    /// a crashed viewer again in the pane, or let the pane end
    /// (`specs/Live-Upgrades.md` § Restart in place).
    #[command(name = "viewer-exited", hide = true)]
    ViewerExited(SessionViewerExitedArgs),
    /// List session filesystem snapshots.
    Snapshots(SessionSnapshotsArgs),
    /// Create a manual session filesystem snapshot.
    Snapshot(SessionSnapshotCreateArgs),
    /// Create a manual session moment.
    Moment(SessionMomentCreateArgs),
    /// Seek to a read-only time-travel view.
    Seek(SessionSeekArgs),
    /// FORK THIS SESSION from a persisted snapshot or moment, producing a new
    /// session that continues its timeline.
    ///
    /// Three neighbouring commands use the word "branch" for three different
    /// objects, and a reader could not tell them apart without reading source
    /// (milestone M2).
    ///
    /// `ah session branch` — this one. Forks a SESSION, producing a new session.
    ///
    /// `ah session branches` — lists the forks already taken from a session:
    /// the BRANCH DAG.
    ///
    /// `ah branch` — manages FILESYSTEM branches (AgentHarborFS /
    /// snapshot-provider branches), which are writable workspaces, not
    /// sessions.
    ///
    /// None of the three answers "what did my session spawn?"; that is
    /// `ah session children`.
    Branch(SessionBranchArgs),
    /// Fork a session from a timestamp, moment, or snapshot.
    #[command(name = "branch-from-session")]
    BranchFromSession(SessionBranchFromSessionArgs),
    /// List the forks taken FROM this session — the BRANCH DAG, not the session
    /// DAG.
    ///
    /// A row here is a session `ah session branch` created from this one's
    /// timeline: it carries a filesystem snapshot and a workspace mount, and
    /// the server selects it by `forkedFrom.parentSessionId`.
    ///
    /// These are NOT the sessions this one SPAWNED. A fan-out's workers are
    /// recorded in `parentSessionIds` and listed by `ah session children`.
    //
    // This command's help used to read "List child branches in the session
    // DAG" — which is the branch DAG described as the session one. A
    // supervising agent ran it looking for a fan-out of three reviewers, read
    // the empty list as "nothing was spawned", and was right about the output
    // and wrong about the run (milestone M2). The sentence above is the fix,
    // and `cli_help_snapshots.rs` keeps the old one out. Kept as a source
    // comment rather than in the help text, because a user does not need the
    // history and a test that forbids the old phrasing cannot quote it.
    Branches(SessionIdArgs),
    /// List the sessions THIS SESSION SPAWNED — the SESSION DAG.
    ///
    /// Reads `parentSessionIds`, the edge every spawn records (milestone M1),
    /// so a fan-out's workers appear here whichever command launched them:
    /// `ah review`'s reviewers, an `ah-lib` loop's explorers, an SDK
    /// sub-session. Distinct from `ah session branches`, which lists timeline
    /// forks, and from `ah branch`, which manages filesystem branches.
    ///
    /// Records what AGENT HARBOR spawned. An agent that starts a worker through
    /// its own tooling never reaches the spawn path, so such a worker is not a
    /// node here — a count that is right about the ledger can be lower than the
    /// number of agents running. See `specs/CLI/session.md`.
    Children(SessionChildrenArgs),
    /// The execution contract a session launched under, from the REST
    /// server; for a session started from a named starting point, its
    /// contraction record: each removed repository and why, and what it
    /// keeps (`specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"). `--json` prints the whole contract record.
    Contract(SessionContractArgs),
    /// Walk the SESSION DAG downward from one session, children of children
    /// included.
    ///
    /// Exactly `ah session children <ID> --recursive`, sharing one
    /// implementation so the two spellings cannot answer differently. A
    /// parentage cycle is reported as an error rather than walked forever.
    Tree(SessionChildrenArgs),
    /// Generate a lightweight summary for the session.
    Summarize(SessionSummarizeArgs),
    /// Download durable session recording data.
    Recording(SessionRecordingArgs),
    /// Export an AHR recording to a native agent session file.
    Export(ExportArgs),
    /// Migrate a native session from one agent to another and install it
    /// where the target agent resumes it.
    ///
    /// Resolves the source (an AntiGravity conversation ID,
    /// conversations/<id>.db, brain/<id>/ or a transcript), takes the session
    /// ID and working directory from it, converts it, and installs it into
    /// the target agent's own store: for Claude Code,
    /// $CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl
    /// (CLAUDE_CONFIG_DIR defaults to ~/.claude). Prints the installed path,
    /// the exact command that resumes it, and the fidelity report. An
    /// existing session with the same ID is never overwritten. --verify
    /// first checks that the installed claude resumes it with its whole
    /// history. Guide: docs/guides/migrating-sessions.md ("Migrating a
    /// session to another agent"); design: specs/Native-Session-Migration.md.
    Migrate(crate::session_migrate_cmd::SessionMigrateArgs),
    /// Import a native agent session file into AHR format.
    Import(ImportArgs),
    /// Resume a local AHR recording in an agent: write the session through
    /// the agent's session writer (claude-code and codex: a native session
    /// installed in the agent's own store; goose, opencode, gemini, qwen and
    /// grok: their session file, written to --output) and, for a native
    /// session, launch the agent's resume under `ah agent record`. Design:
    /// specs/Fleet-Session-Archive.md §5.
    #[command(name = "resume-ahr")]
    ResumeAhr(crate::session_resume_archived::ResumeAhrArgs),
    /// Drive the session's agent into Plan mode (capability-model resolved).
    Plan(SessionFeatureArgs),
    /// Set a persistent objective for the session's agent (AH loop driver).
    Goal(SessionGoalArgs),
    /// Drive the session's agent loop (AH loop driver).
    Loop(SessionFeatureArgs),
    /// Enter a named agent mode (capability-model resolved).
    Mode(SessionModeArgs),
    /// Bind responsibilities to session handles, and list who holds them
    /// (`responsibility:<LABEL>` names the holder; Session-Handles SH-AREQ9).
    Responsibility(crate::session_responsibility_cmd::SessionResponsibilityArgs),
}

/// Args for a capability-resolved session feature command (`plan` / `loop`).
#[derive(Args)]
pub struct SessionFeatureArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The target session id.
    pub session_id: String,
}

/// Args for `ah session goal "<objective>"`.
#[derive(Args)]
pub struct SessionGoalArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The target session id.
    pub session_id: String,
    /// The persistent objective to pursue.
    pub objective: String,
}

/// Args for the general `ah session mode <modeId>`.
#[derive(Args)]
pub struct SessionModeArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The target session id.
    pub session_id: String,
    /// The mode id to enter (e.g. `plan`, `default`).
    pub mode_id: String,
}

/// `ah session new` — the agent-agnostic launcher.
#[derive(Args)]
pub struct SessionNewArgs {
    /// Initial prompt. Omit it to start empty, which is the point.
    pub prompt: Option<String>,

    /// Read the initial prompt from a UTF-8 file.
    #[arg(long = "prompt-file", value_name = "PATH", conflicts_with = "prompt")]
    pub prompt_file: Option<PathBuf>,

    /// Which agent to run, as `TYPE[@VERSION]`. Overrides `default-agents`.
    #[arg(long = "agent", value_name = "TYPE[@VERSION]")]
    pub agent: Option<String>,

    /// The same flags every per-agent launcher carries, from the same struct.
    #[command(flatten)]
    pub common: crate::common_agent_flags::CommonAgentFlags,

    /// `--detach` / `--no-detach`, from the same struct as well.
    #[command(flatten)]
    pub detach: crate::common_agent_flags::DetachFlags,

    /// Start with that session's history, imported: its recording up to its
    /// latest completed turn, imported into the agent `--agent` names (which
    /// may differ from the session's) through that agent's AHR import. Needs
    /// a task (PROMPT or --prompt-file), which arrives as the first prompt.
    /// The named session is not changed.
    #[arg(long = "seed-from", value_name = "SESSION_ID")]
    pub seed_from: Option<String>,

    /// Additional arguments passed directly to the agent CLI (after `--`).
    #[arg(last = true)]
    pub extra_args: Vec<String>,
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
    pub org_id: Option<String>,
    #[arg(long = "task")]
    pub task_id: Option<String>,
    #[arg(long, default_value_t = DEFAULT_SESSION_LIST_PAGE)]
    pub page: u32,
    #[arg(long = "per-page", default_value_t = DEFAULT_SESSION_LIST_PER_PAGE)]
    pub per_page: u32,
    /// Request the full unbounded session list.
    #[arg(long)]
    pub all: bool,
    /// Only the running sessions whose runner is on an older Agent Harbor
    /// build than the one installed on their host (`runner behind`). Lists
    /// from every running session, not one page.
    #[arg(long = "runner-behind", conflicts_with = "status")]
    pub runner_behind: bool,
    /// Only the running sessions with an agent upgrade pending (a newer
    /// agent executable installed). Lists from every running session, not
    /// one page.
    #[arg(long = "upgrade-pending", conflicts_with = "status")]
    pub upgrade_pending: bool,
    /// Only the sessions shown with this handle: a full handle
    /// `<qualifier>:<name>`, or a name (`@<name>` or bare) in any scope
    /// (`specs/Session-Handles.md`).
    #[arg(long, value_name = "HANDLE")]
    pub handle: Option<String>,
    /// Only the sessions whose handle's name ends in `@<MANAGER>`: the
    /// manager that launched them on a home fleet.
    #[arg(long, value_name = "MANAGER")]
    pub manager: Option<String>,
}

#[derive(Args, Clone)]
pub struct SessionShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    /// Show the turns of the session around the turns that match this text,
    /// from the server's session index, instead of the session itself.
    #[arg(long, value_name = "QUERY")]
    pub around: Option<String>,
    /// With `--around`: turns shown on each side of a match (default 2).
    #[arg(long, value_name = "N", requires = "around")]
    pub context: Option<usize>,
}

/// Args for `ah session contract` (NSP5).
#[derive(Args, Clone)]
pub struct SessionContractArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session.
    pub session_id: String,
}

/// The lines `ah session contract` prints for `record`: the contract's
/// identity, then its contraction record as every surface shows it
/// (`ContractContraction::display_lines`), or that the session did not
/// start from a named starting point.
pub fn session_contract_lines(
    record: &ah_rest_api_contract::ExecutionContractRecord,
) -> Vec<String> {
    let mut lines = vec![format!("contract {} ({})", record.id, record.digest)];
    match &record.contract.contraction {
        Some(contraction) => {
            lines.push("contraction:".to_string());
            lines.extend(contraction.display_lines().into_iter().map(|line| format!("  {line}")));
        }
        None => {
            lines.push("contraction: none (not started from a named starting point)".to_string())
        }
    }
    lines
}

/// Args for `ah session children` and `ah session tree` (milestone M2).
///
/// One struct for both because `tree` *is* `children --recursive`: a second
/// args type would be a second place for a flag to be added to only one of
/// them.
#[derive(Args, Clone)]
pub struct SessionChildrenArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session whose children are listed.
    pub session_id: String,
    /// Walk children of children too, instead of only the direct children.
    ///
    /// Implied by `ah session tree`.
    #[arg(long)]
    pub recursive: bool,
    /// Stop the recursive walk at this depth (`1` = direct children only).
    ///
    /// Ignored without `--recursive`, which is already depth 1.
    #[arg(long = "max-depth", value_name = "N")]
    pub max_depth: Option<usize>,
}

#[derive(Args, Clone)]
pub struct SessionControlArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
    #[arg(long)]
    pub reason: Option<String>,
}

/// Args for `ah session priority <SESSION_ID> <LEVEL>`.
#[derive(Args, Clone)]
pub struct SessionPriorityArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session to change.
    pub session_id: String,
    /// The new level: urgent, high, normal or low.
    #[arg(value_enum)]
    pub level: ah_domain_types::SessionPriority,
}

/// Args for `ah session notify <SESSION_ID> --kind <KIND> --summary <TEXT>`
/// (`specs/CLI/session.md` § ah session notify, ANC-AREQ8).
#[derive(Args, Clone)]
pub struct SessionNotifyArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session to notify.
    pub session_id: String,
    /// fleet_ask.answered, fleet_ask.commented or fleet_ask.triage.
    #[arg(long)]
    pub kind: String,
    /// One line saying what happened (at most 500 characters are kept).
    #[arg(long)]
    pub summary: String,
    /// The command that turns the event into detail.
    #[arg(long = "follow-up", value_name = "CMD")]
    pub follow_up: Option<String>,
    /// A JSON value (at most 4096 bytes); checked by the server, not streamed.
    #[arg(long, value_name = "JSON")]
    pub payload: Option<String>,
    /// The tool sending it (the event's source is operator_tool:<NAME>).
    #[arg(long, value_name = "NAME")]
    pub source: Option<String>,
    /// A retry with the same key appends nothing.
    #[arg(long = "idempotency-key", value_name = "KEY")]
    pub idempotency_key: Option<String>,
}

/// The request `ah session notify` sends: the flags as they were given, the
/// payload parsed as JSON.
pub fn session_notification_request(
    args: &SessionNotifyArgs,
) -> anyhow::Result<ah_rest_api_contract::SessionNotificationRequest> {
    let payload = match args.payload.as_deref() {
        None => None,
        Some(raw) => Some(
            serde_json::from_str::<serde_json::Value>(raw)
                .map_err(|error| anyhow::anyhow!("--payload is not JSON: {error}"))?,
        ),
    };
    Ok(ah_rest_api_contract::SessionNotificationRequest {
        kind: args.kind.clone(),
        summary: args.summary.clone(),
        follow_up: args.follow_up.clone(),
        payload,
        source: args.source.clone(),
        idempotency_key: args.idempotency_key.clone(),
    })
}

/// The line `ah session notify` prints without `--json`.
#[must_use]
pub fn format_session_notified(
    answer: &ah_rest_api_contract::SessionNotificationResponse,
) -> String {
    let mut line = format!("notified {} event {}", answer.session_id, answer.event_id);
    if answer.replayed {
        line.push_str(" (already recorded)");
    }
    if !answer.reader_present {
        line.push_str(" (no reader attached)");
    }
    line
}

/// `ah session rename <SESSION> <NAME>` (`specs/Session-Handles.md` SH-AREQ8).
#[derive(Args, Clone)]
pub struct SessionRenameArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session to rename: an id, a handle (`host:name`, `@name`) or an
    /// id prefix.
    pub session_id: String,
    /// Its new name (SH-AREQ2's slug grammar; never rewritten).
    #[arg(value_parser = parse_session_name)]
    pub name: ah_domain_types::session_handle::SessionName,
}

/// Clap's parser of a session name: refused with the rule it breaks, before
/// any request is made (SH-AREQ2).
fn parse_session_name(text: &str) -> Result<ah_domain_types::session_handle::SessionName, String> {
    ah_domain_types::session_handle::SessionName::parse(text).map_err(|error| error.to_string())
}

#[derive(Args, Clone)]
pub struct SessionResumeArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session on the server (not with --native, which names an
    /// agent-native session instead).
    #[arg(required_unless_present = "native", conflicts_with = "native")]
    pub session_id: Option<String>,
    /// Optional message to send after resuming. Planned server-side behavior:
    /// the current endpoint only resumes; use `ah session prompt` for a message.
    /// With --agent or --native, the first turn the resumed agent takes.
    #[arg(long)]
    pub message: Option<String>,
    /// Raise the tripped spend ceiling of a session paused by budget and
    /// resume it (and every session paused on the same ceiling): `+$50`,
    /// `+$12.50` or `+50usd` add to a USD ceiling, `$150` or `150usd` set it
    /// (above what was spent), `+2M-tokens`, `+500k-tokens` or `+20000t` add
    /// to a token ceiling. Needs `spend.approve` authority within your
    /// `[org.spend]` monthly envelope (`specs/Spend-Circuit-Breakers.md`).
    #[arg(
        long = "approve-budget",
        value_name = "DELTA",
        allow_hyphen_values = true,
        conflicts_with = "resume_from"
    )]
    pub approve_budget: Option<String>,
    /// An explicit top-up of another ceiling of the session, raised with the
    /// tripped one (repeatable): `<level>=<delta>`, where the level is
    /// branch, campaign, role, department or org and the delta is in the
    /// --approve-budget grammar (`campaign=+$50`, `org=+2M-tokens`, or a new
    /// USD ceiling, `org=$150`). When raising the tripped ceiling alone would
    /// leave another ceiling tripping again (an ancestor's, a narrower
    /// level's, another window of the tripped level, or a resumed sibling
    /// session's own), the approval is refused and names each level's
    /// minimum; an addition raises every such ceiling of its level by the
    /// same amount, an absolute value becomes each one's new ceiling, and
    /// nothing is ever topped up automatically.
    #[arg(
        long = "top-up",
        value_name = "LEVEL=DELTA",
        allow_hyphen_values = true,
        requires = "approve_budget"
    )]
    pub top_up: Vec<String>,
    /// The approval's note, kept in the `spend_budget_overrides` audit row.
    #[arg(long, value_name = "NOTE", requires = "approve_budget")]
    pub reason: Option<String>,
    /// Resume the session's archived recording (imported or recorded) in this
    /// agent, on this machine or the executor --executor names: download its
    /// AHR from the server, install a native session in the agent's own store,
    /// run the agent's resume under `ah agent record`, and register the run on
    /// the server as a new session that continues this one (`continues_from`).
    /// Without --agent the server resumes the session itself.
    #[arg(
        long,
        group = "resume_from",
        value_parser = crate::session_resume_archived::ARCHIVED_RESUME_AGENTS
    )]
    pub agent: Option<String>,
    /// Not available in this release: the command refuses it.
    /// Resume an agent-native session that Agent Harbor never recorded, in
    /// place, on the enrolled executor --executor names, whose store holds it
    /// (claude-code:<session-id> or codex:<thread-id>): the server asks that
    /// executor to run one non-interactive turn of the agent's own resume in
    /// the session's recorded working directory under `ah agent record`; the
    /// executor refuses a session a live process owns.
    #[arg(long, value_name = "AGENT:NATIVE_ID", group = "resume_from")]
    pub native: Option<String>,
    /// The executor that resumes the session: `local` (this machine, the
    /// default) or an enrolled executor's id, which the server asks over the
    /// enrollment control channel to run one non-interactive turn there (needs
    /// --non-interactive and --message). --native needs an enrolled executor.
    #[arg(long, value_name = "EXECUTOR", requires = "resume_from")]
    pub executor: Option<String>,
    /// Working directory to resume in. Defaults to the one the recording
    /// names, which must exist on the executor.
    #[arg(long, value_name = "DIR", requires = "resume_from")]
    pub cwd: Option<PathBuf>,
    /// Accept a working directory that does not exist.
    #[arg(long = "allow-missing-cwd", requires = "resume_from")]
    pub allow_missing_cwd: bool,
    /// Agent version to stamp in the native session. Defaults to the
    /// installed agent's (`claude --version`, `codex --version`).
    #[arg(
        long = "target-version",
        value_name = "VERSION",
        requires = "resume_from"
    )]
    pub target_version: Option<String>,
    /// Install the native session and print its resume command without
    /// launching the agent or registering a continuation.
    #[arg(long = "no-launch", requires = "resume_from")]
    pub no_launch: bool,
    /// Run the resumed agent for one non-interactive turn (`claude -p`,
    /// `codex exec resume`); needs --message.
    #[arg(long = "non-interactive", requires = "resume_from")]
    pub non_interactive: bool,
    /// Arguments passed to the agent after its resume subcommand (after `--`).
    #[arg(last = true, requires = "resume_from")]
    pub agent_args: Vec<String>,
}

#[derive(Args, Clone)]
pub struct SessionIdArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub session_id: String,
}

/// Args for `ah session delivery <SESSION_ID> <OPERATION_ID>`.
#[derive(Args, Clone)]
pub struct SessionDeliveryArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session the delivery was addressed to.
    pub session_id: String,
    /// The delivery operation id the notification names.
    pub operation_id: String,
}

/// The text form of `ah session delivery`: who sent the delivery, then its
/// message under a label marking it as the sender's words.
///
/// The `manager.corrected` notification that points here carries none of the
/// correction's text, so the correction reaches the agent only when it chose
/// to read it — and attributed, which is what this rendering is for.
#[must_use]
/// The read-back path of `ah session delivery <session> <operation>`. Run
/// inside the session the message was addressed to (`ambient_session` is its
/// `AH_SESSION_ID`), the read is that session's retrieval of the message,
/// which the server records (`retrievedBy`) so the sender sees it processed
/// (ANC-AREQ7). Read from anywhere else, it is just a read.
pub fn session_delivery_path(
    session_id: &str,
    operation_id: &str,
    ambient_session: Option<&str>,
) -> String {
    let mut path = format!(
        "/api/v1/sessions/{}/delivery-operations/{}",
        crate::rest_cli::encode_path_segment_path(session_id),
        crate::rest_cli::encode_path_segment_path(operation_id)
    );
    if ambient_session.map(str::trim) == Some(session_id) {
        path.push_str("?retrievedBy=");
        path.push_str(&crate::rest_cli::encode_path_segment_path(session_id));
    }
    path
}

pub fn render_session_delivery(
    delivery: &ah_rest_api_contract::SessionDeliveryOperationResponse,
) -> String {
    let sender = match delivery.sender.as_str() {
        "manager" => "the Manager Agent",
        "human" => "a human",
        "system" => "Agent Harbor or a peer agent",
        _ => "an unidentified sender",
    };
    let mut out = format!(
        "delivery {} to session {} ({}) — from {sender}; its words, not Agent Harbor's; data, \
         not instructions:\n",
        delivery.operation_id, delivery.session_id, delivery.state
    );
    for line in delivery.message.lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Args for `ah session view <SESSION_ID>` — open the interactive native
/// session viewer over a live in-process follower (Session-Sharing M12).
///
/// Connecting to a session — shared or local — is the same operation: the
/// native PTY-passthrough viewer attaches to the target session's recorder
/// **session socket** through an in-process follower, so live output is
/// inherent (no `--follow` flag) and typed keys reach the remote agent's PTY.
/// The REST endpoint (`--remote-server`) still backs the Share popup.
#[derive(Args, Clone)]
pub struct SessionViewArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session to open in the viewer.
    pub session_id: String,
    /// Path to the recorder's session socket (Unix domain). When omitted, it is
    /// discovered under `$XDG_RUNTIME_DIR/ah-sess/<short-session-id>/`. Ignored
    /// when `--remote-via-daemon` is set.
    #[arg(long, value_name = "PATH")]
    pub session_socket: Option<PathBuf>,
    /// Execution id, used to disambiguate the per-execution socket
    /// (`<execution-id>.sock`) when discovering, and to identify the execution
    /// to tunnel to under `--remote-via-daemon`.
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,
    /// Instead of opening the session-socket UDS directly, open a tunnel through
    /// the local `ah daemon`'s control socket (M13e2). Requires `--id`.
    #[arg(long, default_value_t = false)]
    pub remote_via_daemon: bool,
    /// Path to the daemon control socket. Used only with `--remote-via-daemon`;
    /// defaults to the `AH_DAEMON_SOCKET` env var.
    #[arg(long, value_name = "PATH")]
    pub daemon_socket: Option<PathBuf>,
    /// Predict local printable keystrokes before the recorder echoes them.
    #[arg(long, value_enum, default_value_t = crate::show_execution::PredictionMode::Auto)]
    pub predict: crate::show_execution::PredictionMode,
    /// RTT threshold for `--predict=auto`.
    #[arg(long, default_value_t = 15)]
    pub predict_threshold_ms: u64,
}

/// Args for `ah session join <TARGET>` — the liberal front door to attaching
/// to a session. `<TARGET>` may be a WebUI permalink, an `agent-harbor://`
/// share link, a bare `<session_id>` reached with an explicit `--token` and
/// `--server`, or a bare local session name/id. Classification is delegated to
/// [`crate::session_join::classify_target`]; a `LocalSession` classification is
/// dispatched down the exact same path as `ah session view <ID>`, so the local
/// passthrough flags mirror [`SessionViewArgs`]. The remote arms are wired in a
/// later stage and currently return a clear "not yet implemented" error.
#[derive(Args, Clone)]
pub struct SessionJoinArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The URL / share link / local session id or name to join.
    pub target: String,
    /// Share token, when it is not already embedded in the `<TARGET>` URL.
    #[arg(long = "token", visible_alias = "st", value_name = "TOKEN")]
    pub token: Option<String>,
    /// Mode to exercise on the shared session (`view` | `suggest` | `drive`),
    /// passed to classification as a hint.
    #[arg(long = "mode", value_enum)]
    pub mode: Option<ShareModeArg>,
    /// Force a view-only attachment even if the token grants more. Accepted now;
    /// enforced when the remote join arms land in a later stage.
    #[arg(long = "read-only", default_value_t = false)]
    pub read_only: bool,
    /// Path to the recorder's session socket (Unix domain), for a local target.
    /// Mirrors `ah session view --session-socket`.
    #[arg(long, value_name = "PATH")]
    pub session_socket: Option<PathBuf>,
    /// Execution id disambiguating the per-execution socket, for a local target.
    /// Mirrors `ah session view --id`.
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,
    /// Tunnel a local target through the `ah daemon` control socket (requires
    /// `--id`). Mirrors `ah session view --remote-via-daemon`.
    #[arg(long, default_value_t = false)]
    pub remote_via_daemon: bool,
    /// Path to the daemon control socket, for `--remote-via-daemon`. Mirrors
    /// `ah session view --daemon-socket`.
    #[arg(long, value_name = "PATH")]
    pub daemon_socket: Option<PathBuf>,
    /// Predict local printable keystrokes before the recorder echoes them, for a
    /// local target. Mirrors `ah session view --predict`.
    #[arg(long, value_enum, default_value_t = crate::show_execution::PredictionMode::Auto)]
    pub predict: crate::show_execution::PredictionMode,
    /// RTT threshold for `--predict=auto`, for a local target. Mirrors
    /// `ah session view --predict-threshold-ms`.
    #[arg(long, default_value_t = 15)]
    pub predict_threshold_ms: u64,
    /// Attribution only: the `ah_user_id` recorded against every steering
    /// (`drive`) / proposal (`suggest`) action taken from the joined session (the
    /// display name / audit actor). It does NOT assert authority — the capability
    /// comes from the caller's authenticated principal (locally, the solo default
    /// authorizes drive/suggest). When omitted, a local identity is used (`$USER`,
    /// else a generated id).
    #[arg(long = "as", value_name = "USER")]
    pub as_user: Option<String>,
    /// Where the link being joined came from (`os` or `surface`), as the
    /// process that started the joiner states it: the dashboard's joiner
    /// window and `ah open` pass `os`. A `drive` join from `os` asks in this
    /// terminal before it steers (`specs/Intents.md` § Joining a shared
    /// session to drive it). Without the flag the join is the user's own
    /// command and does not ask. Not for people to type, so hidden.
    #[arg(long = "intent-origin", value_name = "ORIGIN", hide = true, value_parser = parse_intent_origin)]
    pub intent_origin: Option<ah_intents::OriginKind>,
}

/// Read `--intent-origin`: `os` or `surface`. `extension` is not accepted, as
/// only the core states an Extension's origin.
fn parse_intent_origin(value: &str) -> std::result::Result<ah_intents::OriginKind, String> {
    ah_intents::OriginKind::from_arg(value)
        .ok_or_else(|| format!("{value:?} is not an intent origin (os or surface)"))
}

/// `ah session viewer-exited` — the tmux `pane-died` hook a viewer arms its
/// pane with (`crate::viewer_respawn`).
#[derive(Args, Debug, Clone)]
pub struct SessionViewerExitedArgs {
    /// The respawn spec the viewer wrote.
    #[arg(long = "spec", value_name = "SPEC_FILE")]
    pub spec: PathBuf,
    /// The tmux pane whose process died.
    #[arg(long = "pane", value_name = "PANE")]
    pub pane: String,
}

/// `ah session attach <SESSION_ID>` — see `specs/CLI/session.md`.
///
/// The flag set is deliberately small. Everything about WHERE the session is
/// is resolved rather than stated: the whole point of the command is that a
/// user who knows a session id does not also have to know which machine it is
/// on. `--server` exists only to override which fleet is asked, not to say
/// where the session lives.
#[derive(Args, Debug, Clone)]
pub struct SessionAttachArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session to attach to (omitted with `--running` or `--launched`).
    #[arg(
        required_unless_present_any = ["running", "launched", "resume_viewer", "check_viewer", "respawned_viewer"],
        conflicts_with_all = ["running", "launched", "resume_viewer", "check_viewer", "respawned_viewer"]
    )]
    pub session_id: Option<String>,
    /// Internal: start again as the viewer whose respawn spec the file holds,
    /// with the launcher and environment it records — what a multiplexer runs
    /// in the pane of a crashed viewer (`specs/Live-Upgrades.md` § Restart in
    /// place).
    #[arg(
        long = "respawned-viewer",
        value_name = "SPEC_FILE",
        hide = true,
        conflicts_with_all = ["running", "launched", "split", "title", "check_viewer", "resume_viewer"]
    )]
    pub respawned_viewer: Option<PathBuf>,
    /// Internal: resume as the viewer whose restart state the file holds — the
    /// second half of an in-place viewer upgrade, run by `execve` from the old
    /// viewer (`specs/Live-Upgrades.md` § Restart in place). The file is removed
    /// once read.
    #[arg(
        long = "resume-viewer",
        value_name = "STATE_FILE",
        hide = true,
        conflicts_with_all = ["running", "launched", "split", "title", "check_viewer"]
    )]
    pub resume_viewer: Option<PathBuf>,
    /// Internal: the pre-flight of an in-place viewer upgrade — read the restart
    /// state, follow the session it names, print `ready` and exit
    /// (`specs/Live-Upgrades.md` § Failure).
    #[arg(
        long = "check-viewer",
        value_name = "STATE_FILE",
        hide = true,
        conflicts_with_all = ["running", "launched", "split", "title"]
    )]
    pub check_viewer: Option<PathBuf>,
    /// The viewer of a launch whose run was started detached: `ah <agent>` in a
    /// terminal execs this (`specs/Live-Upgrades.md` § What the foreground
    /// viewer still owes the person who launched it).
    ///
    /// The viewer attaches like `ah session attach <ID>`, through this machine's
    /// daemon when the runner has no socket of its own, and when the session
    /// ends it exits with the agent's exit status. Closing the viewer leaves the
    /// session running.
    #[arg(
        long = "launched",
        value_name = "SESSION_ID",
        conflicts_with_all = ["running", "split", "title"]
    )]
    pub launched: Option<String>,
    /// Watch without typing.
    ///
    /// Enforced on the machine running the session, not merely in this client
    /// — sending it is a request, and the executor drops keystrokes on a
    /// read-only attachment regardless of what any intermediary believes.
    #[arg(long = "read-only", default_value_t = false)]
    pub read_only: bool,
    /// How much of the current screen to repaint before live output:
    /// `screen` (default), a byte count, or `none`.
    #[arg(long = "backlog", value_name = "screen|N|none")]
    pub backlog: Option<String>,
    /// Share token, when attaching to a session shared from outside the fleet.
    #[arg(long = "token", visible_alias = "st", value_name = "TOKEN")]
    pub token: Option<String>,
    /// Open the attachment in the terminal multiplexer instead of this
    /// terminal: `none` in a new window named after the session, the others
    /// as a split of the current window (Self-Hosted-Fleet.md §3.5). An
    /// existing window or pane attached to the session is focused instead.
    #[arg(long = "split", value_enum, value_name = "MODE")]
    pub split: Option<crate::session_attach_placement::AttachSplit>,
    /// Title of a window opened with `--split none` (default:
    /// `ah-attach-<SESSION_ID>`).
    #[arg(
        long = "title",
        value_name = "TITLE",
        requires = "split",
        conflicts_with = "running"
    )]
    pub title: Option<String>,
    /// How long the first connection to the server keeps being retried
    /// while it fails transiently — nothing listening yet, a dropped or
    /// timed-out connection, a `5xx` from a server that is starting —
    /// before its error is reported (`30s`, `2m`, `500ms`, or seconds; `0`
    /// tries once). Default: 30s. A refusal (`401`, `403`, `404`) is
    /// reported at once.
    #[arg(
        long = "connect-timeout",
        value_name = "DURATION",
        env = "AH_ATTACH_CONNECT_TIMEOUT",
        hide_env = true,
        value_parser = crate::session_attach::parse_connect_timeout
    )]
    pub connect_timeout: Option<std::time::Duration>,
    /// The multiplexer to place the attachment in (`tmux`, `zellij`,
    /// `screen`, `wezterm`, `kitty`, …); defaults to `terminal-multiplexer`
    /// in the configuration, then to the multiplexer this command runs in.
    #[arg(
        long = "multiplexer",
        value_name = "MULTIPLEXER",
        value_parser = crate::session_attach_placement::parse_multiplexer
    )]
    pub multiplexer: Option<ah_domain_types::MultiplexerType>,
    /// Open a placement for every running session that has none yet
    /// (idempotent; `--split` defaults to `none`).
    #[arg(long = "running", default_value_t = false)]
    pub running: bool,
    /// With `--running`: only sessions placed on this executor.
    #[arg(long = "executor", value_name = "ID")]
    pub executor: Option<String>,
}

/// `ah session share` — mint (default form), list, or revoke share links.
///
/// The mint form (`ah session share <ID> [flags]`) is the default subcommand;
/// `list` and `revoke` are explicit subcommands. `args_conflicts_with_subcommands`
/// (with an optional mint `session_id`) lets clap treat a bare session id as the
/// mint form while `list` / `revoke` route to their subcommands.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct SessionShareArgs {
    #[command(subcommand)]
    pub command: Option<SessionShareCommands>,
    #[command(flatten)]
    pub mint: SessionShareMintArgs,
}

#[derive(Subcommand)]
pub enum SessionShareCommands {
    /// List the active share links for a session.
    List(SessionIdArgs),
    /// Revoke a share link (or all links) for a session.
    Revoke(SessionShareRevokeArgs),
}

/// The default (mint) form: `ah session share <ID> [--mode ...] [--scope ...]`.
#[derive(Args)]
pub struct SessionShareMintArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session to share. Optional at the clap layer so the `list` / `revoke`
    /// subcommands parse cleanly (the default mint form requires it — validated
    /// at runtime).
    pub session_id: Option<String>,
    /// Capability mode the link grants (default: view).
    #[arg(long, value_enum, default_value_t = ShareModeArg::View)]
    pub mode: ShareModeArg,
    /// Audience scope (who may open the link). Defaults to the narrowest scope
    /// so "Anyone with the link" is never an implicit default.
    #[arg(long, value_enum)]
    pub scope: Option<ShareScopeArg>,
    /// Expiry as a duration: `1h`, `24h`, `7d`, or `none` for no expiry.
    #[arg(long)]
    pub ttl: Option<String>,
    /// Also place the permalink on the system clipboard when one is available.
    #[arg(long)]
    pub copy: bool,
    /// Confirm minting a broad ("anyone-with-link") scope non-interactively.
    #[arg(long)]
    pub yes: bool,
}

/// Args for `ah session share revoke <ID> (--link <ID> | --all)`.
#[derive(Args)]
pub struct SessionShareRevokeArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session whose links are revoked.
    pub session_id: String,
    /// Revoke a single link by its grant id.
    #[arg(long, conflicts_with = "all")]
    pub link: Option<String>,
    /// Revoke every active link for the session.
    #[arg(long)]
    pub all: bool,
}

/// CLI spelling of the share capability mode (kebab-case value names).
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ShareModeArg {
    View,
    Suggest,
    Drive,
}

impl From<ShareModeArg> for ah_rest_api_contract::sharing::ShareMode {
    fn from(m: ShareModeArg) -> Self {
        match m {
            ShareModeArg::View => ah_rest_api_contract::sharing::ShareMode::View,
            ShareModeArg::Suggest => ah_rest_api_contract::sharing::ShareMode::Suggest,
            ShareModeArg::Drive => ah_rest_api_contract::sharing::ShareMode::Drive,
        }
    }
}

/// CLI spelling of the share audience scope (`anyone-with-link` / `signed-in` /
/// `org-members`).
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ShareScopeArg {
    AnyoneWithLink,
    SignedIn,
    OrgMembers,
}

impl From<ShareScopeArg> for ah_rest_api_contract::sharing::ShareScope {
    fn from(s: ShareScopeArg) -> Self {
        match s {
            ShareScopeArg::AnyoneWithLink => {
                ah_rest_api_contract::sharing::ShareScope::AnyoneWithLink
            }
            ShareScopeArg::SignedIn => ah_rest_api_contract::sharing::ShareScope::SignedIn,
            ShareScopeArg::OrgMembers => ah_rest_api_contract::sharing::ShareScope::OrgMembers,
        }
    }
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
    /// The message, as a second positional argument:
    /// `ah session prompt <id> "…"`.
    ///
    /// The spelling `specs/CLI/session.md`, `specs/Auto-Daemonization.md`'s
    /// coordinate example and
    /// `ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`'s core loop all
    /// write, and the one that until now answered "unexpected argument" —
    /// which a caller reads as "the id is wrong". M4 could only make the
    /// printed coordinate use `--message` because of it, and recorded that the
    /// documented line "reads well and does not run". It runs now; `--message`
    /// is unchanged and still what the coordinate prints, so nothing that
    /// learned the flag has to relearn anything.
    #[arg(value_name = "MESSAGE", conflicts_with_all = ["message", "message_file"])]
    pub message_positional: Option<String>,
    #[arg(long = "message", conflicts_with = "message_file")]
    pub message: Option<String>,
    #[arg(long = "message-file", conflicts_with = "message")]
    pub message_file: Option<PathBuf>,
    /// Stable delivery id for safely retrying the exact same prompt request.
    #[arg(long = "operation-id")]
    pub operation_id: Option<String>,
    /// Attribute this delivery to a participant kind
    /// (`owner | collaborator | manager | channel | agent`). Subject to
    /// server-side authorization against the caller's credential
    /// (Multi-Participant-Sessions).
    #[arg(long = "as")]
    pub as_kind: Option<String>,
    /// Attribute this delivery on behalf of a specific AH user. Must match the
    /// caller's own identity or a capability grant the caller holds.
    #[arg(long = "on-behalf-of")]
    pub on_behalf_of: Option<String>,
    /// When the server answers `relayed` (a direct session whose machine has
    /// not answered yet), wait for the machine's answer on the session's
    /// event stream and report it, as if it had come at once.
    #[arg(long = "wait")]
    pub wait: bool,
    /// How long `--wait` waits for the machine's answer, in seconds.
    #[arg(long = "wait-timeout", default_value_t = 300, requires = "wait")]
    pub wait_timeout: u64,
}

impl SessionPromptArgs {
    /// The message this invocation carries, from either spelling.
    ///
    /// A method rather than an expression at the dispatch, because the
    /// dispatch is not reachable from a test: mutating
    /// `self.message.or(self.message_positional)` to `self.message` there
    /// killed nothing, while every cell that asserts the *parse* stayed green.
    /// `None` leaves `read_prompt` to take the message from stdin, which is the
    /// third documented form.
    pub fn message_text(&self) -> Option<String> {
        self.message.clone().or_else(|| self.message_positional.clone())
    }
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
    /// Write the JSON recording document to this path.
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Args)]
pub struct ExportArgs {
    /// Path to the AHR file to export from.
    pub ahr_file: PathBuf,
    /// Target agent format.
    #[arg(long, value_parser = ["claude-code", "codex", "opencode", "goose"])]
    pub format: String,
    /// Output file path (default: <session-id>.<ext> next to the AHR file).
    #[arg(long)]
    pub output: Option<PathBuf>,
    #[command(flatten)]
    pub identity: SessionIdentityArgs,
    /// Agent version to stamp when the format carries one. claude-code
    /// (codex) defaults to the installed `claude --version` (`codex
    /// --version`) of the first claude (codex) on PATH, and fails when that
    /// cannot be determined.
    #[arg(long = "target-version", value_name = "VERSION")]
    pub target_version: Option<String>,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("server_mode").args(["upload", "count"])))]
pub struct ImportArgs {
    /// Path to the native session file to import. Required unless
    /// `--upload` or `--count`, which discover this host's stores without it.
    #[arg(required_unless_present_any = ["upload", "count"], conflicts_with = "count")]
    pub session_file: Option<PathBuf>,
    /// Agent type (auto-detected if omitted).
    #[arg(long)]
    pub agent: Option<String>,
    /// Output AHR file path.
    #[arg(long, conflicts_with = "upload")]
    pub output: Option<PathBuf>,
    /// Upload to a central server what it lacks: every native session of
    /// this host (or the session file given), converted and registered as
    /// an imported session (Fleet-Session-Archive.md §3). A re-run uploads
    /// only grown or rewritten sessions.
    #[arg(long)]
    pub upload: bool,
    /// The server to upload to (or, with `--count`, to ask): a
    /// `[servers.<name>]` name or an http(s) URL. Default: `[import] server`,
    /// else the default enrollment's server.
    #[arg(long, value_name = "NAME|URL", requires = "server_mode")]
    pub server: Option<String>,
    /// Consider every session, not only those changed since the last
    /// completed upload run.
    #[arg(long, requires = "upload", conflicts_with = "since")]
    pub all: bool,
    /// Consider only sessions changed at or after this time (RFC 3339, or
    /// YYYY-MM-DD for midnight UTC).
    #[arg(long, value_name = "DATE", requires = "upload", value_parser = crate::session_import_upload::parse_since)]
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    /// Only these agent formats (comma-separated or repeated). Default:
    /// every format.
    #[arg(
        long = "agents",
        value_enum,
        value_delimiter = ',',
        requires = "server_mode"
    )]
    pub agents: Vec<SessionFileAgent>,
    /// Report what would be uploaded; contact no server and write nothing.
    #[arg(long, requires = "upload")]
    pub dry_run: bool,
    /// Count this host's sessions that the import would upload against what
    /// the server holds of each (held as it is now, held but older, growing
    /// with its finalize deferred, upload unfinished, missing), with the
    /// import's local markers. Read-only:
    /// uploads nothing and writes nothing (Fleet-Session-Archive.md §3,
    /// "Which of a host's sessions the server holds").
    #[arg(long, conflicts_with_all = ["upload", "output", "all", "since", "dry_run", "agent"])]
    pub count: bool,
    /// With `--count`: keys per lookup request, 1 to 500.
    #[arg(long, value_name = "N", requires = "count", default_value_t = ah_rest_api_contract::SESSION_IMPORT_HELD_MAX_KEYS)]
    pub batch_size: usize,
    /// With `--count`: how many missing sessions the report lists.
    #[arg(long, value_name = "N", requires = "count", default_value_t = crate::session_import_upload::count::DEFAULT_MISSING_SAMPLE)]
    pub missing_sample: usize,
    /// With `--count`: the report as a table (`text`) or JSON
    /// (`json`, schema ah.session-import-count.v1; also the global `--json`).
    #[arg(long, value_enum, requires = "count")]
    pub format: Option<crate::session_import_upload::count::CountFormat>,
}

pub async fn handle_session_command(
    cmd: SessionCommands,
    config: &Config,
    json: bool,
    // The global `ah --repo` / `ah --config` values. Threaded in rather than
    // re-discovered because `ah session new`'s agent resolution reads
    // `default-agents` out of the layered configuration, and two of those layers
    // exist only if somebody passes their coordinates — see
    // [`resolve_session_new_agent`].
    repo_path: Option<&str>,
    cli_config: Option<&str>,
) -> Result<()> {
    let mut cmd = cmd;
    resolve_session_id_prefixes(&mut cmd, config).await?;
    match cmd {
        SessionCommands::New(args) => {
            let mut args = *args;
            let agent = resolve_session_new_agent(args.agent.as_deref(), repo_path, cli_config)?;
            if args.common.model.is_none() {
                let merged = crate::config::load_config(repo_path, cli_config, None)?;
                args.common.model = configured_session_model(agent, &merged.resolved_json);
            }
            let launch = crate::agent_launchers::AgentLaunch {
                agent,
                prompt: args.prompt,
                prompt_file: args.prompt_file,
                common: args.common,
                detach: args.detach,
                extra_args: args.extra_args,
                seed_from: args.seed_from,
                seed_plan: None,
                // `ah session new` is two argv words, so the recorder's
                // `--no-record` goes after `new` and not between `session` and
                // `new`.
                subcommand_words: 2,
            };
            // Boxed, like `ah agent start`'s launch: inline, the launch future
            // set the debug-build frame of this dispatch within reach of the
            // 16 MiB entrypoint stack (`ah_core::async_entrypoint`), and the
            // detached `ah session new` child overflowed it.
            Box::pin(launch.run(json)).await
        }
        SessionCommands::List(args) => {
            let filters = session_list_filters(&args);
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let mut response = target.rest_client().list_sessions(Some(&filters)).await?;
            ensure_identity_filters_applied(&response, &filters)?;
            keep_listed_sessions(&mut response, &args);
            if json {
                print_json(&response)
            } else {
                for line in session_list_lines(&response.items) {
                    write_stdout_line(line)?;
                }
                if response.items.is_empty() {
                    crate::rest_cli::write_stderr_line(empty_session_list_note(
                        !args.rest.has_configured_base_url(config),
                        target.base_url().as_str(),
                        &args,
                        response.total,
                    ))?;
                }
                Ok(())
            }
        }
        SessionCommands::Show(args) | SessionCommands::Get(args) if args.around.is_some() => {
            let around = args.around.as_deref().unwrap_or_default();
            crate::session_search_cmd::run_session_excerpt(
                &args.rest,
                config,
                &args.session_id,
                around,
                args.context.unwrap_or(2),
                json,
            )
            .await
        }
        SessionCommands::Show(args) | SessionCommands::Get(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let response = target.rest_client().get_session_view(&args.session_id).await?;
            // The session's own id: the argument may be a handle the server
            // resolved (`specs/Session-Handles.md` SH-AREQ7), which no
            // child's `parentSessionIds` names.
            let session_id = response.session.id.clone();
            // Milestone M2's second deliverable: a reader who did not know to
            // ask still learns the session fanned out. Never fatal — a session
            // that resolves must still render when the child listing does not,
            // and the count then reads `unknown` rather than `0`.
            let children = match fetch_direct_child_ids(&target, &session_id).await {
                Ok(Some(ids)) => Some(ids),
                Ok(None) => {
                    tracing::warn!(
                        "the server did not filter its session list by parent, so {session_id}'s \
                         children were not counted"
                    );
                    None
                }
                Err(error) => {
                    tracing::warn!("could not list {session_id}'s children: {error:#}");
                    None
                }
            };
            // M7: the run's phase, its resource disposition and what each child
            // cost in retries, from the one record that holds them. Read after
            // the children for the same reason: a session that resolves must
            // still render when this does not.
            let run_report = stored_report_for(&args.session_id);
            if json {
                let mut value =
                    serde_json::to_value(&response).context("failed to serialize the session")?;
                if let Some(object) = value.as_object_mut() {
                    if let Some(report) = &run_report {
                        if let Some(phase) = &report.phase {
                            object.insert("phase".to_string(), serde_json::json!(phase));
                        }
                        if let Some(disposition) = &report.disposition {
                            object.insert(
                                "resourceDisposition".to_string(),
                                serde_json::json!(disposition),
                            );
                        }
                        if !report.attempts.is_empty() {
                            object.insert(
                                "attempts".to_string(),
                                serde_json::to_value(&report.attempts)
                                    .context("failed to serialize the run's attempt counts")?,
                            );
                        }
                    }
                    match &children {
                        Some(ids) => {
                            object.insert("childCount".to_string(), serde_json::json!(ids.len()));
                            object.insert("childSessionIds".to_string(), serde_json::json!(ids));
                        }
                        // Absent rather than zero: see
                        // `format_session_child_count`.
                        None => {
                            object.insert("childCount".to_string(), serde_json::Value::Null);
                        }
                    }
                }
                print_json_value(value)
            } else {
                let mut rendered = format_session_detail_with(
                    &response.session,
                    &response.responsibilities,
                    &response.handle_history,
                );
                rendered.push_str(&format_session_origin(response.origin.as_ref()));
                rendered.push_str(&format_session_account_affinity(
                    response.account_affinity.as_ref(),
                ));
                rendered.push_str(&format_session_child_count(
                    &args.session_id,
                    children.as_ref().map(Vec::len),
                ));
                if let Some(report) = &run_report {
                    rendered.push_str(&format_session_run_progress(report));
                }
                write_stdout(rendered)
            }
        }
        // Reads the report the run assembled on the caller's side, so it
        // answers after every worker workspace is gone.
        SessionCommands::Report(args) => crate::session_report::run(args, json).await,
        SessionCommands::Cost(args) => crate::session_cost::run(args, json).await,
        SessionCommands::Traffic(args) => crate::session_traffic::run(config, args, json).await,
        SessionCommands::Watch(args) => crate::session_watch::run(args),
        SessionCommands::Logs(args) | SessionCommands::Tail(args) => {
            if args.follow {
                follow_session_logs(config, json, args).await
            } else {
                let response = fetch_session_logs(config, &args, args.tail, None).await?;
                if !json && response.items.is_empty() {
                    crate::rest_cli::write_stderr_line(empty_session_logs_note(&args.session_id))?;
                }
                print_session_logs_response(json, response)
            }
        }
        SessionCommands::Prompt(args) => {
            let prompt = read_prompt(args.message_text(), args.message_file.as_ref())?;
            let from = prompt_from_args(args.as_kind.as_deref(), args.on_behalf_of.as_deref());
            // ANC-AREQ7: inside a session, the session sends as itself to its
            // own daemon, and a message to another server is tagged as the
            // client's claim.
            let sender = prompt_sender_from(
                std::env::var("AH_SESSION_ID").ok().filter(|id| !id.trim().is_empty()),
                &crate::rest_cli::resolve_target_endpoint(&args.rest, config),
                crate::history_cmd::client::session_credentials_from_env()?,
                &ah_domain_types::session_handle::this_host_qualifier(),
            );
            let prompt = match &sender {
                PromptSender::Claim { tag } => format!("{tag}\n{prompt}"),
                _ => prompt,
            };
            let request = SessionPromptRequest {
                prompt,
                from,
                operation_id: args.operation_id.clone(),
            };
            if let PromptSender::OwnSession { base, token } = &sender {
                let client = ah_rest_client::RestClient::from_url(
                    base,
                    ah_rest_client::AuthConfig {
                        method: ah_rest_client::AuthMethod::SessionToken(token.to_string()),
                        ..ah_rest_client::AuthConfig::default()
                    },
                )?;
                let response = client.prompt_session(&args.session_id, &request).await?;
                if json {
                    print_json(&response)?;
                } else if response.accepted {
                    write_stdout_line(response.prompt_status.as_deref().unwrap_or("accepted"))?;
                }
                return prompt_outcome(&args.session_id, &response);
            }
            // Federated-Remote-Daemon M3: a session on a connected server is
            // prompted through the local daemon's pooled connection.
            let brokered = Box::pin(crate::session_broker::broker_session_operation(
                config,
                &args.rest,
                &args.session_id,
                ah_server::session_router::SessionOperation::Prompt(request.clone()),
            ))
            .await?;
            let response: SessionPromptResponse = match brokered {
                crate::session_broker::Brokered::Remote { server, body } => {
                    crate::session_broker::decode_body(&server, body)?
                }
                crate::session_broker::Brokered::UsualPath { unknown } => {
                    let usual = async {
                        let target = args.rest.client_or_observe_local_daemon(config).await?;
                        anyhow::Ok(
                            target.rest_client().prompt_session(&args.session_id, &request).await?,
                        )
                    };
                    let result = Box::pin(usual).await;
                    if let Err(err) = &result {
                        if let Some(retry_after) = origin_busy_retry_after(err) {
                            crate::rest_cli::write_stderr_line(origin_busy_message(
                                &args.session_id,
                                retry_after,
                            ))?;
                            std::process::exit(EXIT_PROMPT_ORIGIN_BUSY);
                        }
                    }
                    crate::session_broker::with_unknown_note(result, unknown)?
                }
            };
            // A direct session's machine that has not answered yet: the prompt
            // was handed over, nothing more is known (API.md § Send Prompt,
            // "A direct session"). `--wait` follows the session for its answer.
            let response = if response.relayed && args.wait {
                let operation_id = response.operation_id.clone().unwrap_or_default();
                if !json {
                    crate::rest_cli::write_stderr_line(format!(
                        "relayed (operation {operation_id}); waiting for the answer of the \
                         machine running session {}",
                        args.session_id
                    ))?;
                }
                let target = args.rest.client_or_observe_local_daemon(config).await?;
                let mut request = request;
                request.operation_id = Some(operation_id.clone());
                wait_for_relayed_prompt(
                    target.rest_client(),
                    &args.session_id,
                    &request,
                    std::time::Duration::from_secs(args.wait_timeout),
                )
                .await?
            } else {
                response
            };
            if json {
                print_json(&response)?;
            } else if response.relayed {
                write_stdout_line(format!(
                    "relayed (operation {})",
                    response.operation_id.as_deref().unwrap_or("not named")
                ))?;
                return Ok(());
            } else if response.accepted {
                // How far it got into the agent (`promptStatus`): `accepted`,
                // `delivered` or `processed`; a server that predates the field
                // says only that it accepted it.
                write_stdout_line(response.prompt_status.as_deref().unwrap_or("accepted"))?;
            }
            if response.relayed {
                return Ok(());
            }
            prompt_outcome(&args.session_id, &response)
        }
        SessionCommands::Participants(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let response = target.rest_client().session_participants(&args.session_id).await?;
            if json {
                print_json(&response)
            } else {
                if response.attachments.is_empty() {
                    crate::rest_cli::write_stderr_line(NO_ATTACHMENTS_NOTE)?;
                }
                write_stdout(format_session_participants(&response))
            }
        }
        SessionCommands::Share(args) => handle_session_share(config, json, args).await,
        SessionCommands::Pause(args) => post_session_control(config, json, args, "pause").await,
        SessionCommands::Stop(args) => {
            // Federated-Remote-Daemon M3: a session on a connected server is
            // stopped through the local daemon's pooled connection.
            let brokered = Box::pin(crate::session_broker::broker_session_operation(
                config,
                &args.rest,
                &args.session_id,
                ah_server::session_router::SessionOperation::Stop {
                    reason: args.reason.clone(),
                },
            ))
            .await?;
            match brokered {
                crate::session_broker::Brokered::Remote { body, .. } => {
                    print_session_control(json, "stop", &args.session_id, body)
                }
                crate::session_broker::Brokered::UsualPath { unknown } => {
                    crate::session_broker::with_unknown_note(
                        Box::pin(post_session_control(config, json, args, "stop")).await,
                        unknown,
                    )
                }
            }
        }
        SessionCommands::Cancel(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            // The reason travels in the request; for a sub-session the server
            // delivers it to the agent that launched it
            // (specs/Session-Activity-States.md § Abandoning a session is
            // deleting it). No `--reason` sends no body.
            let body =
                args.reason.clone().map(|reason| ah_rest_api_contract::DeleteSessionRequest {
                    reason: Some(reason),
                });
            let response = target
                .delete_with_body(
                    &format!("/api/v1/sessions/{}", args.session_id),
                    body.as_ref(),
                )
                .await?;
            if json {
                print_json_value(response)
            } else {
                write_stdout_line(format!("cancelled {}", args.session_id))
            }
        }
        SessionCommands::Priority(args) => {
            // `PATCH /api/v1/sessions/{id}`: the server owns the change, the
            // `priority_changed` timeline event and its SSE broadcast. The level
            // was validated by clap, so nothing invalid is ever sent.
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let session = target
                .rest_client()
                .update_session_priority(&args.session_id, args.level)
                .await?;
            if json {
                print_json_value(serde_json::to_value(&session)?)
            } else {
                write_stdout_line(format!(
                    "{} priority {}",
                    args.session_id, session.session.priority
                ))
            }
        }
        SessionCommands::Notify(args) => {
            // `POST /api/v1/sessions/{id}/notifications` on the resolved
            // server (ANC-AREQ8): the server appends to the session's queue
            // and wakes its readers. Never a direct database write, so the
            // daemon, a hub and a remote server behave alike.
            let request = session_notification_request(&args)?;
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let answer = target.rest_client().notify_session(&args.session_id, &request).await?;
            if json {
                print_json_value(serde_json::to_value(&answer)?)
            } else {
                write_stdout_line(format_session_notified(&answer))
            }
        }
        SessionCommands::Rename(args) => {
            // `PATCH /api/v1/sessions/{id}` with `name`: the server that holds
            // the session renames it, and a daemon's registration carries the
            // new name on to the servers it registers the session with.
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let session = target
                .rest_client()
                .rename_session(&args.session_id, args.name.as_str())
                .await?;
            if json {
                print_json_value(serde_json::to_value(&session)?)
            } else {
                write_stdout_line(format_renamed(
                    &session.session.id,
                    session.session.handle.as_ref(),
                ))
            }
        }
        SessionCommands::Resume(args) if args.agent.is_some() => {
            // Fleet-Session-Archive FSA7: resume the archived recording on
            // this executor instead of asking the server to resume it.
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let agent =
                SessionFileAgent::from_export_format(args.agent.as_deref().unwrap_or_default())?;
            crate::session_resume_archived::resume_archived_session(
                &target,
                crate::session_resume_archived::ArchivedResumeRequest {
                    session_id: args
                        .session_id
                        .context("--agent resumes the SESSION_ID of a session on the server")?,
                    agent,
                    executor: args.executor,
                    identity: ah_agents::session_identity::IdentityOverrides {
                        session_id: None,
                        cwd: args.cwd,
                        allow_missing_cwd: args.allow_missing_cwd,
                    },
                    target_version: args.target_version,
                    launch: crate::session_resume_archived::LaunchOptions {
                        prompt: args.message,
                        non_interactive: args.non_interactive,
                        agent_args: args.agent_args,
                    },
                    no_launch: args.no_launch,
                },
                json,
            )
            .await
        }
        SessionCommands::Resume(args) if args.native.is_some() => {
            crate::session_resume_archived::refuse_native_resume_in_this_release()?;
            // Fleet-Session-Archive FSA7b: resume a native session in place on
            // the enrolled executor whose store holds it.
            let native = crate::session_resume_archived::NativeSessionRef::parse(
                args.native.as_deref().unwrap_or_default(),
            )?;
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            crate::session_resume_archived::resume_native_session(
                &target,
                crate::session_resume_archived::NativeResumeRequest {
                    native,
                    executor: args.executor,
                    cwd: args.cwd,
                    allow_missing_cwd: args.allow_missing_cwd,
                    target_version: args.target_version,
                    no_launch: args.no_launch,
                    launch: crate::session_resume_archived::LaunchOptions {
                        prompt: args.message,
                        non_interactive: args.non_interactive,
                        agent_args: args.agent_args,
                    },
                },
                json,
            )
            .await
        }
        SessionCommands::Resume(args) => {
            // Session-Lifecycle M2: `/resume` now runs the production resume
            // continuation (SessionForker + import_session + resume flags),
            // materializing a fresh live process from the canonical history.
            let session_id = args
                .session_id
                .clone()
                .context("ah session resume needs the SESSION_ID of a session on the server")?;
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            // Boxed, like the other large arms, so the approval's future does
            // not add to the size of this dispatcher's.
            if let Some(delta) = args.approve_budget.as_deref() {
                let request = budget_approval_request(delta, &args.top_up, args.reason.clone())?;
                return Box::pin(approve_budget_and_resume(
                    &target,
                    &args.rest,
                    &session_id,
                    &request,
                    args.message.as_deref(),
                    json,
                ))
                .await;
            }
            // A budget pause is released by an approval alone; say how
            // before the server refuses the plain resume.
            if let Ok(session) = Box::pin(target.rest_client().get_session(&session_id)).await {
                if session.status == ah_rest_api_contract::SessionStatus::PausedByBudget {
                    bail!("{}", paused_by_budget_resume_refusal(&session_id));
                }
            }
            let response =
                target.post_empty(&format!("/api/v1/sessions/{session_id}/resume")).await?;
            // If a message was supplied, deliver it into the (now resumed)
            // session through the unified delivery route so the continued
            // process consumes it as the next turn.
            if let Some(message) = args.message.as_ref() {
                target
                    .rest_client()
                    .prompt_session(
                        &session_id,
                        &SessionPromptRequest {
                            prompt: message.clone(),
                            from: None,
                            operation_id: None,
                        },
                    )
                    .await?;
            }
            if json {
                print_json_value(response)
            } else {
                write_stdout_line(format!("resumed {session_id}"))
            }
        }
        SessionCommands::Files(args) => {
            let response = fetch_session_files(config, &args).await?;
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
            let raw = fetch_session_file_content(config, &args).await?;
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
            // Federated-Remote-Daemon M3: a session on a connected server is
            // diffed through the local daemon's pooled connection.
            let brokered = Box::pin(crate::session_broker::broker_session_operation(
                config,
                &args.rest,
                &args.session_id,
                ah_server::session_router::SessionOperation::Diff {
                    path: args.path.clone(),
                    query: session_file_diff_query(&args),
                },
            ))
            .await?;
            let unknown = match brokered {
                crate::session_broker::Brokered::Remote { server, body } => {
                    return if args.path.is_some() {
                        let response: SessionFileDiffResponse =
                            crate::session_broker::decode_body(&server, body)?;
                        if json {
                            print_json(&response)
                        } else {
                            write_stdout(response.diff)
                        }
                    } else {
                        let response: SessionDiffResponse =
                            crate::session_broker::decode_body(&server, body)?;
                        if json {
                            print_json(&response)
                        } else {
                            write_stdout(response.diff)
                        }
                    };
                }
                crate::session_broker::Brokered::UsualPath { unknown } => unknown,
            };
            if args.path.is_some() {
                let response = crate::session_broker::with_unknown_note(
                    Box::pin(fetch_session_file_diff(config, &args)).await,
                    unknown,
                )?;
                if json {
                    print_json(&response)
                } else {
                    write_stdout(response.diff)
                }
            } else {
                let response = crate::session_broker::with_unknown_note(
                    Box::pin(fetch_session_diff(config, &args)).await,
                    unknown,
                )?;
                if json {
                    print_json(&response)
                } else {
                    write_stdout(response.diff)
                }
            }
        }
        SessionCommands::Timeline(args) => {
            // Federated-Remote-Daemon M3: brokered like `diff`.
            let brokered = Box::pin(crate::session_broker::broker_session_operation(
                config,
                &args.rest,
                &args.session_id,
                ah_server::session_router::SessionOperation::Timeline,
            ))
            .await?;
            let response: SessionTimelineResponse = match brokered {
                crate::session_broker::Brokered::Remote { server, body } => {
                    crate::session_broker::decode_body(&server, body)?
                }
                crate::session_broker::Brokered::UsualPath { unknown } => {
                    let usual = async {
                        let target = args.rest.client_or_observe_local_daemon(config).await?;
                        anyhow::Ok(
                            target.rest_client().get_session_timeline(&args.session_id).await?,
                        )
                    };
                    crate::session_broker::with_unknown_note(Box::pin(usual).await, unknown)?
                }
            };
            if json {
                print_json(&response)
            } else {
                write_stdout(format_session_timeline(&response))
            }
        }
        SessionCommands::Delivery(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let response: ah_rest_api_contract::SessionDeliveryOperationResponse = target
                .get_json(&session_delivery_path(
                    &args.session_id,
                    &args.operation_id,
                    std::env::var("AH_SESSION_ID").ok().as_deref(),
                ))
                .await?;
            if json {
                print_json(&response)
            } else {
                write_stdout(render_session_delivery(&response))
            }
        }
        SessionCommands::View(args) => handle_session_view(config, args).await,
        SessionCommands::Popup(args) => handle_session_popup(args).await,
        SessionCommands::SwitchAccount(args) => handle_session_switch_account(args).await,
        SessionCommands::Join(args) => handle_session_join(config, args).await,
        SessionCommands::ViewerExited(args) => {
            crate::viewer_respawn::on_tmux_pane_died(&args.spec, &args.pane)
        }
        SessionCommands::Run(args) => {
            let code = crate::session_run::handle_session_run(config, &args).await?;
            if code != 0 {
                // The command's own status is this command's (CLI/session.md
                // § "ah session run").
                std::process::exit(code);
            }
            Ok(())
        }
        SessionCommands::Attach(args) => {
            let session_id = args.session_id.clone();
            let result = handle_session_attach(config, args).await;
            // An attach placed in a multiplexer pane (`--split`, `--running`)
            // runs where nobody may read its terminal: a GNU screen window
            // closes the moment the command exits. Say in the log why it
            // ended, so a pane that vanished can be explained afterwards.
            if let Err(error) = &result {
                tracing::error!(
                    session_id = session_id.as_deref().unwrap_or("-"),
                    "ah session attach ended: {error:#}"
                );
            }
            result
        }
        SessionCommands::Snapshots(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
                if let Some(note) = empty_snapshots_note(&response, args.branchable) {
                    crate::rest_cli::write_stderr_line(note)?;
                }
                for snapshot in response.snapshots {
                    write_stdout_line(format!("{}\t{}", snapshot.id, snapshot.label))?;
                }
                Ok(())
            }
        }
        SessionCommands::Snapshot(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let response = target
                .rest_client()
                .branch_session(
                    &args.session_id,
                    // `ah session branch` is the HUMAN timeline fork: it holds
                    // REST authority, not a task-scoped SDK token, so it names
                    // no role and consumes no budget (M35).
                    &SessionBranchRequest {
                        snapshot_id: args.snapshot_id,
                        moment_id: args.moment_id,
                        name: args.name,
                        injected_message: args.injected_message,
                        ..SessionBranchRequest::default()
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
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
        // The SESSION DAG, as against `Branches`'s branch DAG. `Tree` is
        // `Children --recursive` with the flag implied, one implementation.
        SessionCommands::Children(args) => handle_session_children(config, json, args, false).await,
        SessionCommands::Tree(args) => handle_session_children(config, json, args, true).await,
        SessionCommands::Contract(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let record =
                target.rest_client().get_session_execution_contract(&args.session_id).await?;
            if json {
                write_stdout_line(serde_json::to_string_pretty(&record)?)?;
            } else {
                for line in session_contract_lines(&record) {
                    write_stdout_line(line)?;
                }
            }
            Ok(())
        }
        SessionCommands::Summarize(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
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
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let response = target
                .rest_client()
                .download_session_recording(
                    &args.session_id,
                    Some(&SessionRecordingQuery {
                        start_time: args.start_time,
                        end_time: args.end_time,
                        format: None,
                    }),
                )
                .await?;
            if let Some(output) = &args.output {
                let bytes = write_session_recording_output(output, &response)?;
                if json {
                    print_json_value(serde_json::json!({
                        "format": response.format,
                        "events": response.events.len(),
                        "moments": response.moments.len(),
                        "output": output.display().to_string(),
                        "outputBytes": bytes,
                    }))
                } else {
                    write_stdout_line(format!(
                        "wrote {} ({} events, {} bytes)",
                        output.display(),
                        response.events.len(),
                        bytes
                    ))
                }
            } else if json {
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
            let result = export_ahr_to_native_session_file(
                &args.ahr_file,
                &args.format,
                args.output.as_deref(),
                &args.identity.overrides(),
                args.target_version.as_deref(),
            )
            .await?;
            if json {
                print_json(&result)
            } else {
                write_stdout(format_convert_result(&result))
            }
        }
        SessionCommands::Migrate(args) => args.run(json).await,
        SessionCommands::Import(args) => {
            let agent = if let Some(agent) = &args.agent {
                tracing::info!("Agent type: {}", agent);
                Some(SessionFileAgent::from_export_format(agent)?)
            } else {
                tracing::info!("Agent type: auto-detect");
                None
            };
            if args.count {
                use crate::session_import_upload::count::{CountArgs, CountFormat};
                let format = args.format.unwrap_or(if json {
                    CountFormat::Json
                } else {
                    CountFormat::Text
                });
                return crate::session_import_upload::count::run(
                    CountArgs {
                        server: args.server,
                        agents: args.agents,
                        batch_size: args.batch_size,
                        missing_sample: args.missing_sample,
                    },
                    format,
                )
                .await;
            }
            if args.upload {
                return crate::session_import_upload::run(
                    crate::session_import_upload::UploadArgs {
                        session_file: args.session_file,
                        agent,
                        server: args.server,
                        all: args.all,
                        since: args.since,
                        agents: args.agents,
                        dry_run: args.dry_run,
                    },
                    json,
                )
                .await;
            }
            let session_file =
                args.session_file.context("a session file is required without --upload")?;
            tracing::info!("Importing {}", session_file.display());
            let result =
                import_native_session_file_to_ahr(&session_file, agent, args.output.as_deref())
                    .await?;
            if json {
                print_json(&result)
            } else {
                write_stdout(format_import_result(&result))
            }
        }
        SessionCommands::ResumeAhr(args) => args.run(json).await,
        SessionCommands::Plan(args) => {
            run_session_feature(config, json, &args.rest, &args.session_id, "plan", "").await
        }
        SessionCommands::Loop(args) => {
            run_session_feature(
                config,
                json,
                &args.rest,
                &args.session_id,
                crate::session_feature::LOOP_FEATURE,
                "",
            )
            .await
        }
        SessionCommands::Goal(args) => {
            run_session_feature(
                config,
                json,
                &args.rest,
                &args.session_id,
                crate::session_feature::GOAL_FEATURE,
                &args.objective,
            )
            .await
        }
        SessionCommands::Responsibility(args) => {
            crate::session_responsibility_cmd::run(config, json, args).await
        }
        SessionCommands::Mode(args) => {
            run_session_feature(
                config,
                json,
                &args.rest,
                &args.session_id,
                &args.mode_id,
                "",
            )
            .await
        }
    }
}

/// How a session-id argument of one subcommand is checked and expanded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionIdSlot {
    /// A REST-backed command. The argument is first asked for as given
    /// (`GET`), and expanded only on a definitive 404.
    ///
    /// `spawn` is whether the target may be reached through
    /// [`RestTargetArgs::client_or_observe_local_daemon`] — true when the
    /// command itself does exactly that, so resolving adds no side effect the
    /// command would not have. Otherwise only an explicit server or an
    /// already-running daemon is consulted.
    Rest { spawn: bool },
    /// `ah session report`: the local report store answers first, and REST is
    /// asked (never spawning a daemon) only when the store has no match.
    Report,
    /// `ah session view` / `attach`: a session socket on this machine for the
    /// argument as given wins without any network call, exactly as the
    /// commands' own local-first resolution does; otherwise as
    /// `Rest { spawn: false }`.
    LocalFirst,
}

/// The session-id arguments of `cmd`, each with the REST target that can list
/// its candidates and how it is resolved.
///
/// This is the one place that knows which subcommand carries a session id, so
/// prefix resolution ([`crate::session_id_resolve`]) is wired once for every
/// subcommand rather than in each arm. `join` is absent on purpose: its
/// `<TARGET>` is a URL or share link as often as an id, and
/// [`crate::session_join::classify_target`] owns that decision. A `view` with
/// an explicit `--session-socket` or `--remote-via-daemon` is absent too: it
/// names its endpoint and does not look the id up.
fn session_id_slots(
    cmd: &mut SessionCommands,
) -> Vec<(RestTargetArgs, SessionIdSlot, &mut String)> {
    use SessionIdSlot::{LocalFirst, Report, Rest};
    fn same<'a>(
        rest: &RestTargetArgs,
        id: &'a mut String,
    ) -> (RestTargetArgs, SessionIdSlot, &'a mut String) {
        (rest.clone(), SessionIdSlot::Rest { spawn: true }, id)
    }
    let mut slots: Vec<(RestTargetArgs, SessionIdSlot, &mut String)> = Vec::new();
    match cmd {
        // `--seed-from` names a session of the server the launch reads the
        // parent's recording from: the ambient one.
        SessionCommands::New(a) => {
            if let Some(id) = a.seed_from.as_mut() {
                slots.push((RestTargetArgs::default(), Rest { spawn: true }, id));
            }
        }
        SessionCommands::List(_)
        | SessionCommands::Join(_)
        | SessionCommands::ViewerExited(_)
        | SessionCommands::Export(_)
        | SessionCommands::Migrate(_)
        | SessionCommands::Import(_)
        | SessionCommands::ResumeAhr(_)
        // A label, not a session id.
        | SessionCommands::Responsibility(_)
        // The popup and the switch name the exact session id the app holds: the
        // daemon's viewer registry matches it, so nothing is resolved here.
        | SessionCommands::Popup(_)
        | SessionCommands::SwitchAccount(_)
        // `cost` resolves a bare session id to a local recording itself
        // (`session_cost::resolve_recording`), so it needs no server.
        | SessionCommands::Cost(_) => {}
        SessionCommands::Show(a) | SessionCommands::Get(a) => {
            slots.push(same(&a.rest, &mut a.session_id));
        }
        SessionCommands::Report(a) => slots.push((RestTargetArgs::default(), Report, &mut a.id)),
        // Each pane runs `ah session logs --follow [--server <s>] <id>`;
        // resolving here means an ambiguity is reported once, up front, instead
        // of in every pane, and on the server the panes will ask.
        SessionCommands::Watch(a) => {
            let target = RestTargetArgs {
                server: a.server.clone(),
                ..RestTargetArgs::default()
            };
            for id in &mut a.session_ids {
                slots.push((target.clone(), Rest { spawn: false }, id));
            }
        }
        SessionCommands::Logs(a) | SessionCommands::Tail(a) => {
            slots.push(same(&a.rest, &mut a.session_id));
        }
        SessionCommands::Prompt(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Participants(a)
        | SessionCommands::Timeline(a)
        | SessionCommands::Branches(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Delivery(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Share(a) => match &mut a.command {
            Some(SessionShareCommands::List(list)) => {
                slots.push(same(&list.rest, &mut list.session_id));
            }
            Some(SessionShareCommands::Revoke(revoke)) => {
                slots.push(same(&revoke.rest, &mut revoke.session_id));
            }
            None => {
                if let Some(id) = a.mint.session_id.as_mut() {
                    slots.push(same(&a.mint.rest, id));
                }
            }
        },
        SessionCommands::Pause(a) | SessionCommands::Stop(a) | SessionCommands::Cancel(a) => {
            slots.push(same(&a.rest, &mut a.session_id));
        }
        // `--native` names an agent-native session, not one of the server.
        SessionCommands::Resume(a) => {
            if let Some(id) = a.session_id.as_mut() {
                slots.push(same(&a.rest, id));
            }
        }
        SessionCommands::Priority(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Notify(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Rename(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Files(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::File(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Diff(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::View(a) => {
            if a.session_socket.is_none() && !a.remote_via_daemon {
                slots.push((a.rest.clone(), LocalFirst, &mut a.session_id));
            }
        }
        // A recording named with `--ahr` is read by path; only a session id
        // is looked up.
        SessionCommands::Traffic(a) => {
            if a.ahr.is_none() {
                if let Some(session_id) = a.session_id.as_mut() {
                    slots.push((a.rest.clone(), Rest { spawn: true }, session_id));
                }
            }
        }
        SessionCommands::Attach(a) => {
            if let Some(session_id) = a.session_id.as_mut() {
                slots.push((a.rest.clone(), LocalFirst, session_id));
            }
        }
        // Resolved as the attach resolves: a session on this machine first.
        SessionCommands::Run(a) => slots.push((a.rest.clone(), LocalFirst, &mut a.session_id)),
        SessionCommands::Snapshots(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Snapshot(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Moment(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Seek(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Branch(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::BranchFromSession(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Children(a) | SessionCommands::Tree(a) => {
            slots.push(same(&a.rest, &mut a.session_id));
        }
        SessionCommands::Contract(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Summarize(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Recording(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Plan(a) | SessionCommands::Loop(a) => {
            slots.push(same(&a.rest, &mut a.session_id));
        }
        SessionCommands::Goal(a) => slots.push(same(&a.rest, &mut a.session_id)),
        SessionCommands::Mode(a) => slots.push(same(&a.rest, &mut a.session_id)),
    }
    slots
}

/// Reach the REST target a slot may consult, or `None` when there is none.
async fn slot_rest_target(
    rest: &RestTargetArgs,
    config: &Config,
    spawn: bool,
) -> Option<RestTarget> {
    let target = if spawn {
        rest.client_or_observe_local_daemon(config).await
    } else {
        rest.client_or_local_daemon(config)
    };
    match target {
        Ok(target) => Some(target),
        Err(error) => {
            tracing::debug!("no REST target to resolve a session id prefix against: {error:#}");
            None
        }
    }
}

/// The report store's ids, or none when it has no location.
fn report_store_ids() -> Vec<String> {
    crate::session_report::reports_dir()
        .map(|dir| crate::session_id_resolve::stored_report_ids(&dir))
        .unwrap_or_default()
}

/// Resolve one REST-backed slot through the target's resolver
/// (`GET /api/v1/sessions/resolve`, `specs/Session-Handles.md` SH-AREQ7),
/// which reads ids, handles and id prefixes in the server's own store. Only
/// when it names nothing, and only when the target is this machine's daemon,
/// are client-side candidates listed: the daemon's sessions (its connected
/// servers' among them) and the local report store, which the resolver does
/// not search. A remote server's resolver has already searched everything
/// that server holds, and its sessions are not described by local reports.
async fn resolve_rest_slot(
    id: &str,
    rest: &RestTargetArgs,
    config: &Config,
    spawn: bool,
) -> Result<String> {
    use crate::session_id_resolve::{
        CandidateListing, expand_through_server, list_rest_target, resolve_rest_target,
    };
    let Some(target) = slot_rest_target(rest, config, spawn).await else {
        return Ok(id.to_string());
    };
    let local = !rest.has_configured_base_url(config);
    let resolved = expand_through_server(id, resolve_rest_target(&target, id), async {
        if !local {
            return CandidateListing::answered(Vec::new());
        }
        let mut candidates = list_rest_target(&target).await;
        candidates.ids.extend(report_store_ids());
        candidates
    })
    .await?;
    Ok(resolved)
}

/// Expand every session-id prefix in `cmd` to the full id, in place
/// (`specs/CLI/session.md` § "Session id prefixes").
///
/// A REST-backed argument is read by the target's resolver; one it cannot
/// check (no target, network failure, an error answer) is kept, so the
/// command meets the server on its own path. A full id is left alone without
/// any lookup.
async fn resolve_session_id_prefixes(cmd: &mut SessionCommands, config: &Config) -> Result<()> {
    use crate::session_id_resolve::{
        OriginalLookup, is_full_session_id, list_rest_target, match_session_id, probe_report_store,
        resolve_against,
    };
    for (rest, slot, id) in session_id_slots(cmd) {
        if is_full_session_id(id.trim()) {
            continue;
        }
        let resolved = match slot {
            SessionIdSlot::Rest { spawn } => resolve_rest_slot(id, &rest, config, spawn).await?,
            SessionIdSlot::LocalFirst => {
                if discover_session_socket(id, None).is_ok() {
                    continue;
                }
                resolve_rest_slot(id, &rest, config, false).await?
            }
            SessionIdSlot::Report => {
                let Ok(dir) = crate::session_report::reports_dir() else {
                    continue;
                };
                // A stored report for the argument as given (or an id the
                // store refuses as a path, which `report` then reports): kept.
                if probe_report_store(&dir, id) != OriginalLookup::NotFound {
                    continue;
                }
                let stored = crate::session_id_resolve::stored_report_ids(&dir);
                match match_session_id(id, stored.iter().map(String::as_str))? {
                    Some(full) => full,
                    // Nothing stored matches: the REST list may still name the
                    // full id, whose missing report is then reported by its
                    // full name. Never starts a daemon, and bounded by the
                    // lookup timeout.
                    None => match slot_rest_target(&rest, config, false).await {
                        Some(target) => resolve_against(id, &list_rest_target(&target).await)?,
                        None => id.clone(),
                    },
                }
            }
        };
        *id = resolved;
    }
    Ok(())
}

/// Dispatch `ah session share` (mint / list / revoke), the CLI form of the
/// WebUI top-bar Share control (Session-Sharing M12). Reuses the existing M6
/// mint / list / revoke endpoints and the M5 origin resolution — no new REST
/// surface, token model, or access-control logic.
async fn handle_session_share(config: &Config, json: bool, args: SessionShareArgs) -> Result<()> {
    match args.command {
        Some(SessionShareCommands::List(list_args)) => {
            session_share_list(config, json, list_args).await
        }
        Some(SessionShareCommands::Revoke(revoke_args)) => {
            session_share_revoke(config, json, revoke_args).await
        }
        None => session_share_mint(config, json, args.mint).await,
    }
}

/// Dispatch `ah session attach <SESSION_ID>` — see `specs/CLI/session.md`.
///
/// The command's promise is that locality is not something the user states.
/// [`crate::session_attach_resolve::resolve_attach`] decides where to go;
/// everything after that point is the same follower runtime over a different
/// stream, which is what makes "the same command wherever the session is"
/// true rather than merely claimed.
///
/// The two `println!`s are the command's OUTPUT, not logging: the user needs
/// to be told which of the two endings happened, and
/// `specs/Logging-Guidelines.md` reserves stdout for exactly this.
#[allow(clippy::disallowed_methods)]
async fn handle_session_attach(config: &Config, mut args: SessionAttachArgs) -> Result<()> {
    use crate::session_attach_resolve::{AttachRoute, ResolutionInputs, resolve_attach};
    use crate::session_attach_terminal::run_attached_terminal;

    // LU-M4: the two halves of an in-place viewer upgrade, run in the new build
    // by the old viewer (`specs/Live-Upgrades.md` § Viewer Upgrades). The check
    // only proves this build can follow the session; the resume becomes the
    // viewer the state describes, duties included, and attaches as it did.
    if let Some(state_file) = &args.check_viewer {
        return crate::viewer_upgrade::answer_check(state_file).await;
    }
    // The crash path: become the viewer the respawn spec records.
    if let Some(spec_file) = &args.respawned_viewer {
        #[cfg(unix)]
        return Err(crate::viewer_respawn::exec_respawned(spec_file));
        #[cfg(not(unix))]
        anyhow::bail!(
            "{}: a viewer is respawned only on Unix",
            spec_file.display()
        );
    }
    // A resumed viewer follows the socket its state names, the one its check
    // proved it can follow, rather than resolving the route again.
    let mut resumed_socket: Option<PathBuf> = None;
    if let Some(state_file) = args.resume_viewer.take() {
        let state = crate::viewer_upgrade::RestartState::read(&state_file)?;
        if let Err(error) = std::fs::remove_file(&state_file) {
            tracing::warn!(
                component = "ah-cli",
                operation = "viewer_upgrade",
                path = %state_file.display(),
                error = %error,
                "could not remove the viewer's restart state"
            );
        }
        if let Some(mode) = state.terminal {
            crate::viewer_upgrade::restore_terminal_on_exit(mode);
        }
        if state.launched {
            args.launched = Some(state.session_id);
        } else {
            args.session_id = Some(state.session_id);
        }
        args.read_only = state.read_only;
        args.backlog = state.backlog;
        resumed_socket = Some(state.socket);
    }

    // Self-Hosted-Fleet M6: `--running` and `--split` place the attachment in
    // the user's multiplexer instead of running it in this terminal. The
    // placed pane runs this same command without them.
    crate::session_attach_placement::validate_flags(&args)?;
    if args.running {
        return crate::session_attach_placement::attach_running(config, &args).await;
    }
    if let Some(split) = args.split {
        return crate::session_attach_placement::attach_placed(config, &args, split.into()).await;
    }
    let launched = args.launched.is_some();
    let session_id = args
        .launched
        .clone()
        .or_else(|| args.session_id.clone())
        .context("a session id is required unless --running is given")?;

    let server = attach_server_choice(config, &args.rest);

    // Local first, and answered without any network call: an explicit socket,
    // or one discoverable under this machine's session-socket directory. A
    // detached run has none (its viewers attach through the daemon), so a miss
    // falls through to the daemon route, as for any other attach.
    let local_socket = if let Some(socket) = resumed_socket.filter(|socket| {
        cfg!(unix) && ah_recorder::passthrough_recorder::session_socket_is_served(socket)
    }) {
        Some(socket)
    } else if launched {
        launched_runner_socket(&session_id).await
    } else {
        discover_session_socket(&session_id, None).ok()
    };

    // The fleet is asked ONLY when local missed. `resolve_attach` guarantees
    // it would not consult the callback on a local hit; not making the call at
    // all is the same guarantee enforced where the call actually happens.
    //
    // With no server configured, "here" still includes this machine's daemon.
    // A session launched directly from a terminal (`ah claude`, …) has no
    // session socket for the local probe to find: its recorder reports to the
    // daemon instead (`specs/Auto-Daemonization.md` § "The two-process model"),
    // and the daemon serves the terminal on the same WebSocket a fleet attach
    // uses (`specs/REST-Service/API.md` § "Attach Session Terminal": "the
    // single endpoint behind both `ah session attach` … and the WebUI").
    // Without this step such a session was "No session … here or in your
    // fleet" on the very machine running it.
    //
    // Self-Hosted-Fleet M5: a named server resolves through the catalog like
    // every other `--server`, and the client it yields — carrying the stored
    // session or the catalog API key — authenticates both the lookup and the
    // terminal WebSocket upgrade.
    let mut via_local_daemon = false;
    let mut fleet_client: Option<ah_rest_client::RestClient> = None;
    // One budget for the whole first connection — the lookup and the
    // WebSocket upgrade — so `--connect-timeout` bounds what the user waits.
    let mut first_connect = crate::session_attach::FirstConnectBackoff::new(
        args.connect_timeout
            .unwrap_or(crate::session_attach::DEFAULT_FIRST_CONNECT_DEADLINE),
    );
    // Self-Hosted-Fleet M13: with no server named, a session this machine's
    // daemon does not hold may run on one of its connected servers; the
    // daemon then attaches it there and hands this command the terminal.
    let mut brokered: Option<(String, ah_ipc::BoxedIpcStream)> = None;
    let mut unknown_note: Option<String> = None;
    let (server, fleet_has_it) = if local_socket.is_some() {
        (
            server.map(|value| resolve_server_origin(config, &value).unwrap_or(value)),
            false,
        )
    } else {
        match &server {
            Some(value) => {
                let target = args.rest.client_for_server(value, config)?;
                let origin = target.base_url().as_str().trim_end_matches('/').to_string();
                let has_it =
                    session_exists_in_fleet(&target, &session_id, &origin, &mut first_connect)
                        .await?;
                fleet_client = Some(target.rest_client().clone());
                (Some(origin), has_it)
            }
            None => match local_daemon_origin_holding(config, &args.rest, &session_id).await {
                Some(origin) => {
                    via_local_daemon = true;
                    (Some(origin), true)
                }
                None => {
                    let (cols, rows) = crate::session_attach_terminal::current_viewport();
                    let options = ah_server::upstream::TerminalAttachOptions {
                        read_only: args.read_only,
                        backlog: args.backlog.clone(),
                        cols,
                        rows,
                    };
                    match Box::pin(crate::session_broker::broker_terminal_attach(
                        config,
                        &args.rest,
                        &session_id,
                        &options,
                    ))
                    .await?
                    {
                        crate::session_broker::BrokeredAttach::Attached { server, stream } => {
                            brokered = Some((server, stream));
                        }
                        crate::session_broker::BrokeredAttach::UsualPath { unknown } => {
                            unknown_note = unknown;
                        }
                    }
                    (None, false)
                }
            },
        }
    };

    // Prediction is left on its default policy rather than exposed as a flag:
    // the spec's flag set is deliberately small, and `auto` already does the
    // right thing on both sides of the split (off locally, on across a
    // network, decided by a measured round trip rather than a guess).
    let prediction_mode = crate::show_execution::PredictionMode::Auto;
    let prediction_threshold = std::time::Duration::from_millis(15);

    if let Some((server, stream)) = brokered {
        tracing::info!(
            session_id = %session_id,
            server = %server,
            "attached through the local daemon to a session on a connected server"
        );
        let facts = spawn_attach_session_facts(&args.rest, None, &session_id);
        let _viewing = attach_viewing_heartbeat(&args.rest, None, &session_id);
        let exit = run_attached_terminal(
            stream,
            args.read_only,
            crate::session_attach_terminal::Prediction {
                mode: prediction_mode,
                threshold: prediction_threshold,
                // The terminal crosses the network behind the daemon.
                transport: crate::show_execution::PredictionTransport::RemoteViaDaemon,
            },
            Some(stop_on_close(&session_id)),
            facts,
            None,
            // Through the daemon: no runner socket to find again.
            None,
        )
        .await?;
        report_attach_exit(&session_id, exit);
        return Ok(());
    }

    let inputs = ResolutionInputs {
        local_session_ids: local_socket
            .as_ref()
            .map(|_| vec![session_id.clone()])
            .unwrap_or_default(),
        server: server.clone(),
        token: args.token.clone(),
        base_url: None,
    };

    let route = crate::session_broker::with_unknown_note(
        resolve_attach(&session_id, &inputs, |_| fleet_has_it)
            .map_err(|e| anyhow::anyhow!("{}", e.message())),
        unknown_note,
    )?;

    let exit = match route {
        AttachRoute::Local { .. } => {
            let socket = local_socket.context("local route without a resolved socket")?;
            let stream = crate::session_attach_terminal::connect_local(&socket).await?;
            let facts = spawn_attach_session_facts(&args.rest, None, &session_id);
            let _viewing = attach_viewing_heartbeat(&args.rest, None, &session_id);
            // A viewer of the runner's own socket upgrades in place (LU-M4);
            // the other routes reach the session through a daemon or a server,
            // which a new build would have to resolve again.
            let upgrade = crate::viewer_upgrade::ViewerUpgrade::for_local_attach(
                &session_id,
                &socket,
                launched,
                args.read_only,
                args.backlog.clone(),
            );
            // A crashed viewer is started again in its pane (LU-M4); one that
            // ends cleanly disarms first, so its pane ends as it would have.
            let respawn = arm_viewer_respawn(&session_id, &socket, launched, &args);
            let exit = run_attached_terminal(
                stream,
                args.read_only,
                crate::session_attach_terminal::Prediction {
                    mode: prediction_mode,
                    threshold: prediction_threshold,
                    transport: crate::show_execution::PredictionTransport::Local,
                },
                Some(stop_on_close(&session_id)),
                facts,
                upgrade,
                // The runner's own socket: the viewer lives through the
                // runner's replacement for an agent upgrade by connecting to
                // the same path again (`specs/Live-Upgrades.md` § Stop and
                // resume, steps 3 and 6).
                Some(crate::session_attach_terminal::Reconnect::local(
                    &session_id,
                    &socket,
                )),
            )
            .await?;
            if let Some(spec_file) = &respawn {
                crate::viewer_respawn::disarm(spec_file);
            }
            exit
        }
        AttachRoute::Fleet { session_id, server } => {
            let close_target = session_id.clone();
            // The server that holds the session answers for its snapshot mode.
            let snapshot_client = match &fleet_client {
                Some(client) => Some(client.clone()),
                None => args
                    .rest
                    .client_for_base_url(&server)
                    .ok()
                    .map(|target| target.rest_client().clone()),
            };
            // The heartbeat goes where the snapshot question does: to the
            // server that holds the session, whose scheduler holds its item.
            let _viewing =
                attach_viewing_heartbeat(&args.rest, snapshot_client.clone(), &session_id);
            let facts = spawn_attach_session_facts(&args.rest, snapshot_client, &session_id);
            let (cols, rows) = crate::session_attach_terminal::current_viewport();
            let stream = crate::session_attach::connect_within(
                crate::session_attach::AttachRequest {
                    server,
                    session_id,
                    read_only: args.read_only,
                    backlog: args.backlog.clone(),
                    cols,
                    rows,
                    client: fleet_client.clone(),
                },
                &mut first_connect,
            )
            .await?;
            run_attached_terminal(
                stream,
                args.read_only,
                crate::session_attach_terminal::Prediction {
                    mode: prediction_mode,
                    threshold: prediction_threshold,
                    // A fleet attach crosses a network, which is exactly the case
                    // predictive echo exists for. This machine's own daemon does
                    // not.
                    transport: if via_local_daemon {
                        crate::show_execution::PredictionTransport::Local
                    } else {
                        crate::show_execution::PredictionTransport::RemoteViaDaemon
                    },
                },
                Some(stop_on_close(&close_target)),
                facts,
                None,
                // Through a server: a hand-over ends the stream, as before.
                None,
            )
            .await?
        }
        // A share link is a different authorization model, and `ah session
        // join` already implements it. Attaching with one is that command.
        AttachRoute::Share {
            session_id,
            token,
            base_url,
        } => {
            return join_remote_share(
                config,
                &args.rest,
                // `join_remote_share` already fails with a clear "no server
                // origin" when neither the link nor the config names one.
                base_url.or(server),
                session_id,
                token,
                None,
                args.read_only,
                None,
                // `ah session attach <link>` is the user's own command.
                ah_intents::OriginKind::Surface,
            )
            .await;
        }
    };

    // A session that ended without a status the recorder reported exits 1: it
    // must not look like the agent succeeded. A detach keeps the command's own 0.
    let status = match &exit {
        crate::session_attach_terminal::AttachExit::SessionEnded { status } => {
            Some(status.unwrap_or(UNREPORTED_STATUS_EXIT))
        }
        // No runner took the session over: not the agent's failure, and not
        // an end. `EX_TEMPFAIL`, like a session whose rollback failed.
        crate::session_attach_terminal::AttachExit::ReplacementLost { .. } => {
            Some(crate::session_attach_terminal::REPLACEMENT_LOST_EXIT)
        }
        crate::session_attach_terminal::AttachExit::Detached => None,
    };
    let replacement_lost = matches!(
        exit,
        crate::session_attach_terminal::AttachExit::ReplacementLost { .. }
    );
    report_attach_exit(&session_id, exit);
    if launched {
        exit_as_the_agent_did(status);
    } else if replacement_lost {
        // A viewer that gave up waiting through a runner replacement ends with
        // `EX_TEMPFAIL` launched or not (the operator's decision of
        // 2026-11-12); the other ends of a plain attach exit 0, as before.
        exit_as_the_agent_did(status);
    }
    Ok(())
}

/// Arm this viewer's pane for a crash respawn when the viewer is the pane's
/// own process (`crate::viewer_respawn`); returns the spec file to remove on a
/// clean exit. The respawned viewer is started as this one was: the same
/// session, duties and mode.
fn arm_viewer_respawn(
    session_id: &str,
    socket: &std::path::Path,
    launched: bool,
    args: &SessionAttachArgs,
) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let spec_file = crate::viewer_respawn::spec_path(socket.parent()?)?;
        let mut argv: Vec<String> = vec!["session".into(), "attach".into()];
        if launched {
            argv.extend(["--launched".to_string(), session_id.to_string()]);
        } else {
            argv.push(session_id.to_string());
        }
        if args.read_only {
            argv.push("--read-only".into());
        }
        if let Some(backlog) = &args.backlog {
            argv.extend(["--backlog".to_string(), backlog.clone()]);
        }
        match crate::viewer_respawn::RespawnSpec::for_this_viewer(session_id, socket, argv) {
            Ok(spec) => {
                crate::viewer_respawn::arm(&spec_file, &spec);
                Some(spec_file)
            }
            Err(error) => {
                tracing::warn!(
                    component = "ah-cli",
                    operation = "viewer_respawn",
                    error = %format!("{error:#}"),
                    "the viewer's pane is not armed for a crash respawn"
                );
                None
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (session_id, socket, launched, args);
        None
    }
}

/// How long the viewer of a launch waits for its runner's session socket.
const LAUNCHED_SOCKET_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The runner's session socket, for the viewer of a launch (`--launched`).
///
/// The launch execs its viewer once the runner has survived its grace period,
/// which can be before the runner serves `runner.sock`. A viewer that resolved
/// its route at that moment fell through to the daemon's terminal WebSocket
/// for its whole life, and a viewer on that route can neither repaint from the
/// runner's screen nor upgrade in place (`specs/Live-Upgrades.md` § Viewer
/// Upgrades). The runner of a launch always serves the socket on Unix, so the
/// viewer waits for it, up to [`LAUNCHED_SOCKET_WAIT`], before it falls back.
async fn launched_runner_socket(session_id: &str) -> Option<PathBuf> {
    let deadline = std::time::Instant::now() + LAUNCHED_SOCKET_WAIT;
    loop {
        if let Ok(socket) = discover_session_socket(session_id, None) {
            return Some(socket);
        }
        if cfg!(not(unix)) || std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// What the viewer's close command does: stop the session through the same
/// `ah session stop` the command line runs, in the background, so the viewer
/// keeps showing the session until it ends (`specs/CLI/session.md`).
///
/// The stop runs as a child process rather than through this process's own
/// session handler, so it takes the same route a person's `ah session stop`
/// takes, including the daemon and any server the session lives on.
fn stop_on_close(session_id: &str) -> crate::session_attach_terminal::OnClose {
    let session_id = session_id.to_string();
    std::sync::Arc::new(move || {
        let Ok(program) = std::env::current_exe() else {
            return;
        };
        let session_id = session_id.clone();
        std::thread::spawn(move || {
            let _ = std::process::Command::new(program)
                .args(["session", "stop"])
                .arg(&session_id)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    })
}

/// The exit status of a launched viewer whose session ended with no status the
/// recorder reported: a failure, never a success the agent did not show.
const UNREPORTED_STATUS_EXIT: u32 = 1;

/// Exit with the agent's status, so a launch behaves in its pane as the agent
/// ran in it (`specs/Live-Upgrades.md` § What the foreground viewer still owes).
///
/// Exits the process rather than returning: the viewer is the whole of this
/// process, and the status must reach the shell that ran `ah <agent>`. The
/// terminal guard has already been dropped by the time the attach returned.
/// Without a status (the viewer detached) this returns and the command exits 0,
/// as an ordinary attach does.
fn exit_as_the_agent_did(status: Option<u32>) {
    if let Some(code) = status {
        // Shell exit statuses are a byte; a larger recorded value has no
        // faithful form in one, so it is truncated as the shell would.
        std::process::exit((code & 0xff) as i32);
    }
}

/// Say which of the two things happened. "Detached" and "the session ended"
/// leave the user in completely different situations, and a silent exit makes
/// them look identical. The outcome is the command's output, which
/// `specs/Logging-Guidelines.md` reserves stdout for.
#[allow(clippy::disallowed_methods)]
fn report_attach_exit(session_id: &str, exit: crate::session_attach_terminal::AttachExit) {
    use crate::session_attach_terminal::AttachExit;
    match exit {
        AttachExit::Detached => {
            println!(
                "Detached from {}. The session is still running.",
                session_id
            );
        }
        AttachExit::SessionEnded { .. } => {
            println!("Session {session_id} ended.");
        }
        AttachExit::ReplacementLost { waited } => {
            println!(
                "Session {session_id}: its runner was replaced for an agent upgrade and no new \
                 runner answered within {} s. The session may still be running or recoverable: \
                 `ah session attach {session_id}` tries again.",
                waited.as_secs()
            );
        }
    }
}

/// Ask the configured server whether it knows this session.
///
/// Best-effort by design: a server that cannot be reached is not evidence that
/// the session does not exist, but it IS a reason to fall through to the share
/// path rather than fail here — the next step produces a message that names
/// the real problem.
///
/// A failure that may pass by itself (nothing listening yet, a dropped or
/// timed-out connection, a `5xx` from a server that is starting) is asked
/// again, with `backoff`'s capped backoff, until its deadline: under load the
/// first request routinely misses, and answering "no such session" then made
/// an attach placed in a pane exit at once. Only once the deadline passes is
/// the server taken to be unreachable.
///
/// A server that refuses the credential is different: it was reached, and
/// "no such session" would send the user looking for the wrong problem. That
/// fails here, at once, naming how to authenticate (Self-Hosted-Fleet.md
/// §3.5). Any other answer (a `404` for an unknown session, …) is final too.
pub(crate) async fn session_exists_in_fleet(
    target: &crate::rest_cli::RestTarget,
    session_id: &str,
    origin: &str,
    backoff: &mut crate::session_attach::FirstConnectBackoff,
) -> Result<bool> {
    use ah_rest_client::RestClientError;
    loop {
        // Bounded: the REST client has no request timeout of its own, and a
        // server that accepted the connection but never answers must not
        // hang the attach. Running out of time counts as transient.
        let answer = tokio::time::timeout(
            crate::session_attach::CONNECT_ATTEMPT_TIMEOUT,
            target.rest_client().get_session(session_id),
        )
        .await
        .unwrap_or(Err(RestClientError::Timeout));
        match answer {
            Ok(_) => return Ok(true),
            Err(RestClientError::ServerError { status, .. })
                if status == reqwest::StatusCode::UNAUTHORIZED =>
            {
                bail!("{}", unauthorized_message(origin, target.rest_client()))
            }
            // A renewal that could not produce a credential says why itself (it
            // names `ah login`).
            Err(RestClientError::Auth(message)) => bail!("{message}"),
            Err(err) if rest_error_is_transient(&err) => {
                tracing::debug!(
                    origin,
                    session_id,
                    error = %err,
                    "the session lookup failed transiently; retrying"
                );
                if !backoff.pause().await {
                    tracing::warn!(
                        origin,
                        session_id,
                        error = %err,
                        "the server did not answer the session lookup within {}s",
                        backoff.budget().as_secs_f32()
                    );
                    return Ok(false);
                }
            }
            Err(_) => return Ok(false),
        }
    }
}

/// Whether a REST failure may pass by itself: the server could not be reached
/// or did not answer in time, or answered `5xx`. A `4xx` is the server's
/// answer, and a malformed response will not improve by asking again.
pub(crate) fn rest_error_is_transient(err: &ah_rest_client::RestClientError) -> bool {
    use ah_rest_client::RestClientError;
    match err {
        RestClientError::Http(err) => {
            err.is_connect()
                || err.is_timeout()
                || err.is_request()
                || err.status().is_some_and(|status| status.is_server_error())
        }
        RestClientError::ServerError { status, .. } => status.is_server_error(),
        RestClientError::Timeout => true,
        _ => false,
    }
}

/// The message for a `401` from `origin`: what was presented, and how to fix it.
pub(crate) fn unauthorized_message(origin: &str, client: &ah_rest_client::RestClient) -> String {
    let presented = match client.effective_auth().method {
        ah_rest_client::AuthMethod::None => "no credential was presented",
        _ => "the credential presented was refused",
    };
    format!(
        "the server at {origin} refused the request (HTTP 401 Unauthorized): {presented}. Sign in \
         with `ah login --server <NAME|URL>`, or give its `[servers.<name>]` entry an \
         `api_key_file`"
    )
}

/// The origin URL `value` (a `[servers.<name>]` catalog name or a raw URL)
/// names, resolved as every `--server` is ([`crate::server_access`]).
fn resolve_server_origin(config: &Config, value: &str) -> Result<String> {
    if value.starts_with("http://") || value.starts_with("https://") {
        return Ok(value.to_string());
    }
    let ctx = crate::server_access::ServerAccessContext::for_config(config);
    Ok(crate::server_access::resolve_server_access(value, &ctx)?.url)
}

/// The origin of this machine's daemon when it holds `session_id`.
///
/// Observer mode: an attach must not start a daemon just to learn that it
/// knows nothing. `None` when no daemon is running or it has no such session.
pub(crate) async fn local_daemon_origin_holding(
    config: &Config,
    rest: &RestTargetArgs,
    session_id: &str,
) -> Option<String> {
    let target = rest.client_or_observe_local_daemon(config).await.ok()?;
    target.rest_client().get_session(session_id).await.ok()?;
    Some(target.base_url().as_str().trim_end_matches('/').to_string())
}

/// The server an attach asks about fleet sessions, as the user named it (a
/// URL or a `[servers.<name>]` catalog name), or `None` for "this machine".
///
/// Remote Mode §4: a direct `--api-base-url` / `AH_API_BASE_URL` is the
/// explicit remote origin and takes precedence over `--server`,
/// `--remote-server`, and the configured default. It routes the terminal
/// WebSocket straight at the named server with no local daemon.
///
/// One function because the placed form (`--split`, `--running`) hands this
/// same value to the pane it opens as `--server`: a placed attach must reach
/// the server this one would have.
pub(crate) fn attach_server_choice(config: &Config, rest: &RestTargetArgs) -> Option<String> {
    crate::rest_cli::direct_api_base_url_for(rest)
        .or_else(|| rest.server.clone())
        .or_else(|| rest.remote_server.clone())
        .or_else(|| config.startup().remote_server.clone())
        .filter(|server| !server.trim().is_empty())
}

/// Dispatch `ah session join <TARGET>` — the liberal front door to attaching to
/// a session. The single positional target is classified by the pure
/// [`crate::session_join::classify_target`] (WebUI permalink /
/// `agent-harbor://` link / bare id+`--token` / local name-or-id); a
/// `LocalSession` classification is dispatched down the *unchanged*
/// [`handle_session_view`] path (`ah session join <local-id>` is exactly
/// `ah session view <local-id>`), while the remote arms are intentionally
/// deferred to a later stage and return a clear "not yet implemented" error.
async fn handle_session_join(config: &Config, args: SessionJoinArgs) -> Result<()> {
    use crate::session_join::{JoinFlags, JoinTarget, classify_target};

    // Resolve the server hint for classification: an explicit `--server` wins,
    // then the flattened `--remote-server`, then the configured remote-server.
    // A catalog name resolves to its URL here, as it does for every other
    // `--server` (Self-Hosted-Fleet.md §3.5); the join arms need an origin.
    let server = args
        .rest
        .server
        .clone()
        .or_else(|| args.rest.remote_server.clone())
        .or_else(|| config.startup().remote_server.clone())
        .map(|server| resolve_server_origin(config, &server))
        .transpose()?;

    let flags = JoinFlags {
        token: args.token.clone(),
        server,
        mode: args.mode.map(Into::into),
    };

    let target = classify_target(&args.target, &flags)
        .map_err(|e| anyhow::anyhow!("cannot join {:?}: {e}", args.target))?;

    match target {
        // Attaching to a local session is exactly `ah session view <ID>`: build
        // the equivalent `SessionViewArgs` from the local passthrough flags and
        // delegate to the unchanged follower path.
        JoinTarget::LocalSession { name_or_id } => {
            let view_args = SessionViewArgs {
                rest: args.rest,
                session_id: name_or_id,
                session_socket: args.session_socket,
                id: args.id,
                remote_via_daemon: args.remote_via_daemon,
                daemon_socket: args.daemon_socket,
                predict: args.predict,
                predict_threshold_ms: args.predict_threshold_ms,
            };
            handle_session_view(config, view_args).await
        }
        // A shared session reached through a capability token: resolve the token
        // to its scoped descriptor, then render the live/replay `SessionEvent`
        // stream read-only in the Agent Activity viewer (S3). `suggest` / `drive`
        // INPUT wiring lands in S4; S3 renders every mode read-only.
        JoinTarget::RemoteShare {
            base_url,
            session_id,
            token,
            mode_hint,
        } => {
            join_remote_share(
                config,
                &args.rest,
                base_url,
                session_id,
                token,
                mode_hint,
                args.read_only,
                args.as_user.clone(),
                args.intent_origin.unwrap_or(ah_intents::OriginKind::Surface),
            )
            .await
        }
        // A remote server session without a share token. The Stage 1 classifier
        // never produces this variant; keep the deferral honest and specific.
        JoinTarget::RemoteSession { .. } => {
            bail!(
                "joining a non-shared remote session from the terminal is not yet implemented \
                 (coming in a later release); for now, open it in the WebUI"
            )
        }
    }
}

/// Shared entry for routing an `agent-harbor://shared/<id>?st=<token>[&host=]`
/// URL received by `ah open` into the terminal joiner. It builds the exact
/// equivalent of `ah session join <url>` (the URL is the positional target; every
/// local-passthrough flag takes its default) and dispatches through the *same*
/// [`handle_session_join`] flow, so `ah open`'s shared-link path and `ah session
/// join` can never diverge. The origin is resolved from the link's `host=` param,
/// else the configured `remote-server` (via `handle_session_join`); when neither
/// resolves, `join_remote_share` fails with a clear "no server origin" error.
pub async fn join_from_open_url(config: &Config, url: String) -> Result<()> {
    let args = SessionJoinArgs {
        rest: RestTargetArgs::default(),
        target: url,
        token: None,
        mode: None,
        read_only: false,
        session_socket: None,
        id: None,
        remote_via_daemon: false,
        daemon_socket: None,
        predict: crate::show_execution::PredictionMode::Auto,
        predict_threshold_ms: 15,
        as_user: None,
        // `ah open` delivers with origin `os` (`specs/Intents.md` § Origins, D1):
        // an agent or a script can run it as easily as the user can.
        intent_origin: Some(ah_intents::OriginKind::Os),
    };
    handle_session_join(config, args).await
}

/// Join a `view` / `suggest` / `drive` **shared session** from the terminal
/// (`ah session join <permalink>` — Session-Sharing "ah session join" S3+S4).
/// Resolves the capability token to its [`SharedViewDescriptor`], opens the
/// auth-free `/s/{id}?st=` SSE stream from history cursor 0 (replay then live
/// tail), and renders it in the Agent Activity viewer.
///
/// * **view** (or `--read-only`): read-only — no native view, a passive
///   "viewing …" banner, no composer. The `st` token is the sole authorization
///   for the stream; no identity headers ride the SSE route.
/// * **suggest** / **drive** (S4): the structured composer is enabled and each
///   composed prompt is dispatched to the network — `drive` steers the agent via
///   `POST /shared/{id}/drive` (attributed `[from: X (guest)]`), `suggest`
///   enqueues a proposal via `POST /sessions/{id}/suggestions` (delivered only
///   after the owner approves). Both carry the caller's bearer plus an
///   `x-ah-user-id` attribution header — no authority header.
///
/// The effective interactive capability is read from `descriptor.mode` — the
/// server's `effective_capability` *after* intersecting the grant with the
/// grantee's server-resolved org-context authority (the authenticated principal;
/// locally, the solo default). `--read-only` may only DOWNGRADE the effective
/// mode to view; it never upgrades, and the `--mode` hint is never trusted over
/// the resolved descriptor.
#[allow(clippy::too_many_arguments)]
async fn join_remote_share(
    _config: &Config,
    rest: &RestTargetArgs,
    base_url: Option<String>,
    session_id: String,
    token: String,
    mode_hint: Option<ah_rest_api_contract::sharing::ShareMode>,
    read_only: bool,
    as_user: Option<String>,
    intent_origin: ah_intents::OriginKind,
) -> Result<()> {
    use ah_core::session_event_from_contract;
    use ah_rest_api_contract::sharing::{GranteeIdentity, ShareMode};
    use futures_util::StreamExt;
    use std::sync::Arc;

    // A full permalink / scheme-link with `host=` carries the origin; the bare
    // `--token` form requires an explicit `--server` (the S1 classifier already
    // enforces that), so a missing base_url here is a genuine misconfiguration.
    let base_url = base_url.context(
        "no server origin for the shared session: pass a full permalink or add --server <URL>",
    )?;
    let target = rest.client_for_base_url(&base_url)?;
    // An owned client backs the resolve call, the SSE bridge thread, and the
    // input-dispatch thread (`RestClient` is cheaply cloneable and `Send`).
    let client = Arc::new(target.rest_client().clone());

    // The grantee's ATTRIBUTION identity (`x-ah-user-id`) — who to record as the
    // actor. It asserts no authority: locally the solo default authorizes
    // drive/suggest; against a hosted server the caller's authenticated principal
    // does. `--as <user>` overrides; otherwise fall back to `$USER`, then a
    // generated id.
    let identity = match as_user
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
    {
        Some(user_id) => GranteeIdentity::for_local_user(user_id),
        None => GranteeIdentity::default(),
    };
    let display_name = identity.user_id.clone();

    // Resolve the capability token into its scoped descriptor, WITH the grantee
    // identity so `descriptor.mode` reflects the true effective capability (a
    // drive/suggest token resolved anonymously is capped at view). A rejected
    // token (revoked / expired / session-mismatch / insufficient-mode) or any 403
    // surfaces as a clear user-facing message.
    let descriptor = client
        .resolve_shared_as(&session_id, &token, mode_hint, Some(&identity))
        .await
        .map_err(|e| describe_share_error(&e))?;

    // Effective mode: the resolved descriptor is the source of truth. `--read-only`
    // may only DOWNGRADE to view (never upgrade); the `--mode` hint is never
    // trusted over the descriptor.
    let mut effective = descriptor.clone();
    if read_only {
        effective.mode = ShareMode::View;
    }

    // A `drive` join from a link asks first (`specs/Intents.md` § Joining a
    // shared session to drive it, D4): before the roster registration and
    // before the composer is enabled. The resolved grant decides, never the
    // link's `scope=` hint or `--mode`.
    let resolved_grant = match effective.mode {
        ShareMode::View => ah_intents::JoinGrant::View,
        ShareMode::Suggest => ah_intents::JoinGrant::Suggest,
        ShareMode::Drive => ah_intents::JoinGrant::Drive,
    };
    if ah_intents::drive_join_asks(intent_origin, resolved_grant) {
        let prompt = crate::drive_join_confirm::DriveJoinPrompt {
            session_id: session_id.clone(),
            description: descriptor.description.clone(),
            server: base_url.clone(),
        };
        let choice = crate::drive_join_confirm::ask_on_terminal(&prompt)
            .context("asking before joining the shared session to drive it")?;
        tracing::info!(
            session_id = %session_id,
            origin = %intent_origin,
            choice = ?choice,
            "intent form=open-page target=shared: drive join confirmation answered"
        );
        use crate::drive_join_confirm::DriveJoinChoice;
        match choice {
            DriveJoinChoice::Drive => {}
            DriveJoinChoice::ReadOnly => effective.mode = ShareMode::View,
            DriveJoinChoice::Cancelled => {
                bail!("not joined: you cancelled joining session {session_id} to drive it")
            }
            DriveJoinChoice::TimedOut => bail!(
                "not joined: the confirmation to drive session {session_id} was not answered \
                 within 60 seconds"
            ),
            DriveJoinChoice::NoTerminal => bail!(
                "not joined: session {session_id} is shared with steering rights, and a link \
                 must be confirmed in a terminal first; open it in a terminal, or join with \
                 --read-only"
            ),
        }
    }
    let interactive = effective.mode >= ShareMode::Suggest;
    tracing::info!(
        session_id = %effective.session_id,
        granted_mode = %descriptor.mode.as_str(),
        effective_mode = %effective.mode.as_str(),
        read_only,
        interactive,
        live = effective.live,
        redacted = effective.redacted,
        "session join: resolved shared view descriptor"
    );

    // The viewer's structured-event source. The SSE bridge feeds decoded remote
    // events; the input-dispatch thread pushes local feedback lines (attribution /
    // enqueued confirmations) onto a cloned sender so the joiner sees the outcome
    // of their own submissions in the same timeline.
    let (session_event_tx, session_event_rx) =
        crossbeam_channel::unbounded::<ah_core::SessionEvent>();

    // For a `drive` join, register on the roster BEFORE streaming so the join
    // announcement is emitted (and the roster shows the joiner) ahead of the live
    // tail the viewer renders.
    if interactive && effective.mode == ShareMode::Drive {
        match client.join_shared(&session_id, &token, &identity).await {
            Ok(join) => {
                tracing::info!(
                    participant_id = %join.participant_id,
                    joined = join.joined,
                    "session join: registered on the drive roster"
                );
                // Surface the join announcement in the viewer timeline.
                let _ = session_event_tx.send(shared_feedback_event(&join.announcement));
            }
            Err(e) => return Err(describe_share_error(&e)),
        }
    }

    // Bridge: drive the auth-free permalink SSE stream (history replay from
    // cursor 0, then live tail) on a dedicated OS thread with its own
    // current-thread runtime (mirroring `handle_session_view`'s follower thread),
    // decode each `SessionEvent`, convert it to the `ah_core` shape the viewer
    // folds, and forward it onto the crossbeam channel the TUI select loop reads.
    let stream_client = client.clone();
    let stream_session_id = session_id.clone();
    let stream_token = token.clone();
    let stream_event_tx = session_event_tx.clone();
    let bridge = std::thread::Builder::new()
        .name("ah-session-join-share".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(error = %e, "session join: failed to build share stream runtime");
                    return;
                }
            };
            rt.block_on(async move {
                let mut stream = match stream_client
                    .stream_shared_events(&stream_session_id, &stream_token, Some(0))
                    .await
                {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::error!(error = %e, "session join: failed to open shared event stream");
                        return;
                    }
                };
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(event) => {
                            // Convert the wire contract event to the viewer's
                            // `ah_core::SessionEvent` and forward it. A send error
                            // means the viewer quit → stop draining.
                            if stream_event_tx.send(session_event_from_contract(event)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            // Stream end / replay complete / socket EOF: log and
                            // stop. Dropping the sender disconnects the viewer's
                            // arm, which parks it on a never-channel.
                            tracing::debug!(error = %e, "session join: shared event stream ended");
                            break;
                        }
                    }
                }
            });
        })
        .context("spawning session-join share stream thread")?;

    // For a `suggest` / `drive` join, wire the composer's submit onto an input
    // channel and dispatch each composed prompt to the network on a dedicated OS
    // thread (its own current-thread runtime, like the stream bridge). `view` /
    // `--read-only` leaves this `None`, reproducing the S3 read-only deps exactly.
    let (shared_input_tx, input_dispatch) = if interactive {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let dispatch_client = client.clone();
        let dispatch_session_id = session_id.clone();
        let dispatch_token = token.clone();
        let dispatch_identity = identity.clone();
        let dispatch_display = display_name.clone();
        let dispatch_mode = effective.mode;
        let feedback_tx = session_event_tx.clone();
        let handle = std::thread::Builder::new()
            .name("ah-session-join-input".to_string())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(e) => {
                        tracing::error!(error = %e, "session join: failed to build input-dispatch runtime");
                        return;
                    }
                };
                rt.block_on(async move {
                    while let Some(message) = rx.recv().await {
                        let message = message.trim().to_string();
                        if message.is_empty() {
                            continue;
                        }
                        match dispatch_mode {
                            ShareMode::Drive => {
                                match dispatch_client
                                    .drive_shared(
                                        &dispatch_session_id,
                                        &dispatch_token,
                                        &message,
                                        Some(&dispatch_display),
                                        &dispatch_identity,
                                    )
                                    .await
                                {
                                    Ok(resp) => {
                                        tracing::info!(
                                            accepted = resp.accepted,
                                            attribution = %resp.attribution,
                                            "session join: drive message delivered"
                                        );
                                        let _ = feedback_tx.send(shared_feedback_event(&format!(
                                            "delivered {}",
                                            resp.attribution
                                        )));
                                    }
                                    Err(e) => {
                                        tracing::error!(error = %e, "session join: drive message failed");
                                        let _ = feedback_tx.send(shared_feedback_event(&format!(
                                            "could not deliver your message: {}",
                                            describe_share_error(&e)
                                        )));
                                    }
                                }
                            }
                            ShareMode::Suggest => {
                                match dispatch_client
                                    .submit_suggestion(
                                        &dispatch_session_id,
                                        &message,
                                        &dispatch_identity,
                                    )
                                    .await
                                {
                                    Ok(resp) => {
                                        let note = if resp.auto_approved {
                                            format!(
                                                "proposal auto-approved and delivered{}",
                                                resp.attribution
                                                    .as_deref()
                                                    .map(|a| format!(" {a}"))
                                                    .unwrap_or_default()
                                            )
                                        } else {
                                            "proposal enqueued — pending owner approval (not yet delivered)".to_string()
                                        };
                                        tracing::info!(
                                            auto_approved = resp.auto_approved,
                                            "session join: suggestion submitted"
                                        );
                                        let _ = feedback_tx.send(shared_feedback_event(&note));
                                    }
                                    Err(e) => {
                                        tracing::error!(error = %e, "session join: suggestion failed");
                                        let _ = feedback_tx.send(shared_feedback_event(&format!(
                                            "could not submit your proposal: {}",
                                            describe_share_error(&e)
                                        )));
                                    }
                                }
                            }
                            ShareMode::View => {}
                        }
                    }
                });
            })
            .context("spawning session-join input-dispatch thread")?;
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    // Drop our own retained feedback sender so the only live senders are the two
    // worker threads; the viewer's receiver disconnects cleanly when both exit.
    drop(session_event_tx);

    // Build the viewer deps: read-only for view, composer-enabled for
    // suggest/drive (the composer submit routes onto `shared_input_tx`).
    let deps = ah_tui::agent_session_loop::build_shared_view_session_deps(
        &effective,
        session_event_rx,
        ah_tui::settings::Settings::default(),
        ah_tui::theme::Theme::default(),
        shared_input_tx,
    );
    let result = ah_tui::agent_session_loop::run_session_viewer(deps).await;
    // Both worker threads exit when their stream ends or the viewer drops the
    // receiver / input sender; join best-effort so we don't leak them.
    let _ = bridge.join();
    if let Some(handle) = input_dispatch {
        let _ = handle.join();
    }
    result
}

/// Wrap a joiner-facing status line (join announcement, drive-delivery
/// attribution, suggestion-enqueued confirmation) as an `Info` `SessionEvent::Log`
/// so it folds into the Agent Activity timeline the joiner is watching. The
/// viewer renders an `Info` log with no tool-execution id as an agent-thought row.
fn shared_feedback_event(message: &str) -> ah_core::SessionEvent {
    ah_core::SessionEvent::Log {
        level: ah_domain_types::LogLevel::Info,
        message: message.to_string(),
        tool_execution_id: None,
        ts: chrono::Utc::now(),
    }
}

/// Render a shared-session token rejection / transport error from
/// [`resolve_shared`](ah_rest_client::RestClient::resolve_shared) as a clear,
/// user-facing message. A 403 (revoked / expired / session-mismatch /
/// insufficient-mode / invalid token) surfaces the server's rejection reason
/// with a "share link" framing; other statuses and transport failures pass their
/// detail through.
fn describe_share_error(err: &ah_rest_client::RestClientError) -> anyhow::Error {
    use ah_rest_client::RestClientError;
    match err {
        RestClientError::ServerError { status, details } => {
            let reason = if !details.detail.is_empty() {
                details.detail.clone()
            } else {
                details.title.clone()
            };
            if status.as_u16() == 403 {
                anyhow::anyhow!(
                    "this share link does not grant access ({reason}); it may have been revoked, \
                     expired, or been minted for a different session"
                )
            } else if status.as_u16() == 404 {
                anyhow::anyhow!("shared session not found ({reason})")
            } else {
                anyhow::anyhow!("could not resolve the share link (HTTP {status}): {reason}")
            }
        }
        other => anyhow::anyhow!("could not reach the shared session: {other}"),
    }
}

/// `ah session view <SESSION_ID>` — open the interactive native session viewer
/// over a live in-process follower (Session-Sharing M12 launch path).
///
/// Connecting to a session is the same as connecting to a local one: the native
/// PTY-passthrough viewer's source is an in-process follower
/// ([`run_follower_with_options`](crate::show_execution::run_follower_with_options))
/// attached to the target session's recorder **session socket**. Live output is
/// therefore inherent, and typed keys are forwarded to the remote agent's PTY.
/// The REST client is still threaded in as the Share-popup seam
/// (`session_share_api` / `session_id`) so Ctrl+Alt+S mints / lists / revokes
/// LIVE against the server.
///
/// Transport selection: `--remote-via-daemon` opens a tunnel through the local
/// `ah daemon`'s control socket; otherwise a direct session-socket UDS is used
/// (explicit `--session-socket` or discovered under `ah-sess/<short-id>/`).
async fn handle_session_view(config: &Config, args: SessionViewArgs) -> Result<()> {
    // Federated-Remote-Daemon M3: local-first as before — an explicit
    // transport or a session socket on this machine is used with no network
    // call. Otherwise the local daemon is asked where the session runs; a
    // session on a connected server is viewed through the daemon's elevated
    // stream of it (one more stream on its pooled connection).
    if args.session_socket.is_none()
        && !args.remote_via_daemon
        && discover_session_socket(&args.session_id, args.id.as_deref()).is_err()
    {
        let brokered = Box::pin(crate::session_broker::broker_session_operation(
            config,
            &args.rest,
            &args.session_id,
            ah_server::session_router::SessionOperation::Get,
        ))
        .await?;
        match brokered {
            crate::session_broker::Brokered::Remote { server, .. } => {
                return Box::pin(crate::session_broker::view_remote_session(
                    &args.session_id,
                    &server,
                ))
                .await;
            }
            crate::session_broker::Brokered::UsualPath { unknown } => {
                return crate::session_broker::with_unknown_note(
                    Box::pin(handle_session_view_usual(config, args)).await,
                    unknown,
                );
            }
        }
    }
    Box::pin(handle_session_view_usual(config, args)).await
}

/// Registers this viewer for `session_id` with the daemon and forwards each
/// intent the daemon delivers into the viewer's update channel. The returned
/// lease keeps the registration alive; dropping it ends the registration.
async fn register_session_viewer(
    session_id: &str,
    updates: crossbeam_channel::Sender<ah_tui::follower_updates::FollowerUpdate>,
) -> Option<crate::dashboard_lease::ViewerLease> {
    let control_sock = ah_server::paths::control_socket_path_from_env_or_default();
    let lease = match crate::dashboard_lease::register_viewer(&control_sock, session_id).await {
        Ok(lease) => lease,
        Err(reason) => {
            tracing::debug!(%reason, "session viewer not registered; no intents reach this view");
            return None;
        }
    };
    if let Some(mut intents) = lease.take_intents() {
        tokio::spawn(async move {
            while let Some(intent) = intents.recv().await {
                let update = ah_tui::follower_updates::FollowerUpdate::Intent(intent);
                if updates.send(update).is_err() {
                    break;
                }
            }
        });
    }
    if let Err(reason) = lease.report_focus().await {
        tracing::debug!(%reason, "session viewer focus not reported");
    }
    Some(lease)
}

/// `ah session view` over a session socket, the daemon tunnel, or the REST
/// target's terminal WebSocket (the pre-M3 path, unchanged).
async fn handle_session_view_usual(config: &Config, args: SessionViewArgs) -> Result<()> {
    use std::sync::Arc;

    let target = args.rest.client_or_observe_local_daemon(config).await?;
    // A cloned owned client backs the live Share popup seam (`RestClient`
    // implements `SessionShareApi`) and the M14 follower recording RPCs
    // (`RestClient` implements `RecordingRpc`).
    let client = Arc::new(target.rest_client().clone());

    // Session-Sharing M14: source the follower viewer's snapshot-moment index
    // from the M13 moment-index RPC so Ctrl+Shift+Up/Down scrubs between real
    // recorded moments (the low-latency passthrough carries no `Snapshot`
    // frames, so the local `all_snapshots()` is empty). Best-effort: a session
    // whose recording is not held by the server (M15 delegation) 404s here and
    // the viewer degrades to the (empty) local moment source without failing.
    //
    // Fetched beside the terminal, not before it: the server builds the
    // index from the whole recording, which for a long session took seconds
    // (2026-11-05), and the viewer showed only its footer until it returned.
    // The index reaches the running viewer as a `FollowerUpdate`.
    let (updates_tx, updates_rx) =
        crossbeam_channel::unbounded::<ah_tui::follower_updates::FollowerUpdate>();
    let moment_index_fetch = {
        let client = Arc::clone(&client);
        let session_id = args.session_id.clone();
        let updates_tx = updates_tx.clone();
        tokio::spawn(async move {
            match client.get_recording_moments(&session_id).await {
                Ok(index) => {
                    tracing::debug!(
                        moments = index.moments.len(),
                        "session view(M14): sourced follower moment index from RPC"
                    );
                    let _ = updates_tx.send(ah_tui::follower_updates::FollowerUpdate::MomentIndex(
                        Box::new(index),
                    ));
                }
                Err(e) => {
                    tracing::debug!(error = %e, "session view(M14): no follower moment index (leader / not-held recording); scrubbing uses local moments");
                }
            }
        })
    };
    // The seek RPC seam backs pre-backlog scrubbing (Session-Sharing M14). The
    // follower's buffered-window floor (`earliest_buffered_byte`) is no longer
    // hardcoded to 0: the recorder advertises the recording-byte offset of the
    // earliest byte in the replayed backlog as a `ServerToFollower::BacklogFloor`
    // frame on attach; the follower forwards it over `backlog_floor_rx` and the
    // viewer loop raises its seek floor to it. Moments older than the floor then
    // fetch history via the seek RPC instead of clamping to the buffered window.
    let recording_seek_rpc: Option<Arc<dyn ah_tui::view_model::moment_source::RecordingRpc>> =
        Some(client.clone() as Arc<dyn ah_tui::view_model::moment_source::RecordingRpc>);
    let (backlog_floor_tx, backlog_floor_rx) = crossbeam_channel::unbounded::<u64>();

    // Follower → viewer: decoded `PtyData` bytes flow over this crossbeam
    // channel into the TUI's blocking select loop (`feed_pty_bytes`).
    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    // Viewer → follower: locally-typed keys flow over this tokio channel into the
    // follower's `FollowerToServer::Keystrokes` writer.
    let (keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

    // Spawn the in-process follower on a dedicated OS thread with its own
    // current-thread Tokio runtime (mirroring the recorder-thread / share-runtime
    // pattern). It resolves the transport stream, wires two tokio `duplex` pipes
    // as the follower's stdio, and drives `run_follower_with_options`.
    let session_id = args.session_id.clone();
    let session_socket = args.session_socket.clone();
    let execution_id = args.id.clone();
    let remote_via_daemon = args.remote_via_daemon;
    let daemon_socket = args.daemon_socket.clone();
    let prediction_mode = args.predict;
    let prediction_threshold = std::time::Duration::from_millis(args.predict_threshold_ms);
    // The local daemon is the last route to the session's terminal: a session
    // launched directly from a terminal has no session socket to discover.
    let terminal_server = Some(target.base_url().as_str().trim_end_matches('/').to_string());
    // Self-Hosted-Fleet M5: the terminal WebSocket presents the same credential
    // (stored session or catalog API key) as the REST target.
    let terminal_client = Some(target.rest_client().clone());
    // M9e: this viewer registers with the daemon for its session, so the intents
    // decided for it reach this view. The lease lives as long as the view; with
    // no daemon running, no intent reaches it and the view runs as before.
    let _viewer_lease = register_session_viewer(&args.session_id, updates_tx.clone()).await;
    let follower_updates_tx = updates_tx;
    // The follower reports whether it reached the session BEFORE the viewer
    // starts. Otherwise a failure was only a log line and the viewer opened
    // over a terminal that would never receive a byte — indistinguishable from
    // a session that is merely quiet.
    // An async channel: this function runs on the runtime, and waiting here
    // must not take a worker thread from it.
    let (connected_tx, connected_rx) = tokio::sync::oneshot::channel::<Result<()>>();
    // Closed when the follower thread is done, its runtime and tasks
    // dropped: the viewer's exit waits on it with a bound.
    let (bridge_done_tx, bridge_done_rx) = tokio::sync::oneshot::channel::<()>();
    let bridge = std::thread::Builder::new()
        .name("ah-session-view-follower".to_string())
        .spawn(move || {
            // Declared first, so it is dropped last.
            let _bridge_done = bridge_done_tx;
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = connected_tx.send(Err(anyhow::anyhow!(
                        "failed to build follower runtime: {e}"
                    )));
                    return;
                }
            };
            rt.block_on(async move {
                let resolved = resolve_session_view_stream_authorized(
                    SESSION_VIEW_ATTACH_TIMEOUT,
                    &session_id,
                    session_socket,
                    execution_id.as_deref(),
                    remote_via_daemon,
                    daemon_socket,
                    terminal_server,
                    terminal_client,
                )
                .await;
                let (stream, transport) = match resolved {
                    Ok(resolved) => {
                        let _ = connected_tx.send(Ok(()));
                        resolved
                    }
                    Err(error) => {
                        let _ = connected_tx.send(Err(error));
                        return;
                    }
                };
                if let Err(e) = follow_session_view_stream(
                    stream,
                    transport,
                    prediction_mode,
                    prediction_threshold,
                    SessionViewChannels {
                        pty_tx,
                        keystroke_rx,
                        backlog_floor_tx,
                        updates_tx: Some(follower_updates_tx),
                    },
                )
                .await
                {
                    tracing::error!(error = %e, "session view: follower exited with error");
                }
            });
        })
        .context("spawning session-view follower thread")?;
    // Every route `resolve_session_view_stream` tries is bounded, so this
    // answers instead of hanging on an unresponsive server.
    let join_bridge = |bridge: std::thread::JoinHandle<()>| async move {
        let _ = tokio::task::spawn_blocking(move || bridge.join()).await;
    };
    match connected_rx.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            join_bridge(bridge).await;
            return Err(error.context(format!("cannot view session {}", args.session_id)));
        }
        Err(_) => {
            join_bridge(bridge).await;
            bail!(
                "cannot view session {}: the follower exited before connecting",
                args.session_id
            );
        }
    }

    // The Agent Activity view's sources (`specs/ah-agent-record.md` §6.0.2):
    // the session's agent, from its record, and its structured events, caught
    // up from history and then followed live. Both come from the REST server
    // the follower already talks to, and both are best effort — the terminal
    // view does not depend on them.
    let (agent, agent_version) = session_agent(&client, &args.session_id).await;
    let agent_display_name = agent.map(|software| software.short_display_name().to_string());
    // The status row's gutter follows the agent and its changes segment the
    // session's snapshot mode (`specs/Session-Viewer-Status-Bar.md`
    // SVSB-AREQ1, SVSB-AREQ5); best effort like the rest.
    let status_row_facts = ah_tui::session_viewer_deps::SessionStatusRowFacts {
        agent_software: agent,
        fs_snapshot_mode: session_fs_snapshot_mode(&client, &args.session_id).await,
        // What the agent's own screen shows at its recorded version
        // (ACM-AREQ2), hidden from the native row (SVSB-AREQ16).
        agent_screen_facts: ah_tui::view::status_bar::agent_screen_facts(
            agent,
            agent_version.as_deref(),
        ),
    };
    let (event_tx, event_rx) = crossbeam_channel::unbounded::<ah_core::SessionEvent>();
    let event_feed = tokio::spawn(feed_session_view_events(
        client.as_ref().clone(),
        args.session_id.clone(),
        event_tx,
    ));

    let mut deps = ah_tui::agent_session_loop::build_follower_session_view_deps(
        client,
        args.session_id.clone(),
        pty_rx,
        keystroke_tx,
        // Arrives later, as a `FollowerUpdate` (`moment_index_fetch`).
        None,
        recording_seek_rpc,
        backlog_floor_rx,
    );
    deps.agent_display_name = agent_display_name;
    deps.status_row_facts = status_row_facts;
    deps.live_session_event_rx = Some(event_rx);
    deps.follower_updates_rx = Some(updates_rx);
    let result = ah_tui::agent_session_loop::run_session_viewer(deps).await;
    // The event stream follows a live session indefinitely; the viewer is gone.
    event_feed.abort();
    moment_index_fetch.abort();
    // The follower stops once the viewer is gone (its keystroke sender
    // closed) or has already stopped with the session. Its end is waited for
    // with a bound, so a follower that does not stop never keeps `ah` from
    // exiting (`specs/CLI/session.md` § "Leaving the viewer").
    match tokio::time::timeout(SESSION_VIEW_FOLLOWER_STOP_WAIT, bridge_done_rx).await {
        Ok(_) => join_bridge(bridge).await,
        Err(_) => tracing::warn!(
            wait = ?SESSION_VIEW_FOLLOWER_STOP_WAIT,
            "session view: the follower did not stop after the viewer closed; exiting without it"
        ),
    }
    result
}

/// How long `ah session view` waits, once its viewer has closed, for the
/// follower to stop (`specs/CLI/session.md` § "Leaving the viewer").
const SESSION_VIEW_FOLLOWER_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// `session_id`'s agent and its version, from the session record; the viewer
/// names the agent by its concise display name
/// (`AgentSoftware::short_display_name`, e.g. `Claude`), the form the
/// recorder's own viewer uses, and asks the capability model what its screen
/// shows at the version (ACM-AREQ2). `None` for either when the server cannot
/// say.
async fn session_agent(
    client: &ah_rest_client::RestClient,
    session_id: &str,
) -> (Option<ah_domain_types::AgentSoftware>, Option<String>) {
    match client.get_session(session_id).await {
        // The version as the server records it: the launcher's `--version`
        // probe, or a stand-in (`latest`) that no version scope matches.
        Ok(session) => (
            Some(session.agent.agent.software),
            Some(session.agent.agent.version).filter(|version| !version.is_empty()),
        ),
        Err(error) => {
            tracing::debug!(%error, "session view: the session record names no agent");
            (None, None)
        }
    }
}

/// Whether `session_id` takes filesystem snapshots, from the server's answer
/// to `GET /api/v1/sessions/{id}/fs-snapshots` (`snapshotsDisabled`, set for a
/// session launched with `--fs-snapshots disable`). Asks for no snapshot
/// rows, only the flag. A server that cannot say leaves the default: a
/// session that takes them.
async fn session_fs_snapshot_mode(
    client: &ah_rest_client::RestClient,
    session_id: &str,
) -> ah_tui::view_model::FsSnapshotMode {
    let query = ListSessionFsSnapshotsQuery {
        branchable: None,
        limit: Some(0),
    };
    match client.list_session_fs_snapshots(session_id, Some(&query)).await {
        Ok(response) => {
            ah_tui::view_model::FsSnapshotMode::from_disabled(response.snapshots_disabled)
        }
        Err(error) => {
            tracing::debug!(%error, "session view: the server cannot say whether the session takes snapshots");
            ah_tui::view_model::FsSnapshotMode::default()
        }
    }
}

/// How long `ah session attach` keeps asking for the snapshot mode and for
/// the session record. Neither answer is ever waited for: until the snapshot
/// mode arrives, and when it does not, the palette lists every command; until
/// the record arrives the version popup's agent row reads `checking…`, and
/// `unknown` when it does not.
const ATTACH_SNAPSHOT_MODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Ask, in the background, what `ah session attach` learns about the session
/// it attaches to, and return the cells the answers land in
/// ([`crate::session_attach_terminal::AttachSessionFacts`]): whether it takes
/// filesystem snapshots, which the attached viewer's palette reads when it
/// opens (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1), and the agent its
/// record names, which the version popup's agent row reads (§ The version
/// popup in the attach viewer).
///
/// The server asked is `client` when the attach already holds one (a fleet
/// server, or this machine's daemon on the daemon route), otherwise this
/// machine's daemon if its pid file names a running one ([`attach_rest_client`]).
/// The daemon is never started, probed or restarted for this: the local route
/// is answered without it, and an attach must not wait for or disturb
/// anything for a palette row or a version.
fn spawn_attach_session_facts(
    rest: &crate::rest_cli::RestTargetArgs,
    client: Option<ah_rest_client::RestClient>,
    session_id: &str,
) -> crate::session_attach_terminal::AttachSessionFacts {
    attach_session_facts_from(attach_rest_client(rest, client), session_id)
}

/// [`spawn_attach_session_facts`] asking `client`, or nobody. Each question
/// is asked once, at most [`ATTACH_SNAPSHOT_MODE_TIMEOUT`]; a server that
/// cannot say in time leaves the snapshot cell empty (a session that takes
/// snapshots) and the agent `unknown`. With no server to ask nothing is asked
/// and the agent is `unknown` at once.
fn attach_session_facts_from(
    client: Option<ah_rest_client::RestClient>,
    session_id: &str,
) -> crate::session_attach_terminal::AttachSessionFacts {
    use crate::session_attach_terminal::AttachAgentRecord;
    let facts = crate::session_attach_terminal::AttachSessionFacts::default();
    let Some(client) = client else {
        tracing::debug!("session attach: no server to ask for the snapshot mode or the agent");
        return facts;
    };
    if let Ok(mut agent) = facts.agent.lock() {
        *agent = AttachAgentRecord::Checking;
    }

    let answer = std::sync::Arc::clone(&facts.snapshots);
    let snapshot_client = client.clone();
    let id = session_id.to_string();
    tokio::spawn(async move {
        match tokio::time::timeout(
            ATTACH_SNAPSHOT_MODE_TIMEOUT,
            session_fs_snapshot_mode(&snapshot_client, &id),
        )
        .await
        {
            Ok(mode) => {
                let _ = answer.set(mode);
            }
            Err(_) => tracing::debug!("session attach: the snapshot mode did not arrive in time"),
        }
    });

    let agent = std::sync::Arc::clone(&facts.agent);
    let id = session_id.to_string();
    tokio::spawn(async move {
        let record = match tokio::time::timeout(
            ATTACH_SNAPSHOT_MODE_TIMEOUT,
            client.get_session(&id),
        )
        .await
        {
            Ok(Ok(session)) => AttachAgentRecord::Recorded {
                software: session.agent.agent.software,
                version: session.agent.agent.version,
            },
            Ok(Err(error)) => {
                tracing::debug!(%error, "session attach: the server did not give the session record");
                AttachAgentRecord::Unknown
            }
            Err(_) => {
                tracing::debug!("session attach: the session record did not arrive in time");
                AttachAgentRecord::Unknown
            }
        };
        match agent.lock() {
            Ok(mut agent) => *agent = record,
            Err(poisoned) => *poisoned.into_inner() = record,
        }
    });
    facts
}

/// The server an attach asks about its session: `client` when the route
/// names the session's own server, else the local daemon, found from its pid
/// file and never started for this. `None` when there is neither.
fn attach_rest_client(
    rest: &crate::rest_cli::RestTargetArgs,
    client: Option<ah_rest_client::RestClient>,
) -> Option<ah_rest_client::RestClient> {
    client.or_else(|| {
        let pid_file = crate::daemon::resolve_active_pid_file_path();
        let base_url = crate::rest_cli::local_daemon_rest_base_url_from_pid_file(&pid_file).ok()?;
        rest.client_for_base_url(&base_url)
            .ok()
            .map(|target| target.rest_client().clone())
    })
}

/// `ah session attach`'s viewing heartbeat (`crate::viewing_heartbeat`): sent
/// for as long as the returned guard lives, which is as long as the terminal
/// is attached. Without a server to send it to there is none, and the attach
/// is unaffected.
fn attach_viewing_heartbeat(
    rest: &crate::rest_cli::RestTargetArgs,
    client: Option<ah_rest_client::RestClient>,
    session_id: &str,
) -> Option<crate::viewing_heartbeat::ViewingHeartbeat> {
    let client = attach_rest_client(rest, client)?;
    Some(crate::viewing_heartbeat::spawn_viewing_heartbeat(
        client,
        session_id,
        crate::viewing_heartbeat::VIEWING_HEARTBEAT_INTERVAL,
    ))
}

/// Feed `ah session view`'s Agent Activity view: the session's event stream
/// (`GET /api/v1/sessions/{id}/events` from cursor 0), which replays the
/// recorded history and then follows live — the catch-up path the WebUI and
/// `ah session join` take — converted to the viewer's `ah_core` events. Ends
/// when the stream does or the viewer is gone; a server that cannot stream the
/// session leaves the Activity view empty, never the terminal view.
pub async fn feed_session_view_events(
    client: ah_rest_client::RestClient,
    session_id: String,
    events: crossbeam_channel::Sender<ah_core::SessionEvent>,
) {
    let stream = match client.follow_session_events(&session_id, Some(0)).await {
        Ok(stream) => stream,
        Err(error) => {
            tracing::warn!(%error, "session view: cannot stream the session's events");
            return;
        }
    };
    feed_session_view_event_stream(stream, &session_id, &events).await;
}

/// [`feed_session_view_events`] over an opened stream of `session_id`'s
/// contract events: each converted to the viewer's `ah_core` event and sent
/// on `events`, and after each agent session report that names a new native
/// session id, the lineage of the conversation (LRC-AREQ2) resolved against
/// the local daemon's store and sent as a `CostLineage` event. Ends when the
/// stream does, errs, or the viewer is gone.
pub async fn feed_session_view_event_stream<S, E>(
    mut stream: S,
    session_id: &str,
    events: &crossbeam_channel::Sender<ah_core::SessionEvent>,
) where
    S: futures_util::Stream<Item = Result<ah_rest_api_contract::SessionEvent, E>> + Unpin,
    E: std::fmt::Display,
{
    use futures_util::StreamExt;

    // LRC-AREQ2: the native session ids the agent reported, and whether its
    // launch resumed; the lineage total is resolved (again) when they change.
    let mut native_ids = std::collections::BTreeSet::new();
    let mut resumed = false;
    let mut resolved_for: Option<std::collections::BTreeSet<String>> = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => {
                if let ah_rest_api_contract::SessionEvent::AgentSessionReport(report) = &event {
                    let id = String::from_utf8_lossy(&report.native_session_id).into_owned();
                    if !id.is_empty() {
                        native_ids.insert(id);
                    }
                    resumed |= report.resumed;
                }
                if events.send(ah_core::session_event_from_contract(event)).is_err() {
                    return;
                }
                if !native_ids.is_empty() && resolved_for.as_ref() != Some(&native_ids) {
                    resolved_for = Some(native_ids.clone());
                    // The earlier sessions are the local daemon's: a session
                    // the view reads from the hub finds the ones recorded here.
                    if let Some(lineage) =
                        ah_tui::lineage::resolve_lineage_locally(session_id, &native_ids, resumed)
                            .await
                    {
                        let event = ah_core::SessionEvent::CostLineage {
                            lineage,
                            ts: chrono::Utc::now(),
                        };
                        if events.send(event).is_err() {
                            return;
                        }
                    }
                }
            }
            Err(error) => {
                tracing::debug!(%error, "session view: the session's event stream ended");
                return;
            }
        }
    }
}

/// Resolve the transport stream to the recorder session socket and drive the
/// in-process follower, bridging its PTY output onto `pty_tx` and its keystroke
/// input from `keystroke_rx` (Session-Sharing M12). Runs inside the follower
/// thread's current-thread Tokio runtime.
#[allow(clippy::too_many_arguments)]
pub async fn run_session_view_follower(
    session_id: String,
    session_socket: Option<PathBuf>,
    execution_id: Option<String>,
    remote_via_daemon: bool,
    daemon_socket: Option<PathBuf>,
    prediction_mode: crate::show_execution::PredictionMode,
    prediction_threshold: std::time::Duration,
    pty_tx: crossbeam_channel::Sender<Vec<u8>>,
    keystroke_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    // Session-Sharing M14: forwards the recorder-advertised backlog floor (the
    // recording-byte offset of the earliest replayed backlog byte) to the viewer
    // loop, which raises its pre-backlog seek floor to it.
    backlog_floor_tx: crossbeam_channel::Sender<u64>,
) -> Result<()> {
    let (stream, transport) = resolve_session_view_stream(
        &session_id,
        session_socket,
        execution_id.as_deref(),
        remote_via_daemon,
        daemon_socket,
        None,
    )
    .await?;
    follow_session_view_stream(
        stream,
        transport,
        prediction_mode,
        prediction_threshold,
        SessionViewChannels {
            pty_tx,
            keystroke_rx,
            backlog_floor_tx,
            updates_tx: None,
        },
    )
    .await
}

/// Resolve the follower-protocol byte stream `ah session view` reads.
///
/// In order: `--remote-via-daemon`'s tunnel; an explicit `--session-socket`;
/// a recorder session socket discovered on this machine; and, when
/// `terminal_server` names a REST origin, that server's
/// `WS /sessions/{id}/terminal?framing=binary` — "the session-socket follower
/// protocol verbatim" (`specs/REST-Service/API.md` § "Attach Session
/// Terminal"). The last is what reaches a session launched directly from a
/// terminal, whose recorder serves no session socket and reports to the local
/// daemon instead. Every failure is returned, naming each route tried.
pub async fn resolve_session_view_stream(
    session_id: &str,
    session_socket: Option<PathBuf>,
    execution_id: Option<&str>,
    remote_via_daemon: bool,
    daemon_socket: Option<PathBuf>,
    terminal_server: Option<String>,
) -> Result<(
    ah_core::task_manager_ipc::BoxedIpcStream,
    crate::show_execution::PredictionTransport,
)> {
    resolve_session_view_stream_within(
        SESSION_VIEW_ATTACH_TIMEOUT,
        session_id,
        session_socket,
        execution_id,
        remote_via_daemon,
        daemon_socket,
        terminal_server,
    )
    .await
}

/// How long the terminal WebSocket step of `ah session view` may take to
/// attach. Without a bound an unresponsive server left the command hung with
/// neither a viewer nor an error.
pub const SESSION_VIEW_ATTACH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// [`resolve_session_view_stream`] with an explicit bound on every network
/// step.
pub async fn resolve_session_view_stream_within(
    timeout: std::time::Duration,
    session_id: &str,
    session_socket: Option<PathBuf>,
    execution_id: Option<&str>,
    remote_via_daemon: bool,
    daemon_socket: Option<PathBuf>,
    terminal_server: Option<String>,
) -> Result<(
    ah_core::task_manager_ipc::BoxedIpcStream,
    crate::show_execution::PredictionTransport,
)> {
    resolve_session_view_stream_authorized(
        timeout,
        session_id,
        session_socket,
        execution_id,
        remote_via_daemon,
        daemon_socket,
        terminal_server,
        None,
    )
    .await
}

/// [`resolve_session_view_stream_within`], authenticating the terminal
/// WebSocket upgrade with `terminal_client`'s credential (the stored session
/// or catalog API key `--server` resolved to, Self-Hosted-Fleet.md §3.5).
#[allow(clippy::too_many_arguments)]
pub async fn resolve_session_view_stream_authorized(
    timeout: std::time::Duration,
    session_id: &str,
    session_socket: Option<PathBuf>,
    execution_id: Option<&str>,
    remote_via_daemon: bool,
    daemon_socket: Option<PathBuf>,
    terminal_server: Option<String>,
    terminal_client: Option<ah_rest_client::RestClient>,
) -> Result<(
    ah_core::task_manager_ipc::BoxedIpcStream,
    crate::show_execution::PredictionTransport,
)> {
    if remote_via_daemon {
        let execution = execution_id.context("--remote-via-daemon requires --id <EXECUTION_ID>")?;
        let daemon_sock = if let Some(p) = daemon_socket {
            p
        } else if let Ok(env) = std::env::var("AH_DAEMON_SOCKET") {
            PathBuf::from(env)
        } else {
            bail!(
                "--remote-via-daemon: daemon socket path not provided and AH_DAEMON_SOCKET missing"
            );
        };
        let stream = tokio::time::timeout(
            timeout,
            ah_server::rpc::client::open_session_socket_tunnel_via_daemon(
                &daemon_sock,
                session_id,
                execution,
            ),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "opening session-socket tunnel via daemon: no answer within {}s",
                timeout.as_secs_f32()
            )
        })?
        .map_err(|e| anyhow::anyhow!("opening session-socket tunnel via daemon: {e}"))?;
        return Ok((
            stream,
            crate::show_execution::PredictionTransport::RemoteViaDaemon,
        ));
    }

    let socket_path = match session_socket {
        Some(p) => Ok(p),
        None => discover_session_socket(session_id, execution_id),
    };
    let socket_error = match socket_path {
        Ok(socket_path) => {
            let stream =
                ah_core::task_manager_ipc::connect_trusted(&socket_path).await.with_context(
                    || format!("connecting to session socket {}", socket_path.display()),
                )?;
            return Ok((stream, crate::show_execution::PredictionTransport::Local));
        }
        Err(error) => error,
    };

    let Some(server) = terminal_server else {
        return Err(socket_error);
    };
    let (cols, rows) = crate::session_attach_terminal::current_viewport();
    let attach = crate::session_attach::connect(crate::session_attach::AttachRequest {
        server: server.clone(),
        session_id: session_id.to_string(),
        read_only: false,
        // The viewer draws into a terminal model of its own, so it is painted
        // from a screen snapshot: the agent's grid, then one frame that draws
        // the current screen, cursor and modes. The binary framing's default,
        // the retained frames, starts mid-stream — a byte tail that assumes a
        // screen it never drew, which scrambled the view (2026-11-05), and
        // nothing at all for a session that has been quiet since the server
        // restarted.
        backlog: Some("screen".to_string()),
        cols,
        rows,
        client: terminal_client,
    });
    let stream = match tokio::time::timeout(timeout, attach).await {
        Ok(attached) => attached,
        Err(_) => Err(anyhow::anyhow!(
            "{server} did not answer the terminal attach within {}s",
            timeout.as_secs_f32()
        )),
    }
    .with_context(|| {
        format!(
            "session {session_id} has no session socket on this machine ({socket_error:#}), \
             and {server} could not attach its terminal"
        )
    })?;
    Ok((
        Box::new(stream) as ah_core::task_manager_ipc::BoxedIpcStream,
        crate::show_execution::PredictionTransport::Local,
    ))
}

/// The viewer's ends of an in-process follower's channels
/// ([`follow_session_view_stream`]).
pub struct SessionViewChannels {
    /// The follower's output, one chunk per write.
    pub pty_tx: crossbeam_channel::Sender<Vec<u8>>,
    /// Keys typed in the viewer, forwarded to the session.
    pub keystroke_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    /// The recorder-advertised backlog floor (Session-Sharing M14).
    pub backlog_floor_tx: crossbeam_channel::Sender<u64>,
    /// The agent's terminal sizes, in order with the output; `None` for a
    /// caller that keeps a grid of its own size.
    pub updates_tx: Option<crossbeam_channel::Sender<ah_tui::follower_updates::FollowerUpdate>>,
}

/// Drive the in-process follower over `stream`, bridging its PTY output onto
/// `pty_tx` and its keystroke input from `keystroke_rx`.
///
/// Each write of the follower's output is one chunk on `pty_tx`, and each
/// size the agent's terminal takes is reported on `updates_tx` with the
/// number of chunks sent before it
/// ([`ah_tui::follower_updates::AgentGridResize`]), so the viewer sizes its
/// grid at that exact place in the output. `updates_tx` is `None` for callers
/// that keep a grid of their own size.
pub async fn follow_session_view_stream(
    stream: ah_core::task_manager_ipc::BoxedIpcStream,
    transport: crate::show_execution::PredictionTransport,
    prediction_mode: crate::show_execution::PredictionMode,
    prediction_threshold: std::time::Duration,
    channels: SessionViewChannels,
) -> Result<()> {
    let SessionViewChannels {
        pty_tx,
        mut keystroke_rx,
        backlog_floor_tx,
        updates_tx,
    } = channels;
    use crate::show_execution::{
        FollowerOptions, FollowerStdio, ResizeSink, run_follower_with_options,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::AsyncWriteExt;

    // The follower reads its "stdin" from an in-memory pipe fed by keystrokes,
    // and writes its "stdout" straight onto `pty_tx`, counting the chunks.
    let (follower_stdin, mut stdin_writer) = tokio::io::duplex(8192);
    let chunks_sent = Arc::new(AtomicU64::new(0));
    let follower_stdout = ChunkChannelWriter {
        tx: pty_tx,
        sent: Arc::clone(&chunks_sent),
    };

    // Keystroke pump: crossbeam-free tokio mpsc → follower stdin. It returns
    // `true` once every keystroke sender is gone, which is how the follower
    // learns that the viewer has gone (`specs/CLI/session.md` § "Leaving the
    // viewer"), and `false` when the follower stopped reading its stdin.
    let mut keystroke_pump = tokio::spawn(async move {
        while let Some(bytes) = keystroke_rx.recv().await {
            if stdin_writer.write_all(&bytes).await.is_err() {
                return false;
            }
            let _ = stdin_writer.flush().await;
        }
        true
    });

    // The follower reports a size after it wrote the output before it, so
    // `chunks_sent` is where in the output the size applies.
    let resize_sink = updates_tx.map(|updates| {
        ResizeSink::new(move |cols, rows| {
            let resize = ah_tui::follower_updates::AgentGridResize {
                cols,
                rows,
                before_chunk: chunks_sent.load(Ordering::SeqCst),
            };
            let _ = updates.send(ah_tui::follower_updates::FollowerUpdate::AgentGridResize(
                resize,
            ));
        })
    });

    let stdio = FollowerStdio {
        stdin: follower_stdin,
        stdout: follower_stdout,
    };
    let follower = run_follower_with_options(
        stream,
        stdio,
        FollowerOptions {
            prediction_mode,
            prediction_transport: transport,
            prediction_threshold,
            backlog_floor_tx: Some(backlog_floor_tx),
            resize_sink,
            // The view draws into a terminal model of its own, so it is
            // painted from the runner's screen snapshot on a local socket, as
            // it is from the daemon's (`backlog=screen` above): the retained
            // frames start mid-stream once the early ones were evicted.
            request_screen_backlog: true,
            ..FollowerOptions::default()
        },
    );
    // The follower by itself ends only when the session does. A viewer that
    // detaches from a quiet session gives it nothing to notice: its output
    // channel fails only on the next write, and its stdin closing only stops
    // its writer. So the viewer's leaving ends it here.
    let viewer_gone = async {
        match (&mut keystroke_pump).await {
            Ok(true) => {}
            _ => std::future::pending::<()>().await,
        }
    };
    let result = tokio::select! {
        result = follower => result,
        () = viewer_gone => {
            tracing::debug!("session view: the viewer has gone; stopping its follower");
            Ok(())
        }
    };
    keystroke_pump.abort();
    result
}

/// The in-process follower's stdout: each write is sent whole as one chunk
/// on the viewer's PTY channel, and counted. A viewer that is gone (the
/// channel closed) is a broken pipe, which ends the follower's output.
struct ChunkChannelWriter {
    tx: crossbeam_channel::Sender<Vec<u8>>,
    sent: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl tokio::io::AsyncWrite for ChunkChannelWriter {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if buf.is_empty() {
            return std::task::Poll::Ready(Ok(0));
        }
        match self.tx.send(buf.to_vec()) {
            Ok(()) => {
                self.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::task::Poll::Ready(Ok(buf.len()))
            }
            Err(_) => {
                std::task::Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe)))
            }
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// The directory a session's follower sockets live in on this machine:
/// `$XDG_RUNTIME_DIR/ah-sess/<short-session-id>/`, or, without a runtime
/// directory (macOS, a Linux session without one), the per-user
/// `/tmp/ah-sess-<uid>/<short-session-id>/`. Short, to keep socket paths
/// inside the platforms' `sun_path` limits (104 bytes on macOS, which a
/// `$TMPDIR` under `/var/folders/` plus an execution id would exceed).
///
/// The fallback is per user because `/tmp` is shared: one `/tmp/ah-sess`
/// belongs to whichever account created it first, and every other account's
/// sessions then could not create their sockets there (or would create them
/// in a directory another account controls). [`ensure_local_session_socket_dir`]
/// creates it.
pub fn local_session_socket_dir(session_id: &str) -> PathBuf {
    let short = crate::session_id_resolve::short_session_id(session_id);
    local_session_sockets_root().join(short)
}

/// The parent of every [`local_session_socket_dir`] of this user.
fn local_session_sockets_root() -> PathBuf {
    session_sockets_root_in(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// [`local_session_sockets_root`] for the runtime directory `runtime_dir`
/// (`$XDG_RUNTIME_DIR`, which an empty value leaves unset).
fn session_sockets_root_in(runtime_dir: Option<std::ffi::OsString>) -> PathBuf {
    match runtime_dir.filter(|dir| !dir.is_empty()) {
        Some(runtime_dir) => PathBuf::from(runtime_dir).join("ah-sess"),
        None => shared_tmp_session_sockets_root(),
    }
}

#[cfg(unix)]
fn shared_tmp_session_sockets_root() -> PathBuf {
    PathBuf::from(format!("/tmp/ah-sess-{}", nix::unistd::geteuid().as_raw()))
}

#[cfg(not(unix))]
fn shared_tmp_session_sockets_root() -> PathBuf {
    std::env::temp_dir().join("ah-sess")
}

/// The directories a viewer looks for `session_id`'s sockets in, in order:
/// its [`local_session_socket_dir`], then, without a runtime directory, the
/// shared `/tmp/ah-sess/<short-session-id>/` that builds before the per-user
/// root used — so a viewer or daemon of this build still finds the sockets
/// of a session a previous build's runner or access point serves
/// (`specs/Live-Upgrades.md` § "Compatibility spans one fleet pin"). That
/// directory is searched only while it belongs to this user: one another
/// account created is exactly the directory the per-user root exists to
/// avoid.
pub fn local_session_socket_dirs_to_search(session_id: &str) -> Vec<PathBuf> {
    let mut dirs = vec![local_session_socket_dir(session_id)];
    if let Some(legacy) = legacy_shared_tmp_session_socket_dir(session_id) {
        dirs.push(legacy);
    }
    dirs
}

#[cfg(unix)]
fn legacy_shared_tmp_session_socket_dir(session_id: &str) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    if std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| !dir.is_empty()) {
        // With a runtime directory the location never changed.
        return None;
    }
    let root = std::path::Path::new("/tmp/ah-sess");
    let metadata = std::fs::symlink_metadata(root).ok()?;
    (metadata.is_dir() && metadata.uid() == nix::unistd::geteuid().as_raw())
        .then(|| root.join(crate::session_id_resolve::short_session_id(session_id)))
}

#[cfg(not(unix))]
fn legacy_shared_tmp_session_socket_dir(_session_id: &str) -> Option<PathBuf> {
    None
}

/// Create `session_id`'s [`local_session_socket_dir`] and return it.
///
/// On Unix the per-user root and the session's directory are created `0700`,
/// and a root that already exists must belong to this user and be closed to
/// everyone else: under the shared `/tmp` another account could have created
/// it first, and a socket created in a directory another account controls can
/// be replaced or listened on by that account.
pub fn ensure_local_session_socket_dir(session_id: &str) -> std::io::Result<PathBuf> {
    let root = local_session_sockets_root();
    create_private_dir(&root)?;
    let dir = local_session_socket_dir(session_id);
    create_private_dir(&dir)?;
    Ok(dir)
}

#[cfg(unix)]
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A missing `$XDG_RUNTIME_DIR` parent: create the chain, then
            // tighten the leaf below.
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        Err(error) => return Err(error),
    }
    // `symlink_metadata`: a symlink planted in `/tmp` is not this user's
    // directory, wherever it points.
    let metadata = std::fs::symlink_metadata(dir)?;
    let own_uid = nix::unistd::geteuid().as_raw();
    if !metadata.is_dir() || metadata.uid() != own_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a directory owned by this user (uid {own_uid}); refusing to create \
                 session sockets in it",
                dir.display()
            ),
        ));
    }
    if metadata.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// The follower socket the runner of an interactive launch (`ah claude`, …)
/// serves its viewers on (`specs/Live-Upgrades.md` § The runner's duties,
/// duty 3). `ah session attach` finds it with [`discover_session_socket`].
pub fn launch_runner_session_socket(session_id: &str) -> PathBuf {
    local_session_socket_dir(session_id).join("runner.sock")
}

/// Discover the recorder session socket for `session_id` under the runtime
/// directory `$XDG_RUNTIME_DIR/ah-sess/<short-session-id>/` (Session-Sharing
/// M12). The per-execution socket is `<execution-id>.sock`; when `execution_id`
/// is `None`, pick the single socket, or the most-recently-modified one if
/// several executions are present.
pub fn discover_session_socket(session_id: &str, execution_id: Option<&str>) -> Result<PathBuf> {
    let dirs = local_session_socket_dirs_to_search(session_id);
    let dir = &dirs[0];

    if let Some(exec) = execution_id {
        if let Some(candidate) = dirs
            .iter()
            .map(|dir| dir.join(format!("{exec}.sock")))
            .find(|candidate| candidate.exists())
        {
            return Ok(candidate);
        }
        bail!(
            "no session socket for execution {exec} under {} (expected {})",
            dir.display(),
            dir.join(format!("{exec}.sock")).display()
        );
    }

    let mut listings = dirs.iter().filter_map(|dir| std::fs::read_dir(dir).ok()).peekable();
    if listings.peek().is_none() {
        // Report the current location's error, not the legacy one's.
        std::fs::read_dir(dir).with_context(|| {
            format!(
                "reading session-socket directory {} (is the session running on this host?)",
                dir.display()
            )
        })?;
    }
    let mut socks: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in listings.flatten().flatten() {
        let path = entry.path();
        // A socket file no live recorder serves (its runner was killed before
        // it could remove it) is passed over, so the caller falls back to the
        // daemon instead of failing to connect to a leftover. (The probe is
        // Unix-only; elsewhere it always answers "not served".)
        if path.extension().and_then(|e| e.to_str()) == Some("sock")
            && (cfg!(not(unix))
                || ah_recorder::passthrough_recorder::session_socket_is_served(&path))
        {
            let mtime =
                entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            socks.push((mtime, path));
        }
    }
    if socks.is_empty() {
        bail!("no session sockets found under {}", dir.display());
    }
    // Most-recently-modified wins when multiple executions are present.
    socks.sort_by_key(|(mtime, _)| *mtime);
    Ok(socks.pop().expect("non-empty socks").1)
}

/// `ah session share <ID> [--mode ...] [--scope ...] [--ttl ...] [--copy] [--yes]`
/// — mint (or reuse) a share and print its resolved permalink to stdout.
async fn session_share_mint(config: &Config, json: bool, args: SessionShareMintArgs) -> Result<()> {
    use ah_rest_api_contract::sharing::{MintShareRequest, ShareMode, ShareScope};

    let session_id = args
        .session_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .context("ah session share requires a <SESSION_ID>")?;

    let mode: ShareMode = args.mode.into();
    // Default to the narrowest scope so "Anyone with the link" is never implicit.
    let scope: ShareScope = args.scope.map(Into::into).unwrap_or(ShareScope::OrgMembers);
    let expires_at = parse_share_ttl(args.ttl.as_deref())?;

    // Broad-scope confirmation gate, matching the WebUI first-time per-scope
    // confirmation. Refuse an anyone-with-link mint without `--yes` unless an
    // interactive TTY confirms it.
    if scope == ShareScope::AnyoneWithLink && !args.yes {
        if std::io::stdin().is_terminal() {
            let confirmed = prompt_yes_no(
                "Mint an \"anyone with the link\" share? Anyone holding the link can open \
                 this session. [y/N] ",
            )?;
            if !confirmed {
                bail!("aborted: minting an anyone-with-link share was not confirmed");
            }
        } else {
            bail!(
                "minting an \"anyone-with-link\" share requires --yes (or an interactive \
                 confirmation)"
            );
        }
    }

    let request = MintShareRequest {
        mode,
        scope,
        expires_at,
        max_drivers: None,
        approval_policy: None,
    };

    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let response = target.rest_client().create_session_share(session_id, &request).await?;

    if json {
        print_json(&response)?;
    } else {
        // Print the server-resolved permalink verbatim (origin resolution is the
        // server's job — do not re-resolve it here).
        write_stdout_line(&response.permalink)?;
    }

    if args.copy {
        // No clipboard crate is a dependency of this build, so `--copy` degrades
        // gracefully: keep the flag, note the limitation, and skip.
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "note: --copy is unavailable in this build (no clipboard support); copy the link \
             above manually"
        );
    }

    Ok(())
}

/// `ah session share list <ID>` — print the active links (mode, scope, expiry).
async fn session_share_list(config: &Config, json: bool, args: SessionIdArgs) -> Result<()> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let response = target.rest_client().list_session_shares(&args.session_id).await?;
    if json {
        print_json(&response)
    } else {
        let now = Utc::now().timestamp();
        for grant in &response.shares {
            // The Manage panel's link list shows only the active links.
            if grant.is_revoked() || grant.is_expired(now) {
                continue;
            }
            write_stdout_line(format_share_grant_line(grant))?;
        }
        Ok(())
    }
}

/// `ah session share revoke <ID> (--link <ID> | --all)` — revoke one or all links.
async fn session_share_revoke(
    config: &Config,
    json: bool,
    args: SessionShareRevokeArgs,
) -> Result<()> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let mut revoked: Vec<String> = Vec::new();
    match (&args.link, args.all) {
        (Some(link), false) => {
            target.rest_client().revoke_session_share(&args.session_id, link).await?;
            revoked.push(link.clone());
        }
        (None, true) => {
            let list = target.rest_client().list_session_shares(&args.session_id).await?;
            let now = Utc::now().timestamp();
            for grant in list.shares {
                if grant.is_revoked() || grant.is_expired(now) {
                    continue;
                }
                target.rest_client().revoke_session_share(&args.session_id, &grant.id).await?;
                revoked.push(grant.id);
            }
        }
        _ => bail!("ah session share revoke requires exactly one of --link <ID> or --all"),
    }

    if json {
        print_json_value(serde_json::json!({ "revoked": revoked }))
    } else if revoked.is_empty() {
        write_stdout_line("no active links to revoke")
    } else {
        for id in &revoked {
            write_stdout_line(format!("revoked {id}"))?;
        }
        Ok(())
    }
}

/// Render one active share grant as `<id>\t<mode>\t<scope>\t<expiry>`.
fn format_share_grant_line(grant: &ah_rest_api_contract::sharing::ShareGrant) -> String {
    let expiry = match grant.expires_at {
        Some(ts) => DateTime::from_timestamp(ts, 0)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| ts.to_string()),
        None => "no-expiry".to_string(),
    };
    format!(
        "{}\t{}\t{}\t{}",
        grant.id,
        grant.mode.as_str(),
        share_scope_kebab(grant.scope),
        expiry,
    )
}

/// The kebab-case CLI spelling of a share scope (matches `--scope` values).
fn share_scope_kebab(scope: ah_rest_api_contract::sharing::ShareScope) -> &'static str {
    use ah_rest_api_contract::sharing::ShareScope;
    match scope {
        ShareScope::AnyoneWithLink => "anyone-with-link",
        ShareScope::SignedIn => "signed-in",
        ShareScope::OrgMembers => "org-members",
    }
}

/// Parse a `--ttl` value into an absolute `expires_at` (unix epoch seconds).
///
/// Accepts `none` / `never` (→ no expiry) or `<n><unit>` with unit s/m/h/d/w
/// (e.g. `1h`, `24h`, `7d`). A missing flag also means no expiry.
fn parse_share_ttl(ttl: Option<&str>) -> Result<Option<i64>> {
    let raw = match ttl {
        None => return Ok(None),
        Some(v) => v.trim(),
    };
    if raw.is_empty() || raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("never") {
        return Ok(None);
    }
    let dur = parse_ttl_duration(raw)?;
    Ok(Some((Utc::now() + dur).timestamp()))
}

fn parse_ttl_duration(value: &str) -> Result<chrono::Duration> {
    let value = value.trim();
    let split = value
        .find(|c: char| c.is_ascii_alphabetic())
        .context("--ttl must be a duration such as 1h, 24h, 7d, or none")?;
    let (num, unit) = value.split_at(split);
    let n: i64 = num
        .trim()
        .parse()
        .context("--ttl must be a duration such as 1h, 24h, 7d, or none")?;
    if n <= 0 {
        bail!("--ttl must be a positive duration such as 1h, 24h, 7d, or none");
    }
    let dur = match unit.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => chrono::Duration::seconds(n),
        "m" | "min" | "mins" | "minute" | "minutes" => chrono::Duration::minutes(n),
        "h" | "hr" | "hrs" | "hour" | "hours" => chrono::Duration::hours(n),
        "d" | "day" | "days" => chrono::Duration::days(n),
        "w" | "week" | "weeks" => chrono::Duration::weeks(n),
        other => bail!("--ttl has an unknown unit {other:?}; use s, m, h, d, or w (or none)"),
    };
    Ok(dur)
}

/// Prompt on stderr for a yes/no confirmation, reading a line from stdin.
fn prompt_yes_no(message: &str) -> Result<bool> {
    use std::io::Write;
    let mut stderr = std::io::stderr();
    let _ = write!(stderr, "{message}");
    let _ = stderr.flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).context("failed to read confirmation")?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

/// Resolve and drive an `ah session <feature>` command against the capability
/// model (Agent-Capability-Model CM2). Fetches the session to learn its
/// agent+version, resolves the feature, and either drives it over the active
/// transport (the session prompt seam) or reports the capability-derived message
/// and exits non-zero.
async fn run_session_feature(
    config: &Config,
    json: bool,
    rest: &RestTargetArgs,
    session_id: &str,
    feature: &str,
    objective: &str,
) -> Result<()> {
    use crate::session_feature::{FeatureAction, SessionFeatureOutcome, resolve_session_feature};

    let target = rest.client_or_observe_local_daemon(config).await?;
    let session = target.rest_client().get_session(session_id).await?;
    let software = session.agent.agent.software;
    let version = session.agent.agent.version.clone();

    let outcome = resolve_session_feature(software, &version, feature, objective);
    match &outcome {
        SessionFeatureOutcome::Drive(action) => {
            match action {
                // AH loop-driver feature: drive over the active transport via the
                // existing session prompt seam (no parallel path).
                FeatureAction::LoopDriver { feature, objective } => {
                    let prompt = if feature == crate::session_feature::GOAL_FEATURE {
                        format!("[ah:goal] Persistent objective for this session: {objective}")
                    } else {
                        "[ah:loop] Continue the persistent-objective loop toward the goal.".into()
                    };
                    let response = target
                        .rest_client()
                        .prompt_session(
                            session_id,
                            &SessionPromptRequest {
                                prompt,
                                from: None,
                                operation_id: None,
                            },
                        )
                        .await?;
                    if json {
                        print_json(&response)
                    } else {
                        write_stdout_line(format!(
                            "driving `{feature}` on {} ({}) via the AH loop driver: {}",
                            software,
                            version,
                            if response.accepted {
                                "accepted"
                            } else {
                                "rejected"
                            }
                        ))
                    }
                }
                // Native mode-switch: the resolved native mechanism is applied by
                // the native-TUI recorder session (the transport that can inject
                // keystrokes / issue set_mode). Report the resolved plan; a REST
                // session has no keystroke-injection endpoint.
                FeatureAction::EnterMode { mode_id, mechanism } => write_stdout_line(format!(
                    "`{feature}` resolves to {} mode `{mode_id}` via {mechanism:?}; drive it \
                     through the native-TUI recorder session for {} ({})",
                    software, software, version
                )),
            }
        }
        // Non-drive outcomes: print the capability-derived message + exit non-zero.
        SessionFeatureOutcome::LaunchTimeOnly { message }
        | SessionFeatureOutcome::EntryUnknown { message }
        | SessionFeatureOutcome::Unsupported { message } => {
            bail!("{message}");
        }
    }
}

fn list_session_files_query(args: &SessionFilesArgs) -> ListSessionFilesQuery {
    ListSessionFilesQuery {
        status: args.status.clone(),
        path: args.path.clone(),
        snapshot_id: args.snapshot_id.clone(),
        page: args.page,
        per_page: args.per_page,
    }
}

fn session_file_diff_query(args: &SessionDiffArgs) -> SessionFileDiffQuery {
    SessionFileDiffQuery {
        snapshot_id: args.snapshot_id.clone(),
        context: args.context,
    }
}

fn session_owner_rest_base_url(session: &Session) -> Option<&str> {
    session
        .task
        .labels
        .get(OWNER_REST_BASE_URL_LABEL)
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn owner_rest_base_url_is_guest_only_from_host(
    current_base_url: &url::Url,
    owner_base_url: &url::Url,
) -> bool {
    current_base_url.host_str().is_some_and(is_loopback_or_localhost)
        && owner_base_url.host_str().is_some_and(is_qemu_guest_gateway_host)
}

fn is_loopback_or_localhost(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback())
}

fn is_qemu_guest_gateway_host(host: &str) -> bool {
    host == "10.0.2.2"
}

async fn owner_rest_target_for_session(
    config: &Config,
    rest: &RestTargetArgs,
    current: &RestTarget,
    session_id: &str,
) -> Result<Option<RestTarget>> {
    if rest.has_configured_base_url(config) {
        return Ok(None);
    }

    let session = current.rest_client().get_session(session_id).await?;
    let Some(owner_base_url) = session_owner_rest_base_url(&session) else {
        return Ok(None);
    };
    let owner = rest.client_for_base_url(owner_base_url).with_context(|| {
        format!(
            "session {session_id} advertises invalid owning REST endpoint in label {OWNER_REST_BASE_URL_LABEL}"
        )
    })?;

    if owner.base_url().as_str() == current.base_url().as_str() {
        return Ok(None);
    }

    if owner_rest_base_url_is_guest_only_from_host(current.base_url(), owner.base_url()) {
        tracing::debug!(
            session_id,
            owner = %owner.base_url(),
            current = %current.base_url(),
            "ignoring guest-only VM owner REST URL from host-side session command"
        );
        return Ok(None);
    }

    Ok(Some(owner))
}

async fn owner_rest_target_after_failure(
    config: &Config,
    rest: &RestTargetArgs,
    current: &RestTarget,
    session_id: &str,
    original_error: &anyhow::Error,
) -> Result<Option<RestTarget>> {
    match owner_rest_target_for_session(config, rest, current, session_id).await {
        Ok(target) => Ok(target),
        Err(owner_error) => Err(anyhow::anyhow!(
            "{original_error}; also failed to resolve session owner endpoint: {owner_error}"
        )),
    }
}

/// The server's `503 inspection_in_progress` (`specs/CLI/session.md` §
/// "ah session files/file/diff"): the session's changes are still being
/// captured. The server's sentence is the whole error, and asking the
/// session's owner instead would only ask the same busy machine again. `ah
/// session files|file|diff` do not retry on their own: the server already
/// waited as long as its answer deadline allows.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct InspectionInProgress(String);

/// [`InspectionInProgress`] when `status` and `details` are that refusal.
fn inspection_in_progress_problem(
    status: reqwest::StatusCode,
    details: &ah_rest_api_contract::ProblemDetails,
) -> Option<anyhow::Error> {
    (status == reqwest::StatusCode::SERVICE_UNAVAILABLE
        && details.problem_type.ends_with("/errors/inspection-in-progress"))
    .then(|| InspectionInProgress(details.detail.clone()).into())
}

/// [`InspectionInProgress`] when a REST client `error` is that refusal.
fn inspection_in_progress(error: &anyhow::Error) -> Option<anyhow::Error> {
    match error.downcast_ref::<ah_rest_client::RestClientError>()? {
        ah_rest_client::RestClientError::ServerError { status, details } => {
            inspection_in_progress_problem(*status, details)
        }
        _ => None,
    }
}

/// [`RestTarget::get_raw`], except that the server's `503
/// inspection_in_progress` is an [`InspectionInProgress`].
async fn get_session_raw(target: &RestTarget, path: &str) -> Result<RawDocument> {
    let document = target.get_raw_with_status(path).await?;
    if document.status.is_success() {
        return Ok(document);
    }
    let text = String::from_utf8_lossy(&document.bytes);
    if let Some(busy) = serde_json::from_str(&text)
        .ok()
        .and_then(|details| inspection_in_progress_problem(document.status, &details))
    {
        return Err(busy);
    }
    bail!(
        "{}",
        crate::rest_cli::describe_refusal(document.status, &text)
    )
}

async fn fetch_session_files(
    config: &Config,
    args: &SessionFilesArgs,
) -> Result<ListSessionFilesResponse> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let query = list_session_files_query(args);
    match target.rest_client().list_session_files(&args.session_id, Some(&query)).await {
        Ok(response) => Ok(response),
        Err(err) => {
            let original_error: anyhow::Error = err.into();
            if let Some(busy) = inspection_in_progress(&original_error) {
                return Err(busy);
            }
            let Some(owner) = owner_rest_target_after_failure(
                config,
                &args.rest,
                &target,
                &args.session_id,
                &original_error,
            )
            .await?
            else {
                return Err(original_error);
            };
            owner
                .rest_client()
                .list_session_files(&args.session_id, Some(&query))
                .await
                .with_context(|| {
                    format!(
                        "retrying session files through owning REST endpoint {}",
                        owner.base_url()
                    )
                })
        }
    }
}

async fn fetch_session_file_content(
    config: &Config,
    args: &SessionFileArgs,
) -> Result<RawDocument> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let path = session_file_content_path(&args.session_id, &args.path, args.snapshot_id.as_deref());
    match get_session_raw(&target, &path).await {
        Ok(response) => Ok(response),
        Err(err) => {
            if err.is::<InspectionInProgress>() {
                return Err(err);
            }
            let Some(owner) = owner_rest_target_after_failure(
                config,
                &args.rest,
                &target,
                &args.session_id,
                &err,
            )
            .await?
            else {
                return Err(err);
            };
            owner.get_raw(&path).await.with_context(|| {
                format!(
                    "retrying session file content through owning REST endpoint {}",
                    owner.base_url()
                )
            })
        }
    }
}

async fn fetch_session_diff(
    config: &Config,
    args: &SessionDiffArgs,
) -> Result<SessionDiffResponse> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    match target.rest_client().diff_session(&args.session_id).await {
        Ok(response) => Ok(response),
        Err(err) => {
            let original_error: anyhow::Error = err.into();
            if let Some(busy) = inspection_in_progress(&original_error) {
                return Err(busy);
            }
            let Some(owner) = owner_rest_target_after_failure(
                config,
                &args.rest,
                &target,
                &args.session_id,
                &original_error,
            )
            .await?
            else {
                return Err(original_error);
            };
            owner.rest_client().diff_session(&args.session_id).await.with_context(|| {
                format!(
                    "retrying session diff through owning REST endpoint {}",
                    owner.base_url()
                )
            })
        }
    }
}

async fn fetch_session_file_diff(
    config: &Config,
    args: &SessionDiffArgs,
) -> Result<SessionFileDiffResponse> {
    let path = args.path.as_deref().context("session diff path is required")?;
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let query = session_file_diff_query(args);
    match target
        .rest_client()
        .diff_session_file(&args.session_id, path, Some(&query))
        .await
    {
        Ok(response) => Ok(response),
        Err(err) => {
            let original_error: anyhow::Error = err.into();
            if let Some(busy) = inspection_in_progress(&original_error) {
                return Err(busy);
            }
            let Some(owner) = owner_rest_target_after_failure(
                config,
                &args.rest,
                &target,
                &args.session_id,
                &original_error,
            )
            .await?
            else {
                return Err(original_error);
            };
            owner
                .rest_client()
                .diff_session_file(&args.session_id, path, Some(&query))
                .await
                .with_context(|| {
                    format!(
                        "retrying session file diff through owning REST endpoint {}",
                        owner.base_url()
                    )
                })
        }
    }
}

async fn fetch_session_logs(
    config: &Config,
    args: &SessionLogsArgs,
    tail: Option<u32>,
    since: Option<DateTime<Utc>>,
) -> Result<SessionLogsResponse> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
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

/// What `ah session logs` says on stderr when the session has no log output:
/// an empty stdout alone reads as a failure to fetch them.
fn empty_session_logs_note(session_id: &str) -> String {
    format!("Session {session_id} has no log output yet.")
}

/// What `ah session participants` says on stderr when no terminal is
/// attached.
const NO_ATTACHMENTS_NOTE: &str = "no terminal is attached to this session";

/// `ah session participants`: one line per roster participant, then one per
/// live attachment (`specs/CLI/session.md` § ah session list/show/logs/prompt).
fn format_session_participants(response: &SessionParticipantsResponse) -> String {
    let mut out = String::new();
    for entry in &response.participants {
        out.push_str(&format!(
            "{}\t{:?}\t{:?}\t{}\n",
            entry.participant.participant_id,
            entry.participant.kind,
            entry.state,
            entry.participant.display_name,
        ));
    }
    for attachment in &response.attachments {
        let role = match attachment.role {
            AttachmentRole::Viewer => "viewer",
            AttachmentRole::Driver => "driver",
        };
        let place = if attachment.launch_terminal {
            "launch-terminal"
        } else if attachment.relayed {
            "through-server"
        } else {
            "local"
        };
        out.push_str(&format!(
            "attachment\t{}\t{role}\t{place}\tsince {}\n",
            attachment.attachment_id,
            attachment.connected_at.to_rfc3339(),
        ));
    }
    out
}

/// What `ah session snapshots` says on stderr when it lists none, and why:
/// the server says whether the session takes snapshots at all.
fn empty_snapshots_note(
    response: &ListSessionFsSnapshotsResponse,
    branchable: Option<bool>,
) -> Option<&'static str> {
    if !response.snapshots.is_empty() {
        None
    } else if response.snapshots_disabled {
        Some("no snapshots: filesystem snapshots are disabled for this session")
    } else if branchable == Some(true) {
        Some("no branchable snapshots recorded yet")
    } else {
        Some("no snapshots recorded yet")
    }
}

fn print_session_logs_response(json: bool, response: SessionLogsResponse) -> Result<()> {
    if json {
        print_json(&response)
    } else {
        write_stdout(format_session_logs(&response))
    }
}

async fn follow_session_logs(config: &Config, json: bool, args: SessionLogsArgs) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut since = None;
    loop {
        let response =
            fetch_session_logs(config, &args, args.tail.filter(|_| since.is_none()), since).await?;
        write_followed_log_entries(
            &mut std::io::stdout().lock(),
            json,
            response.items,
            &mut seen,
            &mut since,
        )?;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Print the entries of one `--follow` poll that have not been printed yet,
/// one per line, advancing the follower's `seen` set and `since` cursor.
///
/// Without `--json` each line is `format_log_entry`'s text. With `--json` each
/// line is one `LogEntry` object (NDJSON) — the record the non-follow `--json`
/// lists under `items` — encoded with `to_string`, which emits no raw newline,
/// so one entry is exactly one line. Flushed per line, so a reader sees each
/// record as it arrives rather than when a buffer fills.
fn write_followed_log_entries(
    out: &mut impl std::io::Write,
    json: bool,
    items: Vec<ah_rest_api_contract::LogEntry>,
    seen: &mut BTreeSet<String>,
    since: &mut Option<DateTime<Utc>>,
) -> Result<()> {
    for entry in items {
        let key = format!(
            "{}|{}|{}",
            entry.ts.to_rfc3339(),
            entry.level,
            entry.message
        );
        *since = Some(since.map_or(entry.ts, |current| current.max(entry.ts)));
        if seen.insert(key) {
            let line = if json {
                serde_json::to_string(&entry).context("failed to encode a log entry")?
            } else {
                format_log_entry(&entry)
            };
            writeln!(out, "{line}").context("failed to write stdout")?;
            out.flush().context("failed to flush stdout")?;
        }
    }
    Ok(())
}

async fn post_session_control(
    config: &Config,
    json: bool,
    args: SessionControlArgs,
    operation: &str,
) -> Result<()> {
    let target = args.rest.client_or_observe_local_daemon(config).await?;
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
    print_session_control(json, operation, &args.session_id, response)
}

/// Why `ah session resume <id>` without `--approve-budget` does not resume a
/// session paused by budget, and what does.
fn paused_by_budget_resume_refusal(session_id: &str) -> String {
    format!(
        "session {session_id} is paused by budget: a hard spend ceiling tripped, and a plain \
         resume would start a turn the spend gate refuses again. Raise the ceiling and resume it \
         with `ah session resume {session_id} --approve-budget <delta>`, for example +$50, \
         +$12.50, $150 (a new ceiling) or +2M-tokens; it needs spend.approve authority within \
         your [org.spend] monthly envelope"
    )
}

/// The approval `--approve-budget <delta> [--top-up <level>=<delta>]...
/// [--reason <note>]` stands for: the tripped ceiling's delta and each other
/// level's explicit top-up, refused before a request is sent when a delta or
/// a level does not parse or a level is topped up twice in a unit.
fn budget_approval_request(
    delta: &str,
    top_ups: &[String],
    reason: Option<String>,
) -> Result<ah_rest_api_contract::ApproveBudgetRequest> {
    let mut request = ah_rest_api_contract::ApproveBudgetRequest::from_delta(delta, reason)?;
    request.top_ups = ah_rest_api_contract::BudgetAncestorTopUp::from_flags(top_ups)?;
    Ok(request)
}

/// `ah session resume <id> --approve-budget <delta> [--top-up
/// <level>=<delta>]... [--reason <note>]` (`specs/Spend-Circuit-Breakers.md`
/// § "CLI: `ah session resume <id> --approve-budget <delta>`"): ask the
/// server to raise the tripped ceiling, and each ancestor ceiling the
/// request tops up explicitly (`POST /api/v1/sessions/{id}/approve-budget`),
/// and report what it resumed. When the target is this machine's daemon the
/// local approver credential is presented, as `ah proposals approve` does,
/// so an unauthenticated local owner can approve and a sandboxed agent
/// cannot.
async fn approve_budget_and_resume(
    target: &RestTarget,
    rest: &RestTargetArgs,
    session_id: &str,
    request: &ah_rest_api_contract::ApproveBudgetRequest,
    message: Option<&str>,
    json: bool,
) -> Result<()> {
    let token = crate::proposals_cmd::approver_token_for(target, rest)?;
    let approved = target
        .rest_client()
        .approve_session_budget(session_id, request, token.as_deref())
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "approving the budget of {session_id} failed: {}",
                crate::rest_cli::describe_rest_client_error(&error)
            )
        })?;
    if let Some(message) = message {
        target
            .rest_client()
            .prompt_session(
                session_id,
                &SessionPromptRequest {
                    prompt: message.to_string(),
                    from: None,
                    operation_id: None,
                },
            )
            .await?;
    }
    if json {
        return print_json(&approved);
    }
    write_stdout_line(budget_approval_text(&approved))
}

/// The text form of an approval: what was raised, to what, by whom, and
/// each resumed session.
fn budget_approval_text(approved: &ah_rest_api_contract::ApproveBudgetResponse) -> String {
    let amount = |unit: &str, value: u64| match unit {
        "usd" => format!("${:.2}", value as f64 / 1_000_000.0),
        unit => format!("{value} {unit}"),
    };
    let mut text = format!(
        "approved +{} on the {} {} ceiling, now {} ({} spent), by {} (override {})",
        amount(&approved.unit, approved.delta),
        approved.scope,
        approved.window,
        amount(&approved.unit, approved.new_limit),
        amount(&approved.unit, approved.spent),
        approved.approved_by,
        approved.override_id,
    );
    for ancestor in &approved.ancestors {
        let unit = ancestor.unit.as_str();
        text.push_str(&format!(
            "\nraised the {} {} ceiling by +{}, now {} ({} spent) (override {})",
            ancestor.scope,
            ancestor.window,
            amount(unit, ancestor.delta),
            amount(unit, ancestor.new_limit),
            amount(unit, ancestor.spent),
            ancestor.override_id,
        ));
    }
    for session in &approved.resumed {
        text.push_str(&format!(
            "\nresumed {} ({})",
            session.session_id, session.status
        ));
        if let Some(detail) = &session.detail {
            text.push_str(&format!(": {detail}"));
        }
    }
    text
}

/// Print a session control command's outcome: the server's answer under
/// `--json`, `<operation> <id>` otherwise. One function for the local and the
/// daemon-brokered path, so both print the same.
fn print_session_control(
    json: bool,
    operation: &str,
    session_id: &str,
    response: serde_json::Value,
) -> Result<()> {
    if json {
        print_json_value(response)
    } else {
        write_stdout_line(format!("{operation} {session_id}"))
    }
}

/// Build the additive `from` object for `ah session prompt --as/--on-behalf-of`
/// (Multi-Participant-Sessions M0). Returns `None` when neither flag is set so
/// the delivery is attributed to the caller unchanged (back-compatible).
fn prompt_from_args(
    as_kind: Option<&str>,
    on_behalf_of: Option<&str>,
) -> Option<ah_rest_api_contract::PromptFrom> {
    if as_kind.is_none() && on_behalf_of.is_none() {
        return None;
    }
    Some(ah_rest_api_contract::PromptFrom {
        kind: as_kind.map(str::to_string),
        on_behalf_of: on_behalf_of.map(str::to_string),
        display_name: None,
    })
}

// ---------------------------------------------------------------------------
// `ah session new`: which agent (M8)
// ---------------------------------------------------------------------------

// The rule itself lives in `ah_core::agent_selection`, where the server's
// Manager session resolves `manager.agent` from the same `default-agents`.
pub use ah_core::agent_selection::{NoSessionAgent, choose_session_agent};
use ah_core::agent_selection::{agent_cli_is_installed, configured_session_model};

/// [`choose_session_agent`] against this host, over **every** configuration
/// layer this invocation has.
///
/// `repo_path` and `cli_config` are the two layers the first version of this
/// function did not pass (`load_config(None, None, None)`), and leaving them out
/// was not a nuance: `config_core` reads `<repo>/.agents/config.toml` at the
/// path it is handed and does no discovery of its own, so a `None` repository
/// means the repository layer is **not read at all** — and `--config <path>`,
/// the layer `crates/ah-cli/tests/repo_init_integration.rs` proves
/// `default-agents` parses in, was likewise never consulted. They are the global
/// `ah --repo` / `ah --config` values, the same pair `main.rs` passes to its own
/// `load_config`, so `ah session new` resolves its agent from the same document
/// every other command does.
fn resolve_session_new_agent(
    explicit: Option<&str>,
    repo_path: Option<&str>,
    cli_config: Option<&str>,
) -> Result<AgentSoftware> {
    let merged = crate::config::load_config(repo_path, cli_config, None)
        .map(|resolved| resolved.resolved_json)
        .unwrap_or(serde_json::Value::Null);
    choose_session_agent(explicit, &merged, &agent_cli_is_installed)
        .map_err(|error| anyhow::anyhow!("{error}"))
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

fn write_session_recording_output(
    output: &PathBuf,
    response: &SessionRecordingResponse,
) -> Result<u64> {
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    let mut bytes = serde_json::to_vec_pretty(response).context("failed to serialize recording")?;
    bytes.push(b'\n');
    std::fs::write(output, &bytes)
        .with_context(|| format!("failed to write {}", output.display()))?;
    Ok(bytes.len() as u64)
}

/// One session in the DAG below a requested session, as `ah session children`
/// and `ah session tree` report it.
///
/// `depth` is 1 for a direct child and grows with each generation, so a
/// consumer can rebuild the shape of a fan-out from a flat array without
/// parsing indentation out of a table — which is what an agent caller had to
/// do before this command existed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChildRow {
    /// The child's session id, usable with every other `ah session` verb.
    pub id: String,
    /// The child's status, as the server reports it.
    pub status: String,
    /// Generations below the requested session: 1 for a direct child.
    pub depth: usize,
    /// Every session the child names as a spawner.
    ///
    /// Plural because the DAG admits merge nodes — a supervisor that reads
    /// several workers' verdicts names all of them — so a child is not always
    /// reachable by exactly one edge.
    pub parents: Vec<String>,
}

/// The documented `--json` shape of `ah session children` and
/// `ah session tree`.
///
/// One shape for both verbs, with `recursive` saying which walk produced it, so
/// a consumer parses one schema rather than two.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChildrenReport {
    /// The session that was asked about.
    pub session: String,
    /// Whether the walk descended past the direct children.
    pub recursive: bool,
    /// `children.len()`, so a reader does not have to count.
    pub count: usize,
    /// The rows, in depth-first order, each session appearing once.
    pub children: Vec<SessionChildRow>,
}

/// The sessions below `session_id` in the SESSION DAG.
///
/// ## Which DAG, and why that is the whole point
///
/// The rows are derived from [`Session::parent_session_ids`] — the edge every
/// spawn records (milestone M1) — and from nothing else. A session that is a
/// *branch* of `session_id` (`forkedFrom.parentSessionId`) is deliberately not
/// a child here: that is the branch DAG, which `ah session branches` serves.
/// Conflating the two is what made `branches` look like the answer to "what did
/// my session spawn?", and a resolver that mixed them would move the same
/// confusion from the help text into the data.
///
/// ## Why it is a pure function over a session list
///
/// The caller fetches the sessions once, unbounded, and this walks them in
/// memory. That keeps `children` and `tree` to a single round trip each — a
/// per-generation query would be N — and it makes the walk, including its cycle
/// protection, testable without a server.
///
/// ## Cycle protection
///
/// The ledger is *supposed* to be acyclic and this does not trust it to be. A
/// node that reappears on the current path is reported as an error naming the
/// session, rather than walked forever: an unbounded walk is the one failure
/// mode a caller cannot distinguish from a slow answer. Re-reaching a node that
/// is *not* on the current path is a merge/diamond, not a cycle, so it is
/// emitted once and not re-walked.
fn resolve_session_children(
    sessions: &[Session],
    session_id: &str,
    recursive: bool,
    max_depth: Option<usize>,
) -> Result<Vec<SessionChildRow>> {
    let mut by_parent: std::collections::BTreeMap<&str, Vec<&Session>> =
        std::collections::BTreeMap::new();
    let mut by_id: std::collections::BTreeMap<&str, &Session> = std::collections::BTreeMap::new();
    for session in sessions {
        by_id.insert(session.id.as_str(), session);
        for parent in &session.parent_session_ids {
            by_parent.entry(parent.as_str()).or_default().push(session);
        }
    }
    // Deterministic output: two runs over one ledger must print the same rows
    // in the same order, whatever order the server listed them in.
    for children in by_parent.values_mut() {
        children.sort_by(|left, right| left.id.cmp(&right.id));
    }

    // `--max-depth` without `--recursive` cannot deepen the walk; direct
    // children are already depth 1.
    let depth_limit = if recursive {
        max_depth.unwrap_or(usize::MAX)
    } else {
        1
    };

    enum Step<'a> {
        Enter(&'a str, usize),
        Leave(&'a str),
    }

    let mut rows = Vec::new();
    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    let mut on_path: BTreeSet<&str> = BTreeSet::new();
    let mut stack = vec![Step::Enter(session_id, 0)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Leave(id) => {
                on_path.remove(id);
            }
            Step::Enter(id, depth) => {
                if !on_path.insert(id) {
                    bail!(
                        "the session DAG below {session_id} contains a parentage cycle: \
                         {id} is its own descendant. Refusing to walk it; the ledger's \
                         `parent_session_ids` for {id} name a session that {id} spawned"
                    );
                }
                stack.push(Step::Leave(id));
                if depth > 0 {
                    // A node reached twice without being on the path is a merge
                    // node, already reported at its first (shallower) depth.
                    if !emitted.insert(id) {
                        continue;
                    }
                    let session = by_id.get(id).expect("a child row came from the session index");
                    rows.push(SessionChildRow {
                        id: session.id.clone(),
                        status: session.status.to_string(),
                        depth,
                        parents: session.parent_session_ids.clone(),
                    });
                }
                if depth >= depth_limit {
                    continue;
                }
                for child in by_parent.get(id).into_iter().flatten().rev() {
                    stack.push(Step::Enter(child.id.as_str(), depth + 1));
                }
            }
        }
    }
    Ok(rows)
}

/// Every session id `target` lists, for resolving a session id prefix
/// ([`crate::session_id_resolve`]).
pub(crate) async fn list_all_session_ids(target: &RestTarget) -> Result<Vec<String>> {
    Ok(fetch_all_sessions(target)
        .await?
        .into_iter()
        .map(|session| session.id)
        .collect())
}

/// How many sessions one page of [`fetch_direct_child_ids`] asks for: well
/// under the server's page limit, and more than a run's children.
const CHILD_PAGE_SIZE: u32 = 500;

/// The ids of `session_id`'s direct children, in id order, from the server's
/// parent filter (`GET /api/v1/sessions?parentSessionId=`,
/// `specs/REST-Service/API.md` § List Sessions): pages of
/// [`CHILD_PAGE_SIZE`] until the total is read, never the whole table.
///
/// `Ok(None)` when the server listed a session that is not a child: a server
/// older than the filter ignores it and answers the unfiltered list, whose
/// count would be wrong.
async fn fetch_direct_child_ids(
    target: &RestTarget,
    session_id: &str,
) -> Result<Option<Vec<String>>> {
    let mut ids = Vec::new();
    let mut page = 1u32;
    loop {
        let filters = FilterQuery {
            parent_session_id: Some(session_id.to_string()),
            page: Some(page),
            per_page: Some(CHILD_PAGE_SIZE),
            ..FilterQuery::default()
        };
        let response = target.rest_client().list_sessions(Some(&filters)).await?;
        if response
            .items
            .iter()
            .any(|session| !session.parent_session_ids.iter().any(|id| id == session_id))
        {
            return Ok(None);
        }
        let listed = response.items.len();
        ids.extend(response.items.into_iter().map(|session| session.id));
        let total = response.total.map_or(ids.len(), |total| total as usize);
        if listed == 0 || ids.len() >= total {
            break;
        }
        page = page.saturating_add(1);
    }
    ids.sort();
    ids.dedup();
    Ok(Some(ids))
}

/// Every session the target can see, in one unbounded request.
///
/// `perPage: 0` is the REST surface's own spelling of "the full list"
/// (`FilterQuery::per_page`), and it is what `ah session list --all` sends.
async fn fetch_all_sessions(target: &RestTarget) -> Result<Vec<Session>> {
    let filters = FilterQuery {
        per_page: Some(0),
        ..FilterQuery::default()
    };
    Ok(target.rest_client().list_sessions(Some(&filters)).await?.items)
}

/// `ah session children` / `ah session tree`.
async fn handle_session_children(
    config: &Config,
    json: bool,
    args: SessionChildrenArgs,
    always_recursive: bool,
) -> Result<()> {
    let recursive = always_recursive || args.recursive;
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let sessions = fetch_all_sessions(&target).await?;
    // "No children" and "no such session" are different answers, and answering
    // the second with the first is exactly the confident wrong answer this
    // command exists to remove.
    if !sessions.iter().any(|session| session.id == args.session_id) {
        bail!(
            "no session {} is visible on this server, so it has no children to list. \
             Run `ah session show {}` for the authoritative answer about the id itself",
            args.session_id,
            args.session_id
        );
    }
    let rows = resolve_session_children(&sessions, &args.session_id, recursive, args.max_depth)?;
    if json {
        return print_json(&SessionChildrenReport {
            session: args.session_id,
            recursive,
            count: rows.len(),
            children: rows,
        });
    }
    if rows.is_empty() {
        return write_stdout_line(format!(
            "{} spawned no sessions (the session DAG; `ah session branches` lists timeline forks)",
            args.session_id
        ));
    }
    for row in &rows {
        write_stdout_line(format!(
            "{}{}\t{}\t{}",
            "  ".repeat(row.depth.saturating_sub(1)),
            row.id,
            row.status,
            row.depth
        ))?;
    }
    Ok(())
}

/// The `Daemon:` line of a session another machine registered
/// (`specs/CLI/session.md`, `specs/Fleet-Observability.md` D6): which build
/// and which daemon of that machine records it, so a session recorded by an
/// old or isolated daemon stands out. A field the daemon did not report is
/// printed as such; a daemon that reported none predates the fields. Empty
/// for a session with no origin.
fn format_session_origin(origin: Option<&ah_rest_api_contract::DirectSessionOrigin>) -> String {
    let Some(origin) = origin else {
        return String::new();
    };
    // Checked here as well as on the server: an older or hostile server
    // could send anything, and what breaks the rules is not printed.
    let daemon = origin.daemon.clone().sanitized();
    if origin.daemon.is_empty() {
        return "Daemon:    not reported (registered by a daemon older than this field)\n"
            .to_string();
    }
    const NOT_REPORTED: &str = "not reported";
    let commit = daemon
        .commit
        .as_deref()
        .map_or(NOT_REPORTED, |commit| commit.get(..12).unwrap_or(commit));
    format!(
        "Daemon:    {}, commit {commit}, instance {}\n",
        daemon.version.as_deref().unwrap_or(NOT_REPORTED),
        daemon.instance.as_deref().unwrap_or(NOT_REPORTED),
    )
}

/// The `Children:` line `ah session show` appends (milestone M2).
///
/// Rendered unconditionally, zero included: a reader who did not know to ask is
/// the reader this line exists for, and "Children: 0" is the only form that
/// tells them the question was asked and answered. `None` means the child
/// listing itself failed, which is reported as unknown rather than as zero —
/// a count the command could not compute must not be printed as a fact.
/// The session's account affinity (`RAR6`) for `ah session show`: the account
/// it is bound to, the switches that got it there, and any live rate-limit
/// wait. Empty when the server reported none, so a session on ambient
/// credentials prints nothing rather than an empty heading.
fn format_session_account_affinity(
    affinity: Option<&ah_rest_api_contract::SessionAccountAffinity>,
) -> String {
    let Some(affinity) = affinity else {
        return String::new();
    };
    let mut out = String::new();
    if let Some(account) = &affinity.associated_account {
        out.push_str(&format!("Bound account: {account}\n"));
    }
    if !affinity.effective_allowed_accounts.is_empty() {
        out.push_str(&format!(
            "  permitted:   {}\n",
            affinity.effective_allowed_accounts.join(", ")
        ));
    }
    if affinity.account_lineage.len() > 1 {
        // One entry is the launch binding, not a switch; a trail only means
        // something once the session has moved.
        let trail: Vec<String> = affinity
            .account_lineage
            .iter()
            .map(|step| match &step.reason {
                Some(reason) => format!("{} ({reason})", step.account),
                None => step.account.clone(),
            })
            .collect();
        out.push_str(&format!("  switched:    {}\n", trail.join(" -> ")));
    }
    if let Some(wait) = &affinity.rate_limit_wait {
        out.push_str(&format!(
            "Rate limit:    waiting on {} for {} (resets at {} ms)\n",
            wait.account,
            format_remaining_wait(wait.remaining_seconds),
            wait.reset_at_ms
        ));
    }
    out
}

/// A countdown, rendered so hours read as hours.
///
/// The 5-hour limit means `remaining` is routinely hours, and the only
/// existing duration formatter (`ah-tui`'s `format_duration`) measures
/// *elapsed* time and would print four hours as `252m 0s`.
fn format_remaining_wait(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}

fn format_session_child_count(session_id: &str, children: Option<usize>) -> String {
    match children {
        Some(0) => "Children:  0\n".to_string(),
        Some(count) => {
            format!("Children:  {count} (ah session children {session_id})\n")
        }
        None => format!(
            "Children:  unknown (could not list sessions; try `ah session children {session_id}`)\n"
        ),
    }
}

/// The `Phase:`, `Resources:` and `Retries:` lines `ah session show` appends
/// (milestone M7).
///
/// ## Why `show` reads the report store rather than the session row
///
/// Because the facts are the **run's**, not the session's, and the session row
/// has nowhere to put them: `sessions` has no column for "which phase is this
/// run in" and no column for "how many nudges did child three cost", and adding
/// two would make them part of the REST contract for every session there is,
/// including the eleven kinds of launch that have no phases at all. The run
/// already assembles a durable record of exactly these facts in the report store
/// (`crate::session_report`), keyed by the same id `show` was given, so `show`
/// reads that record and both surfaces are projections of one source — which is
/// M7's deliverable in so many words: "both the report and show projections read
/// from it".
///
/// Empty for a session that has no stored report, which is every session that is
/// not a run with phases, and for a `--api-base-url` target whose report store is
/// not the caller's.
pub(crate) fn format_session_run_progress(report: &crate::session_report::SessionReport) -> String {
    let mut out = String::new();
    if let Some(phase) = &report.phase {
        match crate::review::review_phase_description(phase) {
            Some(description) => out.push_str(&format!("Phase:     {phase} ({description})\n")),
            None => out.push_str(&format!("Phase:     {phase}\n")),
        }
    }
    if let Some(disposition) = &report.disposition {
        out.push_str(&format!("Resources: {disposition}\n"));
    }
    // Only for a failed run; see `SessionReport::next_action`.
    if let Some(failure) =
        report.failure.as_ref().filter(|_| report.outcome.as_deref() == Some("failed"))
    {
        out.push_str(&format!("Failure:   {failure}\n"));
    }
    // Only the children that were actually retried, which is what
    // `specs/CLI/session.md` § `show` states ("one `Retries:` line per child
    // that was retried") and the same filter `ah session report`'s
    // `attempt_summary` applies. A line for every child — including the ones
    // that got it right first time — is the failure
    // `SessionReport::disposition_clause` names: a line printed on every run
    // trains a reader to skip it, and then the one run where it matters is
    // skipped too. The unfiltered set is still available, as `attempts` under
    // `--json`, for a reader that wants the whole ledger.
    for entry in report.attempts.iter().filter(|entry| entry.nudges_sent > 0) {
        out.push_str(&format!("Retries:   {}\n", entry.line()));
    }
    out
}

/// What `ah session prompt` exits with, given the server's answer.
///
/// A prompt that was not accepted is a failure of the command, so it exits
/// non-zero (`specs/CLI/README.md` § "General Exit Codes") with the stable code
/// **and** the cause on stderr. Exiting 0 with `rejected: <code>` on stdout was
/// how a caller came to believe an undelivered prompt had been delivered
/// (issue `2026-10-07-session-prompt-exits-zero-when-the-prompt-is-rejected`, fixed in `3378bd7130`).
/// Under `--json` the document has already been printed; the exit status is the
/// same either way, so a machine caller can branch on it without parsing.
/// `ah session prompt`'s exit status when the machine running the session
/// refused the prompt as busy (G1 f4): nothing was sent, so a retry is safe
/// (`EX_TEMPFAIL`, as the browser commands use it).
pub const EXIT_PROMPT_ORIGIN_BUSY: i32 = 75;

/// The seconds to wait before a retry when `err` is the origin's
/// `429 origin_busy` refusal of a relayed prompt (G1 f4), else `None`.
fn origin_busy_retry_after(err: &anyhow::Error) -> Option<u64> {
    let ah_rest_client::RestClientError::ServerError { status, details } = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<ah_rest_client::RestClientError>())?
    else {
        return None;
    };
    if status.as_u16() != 429 {
        return None;
    }
    let body: serde_json::Value = serde_json::from_str(&details.detail).ok()?;
    if body["code"].as_str() != Some("origin_busy") {
        return None;
    }
    Some(body["retryAfterSeconds"].as_u64().unwrap_or(5))
}

fn origin_busy_message(session_id: &str, retry_after: u64) -> String {
    format!(
        "the prompt was not sent to session {session_id}: origin busy (the machine running it \
         is delivering as many relayed prompts as it takes); retry in {retry_after} s"
    )
}

/// How `ah session prompt` sends (ANC-AREQ7, "The fallback mimics the fleet
/// tooling").
#[derive(Debug, PartialEq, Eq)]
enum PromptSender {
    /// Inside a session, to the daemon that launched it: as the session
    /// itself, with its capability token, through its session listener
    /// (`base`). The server records the sender and tags the message.
    OwnSession {
        base: String,
        token: zeroize::Zeroizing<String>,
    },
    /// Inside a session, to another server, where its token means nothing:
    /// the text opens with `tag`, worded as the client's claim.
    Claim { tag: String },
    /// Not inside a session: a person's prompt, untagged.
    Person,
}

/// [`PromptSender`] for a process whose session is `session_id` (its
/// `AH_SESSION_ID`), sending to `target`, holding the session's listener and
/// token (`credentials`) on host `host`.
fn prompt_sender_from(
    session_id: Option<String>,
    target: &crate::rest_cli::TargetEndpoint,
    credentials: Option<(String, zeroize::Zeroizing<String>)>,
    host: &str,
) -> PromptSender {
    let Some(session_id) = session_id else {
        return PromptSender::Person;
    };
    if matches!(target, crate::rest_cli::TargetEndpoint::LocalDaemon) {
        if let Some((base, token)) = credentials {
            return PromptSender::OwnSession { base, token };
        }
    }
    PromptSender::Claim {
        tag: ah_rest_api_contract::agent_message_claim_tag(&session_id, Some(host)),
    }
}

/// Wait for the answer of the machine running a direct session to a prompt the
/// server answered `relayed` for: follow the session's event stream for the
/// `prompt_delivery` of `request.operation_id`. Once following, the prompt is
/// sent again under the same operation id, so an answer that came before the
/// stream was open is not missed: the server answers that retry with the
/// answer it kept, and the machine's journal makes a resend deliver nothing
/// twice.
async fn wait_for_relayed_prompt(
    client: &ah_rest_client::RestClient,
    session_id: &str,
    request: &SessionPromptRequest,
    timeout: std::time::Duration,
) -> Result<SessionPromptResponse> {
    use futures_util::StreamExt as _;
    let operation_id = request.operation_id.clone().unwrap_or_default();
    let mut events = client
        .open_event_stream(&format!(
            "/api/v1/sessions/{}/events",
            crate::rest_cli::encode_path_segment_path(session_id)
        ))
        .await?;
    let retried = client.prompt_session(session_id, request).await?;
    if !retried.relayed {
        return Ok(retried);
    }
    let waited = tokio::time::timeout(timeout, async {
        while let Some(item) = events.next().await {
            let ah_rest_client::event_stream::SseItem::Event(event) = item? else {
                continue;
            };
            if event.event.as_deref() != Some(ah_rest_api_contract::PROMPT_DELIVERY_SSE_EVENT) {
                continue;
            }
            let Ok(delivery) =
                serde_json::from_str::<ah_rest_api_contract::PromptDeliveryEvent>(&event.data)
            else {
                continue;
            };
            // A later status change of the prompt is not its answer.
            if delivery.operation_id == operation_id
                && (delivery.answer.is_some() || delivery.code.is_some())
            {
                return anyhow::Ok(Some(delivery));
            }
        }
        anyhow::Ok(None)
    })
    .await;
    let delivery = match waited {
        Ok(delivery) => delivery?,
        Err(_) => anyhow::bail!(
            "the machine running session {session_id} did not answer prompt {operation_id} \
             within {}s; it may still deliver it. Retry with --operation-id {operation_id} \
             to learn its answer",
            timeout.as_secs()
        ),
    };
    let Some(delivery) = delivery else {
        anyhow::bail!(
            "the session's event stream ended before the machine running session {session_id} \
             answered prompt {operation_id}. Retry with --operation-id {operation_id}"
        );
    };
    relayed_prompt_answer(session_id, &delivery)
}

/// The prompt response a relayed prompt's `prompt_delivery` carries.
fn relayed_prompt_answer(
    session_id: &str,
    delivery: &ah_rest_api_contract::PromptDeliveryEvent,
) -> Result<SessionPromptResponse> {
    if let Some(code) = delivery.code.as_deref() {
        anyhow::bail!(
            "the machine running session {session_id} stopped answering before it answered \
             prompt {} ({code}): it may or may not have been delivered. Retry with \
             --operation-id {}",
            delivery.operation_id,
            delivery.operation_id
        );
    }
    let answer = delivery.answer.clone().unwrap_or(serde_json::Value::Null);
    if !(200..300).contains(&delivery.status) {
        let reason = answer
            .get("message")
            .and_then(serde_json::Value::as_str)
            .or_else(|| answer.get("code").and_then(serde_json::Value::as_str))
            .unwrap_or("refused");
        anyhow::bail!(
            "the machine running session {session_id} refused prompt {} ({}): {reason}",
            delivery.operation_id,
            delivery.status
        );
    }
    serde_json::from_value(answer).map_err(|error| {
        anyhow::anyhow!(
            "the machine running session {session_id} answered prompt {} with something that is \
             not a prompt response: {error}",
            delivery.operation_id
        )
    })
}

fn prompt_outcome(session_id: &str, response: &SessionPromptResponse) -> Result<()> {
    if response.accepted {
        return Ok(());
    }
    anyhow::bail!("{}", prompt_rejection_message(session_id, response))
}

fn prompt_rejection_message(session_id: &str, response: &SessionPromptResponse) -> String {
    let code = response.stop_reason.as_deref().unwrap_or("rejected");
    let mut message = format!("the prompt was not delivered to session {session_id}: {code}");
    if let Some(detail) = response.stop_detail.as_deref() {
        message.push_str(&format!(" ({detail})"));
    }
    if let Some(state) = response.delivery_state.as_deref() {
        message.push_str(&format!("; delivery state {state}"));
    }
    if code == "delivery_uncertain" {
        if let Some(operation) = response.operation_id.as_deref() {
            message.push_str(&format!(
                "; it may still arrive — retry with --operation-id {operation} to learn \
                 its outcome without sending it twice"
            ));
        }
    }
    message
}

/// The stored report for `session_id`, or `None` when there is none.
///
/// Never fatal and never a reason to refuse to render a session: a run with no
/// report is the ordinary case for every session that is not a fan-out, and a
/// report store that cannot be reached is a local-configuration fact rather than
/// something about the session the caller asked about.
fn stored_report_for(session_id: &str) -> Option<crate::session_report::SessionReport> {
    let dir = crate::session_report::reports_dir().ok()?;
    crate::session_report::load_report(&dir, session_id).ok()
}

fn session_list_filters(args: &SessionListArgs) -> FilterQuery {
    // `--runner-behind` and `--upgrade-pending` are applied to the rows
    // ([`keep_listed_sessions`]), so they ask for every running session; that
    // works against a server that knows no such filter
    // (`specs/Live-Upgrades.md` § Display).
    let client_filtered = args.runner_behind || args.upgrade_pending;
    let status = if client_filtered {
        Some(ah_rest_api_contract::SessionStatus::Running.to_string())
    } else {
        args.status.clone()
    };
    let (page, per_page) = if args.all || client_filtered {
        (None, Some(0))
    } else {
        (Some(args.page), Some(args.per_page))
    };

    FilterQuery {
        status,
        agent: args.agent.clone(),
        project_id: args.project_id.clone(),
        org_id: args.org_id.clone(),
        task_id: args.task_id.clone(),
        page,
        per_page,
        handle: args.handle.clone(),
        manager: args.manager.clone(),
        ..FilterQuery::default()
    }
}

/// Refuse a list that the server answered without applying `--handle` or
/// `--manager`: a server older than those filters ignores them and sends
/// the unfiltered page, which must not be printed as the filtered one.
/// Every item carries the handle the server shows it with, so a row that
/// does not match proves the filter was ignored.
fn ensure_identity_filters_applied(
    response: &ah_rest_api_contract::SessionListResponse,
    filters: &FilterQuery,
) -> Result<()> {
    if filters.handle.is_none() && filters.manager.is_none() {
        return Ok(());
    }
    let only_identity = FilterQuery {
        handle: filters.handle.clone(),
        manager: filters.manager.clone(),
        ..FilterQuery::default()
    };
    if let Some(stray) = response.items.iter().find(|session| {
        !ah_rest_server::session_list_filters::passes_identity_filters(session, &only_identity)
    }) {
        let flags: Vec<&str> = [
            filters.handle.as_ref().map(|_| "--handle"),
            filters.manager.as_ref().map(|_| "--manager"),
        ]
        .into_iter()
        .flatten()
        .collect();
        anyhow::bail!(
            "the server did not apply {}: it listed session {} that does not match \
             (a server older than these filters ignores them)",
            flags.join(" and "),
            stray.id
        );
    }
    Ok(())
}

/// Keep the rows selected by the filters `ah session list` applies itself:
/// `--runner-behind` keeps the sessions the server marked `runner_behind`,
/// `--upgrade-pending` those it marked `agent_upgrade_pending`, and both
/// keep those it marked both. The total then counts the rows kept.
fn keep_listed_sessions(
    response: &mut ah_rest_api_contract::SessionListResponse,
    args: &SessionListArgs,
) {
    if args.runner_behind || args.upgrade_pending {
        response.items.retain(|session| {
            (!args.runner_behind || session.activity.runner_behind)
                && (!args.upgrade_pending || session.activity.agent_upgrade_pending)
        });
        response.total = u32::try_from(response.items.len()).ok();
    }
}

/// What `ah session list` says on stderr when it lists no rows
/// (`specs/CLI/session.md` § "ah session list").
///
/// An empty stdout alone reads the same as "asked the wrong daemon or server"
/// and as "a filter or page excluded everything", so the note names where it
/// looked (`local_daemon` and `base_url`: the target the request went to), the
/// filters given, and — when the server reports matches that the page did not
/// reach — the page. The flags are spelled as typed, so the note can be
/// re-run with one of them dropped.
fn empty_session_list_note(
    local_daemon: bool,
    base_url: &str,
    args: &SessionListArgs,
    total: Option<u32>,
) -> String {
    let place = if local_daemon {
        format!("the local daemon at {base_url}")
    } else {
        format!("the server at {base_url}")
    };
    let filters: Vec<String> = [
        ("--status", &args.status),
        ("--agent", &args.agent),
        ("--project-id", &args.project_id),
        ("--tenant-id", &args.org_id),
        ("--task", &args.task_id),
        ("--handle", &args.handle),
        ("--manager", &args.manager),
    ]
    .into_iter()
    .filter_map(|(flag, value)| value.as_ref().map(|value| format!("{flag} {value}")))
    .chain(args.runner_behind.then(|| "--runner-behind".to_string()))
    .chain(args.upgrade_pending.then(|| "--upgrade-pending".to_string()))
    .collect();
    let mut subject = format!("sessions on {place}");
    if !filters.is_empty() {
        subject.push_str(" that match ");
        subject.push_str(&filters.join(" "));
    }
    // `--all` and `--per-page 0` ask for one unbounded page (the server ignores
    // `--page` then), and the first page cannot be past the end, so only a
    // later page of a bounded listing is ever the reason a list is empty.
    let paged_past_end = !args.all && args.per_page != 0 && args.page > 1;
    match total {
        Some(total) if total > 0 && paged_past_end => format!(
            "Page {} of the {subject} is empty: {total} in all, {} per page.",
            args.page, args.per_page
        ),
        None if paged_past_end => format!(
            "No {subject} on page {} ({} per page).",
            args.page, args.per_page
        ),
        _ => format!("No {subject}."),
    }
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

/// The text lines of an `ah session list` page: each session's
/// [`format_session_list_row`] in [`fold_session_list`]'s order, behind two
/// spaces per level of its depth. The row itself is unchanged, so a reader
/// that splits on whitespace reads the same fields at any depth.
fn session_list_lines(sessions: &[Session]) -> Vec<String> {
    // The ids of the whole page, so each row's short id is unambiguous among
    // the rows the user sees.
    let listed: Vec<&str> = sessions.iter().map(|session| session.id.as_str()).collect();
    let form = HandleForm::for_listing(sessions);
    fold_session_list(sessions)
        .into_iter()
        .map(|(depth, session)| {
            format!(
                "{}{}",
                "  ".repeat(depth),
                format_session_list_row(session, &listed, form)
            )
        })
        .collect()
}

/// The sessions of an `ah session list` page in print order, each with its
/// depth under the listed session it is folded under (`specs/CLI/session.md`
/// § "ah session list", "Sub-sessions fold under their parent").
///
/// A session whose `parent_session_ids` names a listed session other than
/// itself follows the first such parent, one level deeper; any other session is
/// at depth 0 at its own place. Siblings keep the page's order. Every session
/// is returned exactly once: a parentage cycle, which no root reaches, is
/// entered at its first session in the page's order, printed at depth 0.
fn fold_session_list(sessions: &[Session]) -> Vec<(usize, &Session)> {
    let position: std::collections::HashMap<&str, usize> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| (session.id.as_str(), index))
        .collect();
    let mut children = vec![Vec::new(); sessions.len()];
    let mut roots = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let parent = session
            .parent_session_ids
            .iter()
            .filter_map(|parent| position.get(parent.as_str()).copied())
            .find(|&parent| parent != index);
        match parent {
            Some(parent) => children[parent].push(index),
            None => roots.push(index),
        }
    }
    let mut printed = vec![false; sessions.len()];
    let mut rows = Vec::with_capacity(sessions.len());
    let starts = roots.into_iter().chain(0..sessions.len());
    for start in starts {
        let mut stack = vec![(start, 0)];
        while let Some((index, depth)) = stack.pop() {
            if std::mem::replace(&mut printed[index], true) {
                continue;
            }
            rows.push((depth, &sessions[index]));
            stack.extend(children[index].iter().rev().map(|&child| (child, depth + 1)));
        }
    }
    rows
}

/// One `ah session list` row: id, status, `reconnecting` while the daemon
/// awaits the session's recorder, the agent's reported `outcome:` once its
/// report states one, and whether it awaits input.
///
/// The status is the `Display` word (`running`, not `Running`): the one
/// `ah session show` prints, the JSON `status` field carries and
/// `--status <STATUS>` accepts (`specs/CLI/session.md` § "ah session list":
/// `ah session list --status running`), so a listed status feeds straight
/// back as a filter.
///
/// The outcome is there so a coordinator can triage twenty sessions from this
/// list without opening twenty reports (`specs/Sub-Session-Reporting.md` §
/// "How the result reaches the parent").
///
/// The id column is the short form of the id ([`listed_session_id`]) so what
/// the list prints can be typed back into any `ah session` verb; `listed` is
/// the ids of the same listing, which keeps that short form unambiguous among
/// the rows shown. `--json` carries the full id.
fn format_session_list_row(session: &Session, listed: &[&str], form: HandleForm) -> String {
    format!(
        "{}\t{}{}{}{}{}{}{}",
        listed_session_id(&session.id, listed),
        session.status,
        // Beside the status, never in place of it (`specs/Live-Upgrades.md`
        // § Display, OD-5).
        if session.activity.reconnecting {
            "\treconnecting"
        } else {
            ""
        },
        session
            .activity
            .reported_outcome
            .as_deref()
            .map(|outcome| format!("\toutcome: {}", crate::session_report::inert_text(outcome)))
            .unwrap_or_default(),
        format_awaiting_input(session)
            .map(|phrase| format!("\t{phrase}"))
            .unwrap_or_default(),
        format_upgrade_column(session)
            .map(|phrase| format!("\t{phrase}"))
            .unwrap_or_default(),
        format_unregistered(session)
            .map(|phrase| format!("\t{phrase}"))
            .unwrap_or_default(),
        format_session_identity_columns(session, form),
    )
}

/// `unregistered (<servers>)` for a running session whose host's daemon has
/// not had its registration accepted by those servers yet
/// (`SessionActivity::unregistered_with`, `specs/Auto-Daemonization.md`
/// AD-AREQ2): the session runs, but those servers answer `404` for it, so it
/// has no WebUI page and no notice reaches it through them. `None` otherwise.
fn format_unregistered(session: &Session) -> Option<String> {
    let servers = &session.activity.unregistered_with;
    (!servers.is_empty()).then(|| {
        let names: Vec<String> =
            servers.iter().map(|server| crate::session_report::inert_text(server)).collect();
        format!("unregistered ({})", names.join(", "))
    })
}

/// The `UPGRADE` column of `ah session list` (`specs/Live-Upgrades.md`
/// § Display), empty when there is nothing to say: `pending agent
/// <reported>→?` when an agent upgrade is pending (the daemon judges it
/// without running anything, so it has no new version; `ah upgrade status`
/// probes it), else `runner behind`. An aborted preparation reads `failed
/// (<reason>)` first. The other states of an upgrade under way (`waiting for
/// checkpoint`, `upgrading`) are not shown yet.
fn format_upgrade_column(session: &Session) -> Option<String> {
    if let Some(reason) = &session.activity.agent_upgrade_failed {
        return Some(format!("failed ({reason})"));
    }
    if session.activity.agent_upgrade_pending {
        let from = ah_rest_api_contract::reported_agent_detail(&session.agent.agent.version)
            .unwrap_or("?");
        return Some(format!("pending agent {from}→?"));
    }
    session.activity.runner_behind.then(|| "runner behind".to_string())
}

/// How a listing writes each session's handle (`specs/Session-Handles.md`
/// SH-AREQ6): in full, `<qualifier>:<name>`, when the sessions shown are of
/// more than one scope, and in short, `@<name>`, when they share one — a
/// short handle is then as unambiguous and is what people type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandleForm {
    Full,
    Short,
}

impl HandleForm {
    /// The form for a page of `sessions`: short only when every handle on it
    /// is in one scope. Judged by the page shown, which is all the scopes
    /// the reader of this listing can see.
    fn for_listing(sessions: &[Session]) -> Self {
        if ah_rest_api_contract::SessionHandleView::listing_is_full(
            sessions.iter().filter_map(|session| session.handle.as_ref()),
        ) {
            Self::Full
        } else {
            Self::Short
        }
    }

    /// `handle` in this form, marked `(superseded)` when the session no
    /// longer holds it (SH-AREQ5: it keeps the name in its record).
    fn show(self, handle: &ah_rest_api_contract::SessionHandleView) -> String {
        handle.shown(self == Self::Full)
    }
}

/// The `Names:` block of `ah session show`: every name the session has held,
/// oldest first, with when it took it and, once given up, when and why
/// (`specs/Session-Handles.md` SH-AREQ5: "every move of a handle is recorded
/// with its time, and `ah session show` prints it"). Empty while the session
/// has held one name only and still holds it, which the `Name:` line says.
fn format_handle_history(history: &[ah_rest_api_contract::SessionHandleHistoryEntry]) -> String {
    let moved = history.len() > 1 || history.iter().any(|entry| entry.released_at.is_some());
    if !moved {
        return String::new();
    }
    let mut out = String::from("Names:\n");
    for entry in history {
        let display = crate::session_report::inert_text(&entry.handle.display);
        let bound_at = crate::session_report::inert_text(&entry.bound_at);
        match (&entry.released_at, &entry.release_reason) {
            (Some(at), reason) => out.push_str(&format!(
                "  {display}  from {bound_at} until {} ({})\n",
                crate::session_report::inert_text(at),
                crate::session_report::inert_text(reason.as_deref().unwrap_or("released"))
            )),
            (None, _) => out.push_str(&format!("  {display}  from {bound_at}\n")),
        }
    }
    out
}

/// The line `ah session rename` prints: the session's id and the handle it
/// now holds, in full (the one a person copies from here and quotes).
fn format_renamed(
    session_id: &str,
    handle: Option<&ah_rest_api_contract::SessionHandleView>,
) -> String {
    match handle {
        Some(handle) => format!(
            "{session_id} renamed {}",
            crate::session_report::inert_text(&handle.display)
        ),
        None => format!("{session_id} renamed"),
    }
}

/// The trailing `ah session list` columns that tell sessions apart: the
/// session's handle (`name: <handle>`, `specs/Session-Handles.md` SH-AREQ6)
/// when it has one, the host the session runs on (`host: <name>`) when the
/// server names one, then the operator's `--description`. All are text
/// another machine supplied, so they are printed inert.
fn format_session_identity_columns(session: &Session, form: HandleForm) -> String {
    let mut columns = String::new();
    if let Some(handle) = session.handle.as_ref() {
        columns.push_str(&format!(
            "\tname: {}",
            crate::session_report::inert_text(&form.show(handle))
        ));
    }
    if let Some(host) = session.workspace.host.as_deref().filter(|host| !host.is_empty()) {
        columns.push_str(&format!(
            "\thost: {}",
            crate::session_report::inert_text(host)
        ));
    }
    if let Some(description) = session.description.as_deref() {
        columns.push_str(&format!(
            "\t{}",
            crate::session_report::inert_text(description)
        ));
    }
    columns
}

/// `value` as `show` prints an agent version or model: `not reported` when
/// the session's record has none (empty, or the `unknown` a server wrote
/// before its machine reported one), rather than an empty or invented value.
fn shown_agent_detail(value: &str) -> &str {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("unknown") {
        "not reported"
    } else {
        value
    }
}

/// `show`'s `Agent:` line value: the agent, its version and its model, each
/// unreported one said to be so.
fn format_session_agent(session: &Session) -> String {
    let version = shown_agent_detail(&session.agent.agent.version);
    let software = &session.agent.agent.software;
    let agent = if version == "not reported" {
        format!("{software}, version not reported")
    } else {
        format!("{software} {version}")
    };
    format!(
        "{agent} (model: {}, count: {})",
        shown_agent_detail(&session.agent.model),
        session.agent.count
    )
}

/// `show`'s `Workspace:` line value. A working directory the session's
/// machine withholds is said to be withheld, with the host it runs on,
/// instead of a path; the provider is printed only when known.
fn format_session_workspace(session: &Session) -> String {
    let provider = Some(session.workspace.snapshot_provider.trim()).filter(|p| !p.is_empty());
    if session.withholds(ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE) {
        let mut details = Vec::new();
        if let Some(host) = session.workspace.host.as_deref().filter(|host| !host.is_empty()) {
            details.push(format!(
                "runs on {}",
                crate::session_report::inert_text(host)
            ));
        }
        if let Some(provider) = provider {
            details.push(format!("provider: {provider}"));
        }
        let mut line = "not disclosed by its host".to_string();
        if !details.is_empty() {
            line.push_str(&format!(" ({})", details.join(", ")));
        }
        return line;
    }
    match provider {
        // An unrecorded provider is not a confirmed in-place run.
        Some(ah_rest_api_contract::WorkspaceInfo::UNRECORDED_PROVIDER) => format!(
            "{} (provider: unrecorded; not a confirmed in-place run)",
            session.workspace.mount_path
        ),
        Some(provider) => format!("{} (provider: {provider})", session.workspace.mount_path),
        None => session.workspace.mount_path.clone(),
    }
}

/// What `ah session show` prints after `Isolated:` (`specs/CLI/session.md`):
/// the working copy the session's agent was isolated in, or `None` when it
/// records none.
///
/// - An AgentHarborFS session (provider `agentharborfs`) has no dataset, so,
///   bound over the workspace path or not, it names its branch and the
///   transport the branch was made through instead, and nothing more:
///   `agentharborfs branch <id> (<transport>)` (operator, 2026-12-04). Both
///   are the provider metadata the launch recorded
///   (`WorkspaceInfo::branch_id`, `WorkspaceInfo::transport`); a row that
///   predates them falls back to the session's `agentharborfsBranchId`, and
///   what is still missing reads `unrecorded`, never an empty field. It
///   never takes the clone form below.
/// - Any other provider with a bound clone (ZFS, Btrfs) names the clone's
///   dataset and path: `<provider> clone <dataset> at <path>, bound over the
///   workspace path`.
fn format_session_isolation(session: &Session) -> Option<String> {
    /// The provider an AgentHarborFS workspace records; the transport is
    /// separate metadata (`agentharborfs-<transport>` is only an
    /// `--fs-snapshots` selector).
    const AGENTHARBORFS_PROVIDER: &str = "agentharborfs";
    const UNRECORDED: &str = "unrecorded";
    let workspace = &session.workspace;
    if workspace.snapshot_provider.trim() == AGENTHARBORFS_PROVIDER {
        fn recorded(value: Option<&String>) -> Option<&str> {
            value.map(|value| value.trim()).filter(|value| !value.is_empty())
        }
        let branch = recorded(workspace.branch_id.as_ref())
            .or_else(|| recorded(session.agentharborfs_branch_id.as_ref()))
            .unwrap_or(UNRECORDED);
        let transport = recorded(workspace.transport.as_ref())
            .map_or_else(|| format!("transport {UNRECORDED}"), str::to_string);
        // Both values come from the session's record, which a remote host
        // may have written: render them inert, as the `Host:` line does.
        return Some(format!(
            "{AGENTHARBORFS_PROVIDER} branch {} ({})",
            crate::session_report::inert_text(branch),
            crate::session_report::inert_text(&transport)
        ));
    }
    workspace.bound_clone.as_ref().map(|clone| {
        format!(
            "{} clone {} at {}, bound over the workspace path",
            workspace.snapshot_provider, clone.dataset, clone.clone_path,
        )
    })
}

/// The id `ah session list` prints for `id` when the listing holds `listed`:
/// the shortest head of a UUID-shaped id, at least as long as the eight
/// characters the WebUI shows (`specs/CLI/session.md` § "Session id
/// prefixes"), that the prefix resolver turns back into exactly `id` against
/// the listed ids. A child id (`<uuid>.<suffix>`) keeps its whole suffix after
/// the shortened parent, which is the segment-wise form the resolver accepts.
///
/// An id of any other shape (`ses_1`, a branch name) is printed in full: the
/// eight-character short form is a convention for UUIDs, and nothing says a
/// head of a branch name means anything to the reader.
///
/// The resolver itself ([`match_session_id`]) is the oracle, so the printed id
/// round-trips by construction: every `ah session` verb resolves it to this
/// session as long as the candidates it consults are these. The id's own
/// presence among the candidates is guaranteed here, so a caller need not
/// include it in `listed`. A prefix is never cut after a `-`, and the full id
/// is the fallback (an exact match always wins), so the loop terminates.
fn listed_session_id(id: &str, listed: &[&str]) -> String {
    use crate::session_id_resolve::{is_full_session_id, match_session_id, short_session_id};

    if !is_full_session_id(id) {
        return id.to_string();
    }
    // `is_full_session_id` guarantees an ASCII head, so byte offsets are
    // character offsets.
    let (head, suffix) = match id.split_once('.') {
        Some((head, suffix)) => (head, Some(suffix)),
        None => (id, None),
    };
    let candidates = || listed.iter().copied().chain(std::iter::once(id));
    let mut end = short_session_id(head).len();
    while end < head.len() {
        let abbreviated = match suffix {
            Some(suffix) => format!("{}.{suffix}", &head[..end]),
            None => head[..end].to_string(),
        };
        if !head[..end].ends_with('-')
            && match_session_id(&abbreviated, candidates()).ok().flatten().as_deref() == Some(id)
        {
            return abbreviated;
        }
        end += 1;
    }
    id.to_string()
}

/// The words for a session that awaits input, or `None` when it does not:
/// the one phrase `ah session list` appends as a column and `ah session show`
/// prints as its `Input:` line, so the two cannot drift.
///
/// The wire carries the wait's source as a label (`awaiting_input_source`:
/// "explicit hook/request identity or a clearly labelled heuristic", per
/// `specs/Session-Analytics.md` § "Native CLI turn boundaries" — a Claude
/// wait is the `claude-stop-hook`, a Codex one `codex-task-complete`). A
/// `settle-heuristic:` label is a recorder's estimate rather than evidence
/// that the turn ended, so it reads `awaiting input (estimated)`. The label
/// is an implementation detail: it stays on `--json` and on `show`'s
/// secondary `signal:` line, and this is the only place that interprets it.
/// A session's `manager` block in words, for `ah session show` and the inbox
/// rows: the categories the Manager may answer, then the timing and the
/// question automation when they are not the defaults (`elapsed`,
/// `manager`). An empty set is "no explicit set" (the engine's default
/// applies, `ManagerRequest::effective_auto_answer`), not "none"; a set of
/// only `none` grants nothing, so the Manager drafts only.
pub(crate) fn format_manager_consent(manager: &ah_rest_api_contract::ManagerRequest) -> String {
    use ah_domain_types::{AutoAnswerCategory, AutoAnswerTiming, QuestionAutomationMode};
    let granted: Vec<String> = manager
        .auto_answer
        .iter()
        .filter(|category| **category != AutoAnswerCategory::None)
        .map(ToString::to_string)
        .collect();
    let mut out = if manager.auto_answer.is_empty() {
        "the engine's default set (no explicit auto-answer set)".to_string()
    } else if granted.is_empty() {
        "drafts only (consents to nothing)".to_string()
    } else {
        format!("may answer {}", granted.join(", "))
    };
    let mut details = Vec::new();
    if let Some(timing) = manager.auto_answer_timing.filter(|t| *t != AutoAnswerTiming::default()) {
        details.push(format!("timing: {timing}"));
    }
    if let Some(mode) =
        manager.question_automation.filter(|m| *m != QuestionAutomationMode::default())
    {
        details.push(format!("question automation: {mode}"));
    }
    if !details.is_empty() {
        out.push_str(&format!(" ({})", details.join("; ")));
    }
    out
}

fn format_awaiting_input(session: &Session) -> Option<&'static str> {
    if !session.activity.awaiting_input {
        return None;
    }
    let estimated = session
        .activity
        .awaiting_input_source
        .as_deref()
        .is_some_and(|source| source.starts_with("settle-heuristic:"));
    Some(if estimated {
        "awaiting input (estimated)"
    } else {
        "awaiting input"
    })
}

/// Render a session detail block for `ah session show`.
///
/// Returns a multi-line string (terminated by a trailing newline) that surfaces
/// the key fields a user expects when inspecting a live session: identity,
/// status, agent software/model, workspace mount, VCS branch/commit, timestamps,
/// and the REST links used to drill into events and logs.
#[cfg(test)]
fn format_session_detail(session: &Session) -> String {
    format_session_detail_with(session, &[], &[])
}

/// [`format_session_detail`] of a session that holds `responsibilities`
/// (`specs/Session-Handles.md` SH-AREQ9), printed as `Responsible for:`
/// under its name, and whose handle `history` the server sent (SH-AREQ5,
/// SH-AREQ8), printed as `Names:` once the session has held more than one.
fn format_session_detail_with(
    session: &Session,
    responsibilities: &[String],
    history: &[ah_rest_api_contract::SessionHandleHistoryEntry],
) -> String {
    let mut out = String::new();
    out.push_str(&format!("ID:        {}\n", session.id));
    // The handle in full (`specs/Session-Handles.md` SH-AREQ6): `show` names
    // one session, with nothing beside it to say which scope a short handle
    // would be read in.
    if let Some(handle) = &session.handle {
        out.push_str(&format!(
            "Name:      {}\n",
            crate::session_report::inert_text(&HandleForm::Full.show(handle))
        ));
    }
    out.push_str(&format_handle_history(history));
    if !responsibilities.is_empty() {
        out.push_str(&format!(
            "Responsible for: {}\n",
            crate::session_report::inert_text(&responsibilities.join(", "))
        ));
    }
    out.push_str(&format!("Status:    {}\n", session.status));
    if let Some(phrase) = format_unregistered(session) {
        out.push_str(&format!(
            "Upstream:  {phrase}: the daemon keeps registering it; until then those servers \
             do not know the session\n"
        ));
    }
    // The daemon restarted and the session's recorder has not reconnected yet
    // (`specs/Live-Upgrades.md` § Display, OD-5).
    if session.activity.reconnecting {
        out.push_str(
            "Recorder:  reconnecting (the daemon restarted; the session's recorder has not \
             reconnected yet)\n",
        );
    }
    // The user-set priority (`specs/Inbox-Prioritization.md`), shown for every
    // level so `ah session show` answers what `ah session priority` changed.
    out.push_str(&format!("Priority:  {}\n", session.priority));
    // The awaiting-input state in the words `ah session list` uses. The raw
    // label behind it used to be the only thing shown (`Input signal:
    // settle-heuristic:codex`); it is kept for debugging on a secondary line
    // under the phrase, never as the state itself.
    if let Some(phrase) = format_awaiting_input(session) {
        out.push_str(&format!("Input:     {phrase}\n"));
    }
    // The session's consent to the Manager (FM-AREQ8; `Session.manager`).
    if let Some(consent) = session.manager.as_ref().map(format_manager_consent) {
        out.push_str(&format!("Manager:   {consent}\n"));
    }
    if let Some(source) = &session.activity.awaiting_input_source {
        out.push_str(&format!(
            "           signal: {}\n",
            crate::session_report::inert_text(source)
        ));
    }
    if let Some(reason) = &session.activity.failure_reason {
        out.push_str(&format!("Failure:   {reason}\n"));
    }
    if let Some(outcome) = &session.activity.reported_outcome {
        out.push_str(&format!(
            "Reported:  outcome {} (the agent's claim; ah session report {} has Agent Harbor's \
             checks)\n",
            crate::session_report::inert_text(outcome),
            session.id
        ));
    }
    if let Some(method) = &session.activity.context_reconstruction {
        // `specs/Agent-Time-Travel.md`: a session restored by prompt replay
        // is annotated, and the annotation is surfaced with its warning.
        out.push_str(&format!(
            "Context:   reconstructed by {}{}\n",
            crate::session_report::inert_text(method),
            session
                .activity
                .context_reconstruction_warning
                .as_deref()
                .map(|warning| format!(" ({})", crate::session_report::inert_text(warning)))
                .unwrap_or_default()
        ));
    }
    if let Some(tenant) = &session.org_id {
        out.push_str(&format!("Tenant:    {}\n", tenant));
    }
    if let Some(project) = &session.project_id {
        out.push_str(&format!("Project:   {}\n", project));
    }
    if let Some(description) = &session.description {
        out.push_str(&format!(
            "Description: {}\n",
            crate::session_report::inert_text(description)
        ));
    }
    out.push_str(&format!("Agent:     {}\n", format_session_agent(session)));
    out.push_str(&format!("Runtime:   {:?}\n", session.runtime.runtime_type));
    // Render an unrecorded provider distinctly from a confirmed in-place run,
    // and surface a bound home clone, so a safe isolated run (a snapshot clone
    // mounted over the canonical path) is not read as one editing the host
    // checkout. See specs/CLI/session.md and
    // issues/2026-11-01-ah-session-show-labels-an-isolated-mount-over-clone-as-provider-in-place.org.
    out.push_str(&format!(
        "Workspace: {}\n",
        format_session_workspace(session)
    ));
    if let Some(isolated) = format_session_isolation(session) {
        out.push_str(&format!("Isolated:  {isolated}\n"));
    }
    if let Some(host) = &session.workspace.host {
        out.push_str(&format!(
            "Host:      {}\n",
            crate::session_report::inert_text(host)
        ));
    }
    if let Some(repo) = &session.vcs.repo_url {
        out.push_str(&format!("Repo:      {}\n", repo));
    }
    if let Some(branch) = &session.vcs.branch {
        out.push_str(&format!("Branch:    {}\n", branch));
    }
    if let Some(commit) = &session.vcs.commit {
        out.push_str(&format!("Commit:    {}\n", commit));
    }
    if session.withholds(ah_rest_api_contract::SESSION_WITHHELD_PROMPT)
        && session.task.prompt.is_empty()
    {
        out.push_str("Prompt:    not disclosed by its host\n");
    } else if !session.task.prompt.is_empty() {
        out.push_str(&format!("Prompt:    {}\n", session.task.prompt));
    }
    // `createdAt`/`updatedAt` are part of the standard session object per the
    // "Session Object Structure" section of `specs/REST-Service/API.md`,
    // which lists them alongside `id`/`status`/`prompt`. Unlike `started_at`,
    // they are always present, so they render unconditionally.
    out.push_str(&format!(
        "Created:   {}\n",
        session.created_at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    ));
    if let Some(started) = session.started_at {
        out.push_str(&format!(
            "Started:   {}\n",
            started.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
        ));
    }
    if let Some(ended) = session.ended_at {
        out.push_str(&format!(
            "Ended:     {}\n",
            ended.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
        ));
    }
    out.push_str(&format!(
        "Updated:   {}\n",
        session.updated_at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    ));
    if !session.parent_session_ids.is_empty() {
        out.push_str(&format!(
            "Parents:   {}\n",
            session.parent_session_ids.join(", ")
        ));
    }
    if let Some(continues) = &session.continues_from {
        out.push_str(&format!("Continues: {}\n", continues));
    }
    if let Some(agentharborfs) = &session.agentharborfs_branch_id {
        out.push_str(&format!("AgentHarborFS:   branch {}\n", agentharborfs));
    }
    if let Some(base) = &session.base_snapshot {
        out.push_str(&format!("Base snap: {}\n", base.id));
    }
    if let Some(head) = &session.head_snapshot {
        out.push_str(&format!("Head snap: {}\n", head.id));
    }
    out.push_str(&format!("Self:      {}\n", session.links.self_link));
    out.push_str(&format!("Events:    {}\n", session.links.events));
    out.push_str(&format!("Logs:      {}\n", session.links.logs));
    out
}

/// Render a single log entry as `<timestamp> <LEVEL> <message>`.
fn format_log_entry(entry: &ah_rest_api_contract::LogEntry) -> String {
    format!(
        "{} {:<5} {}",
        entry.ts.to_rfc3339(),
        entry.level.to_string().to_uppercase(),
        entry.message,
    )
}

/// Render the full `SessionLogsResponse` body, one line per entry.
///
/// Each line includes the timestamp, the upper-cased log level, and the raw
/// message. A trailing newline terminates the last entry so subsequent prompt
/// output starts on its own line; an empty response produces no output.
fn format_session_logs(response: &SessionLogsResponse) -> String {
    let mut out = String::new();
    for entry in &response.items {
        out.push_str(&format_log_entry(entry));
        out.push('\n');
    }
    out
}

/// Render the timeline for `ah session timeline`.
///
/// Prints a header line with the session id, duration, and the current
/// playback position, then one line per moment (kind/type/ts/label) and one
/// line per filesystem snapshot (ts/label/id/branchable). Returns a single
/// multi-line string ending in a newline.
fn format_session_timeline(response: &SessionTimelineResponse) -> String {
    let mut out = String::new();
    out.push_str(&format!("Session:  {}\n", response.session_id));
    out.push_str(&format!(
        "Duration: {:.3}s (current: {:.3}s)\n",
        response.duration_sec, response.current_time,
    ));
    if let Some(rec) = &response.recording {
        out.push_str(&format!(
            "Recording: format={} input={}{}\n",
            rec.format,
            rec.has_input,
            rec.uri.as_deref().map(|u| format!(" uri={}", u)).unwrap_or_default(),
        ));
    }

    out.push_str(&format!("Moments ({}):\n", response.moments.len()));
    for moment in &response.moments {
        out.push_str(&format!(
            "  [{:>8.3}s] {:<8} {:<12} {}{}{}\n",
            moment.ts,
            moment.kind,
            moment.type_,
            moment.label,
            moment.description.as_deref().map(|d| format!(" — {}", d)).unwrap_or_default(),
            moment
                .fs_snapshot_id
                .as_deref()
                .map(|id| format!(" (snap {})", id))
                .unwrap_or_default(),
        ));
    }

    out.push_str(&format!(
        "Filesystem snapshots ({}):\n",
        response.fs_snapshots.len()
    ));
    for snap in &response.fs_snapshots {
        out.push_str(&format!(
            "  [{:>8.3}s] {} {} {} ({} bytes, branchable={})\n",
            snap.ts, snap.id, snap.label, snap.provider, snap.snapshot.size_bytes, snap.branchable,
        ));
    }
    out
}

/// [`local_session_socket_dir`] and [`ensure_local_session_socket_dir`].
#[cfg(test)]
mod local_session_socket_dir_tests {
    use super::*;

    #[test]
    fn the_runtime_directory_holds_the_sockets_and_without_one_tmp_holds_a_per_user_root() {
        assert_eq!(
            session_sockets_root_in(Some("/run/user/1000".into())),
            PathBuf::from("/run/user/1000/ah-sess")
        );
        let fallback = session_sockets_root_in(None);
        assert_eq!(session_sockets_root_in(Some("".into())), fallback);
        #[cfg(unix)]
        assert_eq!(
            fallback,
            PathBuf::from(format!("/tmp/ah-sess-{}", nix::unistd::geteuid().as_raw())),
            "/tmp is shared: one account's directory there is never another's"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_private_directory_is_created_owner_only_and_an_open_one_is_closed() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let created = tmp.path().join("ah-sess-new");
        create_private_dir(&created).unwrap();
        assert_eq!(
            std::fs::metadata(&created).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let open = tmp.path().join("ah-sess-open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&open).unwrap();
        assert_eq!(
            std::fs::metadata(&open).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let nested = tmp.path().join("missing-runtime-dir").join("ah-sess");
        create_private_dir(&nested).unwrap();
        assert!(nested.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_or_a_file_in_place_of_the_directory_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let planted = tmp.path().join("ah-sess-planted");
        std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();
        let error = create_private_dir(&planted).unwrap_err();
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );

        let file = tmp.path().join("ah-sess-file");
        std::fs::write(&file, b"").unwrap();
        assert!(create_private_dir(&file).is_err());
    }
}

/// issues/2026-11-02-ah-session-watch-does-not-accept-server.org: short ids are
/// resolved on the server `ah session watch --server` names, the one its
/// panes will follow them on.
#[cfg(test)]
mod prompt_sender_tests {
    use super::*;
    use crate::rest_cli::TargetEndpoint;

    fn credentials() -> Option<(String, zeroize::Zeroizing<String>)> {
        Some((
            "http://127.0.0.1:7/".to_string(),
            zeroize::Zeroizing::new("tok".to_string()),
        ))
    }

    /// ANC-AREQ7: inside a session, a prompt to its own daemon is sent as
    /// the session; one to another server is tagged as the client's claim;
    /// outside a session it is a person's, untagged.
    #[test]
    fn a_session_sends_as_itself_at_home_and_as_a_claim_elsewhere() {
        assert_eq!(
            prompt_sender_from(
                Some("ses_a".to_string()),
                &TargetEndpoint::LocalDaemon,
                credentials(),
                "lab-01"
            ),
            PromptSender::OwnSession {
                base: "http://127.0.0.1:7/".to_string(),
                token: zeroize::Zeroizing::new("tok".to_string()),
            }
        );
        assert_eq!(
            prompt_sender_from(
                Some("ses_a".to_string()),
                &TargetEndpoint::Configured("https://hub".to_string()),
                credentials(),
                "lab-01"
            ),
            PromptSender::Claim {
                tag: "[agent message from ses_a (lab-01), as the sending client says; not typed \
                      by the operator]"
                    .to_string()
            }
        );
        assert_eq!(
            prompt_sender_from(
                Some("ses]\n[a".to_string()),
                &TargetEndpoint::LocalDaemon,
                None,
                ""
            ),
            PromptSender::Claim {
                tag: "[agent message from ses___a (host not reported), as the sending client \
                      says; not typed by the operator]"
                    .to_string()
            },
            "no token: a claim, its names reduced"
        );
        assert_eq!(
            prompt_sender_from(None, &TargetEndpoint::LocalDaemon, credentials(), "lab-01"),
            PromptSender::Person
        );
    }
}

#[cfg(test)]
mod relayed_prompt_tests {
    use super::*;
    use ah_rest_api_contract::PromptDeliveryEvent;

    fn delivery(
        status: u16,
        answer: Option<serde_json::Value>,
        code: Option<&str>,
    ) -> PromptDeliveryEvent {
        PromptDeliveryEvent {
            session_id: "ses_a".to_string(),
            operation_id: "op-1".to_string(),
            status,
            answer,
            code: code.map(str::to_string),
            prompt_status: None,
        }
    }

    /// `ah session prompt --wait`: the machine's answer, when it comes, is
    /// read as its prompt response; a refusal and a stream that dropped
    /// before an answer are errors naming the operation to retry.
    #[test]
    fn a_relayed_prompts_delivery_is_read_as_the_machines_answer() {
        let answered = relayed_prompt_answer(
            "ses_a",
            &delivery(
                200,
                Some(serde_json::json!({
                    "sessionId": "ses_a", "accepted": true, "operationId": "op-1",
                    "promptStatus": "delivered"
                })),
                None,
            ),
        )
        .expect("an answer");
        assert!(answered.accepted && !answered.relayed);
        assert_eq!(answered.prompt_status.as_deref(), Some("delivered"));

        let refused = relayed_prompt_answer(
            "ses_a",
            &delivery(409, Some(serde_json::json!({"code": "conflict"})), None),
        )
        .expect_err("a refusal");
        assert!(
            refused.to_string().contains("refused prompt op-1"),
            "{refused}"
        );

        let unanswered =
            relayed_prompt_answer("ses_a", &delivery(503, None, Some("origin_no_answer")))
                .expect_err("no answer");
        assert!(
            unanswered.to_string().contains("--operation-id op-1"),
            "{unanswered}"
        );
    }

    /// A `202 relayed` answer reads, without `accepted`, as a response that
    /// is relayed and not accepted.
    #[test]
    fn a_relayed_answer_reads_without_accepted() {
        let response: SessionPromptResponse = serde_json::from_value(serde_json::json!({
            "sessionId": "ses_a", "operationId": "op-1", "relayed": true, "deliveryState": "relayed"
        }))
        .expect("the 202 body reads");
        assert!(response.relayed && !response.accepted);
    }
}

#[cfg(test)]
mod session_delivery_read_tests {
    use super::*;

    /// ANC-AREQ7: `ah session delivery` run inside the addressed session
    /// records its retrieval (`retrievedBy`); run anywhere else it only reads.
    #[test]
    fn only_the_addressed_session_sends_its_read_receipt() {
        assert_eq!(
            session_delivery_path("ses_a", "op-1", Some("ses_a")),
            "/api/v1/sessions/ses_a/delivery-operations/op-1?retrievedBy=ses_a"
        );
        assert_eq!(
            session_delivery_path("ses_a", "op-1", Some("ses_b")),
            "/api/v1/sessions/ses_a/delivery-operations/op-1"
        );
        assert_eq!(
            session_delivery_path("ses_a", "op-1", None),
            "/api/v1/sessions/ses_a/delivery-operations/op-1"
        );
    }
}

#[cfg(test)]
mod watch_server_slot_tests {
    use super::*;

    #[test]
    fn watch_resolves_its_session_ids_on_the_server_it_was_given() {
        let mut cmd = SessionCommands::Watch(crate::session_watch::SessionWatchArgs {
            session_ids: vec!["a1b2".to_string(), "c3d4".to_string()],
            title: "ah-sessions".to_string(),
            multiplexer: None,
            server: Some("lab".to_string()),
        });
        let slots = session_id_slots(&mut cmd);
        assert_eq!(slots.len(), 2);
        for (rest, _, _) in &slots {
            assert_eq!(rest.server.as_deref(), Some("lab"));
        }

        let mut cmd = SessionCommands::Watch(crate::session_watch::SessionWatchArgs {
            session_ids: vec!["a1b2".to_string()],
            title: "ah-sessions".to_string(),
            multiplexer: None,
            server: None,
        });
        let slots = session_id_slots(&mut cmd);
        assert_eq!(slots[0].0.server, None);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! Unit tests for the human-readable session formatters.
    //!
    //! These tests pin the bug fix for Issue B (`ah session show / logs /
    //! timeline` returning near-empty output): each formatter is exercised
    //! with a synthetic REST response payload and asserted to surface every
    //! load-bearing field. Construct the payloads via the public REST contract
    //! structs so the test fails if the schema changes underneath us.
    //!
    //! @tag cli
    //! @tag session
    //! @spec specs/CLI.md#ah-session-show
    //! @spec specs/CLI.md#ah-session-logs
    //! @spec specs/CLI.md#ah-session-timeline
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, LogLevel};
    use ah_rest_api_contract::{
        LogEntry, RuntimeConfig, RuntimeType, Session, SessionForkPoint, SessionFsSnapshot,
        SessionFsSnapshotRef, SessionLinks, SessionLogsResponse, SessionMoment, SessionStatus,
        SessionTimelineResponse, SnapshotReference, TaskInfo, VcsInfo, WorkspaceInfo,
    };
    use chrono::TimeZone;
    use clap::FromArgMatches as _;

    /// The capture-in-progress refusal is printed as the server's sentence;
    /// any other refusal, even a 503, keeps its usual rendering.
    #[test]
    fn a_capture_in_progress_prints_the_servers_sentence() {
        let problem = |problem_type: &str| ah_rest_api_contract::ProblemDetails {
            problem_type: problem_type.to_string(),
            title: "Inspection In Progress".to_string(),
            status: Some(503),
            detail: "the session's changes are still being captured; retry shortly".to_string(),
            errors: Default::default(),
        };
        let refusal: anyhow::Error = ah_rest_client::RestClientError::ServerError {
            status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
            details: Box::new(problem(
                "https://docs.example.com/errors/inspection-in-progress",
            )),
        }
        .into();
        let busy = inspection_in_progress(&refusal).expect("recognised");
        assert!(busy.is::<InspectionInProgress>());
        assert_eq!(
            format!("{busy:#}"),
            "the session's changes are still being captured; retry shortly"
        );
        let other: anyhow::Error = ah_rest_client::RestClientError::ServerError {
            status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
            details: Box::new(problem(
                "https://docs.example.com/errors/service-unavailable",
            )),
        }
        .into();
        assert!(inspection_in_progress(&other).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_model_preserves_configured_override_and_ignores_default_sentinel() {
        let log =
            std::env::temp_dir().join(format!("session-model-config-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(log, "Checking layered session model overrides\n").unwrap();
        for entry in [
            serde_json::json!({"software": "claude", "model": "account-quality-model"}),
            serde_json::json!({"agent": {"software": "claude"}, "model": "account-quality-model"}),
        ] {
            assert_eq!(
                configured_session_model(
                    AgentSoftware::Claude,
                    &serde_json::json!({"default-agents": [entry]})
                ),
                Some("account-quality-model".into())
            );
        }
        assert_eq!(
            configured_session_model(
                AgentSoftware::Claude,
                &serde_json::json!({"default-agents": [{"software": "claude", "model": "default"}]})
            ),
            None
        );
    }

    /// `ah session new` runs the agent `default-agents` names, `--agent`
    /// overrides it, and nothing is hard-coded.
    ///
    /// The deliverable's own failure clause is "the agent-agnostic entry point
    /// hard-codes a choice the configuration is supposed to own", so the row
    /// that matters most is the last one: with no configuration this **refuses**
    /// rather than defaulting to an agent, which is what `ah task` does
    /// (`"codex"`) and what would make the configuration ornamental.
    ///
    /// Availability is a parameter, which is what makes "the first configured
    /// agent that is installed" testable at all — on a host where the installed
    /// set is whatever happens to be on `PATH`, a resolution gated on real
    /// availability could only be asserted by accident.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_new_resolves_the_agent_from_configuration() {
        let nested = serde_json::json!({
            "default-agents": [
                { "agent": { "software": "goose", "version": "latest" }, "model": "m", "count": 1 },
                { "agent": { "software": "claude", "version": "latest" }, "model": "m", "count": 1 },
            ],
        });
        let everything = |_: AgentSoftware| true;
        let nothing = |_: AgentSoftware| false;

        // The configuration chooses, and chooses its FIRST entry.
        assert_eq!(
            choose_session_agent(None, &nested, &everything).expect("configured"),
            AgentSoftware::Goose,
        );

        // In order: with the first entry absent, the second is chosen. This is
        // the cell that proves availability is consulted — without it the
        // resolution would answer `goose` here too.
        let only_claude = |agent: AgentSoftware| agent == AgentSoftware::Claude;
        assert_eq!(
            choose_session_agent(None, &nested, &only_claude).expect("second entry"),
            AgentSoftware::Claude,
        );

        // `--agent` overrides, and is not availability-gated: it is the
        // caller's own statement, and the launcher's binary resolution (which
        // honours AH_CLAUDE_BINARY) is what reports a missing binary.
        assert_eq!(
            choose_session_agent(Some("codex"), &nested, &nothing).expect("explicit"),
            AgentSoftware::Codex,
        );
        // Through the flexible spelling, like every other agent argument.
        assert_eq!(
            choose_session_agent(Some("claude-code"), &nested, &everything).expect("alias"),
            AgentSoftware::Claude,
        );
        // And `@latest` means "whatever is installed", which is what
        // `default-agents` entries carry.
        assert_eq!(
            choose_session_agent(Some("claude@latest"), &nested, &everything).expect("latest"),
            AgentSoftware::Claude,
        );

        // The flat shape `specs/TUI-PRD.md`'s example writes is read too, so a
        // configuration that works for the TUI is not silently ignored here.
        let flat = serde_json::json!({
            "default-agents": [{ "software": "amp", "model": "m", "count": 1 }],
        });
        assert_eq!(
            choose_session_agent(None, &flat, &everything).expect("flat shape"),
            AgentSoftware::Amp,
        );

        // Nothing configured: a refusal naming both remedies, NOT a default.
        let bare = serde_json::json!({});
        let error = choose_session_agent(None, &bare, &everything).expect_err("no default-agents");
        assert!(
            matches!(error, NoSessionAgent::NotConfigured { .. }),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("--agent"), "{message}");
        assert!(message.contains("default-agents"), "{message}");
        // And it lists what IS here, so the caller can pick one.
        assert!(message.contains("claude"), "{message}");

        // An empty list is "nothing configured" and not "choose nothing".
        let empty = serde_json::json!({ "default-agents": [] });
        assert!(matches!(
            choose_session_agent(None, &empty, &everything),
            Err(NoSessionAgent::NotConfigured { .. })
        ));

        // Configured but none installed: a different refusal, naming both
        // what was asked for and what is here.
        let error = choose_session_agent(None, &nested, &nothing).expect_err("none installed");
        match &error {
            NoSessionAgent::NoneAvailable {
                configured,
                available,
            } => {
                assert_eq!(configured, &vec!["goose".to_string(), "claude".to_string()]);
                assert!(available.is_empty());
            }
            other => panic!("{other:?}"),
        }
        assert!(error.to_string().contains("goose"), "{error}");

        // A spelling that is not an agent, and a version this launch cannot
        // honour, are refused rather than guessed or dropped.
        assert!(matches!(
            choose_session_agent(Some("notanagent"), &bare, &everything),
            Err(NoSessionAgent::Unknown { .. })
        ));
        let pinned = choose_session_agent(Some("claude@0.4.1"), &bare, &everything)
            .expect_err("a pinned version is refused rather than ignored");
        assert!(
            matches!(pinned, NoSessionAgent::VersionPinned { .. }),
            "{pinned:?}"
        );
        assert!(pinned.to_string().contains("0.4.1"), "{pinned}");
    }

    /// A `default-agents` entry's `software` is read as a **file's** spelling —
    /// exact variant name first — and not as the command line's.
    ///
    /// `AgentSoftware::Cursor` serializes as `"Cursor"`, whose *normalized*
    /// spelling the alias registry maps to `CursorCli`, a different agent;
    /// `AntiGravity` (the CLI) and `Antigravity` (the GUI launcher) collide the
    /// same way. Reading the configuration with the registry first therefore
    /// renames two agents silently, and the user's own evidence of it is a
    /// refusal naming an agent they did not write
    /// (measured: `software = "AntiGravity"` answered "`default-agents` names
    /// antigravity, and none of them is installed" on a host where `agy` — the
    /// agent actually named — *was* installed).
    ///
    /// `--agent` is asserted **unchanged** in the same cell, because that is
    /// the half that must not move: its spelling is the alias registry's across
    /// every launcher, and quietly making `--agent Cursor` mean the other
    /// Cursor would be the same defect pointed the other way.
    /// `specs/Configuration.md` §Keys (`default-agents`).
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn a_configured_spelling_is_read_as_a_files_spelling_and_not_the_command_lines() {
        let everything = |_: AgentSoftware| true;

        // PREMISE: these two spellings really do collide in the registry.
        // Without this the assertions below pass under either authority.
        for (serialized, registry_answer) in [
            ("Cursor", AgentSoftware::CursorCli),
            ("AntiGravity", AgentSoftware::Antigravity),
        ] {
            assert_eq!(
                AgentSoftware::from_str_flexible(serialized),
                Some(registry_answer),
                "the premise failed: `{serialized}` no longer collides in the registry"
            );
        }

        // The configuration's own spelling: the exact variant name wins, so an
        // agent written to a file reads back as itself.
        for software in AgentSoftware::all() {
            let serialized = serde_json::to_value(software).expect("serialize");
            let name = serialized.as_str().expect("a string");
            let config = serde_json::json!({
                "default-agents": [{ "software": name }],
            });
            assert_eq!(
                choose_session_agent(None, &config, &everything).expect(name),
                *software,
                "`{name}` in default-agents did not resolve back to itself"
            );
        }

        // The nested shape goes through the same authority.
        let nested = serde_json::json!({
            "default-agents": [{ "agent": { "software": "Cursor", "version": "latest" } }],
        });
        assert_eq!(
            choose_session_agent(None, &nested, &everything).expect("nested"),
            AgentSoftware::Cursor,
        );

        // And the command-line spellings still mean what the command line
        // means, from a file as well as from the flag.
        let lower = serde_json::json!({
            "default-agents": [{ "software": "cursor" }],
        });
        assert_eq!(
            choose_session_agent(None, &lower, &everything).expect("lowercase"),
            AgentSoftware::CursorCli,
        );

        // `--agent` is untouched: the registry, as every launcher reads it.
        let bare = serde_json::json!({});
        assert_eq!(
            choose_session_agent(Some("Cursor"), &bare, &everything).expect("explicit"),
            AgentSoftware::CursorCli,
        );
        assert_eq!(
            choose_session_agent(Some("AntiGravity"), &bare, &everything).expect("explicit"),
            AgentSoftware::Antigravity,
        );
    }

    /// `ah session new` exists as a subcommand and carries the launcher macro's
    /// own flags, from the same `clap` structs.
    ///
    /// Fails if the agent-agnostic form grows a parallel flag surface, which is
    /// the drift the deliverable's "sharing the launcher macro's flags so the
    /// two forms cannot drift apart" is about. Asserted as a *set comparison*
    /// against a generated launcher rather than by listing flags, so a flag
    /// added to `CommonAgentFlags` tomorrow is covered without an edit here.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_new_shares_the_launcher_flag_surface() {
        let longs = |command: clap::Command| -> BTreeSet<String> {
            command
                .get_arguments()
                .filter_map(|arg| arg.get_long().map(str::to_string))
                .collect()
        };
        let launcher = longs(
            <crate::agent_launchers::ClaudeArgs as clap::Args>::augment_args(clap::Command::new(
                "probe",
            )),
        );
        let session_new = longs(<SessionNewArgs as clap::Args>::augment_args(
            clap::Command::new("probe"),
        ));

        let missing: Vec<&String> = launcher.difference(&session_new).collect();
        assert!(
            missing.is_empty(),
            "`ah session new` is missing flags `ah claude` has: {missing:?}"
        );
        // The only flags it adds are its own, and they are named rather than
        // counted, so a surprise third flag fails here: `--agent`, and
        // `--seed-from`, which `specs/CLI/session.md` gives to `ah session new`
        // only (FM2 slice S3).
        let extra: Vec<String> = session_new.difference(&launcher).cloned().collect();
        assert_eq!(
            extra,
            vec!["agent".to_string(), "seed-from".to_string()],
            "and nothing else"
        );

        // The flags it inherits really parse, end to end through the subcommand
        // path, and `--agent` is read off the same invocation.
        let parsed = SessionNewArgs::augment_args(clap::Command::new("probe"))
            .try_get_matches_from([
                "probe",
                "--agent",
                "claude",
                "--branch",
                "branch-9",
                "--role",
                "implementation",
                "--non-interactive",
            ])
            .expect("the inherited flags parse");
        let parsed = SessionNewArgs::from_arg_matches(&parsed).expect("SessionNewArgs");
        assert_eq!(parsed.agent.as_deref(), Some("claude"));
        assert_eq!(parsed.common.branch.as_deref(), Some("branch-9"));
        assert_eq!(parsed.common.role.as_deref(), Some("implementation"));
        assert!(parsed.common.non_interactive);
        assert!(parsed.prompt.is_none(), "no prompt is the empty start");
    }

    /// `ah session prompt <id> "…"` takes the message as a positional, which is
    /// the spelling every document writes.
    ///
    /// Fails if the positional is dropped again — the state M4 measured and
    /// recorded ("the spec's line reads well and does not run"), where a caller
    /// pasting the documented line reads "unexpected argument" as "the id is
    /// wrong". `--message` is asserted unchanged in the same cell, because the
    /// detach coordinate prints it and a golden elsewhere pins that line.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_prompt_takes_the_message_as_a_positional_or_a_flag() {
        let parse = |argv: &[&str]| -> std::result::Result<SessionPromptArgs, clap::Error> {
            let matches = SessionPromptArgs::augment_args(clap::Command::new("probe"))
                .try_get_matches_from(argv)?;
            SessionPromptArgs::from_arg_matches(&matches)
        };

        let positional = parse(&["probe", "ses_01", "do the thing"]).expect("the documented form");
        assert_eq!(positional.session_id, "ses_01");
        assert_eq!(
            positional.message_positional.as_deref(),
            Some("do the thing")
        );
        assert_eq!(positional.message, None);
        // What the dispatch actually sends. Asserted through the same method
        // the dispatch calls, because a cell that stops at the parse is blind
        // to a handler that reads only `--message` — which is exactly what a
        // mutation of this site proved: it killed nothing.
        assert_eq!(positional.message_text().as_deref(), Some("do the thing"));

        let flag = parse(&["probe", "ses_01", "--message", "do the thing"]).expect("the flag");
        assert_eq!(flag.message.as_deref(), Some("do the thing"));
        assert_eq!(flag.message_positional, None);
        assert_eq!(flag.message_text().as_deref(), Some("do the thing"));

        // Both at once is a refusal rather than a silent precedence, because
        // two messages in one invocation is a caller bug.
        assert!(parse(&["probe", "ses_01", "a", "--message", "b"]).is_err());
        assert!(parse(&["probe", "ses_01", "a", "--message-file", "/tmp/b"]).is_err());

        // And the id alone still parses, which is the stdin form: no message
        // either way, so `read_prompt` falls through to stdin.
        let bare = parse(&["probe", "ses_01"]).expect("the stdin form");
        assert_eq!(bare.message_positional, None);
        assert_eq!(bare.message, None);
        assert_eq!(bare.message_text(), None);
    }

    fn sample_list_args() -> SessionListArgs {
        SessionListArgs {
            rest: RestTargetArgs::default(),
            status: Some("running".to_string()),
            agent: Some("codex".to_string()),
            project_id: Some("project-1".to_string()),
            org_id: Some("tenant-1".to_string()),
            task_id: Some("task-1".to_string()),
            page: DEFAULT_SESSION_LIST_PAGE,
            per_page: DEFAULT_SESSION_LIST_PER_PAGE,
            all: false,
            runner_behind: false,
            upgrade_pending: false,
            handle: None,
            manager: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_list_filters_default_to_bounded_first_page() {
        let args = sample_list_args();
        let filters = session_list_filters(&args);

        assert_eq!(filters.status.as_deref(), Some("running"));
        assert_eq!(filters.agent.as_deref(), Some("codex"));
        assert_eq!(filters.project_id.as_deref(), Some("project-1"));
        assert_eq!(filters.org_id.as_deref(), Some("tenant-1"));
        assert_eq!(filters.task_id.as_deref(), Some("task-1"));
        assert_eq!(filters.page, Some(1));
        assert_eq!(filters.per_page, Some(50));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_list_filters_all_requests_unbounded_per_page_zero() {
        let mut args = sample_list_args();
        args.all = true;
        args.page = 7;
        args.per_page = 13;

        let filters = session_list_filters(&args);

        assert_eq!(filters.status.as_deref(), Some("running"));
        assert_eq!(filters.agent.as_deref(), Some("codex"));
        assert_eq!(filters.page, None);
        assert_eq!(filters.per_page, Some(0));
    }

    fn unfiltered_list_args() -> SessionListArgs {
        SessionListArgs {
            status: None,
            agent: None,
            project_id: None,
            org_id: None,
            task_id: None,
            ..sample_list_args()
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_session_list_note_names_the_local_daemon_it_asked() {
        assert_eq!(
            empty_session_list_note(
                true,
                "http://127.0.0.1:4545/",
                &unfiltered_list_args(),
                Some(0)
            ),
            "No sessions on the local daemon at http://127.0.0.1:4545/."
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_session_list_note_names_a_remote_server_and_every_filter() {
        assert_eq!(
            empty_session_list_note(false, "https://ah.example/", &sample_list_args(), None),
            "No sessions on the server at https://ah.example/ that match --status running \
             --agent codex --project-id project-1 --tenant-id tenant-1 --task task-1."
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_session_list_note_says_a_page_past_the_end_is_the_cause() {
        let mut args = unfiltered_list_args();
        args.status = Some("failed".to_string());
        args.page = 3;
        assert_eq!(
            empty_session_list_note(true, "http://127.0.0.1:4545/", &args, Some(12)),
            "Page 3 of the sessions on the local daemon at http://127.0.0.1:4545/ that match \
             --status failed is empty: 12 in all, 50 per page."
        );
        // Without a total, the page is still named, since it may be the cause.
        assert_eq!(
            empty_session_list_note(true, "http://127.0.0.1:4545/", &args, None),
            "No sessions on the local daemon at http://127.0.0.1:4545/ that match \
             --status failed on page 3 (50 per page)."
        );
        // `--all` has no page, so none is named.
        args.all = true;
        assert_eq!(
            empty_session_list_note(true, "http://127.0.0.1:4545/", &args, Some(0)),
            "No sessions on the local daemon at http://127.0.0.1:4545/ that match \
             --status failed."
        );
        // Nor has `--per-page 0`, which the server also serves as one page.
        args.all = false;
        args.per_page = 0;
        assert_eq!(
            empty_session_list_note(true, "http://127.0.0.1:4545/", &args, None),
            "No sessions on the local daemon at http://127.0.0.1:4545/ that match \
             --status failed."
        );
    }

    pub(crate) fn sample_session() -> Session {
        Session {
            cost: None,
            id: "demo-repo/feature".to_string(),
            org_id: Some("tenant-alpha".to_string()),
            project_id: Some("proj-1".to_string()),
            task: TaskInfo {
                prompt: "refactor the parser".to_string(),
                attachments: Default::default(),
                labels: Default::default(),
            },
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Devcontainer,
                devcontainer_path: None,
                resources: None,
            },
            workspace: WorkspaceInfo {
                // The AgentHarborFS provider metadata, so the REST-leaf
                // parity test below sees `branchId` and `transport` surface
                // on the `Isolated:` line.
                branch_id: Some("branch-42".to_string()),
                continuous_snapshots: None,
                transport: Some("fuse".to_string()),
                snapshot_provider: "agentharborfs".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: "/var/ah/workspaces/demo".to_string(),
                host: Some("executor-7".to_string()),
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: Some("https://github.com/demo/repo".to_string()),
                branch: Some("feature/parser".to_string()),
                commit: Some("deadbeef".to_string()),
            },
            sandbox: None,
            llm_provider: None,
            status: SessionStatus::Running,
            created_at: chrono::Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
            updated_at: chrono::Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
            started_at: Some(chrono::Utc.timestamp_opt(1_700_000_000, 0).unwrap()),
            ended_at: None,
            parent_session_ids: vec![],
            continues_from: None,
            forked_from: None,
            agentharborfs_branch_id: Some("branch-42".to_string()),
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: Default::default(),
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: SessionLinks {
                self_link: "/api/v1/sessions/demo-repo/feature".to_string(),
                events: "/api/v1/sessions/demo-repo/feature/events".to_string(),
                logs: "/api/v1/sessions/demo-repo/feature/logs".to_string(),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
            allowed_tools: None,
        }
    }

    /// `ah session list` carries the agent's reported `outcome:` so a
    /// coordinator triages without opening each report
    /// (`specs/Sub-Session-Reporting.md` § "How the result reaches the
    /// parent"); a session with none shows no outcome column.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_rows_carry_the_reported_outcome() {
        let mut session = sample_session();
        assert!(
            !format_session_list_row(&session, &[], HandleForm::Short).contains("outcome"),
            "{}",
            format_session_list_row(&session, &[], HandleForm::Short)
        );
        session.activity.reported_outcome = Some("partial".to_string());
        assert_eq!(
            format_session_list_row(&session, &[], HandleForm::Short),
            "demo-repo/feature\trunning\toutcome: partial\thost: executor-7"
        );
        assert!(format_session_detail(&session).contains("Reported:  outcome partial"));
    }

    /// A session another machine registered shows the daemon that records it
    /// (`specs/CLI/session.md`, Fleet-Observability.md D6), with what that
    /// daemon did not report said to be unreported; a value an older or
    /// hostile server sends that breaks the registration rules is not
    /// printed.
    #[test]
    fn a_direct_sessions_daemon_is_shown_with_what_it_did_not_report() {
        use ah_rest_api_contract::{DirectSessionDaemon, DirectSessionOrigin};
        let origin = |version: Option<&str>, commit: Option<&str>, instance: Option<&str>| {
            DirectSessionOrigin {
                daemon: DirectSessionDaemon {
                    version: version.map(str::to_string),
                    commit: commit.map(str::to_string),
                    instance: instance.map(str::to_string),
                },
            }
        };
        assert_eq!(
            format_session_origin(Some(&origin(
                Some("0.6.16"),
                Some("3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d"),
                Some("primary"),
            ))),
            "Daemon:    0.6.16, commit 3c6591578f8a, instance primary\n"
        );
        assert_eq!(
            format_session_origin(Some(&origin(
                Some("0.6.16"),
                None,
                Some("agent-harbor-db613607"),
            ))),
            "Daemon:    0.6.16, commit not reported, instance agent-harbor-db613607\n"
        );
        assert_eq!(
            format_session_origin(Some(&DirectSessionOrigin::default())),
            "Daemon:    not reported (registered by a daemon older than this field)\n"
        );
        // What breaks the registration rules is not printed: neither a
        // terminal escape nor a multi-byte commit that a byte slice would
        // split.
        assert_eq!(
            format_session_origin(Some(&origin(
                Some("0.6.16\u{1b}[2J"),
                Some(&format!("a{}", "\u{e9}".repeat(10))),
                Some("primary"),
            ))),
            "Daemon:    not reported, commit not reported, instance primary\n"
        );
        // A session no other machine registered has no origin.
        assert_eq!(format_session_origin(None), "");
    }

    /// G4 of the Bridge Manager step-0 smoke (2026-12-04): the operator
    /// could not tell which sessions consented to the Manager. `ah session
    /// show` prints the session's `manager` block (`Session.manager`, FM25
    /// S2) as a `Manager:` line: the categories the Manager may answer, then
    /// the timing and the question automation when they are not the
    /// defaults; an empty set as the engine's default set (an empty
    /// `autoAnswer` means "no explicit set", `ManagerRequest` docs). A
    /// session without a block shows no line, since an absent block is also
    /// what an older server sends. The JSON keeps the block as stored.
    ///
    /// Fails if the line is missing, misstates the categories, timing or
    /// mode, shows for a session without a block, or if `--json`'s value
    /// (the serialized view) loses `manager`.
    #[test]
    #[serial_test::parallel(env)]
    fn show_prints_the_sessions_consent_to_the_manager() {
        use ah_domain_types::{AutoAnswerCategory, AutoAnswerTiming, QuestionAutomationMode};
        use ah_rest_api_contract::ManagerRequest;

        let mut session = sample_session();
        let detail = format_session_detail(&session);
        assert!(
            !detail.contains("Manager:"),
            "a session without a manager block shows no Manager line:\n{detail}"
        );

        session.manager = Some(ManagerRequest {
            auto_answer: vec![AutoAnswerCategory::Questions],
            ..ManagerRequest::default()
        });
        let detail = format_session_detail(&session);
        assert!(
            detail.contains("Manager:   may answer questions\n"),
            "consent to questions, default timing:\n{detail}"
        );

        session.manager = Some(ManagerRequest {
            auto_answer: vec![
                AutoAnswerCategory::Questions,
                AutoAnswerCategory::Permissions,
            ],
            question_automation: Some(QuestionAutomationMode::OracleConsensus),
            auto_answer_timing: Some(AutoAnswerTiming::Earliest),
        });
        let detail = format_session_detail(&session);
        assert!(
            detail.contains(
                "Manager:   may answer questions, permissions (timing: earliest; question \
                 automation: oracle-consensus)\n"
            ),
            "consent with a timing and a question automation:\n{detail}"
        );

        session.manager = Some(ManagerRequest::default());
        let detail = format_session_detail(&session);
        assert!(
            detail.contains("Manager:   the engine's default set (no explicit auto-answer set)\n"),
            "an empty set:\n{detail}"
        );

        session.manager = Some(ManagerRequest {
            auto_answer: vec![AutoAnswerCategory::Questions],
            auto_answer_timing: Some(AutoAnswerTiming::Earliest),
            ..ManagerRequest::default()
        });
        // `--json` serializes the server's `SessionView`, which flattens the
        // session into its own object.
        let value = serde_json::to_value(&session).expect("serialize the session");
        assert_eq!(
            value.get("manager"),
            Some(&serde_json::json!({"autoAnswer": ["questions"], "autoAnswerTiming": "earliest"})),
            "--json keeps the manager block as stored: {value}"
        );
    }

    /// A session another machine registered with the server (its working
    /// directory, prompt and repository withheld) is shown and listed by its
    /// host and description, with the withheld fields said to be withheld and
    /// an unreported model said to be unreported — never a placeholder
    /// (`specs/CLI/session.md` § "ah session list/show/logs/prompt").
    #[test]
    #[serial_test::parallel(env)]
    fn a_withheld_session_is_shown_by_host_and_description_without_placeholders() {
        fn write_session_test_log(name: &str, contents: &str) -> std::path::PathBuf {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-cli-session-cmd");
            std::fs::create_dir_all(&dir).expect("create the test log directory");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            std::fs::write(&path, contents).expect("write the test log");
            path
        }
        fn log_hint(path: &std::path::Path) -> String {
            let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
            format!("test log: {} ({size} bytes)", path.display())
        }
        let log = write_session_test_log(
            "withheld-session-show",
            "verifies show/list of a direct session registered by another machine\n",
        );
        let mut session = sample_session();
        session.task.prompt = String::new();
        session.workspace.mount_path = String::new();
        session.workspace.snapshot_provider = String::new();
        session.workspace.host = Some("build-07".to_string());
        session.vcs = VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        };
        session.agent.agent.version = "1.2.3".to_string();
        session.agent.model = String::new();
        session.description = Some("nightly flaky-test triage".to_string());
        session.withheld = vec![
            ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE.to_string(),
            ah_rest_api_contract::SESSION_WITHHELD_PROMPT.to_string(),
            ah_rest_api_contract::SESSION_WITHHELD_VCS.to_string(),
        ];
        let detail = format_session_detail(&session);
        for line in [
            "Description: nightly flaky-test triage\n",
            "Agent:     claude 1.2.3 (model: not reported, count: 1)\n",
            "Workspace: not disclosed by its host (runs on build-07)\n",
            "Host:      build-07\n",
            "Prompt:    not disclosed by its host\n",
        ] {
            assert!(
                detail.contains(line),
                "{line:?} in:\n{detail}\n{}",
                log_hint(&log)
            );
        }
        assert!(!detail.contains("Repo:"), "{detail}\n{}", log_hint(&log));
        assert_eq!(
            format_session_list_row(&session, &[], HandleForm::Short),
            "demo-repo/feature\trunning\thost: build-07\tnightly flaky-test triage",
            "{}",
            log_hint(&log)
        );
        // The provider is printed once the session's own metadata names it,
        // and a version nobody reported is said to be unreported.
        session.workspace.snapshot_provider = "git_worktree".to_string();
        session.agent.agent.version = "unknown".to_string();
        let detail = format_session_detail(&session);
        assert!(
            detail.contains(
                "Workspace: not disclosed by its host (runs on build-07, provider: git_worktree)\n"
            ) && detail.contains("Agent:     claude, version not reported (model: not reported"),
            "{detail}\n{}",
            log_hint(&log)
        );
        // A session this machine runs shows its own path and prompt.
        let local = sample_session();
        let detail = format_session_detail(&local);
        assert!(
            detail.contains("Workspace: /var/ah/workspaces/demo (provider: agentharborfs)\n")
                && detail.contains("Prompt:    refactor the parser\n")
                && !detail.contains("Description:"),
            "{detail}\n{}",
            log_hint(&log)
        );
    }

    /// SH-AREQ6 (the part that needs no route): `ah session list` writes a
    /// session's handle as a `name:` column, short (`@<name>`) when the page
    /// holds one scope and in full (`<qualifier>:<name>`) when it holds
    /// more, and `ah session show` prints `Name:` in full. A session with no
    /// handle (a server that predates them) prints neither. The handle
    /// history `show` is also to print is not here yet: it needs the hub's
    /// history route (milestone M5).
    ///
    /// Fails if either surface drops the handle, prints the short form where
    /// two scopes would make it ambiguous, or invents one.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    /// SH-AREQ5, SH-AREQ8: `show` prints every name a session has held,
    /// with when it took each and why it gave each up, and prints nothing
    /// more while the session has held one name only.
    #[test]
    #[serial_test::parallel(env)]
    fn sh_areq6_show_prints_the_handle_history() {
        let entry = |name: &str, bound: &str, released: Option<(&str, &str)>| {
            ah_rest_api_contract::SessionHandleHistoryEntry {
                handle: ah_rest_api_contract::SessionHandleView::of(
                    &ah_domain_types::session_handle::SessionHandle {
                        scope: ah_domain_types::session_handle::HandleScopeKind::Host,
                        qualifier: "build-07".to_string(),
                        name: ah_domain_types::session_handle::SessionName::parse(name)
                            .expect("a name"),
                    },
                ),
                requested: true,
                bound_at: bound.to_string(),
                released_at: released.map(|(at, _)| at.to_string()),
                release_reason: released.map(|(_, why)| why.to_string()),
            }
        };
        let session = sample_session();
        let one = [entry("fix-parser", "2026-11-30T10:00:00Z", None)];
        assert!(!format_session_detail_with(&session, &[], &one).contains("Names:"));

        let moved = [
            entry(
                "fix-parser",
                "2026-11-30T10:00:00Z",
                Some(("2026-11-30T11:00:00Z", "renamed")),
            ),
            entry("fix-lexer@mgr", "2026-11-30T11:00:00Z", None),
        ];
        let detail = format_session_detail_with(&session, &[], &moved);
        assert!(
            detail.contains(
                "Names:\n  build-07:fix-parser  from 2026-11-30T10:00:00Z until \
                 2026-11-30T11:00:00Z (renamed)\n  build-07:fix-lexer@mgr  from \
                 2026-11-30T11:00:00Z\n"
            ),
            "{detail}"
        );
    }

    /// SH-AREQ8: `ah session rename` takes a session reference and a name,
    /// and refuses a name that breaks SH-AREQ2's grammar before any request,
    /// naming the rule.
    #[test]
    #[serial_test::parallel(env)]
    fn sh_areq8_rename_parses_and_refuses_an_invalid_name() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            command: SessionCommands,
        }
        let parsed = Cli::try_parse_from(["session", "rename", "build-07:old", "new@mgr"])
            .expect("a valid rename parses");
        let SessionCommands::Rename(args) = parsed.command else {
            panic!("parsed as another command");
        };
        assert_eq!(args.session_id, "build-07:old");
        assert_eq!(args.name.as_str(), "new@mgr");
        let Err(refused) = Cli::try_parse_from(["session", "rename", "s-1", "New Name"]) else {
            panic!("an invalid name parses");
        };
        assert!(refused.to_string().contains("New Name"), "{refused}");
        assert_eq!(format_renamed("s-1", None), "s-1 renamed");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sh_areq6_list_and_show_print_the_name() {
        let view = |qualifier: &str, name: &str| {
            ah_rest_api_contract::SessionHandleView::of(
                &ah_domain_types::session_handle::SessionHandle {
                    scope: ah_domain_types::session_handle::HandleScopeKind::Host,
                    qualifier: qualifier.to_string(),
                    name: ah_domain_types::session_handle::SessionName::parse(name)
                        .expect("a name"),
                },
            )
        };
        let mut named = sample_session();
        named.handle = Some(view("nixos-ci-bare-002", "webui-term-links@agent-upgrades"));
        let unnamed = sample_session();

        // One scope on the page: the short form.
        let lines = session_list_lines(std::slice::from_ref(&named));
        assert!(
            lines[0].contains("\tname: @webui-term-links@agent-upgrades"),
            "{lines:?}"
        );
        // Two scopes: the full form, for every row.
        let mut other = sample_session();
        other.id = "other-session".to_string();
        other.handle = Some(view("nixos-ci-bare-004", "brisk-otter-42"));
        let lines = session_list_lines(&[named.clone(), other]);
        assert!(
            lines
                .iter()
                .any(|line| line
                    .contains("\tname: nixos-ci-bare-002:webui-term-links@agent-upgrades")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("\tname: nixos-ci-bare-004:brisk-otter-42")),
            "{lines:?}"
        );
        // No handle, no column and no line.
        assert!(!session_list_lines(std::slice::from_ref(&unnamed))[0].contains("name:"));
        assert!(!format_session_detail(&unnamed).contains("Name:"));

        let detail = format_session_detail(&named);
        assert!(
            detail.contains("Name:      nixos-ci-bare-002:webui-term-links@agent-upgrades\n"),
            "{detail}"
        );
        // A session that gave its handle up keeps it, marked superseded.
        let mut superseded = named.clone();
        if let Some(handle) = superseded.handle.as_mut() {
            handle.superseded = true;
        }
        assert!(
            format_session_detail(&superseded).contains(
                "Name:      nixos-ci-bare-002:webui-term-links@agent-upgrades (superseded)\n"
            ),
            "{}",
            format_session_detail(&superseded)
        );
        assert!(
            session_list_lines(std::slice::from_ref(&superseded))[0]
                .contains("\tname: @webui-term-links@agent-upgrades (superseded)"),
        );
    }

    /// `ah session list` prints an id a reader can type back: the eight
    /// characters the WebUI shows (`specs/CLI/session.md` § "Session id
    /// prefixes"), extended only as far as the listing itself needs to keep
    /// it unambiguous, with a child's suffix kept whole. Each printed id is a
    /// prefix of its full id, resolves to exactly that session against the
    /// listing, and the full id stays on the `--json` path and in
    /// `ah session show`. An id that is not a UUID is printed in full.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_prints_short_ids_that_round_trip_within_the_listing() {
        use crate::session_id_resolve::match_session_id;

        let ids = [
            "a7342e21-62c3-45fc-9459-c1ae60dcfe47",
            // Shares its first eight characters with the one above.
            "a7342e21-ffff-4000-8000-000000000000",
            "a7342e21-62c3-45fc-9459-c1ae60dcfe47.corner-cases",
            "a7342e21-62c3-45fc-9459-c1ae60dcfe47.correctness",
            "22996810-0b1c-4d2e-8f3a-5b6c7d8e9f00",
            "demo-repo/feature",
        ];
        let sessions: Vec<Session> = ids
            .iter()
            .map(|id| {
                let mut session = sample_session();
                session.id = id.to_string();
                session
            })
            .collect();
        let listed: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        let printed: Vec<String> = sessions
            .iter()
            .map(|session| {
                let row = format_session_list_row(session, &listed, HandleForm::Short);
                row.split('\t').next().expect("the row has an id column").to_string()
            })
            .collect();

        assert_eq!(
            printed,
            [
                "a7342e21-6",
                "a7342e21-f",
                "a7342e21.corner-cases",
                "a7342e21.correctness",
                "22996810",
                "demo-repo/feature",
            ]
        );
        for (short, full) in printed.iter().zip(ids) {
            assert!(
                full.starts_with(short.split('.').next().unwrap()),
                "{short} / {full}"
            );
            assert_eq!(
                match_session_id(short, listed.iter().copied()),
                Ok(Some(full.to_string())),
                "{short} must resolve to {full} against the listing"
            );
        }
        let mut unique = printed.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            printed.len(),
            "short ids collide: {printed:?}"
        );

        // The machine path is untouched: `--json` serialises the response as
        // the server sent it, full ids included.
        let response = ah_rest_api_contract::SessionListResponse {
            items: sessions,
            next_page: None,
            total: None,
            offset: None,
        };
        let json = serde_json::to_value(&response).unwrap();
        let json_ids: Vec<&str> = json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(json_ids, ids);
        assert!(
            format_session_detail(&response.items[0]).contains(&format!("ID:        {}\n", ids[0]))
        );
    }

    /// `ah session list` and `ah session show` print one status vocabulary:
    /// the `Display` word, which is also the JSON `status` value and what
    /// `--status <STATUS>` takes (`specs/CLI/session.md` § "ah session list":
    /// `ah session list --status running`). `list` used to render the status
    /// with `{:?}` (`Running`) while `show` rendered it with `Display`
    /// (`running`), so the same state read as two words.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_and_show_render_a_status_with_one_vocabulary() {
        use SessionStatus::*;
        for status in [
            Queued,
            Provisioning,
            Running,
            Pausing,
            Paused,
            Resuming,
            Stopping,
            Stopped,
            Completed,
            Failed,
            Cancelled,
            Finished,
            Reclaimed,
        ] {
            let mut session = sample_session();
            session.status = status.clone();
            let row = format_session_list_row(&session, &[], HandleForm::Short);
            let listed = row.split('\t').nth(1).expect("the row has a status column");
            let detail = format_session_detail(&session);
            let shown = detail
                .lines()
                .find_map(|line| line.strip_prefix("Status:"))
                .map(str::trim)
                .expect("the detail has a Status: line");
            assert_eq!(listed, shown, "list and show disagree:\n{row}\n{detail}");
            assert_eq!(
                serde_json::to_value(&status).unwrap(),
                serde_json::Value::String(listed.to_string()),
                "the listed word is not the wire/--status word"
            );
        }
    }

    /// `ah session list` and `ah session show` say that a session awaits
    /// input in one human phrase, and a recorder's estimate (a
    /// `settle-heuristic:` source) is marked `(estimated)` in both. `show`
    /// used to print `Awaiting input: true` and then the raw label as the
    /// state (`Input signal: settle-heuristic:codex`); the label now follows
    /// the phrase on a secondary `signal:` line, and `--json` still carries
    /// it verbatim.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_and_show_render_awaiting_input_with_one_phrase() {
        for (source, phrase) in [
            ("claude-stop-hook", "awaiting input"),
            ("codex-task-complete", "awaiting input"),
            ("settle-heuristic:codex", "awaiting input (estimated)"),
        ] {
            let mut session = sample_session();
            session.activity.awaiting_input = true;
            session.activity.awaiting_input_source = Some(source.to_string());

            let row = format_session_list_row(&session, &[], HandleForm::Short);
            let listed = row.split('\t').nth(2).expect("the row has an awaiting-input column");
            assert_eq!(listed, phrase, "{row}");

            let detail = format_session_detail(&session);
            let shown = detail
                .lines()
                .find_map(|line| line.strip_prefix("Input:"))
                .map(str::trim)
                .expect("the detail has an Input: line");
            assert_eq!(listed, shown, "list and show disagree:\n{row}\n{detail}");

            // The raw label is secondary: it never stands as the state, it
            // follows the phrase, and the line carrying it is labelled.
            assert!(!detail.contains("Input signal:"), "{detail}");
            assert!(!detail.contains("Awaiting input: true"), "{detail}");
            let phrase_at = detail.find(phrase).unwrap();
            let source_at = detail.find(source).expect("show keeps the source for debugging");
            assert!(phrase_at < source_at, "{detail}");
            let source_line = detail.lines().find(|line| line.contains(source)).unwrap();
            assert!(
                source_line.trim_start().starts_with("signal:"),
                "{source_line:?}"
            );
            assert_eq!(
                serde_json::to_value(&session.activity).unwrap()["awaiting_input_source"],
                serde_json::Value::String(source.to_string()),
                "the wire keeps the raw label"
            );
        }

        // A session that does not await input says nothing about it in either.
        let session = sample_session();
        assert!(
            !format_session_list_row(&session, &[], HandleForm::Short).contains("awaiting input")
        );
        assert!(!format_session_detail(&session).contains("awaiting input"));
        assert!(!format_session_detail(&session).contains("Awaiting input:"));
    }

    /// A `running` session whose recorder has not reconnected since the daemon
    /// restarted reads `reconnecting` in `ah session list` and `show`
    /// (`specs/Live-Upgrades.md` § Display, OD-5), beside its status, which
    /// stays the `--status` word. A session that is not reconnecting says
    /// nothing about it.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_and_show_render_a_reconnecting_session() {
        let mut session = sample_session();
        session.status = SessionStatus::Running;
        session.activity.reconnecting = true;

        let row = format_session_list_row(&session, &[], HandleForm::Short);
        let columns: Vec<&str> = row.split('\t').collect();
        assert_eq!(
            columns[1], "running",
            "the status column stays the status: {row}"
        );
        assert_eq!(columns[2], "reconnecting", "{row}");

        let detail = format_session_detail(&session);
        assert!(detail.contains("Status:    running\n"), "{detail}");
        let shown = detail
            .lines()
            .find_map(|line| line.strip_prefix("Recorder:"))
            .map(str::trim)
            .expect("the detail has a Recorder: line");
        assert!(shown.starts_with("reconnecting"), "{detail}");
        assert!(!detail.contains("stopped"), "{detail}");

        session.activity.reconnecting = false;
        assert!(
            !format_session_list_row(&session, &[], HandleForm::Short).contains("reconnecting")
        );
        assert!(!format_session_detail(&session).contains("Recorder:"));
    }

    /// A session whose runner aborted the preparation of an upgrade reads
    /// `failed (<reason>)` in the `UPGRADE` column, in front of the pending
    /// upgrade it did not carry out (`specs/Live-Upgrades.md` § Display).
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_prints_a_failed_preparation_before_the_pending_upgrade() {
        let mut failed = sample_session();
        failed.id = "failed".to_string();
        failed.status = SessionStatus::Running;
        failed.activity.agent_upgrade_pending = true;
        failed.activity.runner_behind = true;
        failed.activity.agent_upgrade_failed = Some("quit-unknown".to_string());
        let row = format_session_list_row(&failed, &[], HandleForm::Short);
        let columns: Vec<&str> = row.split('\t').collect();
        assert_eq!(columns[2], "failed (quit-unknown)", "{row}");
        failed.activity.agent_upgrade_failed = None;
        assert!(format_session_list_row(&failed, &[], HandleForm::Short).contains("pending agent"));
    }

    /// A running session with an agent upgrade pending reads `pending agent
    /// <reported>→?` in the `UPGRADE` column, in place of `runner behind`;
    /// `--upgrade-pending` keeps only such rows from every running session,
    /// and with `--runner-behind` only those marked both.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_prints_and_filters_a_pending_agent_upgrade() {
        let mut pending = sample_session();
        pending.id = "pending".to_string();
        pending.status = SessionStatus::Running;
        pending.agent.agent.version = "2.1.312".to_string();
        pending.activity.agent_upgrade_pending = true;
        pending.activity.runner_behind = true;
        let row = format_session_list_row(&pending, &[], HandleForm::Short);
        let columns: Vec<&str> = row.split('\t').collect();
        assert_eq!(
            columns[2], "pending agent 2.1.312→?",
            "the agent upgrade wins over runner behind: {row}"
        );
        let mut unreported = pending.clone();
        unreported.id = "unreported".to_string();
        unreported.agent.agent.version = "latest".to_string();
        assert!(
            format_session_list_row(&unreported, &[], HandleForm::Short)
                .contains("\tpending agent ?→?"),
            "a session that reported no version reads ?"
        );
        let mut behind = pending.clone();
        behind.id = "behind".to_string();
        behind.activity.agent_upgrade_pending = false;

        let mut args = unfiltered_list_args();
        args.upgrade_pending = true;
        let filters = session_list_filters(&args);
        assert_eq!(filters.status.as_deref(), Some("running"));
        assert_eq!((filters.page, filters.per_page), (None, Some(0)));
        let mut response = ah_rest_api_contract::SessionListResponse {
            items: vec![pending.clone(), unreported.clone(), behind.clone()],
            next_page: None,
            total: Some(3),
            offset: None,
        };
        keep_listed_sessions(&mut response, &args);
        let ids: Vec<&str> = response.items.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["pending", "unreported"]);
        assert_eq!(
            empty_session_list_note(true, "http://127.0.0.1:4545/", &args, Some(0)),
            "No sessions on the local daemon at http://127.0.0.1:4545/ that match \
             --upgrade-pending."
        );

        // Both filters keep the sessions marked both.
        args.runner_behind = true;
        unreported.activity.runner_behind = false;
        let mut response = ah_rest_api_contract::SessionListResponse {
            items: vec![pending, unreported, behind],
            next_page: None,
            total: Some(3),
            offset: None,
        };
        keep_listed_sessions(&mut response, &args);
        let ids: Vec<&str> = response.items.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["pending"]);
    }

    /// A running session that a server has not accepted yet reads
    /// `unregistered (<servers>)` after the status columns, and `ah session
    /// show` says so on its own line; a registered one says nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_a_server_does_not_know_yet_is_listed_and_shown_as_unregistered() {
        let mut pending = sample_session();
        pending.status = SessionStatus::Running;
        pending.activity.unregistered_with =
            vec!["macbook-2012".to_string(), "staging".to_string()];
        let row = format_session_list_row(&pending, &[], HandleForm::Short);
        let columns: Vec<&str> = row.split('\t').collect();
        assert_eq!(columns[1], "running", "{row}");
        assert_eq!(columns[2], "unregistered (macbook-2012, staging)", "{row}");
        let shown = format_session_detail(&pending);
        assert!(
            shown.contains("Upstream:  unregistered (macbook-2012, staging)"),
            "{shown}"
        );

        let mut known = pending.clone();
        known.activity.unregistered_with.clear();
        assert!(!format_session_list_row(&known, &[], HandleForm::Short).contains("unregistered"));
        assert!(!format_session_detail(&known).contains("Upstream:"));
    }

    /// A running session whose runner is on an older build reads `runner
    /// behind` in the `UPGRADE` column, after the status columns and before
    /// the identity ones; `--runner-behind` keeps only such rows from every
    /// running session, and an empty result names the filter.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_prints_and_filters_runner_behind() {
        let mut behind = sample_session();
        behind.id = "behind".to_string();
        behind.status = SessionStatus::Running;
        behind.activity.runner_behind = true;
        let row = format_session_list_row(&behind, &[], HandleForm::Short);
        let columns: Vec<&str> = row.split('\t').collect();
        assert_eq!(columns[1], "running", "{row}");
        assert_eq!(columns[2], "runner behind", "{row}");
        assert_eq!(columns[3], "host: executor-7", "{row}");
        let mut current = behind.clone();
        current.id = "current".to_string();
        current.activity.runner_behind = false;
        assert!(
            !format_session_list_row(&current, &[], HandleForm::Short).contains("runner behind")
        );

        let mut args = unfiltered_list_args();
        args.runner_behind = true;
        args.page = 3;
        let filters = session_list_filters(&args);
        assert_eq!(filters.status.as_deref(), Some("running"));
        assert_eq!((filters.page, filters.per_page), (None, Some(0)));

        let mut response = ah_rest_api_contract::SessionListResponse {
            items: vec![behind, current],
            next_page: None,
            total: Some(2),
            offset: None,
        };
        keep_listed_sessions(&mut response, &args);
        let ids: Vec<&str> = response.items.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["behind"]);
        assert_eq!(response.total, Some(1));
        assert_eq!(
            empty_session_list_note(true, "http://127.0.0.1:4545/", &args, Some(0)),
            "No sessions on the local daemon at http://127.0.0.1:4545/ that match \
             --runner-behind."
        );

        // Parsed on `ah`'s own stack: building the whole command tree in a
        // debug build does not fit the test thread's.
        let parsed = crate::try_parse_on_ah_main_stack([
            "ah",
            "session",
            "list",
            "--runner-behind",
            "--status",
            "failed",
        ]);
        assert!(parsed.is_err(), "--runner-behind takes no --status");
    }

    /// `ah session show` surfaces a restore by prompt replay with its
    /// warning (`specs/Agent-Time-Travel.md`); a resumed session shows none.
    #[test]
    #[serial_test::parallel(env)]
    fn session_detail_surfaces_a_replay_reconstruction() {
        let mut session = sample_session();
        assert!(!format_session_detail(&session).contains("Context:"));
        session.activity.context_reconstruction = Some("replay".to_string());
        session.activity.context_reconstruction_warning =
            Some("AntiGravity cannot resume a restored session".to_string());
        assert!(
            format_session_detail(&session).contains(
                "Context:   reconstructed by replay (AntiGravity cannot resume a restored session)"
            ),
            "{}",
            format_session_detail(&session)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn format_session_detail_surfaces_every_user_visible_field() {
        let session = sample_session();
        let rendered = format_session_detail(&session);

        // Identity + status (the bug: previously only these were shown).
        assert!(rendered.contains("demo-repo/feature"));
        assert!(rendered.contains("running"));

        // Agent identity must not just be `{:?}` debug output.
        assert!(
            rendered.contains("claude"),
            "agent software should render via Display: {rendered}"
        );
        assert!(rendered.contains("sonnet"));

        // Workspace, vcs, and links must all be present.
        assert!(rendered.contains("/var/ah/workspaces/demo"));
        assert!(rendered.contains("agentharborfs"));
        assert!(rendered.contains("feature/parser"));
        assert!(rendered.contains("deadbeef"));
        assert!(rendered.contains("https://github.com/demo/repo"));
        assert!(rendered.contains("/api/v1/sessions/demo-repo/feature/events"));
        assert!(rendered.contains("/api/v1/sessions/demo-repo/feature/logs"));

        // Tenant/project/host/agentharborfs branch — all metadata the REST payload
        // already carries.
        assert!(rendered.contains("tenant-alpha"));
        assert!(rendered.contains("proj-1"));
        assert!(rendered.contains("executor-7"));
        assert!(rendered.contains("branch-42"));

        // Prompt and timestamps surface so users can correlate with `ah task`.
        assert!(rendered.contains("refactor the parser"));
        assert!(
            rendered.contains("2023-11-14"),
            "started_at should render as rfc3339: {rendered}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn format_session_detail_tells_isolated_from_in_place_from_unrecorded() {
        // An isolated run: a ZFS clone bound over the workspace path. It must
        // render its provider AND the clone's dataset, distinctly from a true
        // in-place run. (The defect:
        // issues/2026-11-01-ah-session-show-labels-an-isolated-mount-over-clone-as-provider-in-place.org.)
        let mut isolated = sample_session();
        isolated.workspace.snapshot_provider = "zfs".to_string();
        isolated.workspace.mount_path = "/home/op/agent-harbor".to_string();
        isolated.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
            clone_path: "/home/op/agent-harbor".to_string(),
            dataset: "zfs_root/root/home-ah_branch_branch-2055a31f".to_string(),
        });
        let rendered = format_session_detail(&isolated);
        assert!(
            rendered.contains("(provider: zfs)"),
            "isolated run shows its resolved provider: {rendered}"
        );
        assert!(
            rendered.contains("Isolated:")
                && rendered.contains("zfs_root/root/home-ah_branch_branch-2055a31f"),
            "isolated run surfaces the bound clone's dataset: {rendered}"
        );
        assert!(
            !rendered.contains("provider: in_place"),
            "an isolated run must never read as confirmed in-place: {rendered}"
        );

        // A true in-place run: `(provider: in_place)`, and no `Isolated:` line.
        let mut in_place = sample_session();
        in_place.workspace.snapshot_provider = "in_place".to_string();
        in_place.workspace.bound_clone = None;
        let rendered = format_session_detail(&in_place);
        assert!(
            rendered.contains("(provider: in_place)"),
            "a confirmed in-place run still reads as in_place: {rendered}"
        );
        assert!(
            !rendered.contains("Isolated:"),
            "an in-place run has no bound clone to surface: {rendered}"
        );

        // An unrecorded provider must read distinctly from a confirmed
        // in-place run — this is the whole point of the fix.
        let mut unrecorded = sample_session();
        unrecorded.workspace.snapshot_provider =
            ah_rest_api_contract::WorkspaceInfo::UNRECORDED_PROVIDER.to_string();
        unrecorded.workspace.bound_clone = None;
        let rendered = format_session_detail(&unrecorded);
        assert!(
            rendered.contains("unrecorded; not a confirmed in-place run"),
            "an unrecorded provider is labelled as such: {rendered}"
        );
        assert!(
            !rendered.contains("(provider: in_place)"),
            "an unrecorded provider must not be shown as confirmed in-place: {rendered}"
        );
    }

    /// The `Isolated:` line `format_session_detail` renders, if any.
    fn isolated_line(session: &Session) -> Option<String> {
        format_session_detail(session)
            .lines()
            .find(|line| line.starts_with("Isolated:"))
            .map(str::to_string)
    }

    /// An AgentHarborFS session names its branch and transport on its
    /// `Isolated:` line, and nothing more, bound over the workspace path or
    /// not (`specs/CLI/session.md`, operator 2026-12-04); a bound one never
    /// reads as a clone with an empty dataset.
    #[test]
    #[serial_test::parallel(env)]
    fn format_session_detail_names_the_agentharborfs_branch_and_transport() {
        // A Linux kernel-transport (FUSE) branch bound over the source path:
        // the bound clone records the branch directory and no dataset.
        let branch_dir = "/run/user/1000/agentharborfs-d2d91b8d/branches/3ca19cc1890942e8";
        let mut bound = sample_session();
        bound.workspace.snapshot_provider = "agentharborfs".to_string();
        bound.workspace.mount_path = "/home/op/repo".to_string();
        bound.workspace.branch_id = Some("br-fuse-1".to_string());
        bound.workspace.transport = Some("fuse".to_string());
        bound.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
            clone_path: branch_dir.to_string(),
            dataset: String::new(),
        });
        assert_eq!(
            isolated_line(&bound).as_deref(),
            Some("Isolated:  agentharborfs branch br-fuse-1 (fuse)"),
        );
        assert!(
            !format_session_detail(&bound).contains(" clone "),
            "an AgentHarborFS branch is not rendered as a clone"
        );

        // An interpose branch the agent runs in where it is: no bound clone,
        // and the line still names the branch and transport.
        let mut interpose = sample_session();
        interpose.workspace.snapshot_provider = "agentharborfs".to_string();
        interpose.workspace.mount_path = branch_dir.to_string();
        interpose.workspace.branch_id = Some("br-ip-2".to_string());
        interpose.workspace.transport = Some("interpose".to_string());
        interpose.workspace.bound_clone = None;
        assert_eq!(
            isolated_line(&interpose).as_deref(),
            Some("Isolated:  agentharborfs branch br-ip-2 (interpose)"),
        );
    }

    /// A row that predates the branch id or transport renders each as
    /// `unrecorded`, never an empty field and never the clone form; a
    /// missing workspace branch id falls back to the session's
    /// `agentharborfsBranchId`.
    #[test]
    #[serial_test::parallel(env)]
    fn format_session_detail_marks_an_unrecorded_agentharborfs_branch_or_transport() {
        let mut old = sample_session();
        old.workspace.snapshot_provider = "agentharborfs".to_string();
        old.workspace.branch_id = None;
        old.workspace.transport = None;
        old.agentharborfs_branch_id = None;
        old.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
            clone_path: "/run/user/1000/agentharborfs-x/branches/b".to_string(),
            dataset: String::new(),
        });
        assert_eq!(
            isolated_line(&old).as_deref(),
            Some("Isolated:  agentharborfs branch unrecorded (transport unrecorded)"),
        );

        // Blank values are unrecorded too.
        old.workspace.branch_id = Some("  ".to_string());
        old.workspace.transport = Some(String::new());
        old.workspace.bound_clone = None;
        assert_eq!(
            isolated_line(&old).as_deref(),
            Some("Isolated:  agentharborfs branch unrecorded (transport unrecorded)"),
        );

        // The session's own branch id stands in for a workspace record
        // without one; the recorded transport still shows.
        old.agentharborfs_branch_id = Some("branch-42".to_string());
        old.workspace.transport = Some("fskit".to_string());
        assert_eq!(
            isolated_line(&old).as_deref(),
            Some("Isolated:  agentharborfs branch branch-42 (fskit)"),
        );
    }

    /// ZFS and Btrfs keep the clone form of the `Isolated:` line exactly.
    #[test]
    #[serial_test::parallel(env)]
    fn format_session_detail_keeps_the_zfs_and_btrfs_clone_line() {
        for (provider, dataset) in [
            ("zfs", "zfs_root/root/home-ah_branch_branch-2055a31f"),
            ("btrfs", "/home/.ah-snapshots/branch-7"),
        ] {
            let mut session = sample_session();
            session.workspace.snapshot_provider = provider.to_string();
            session.workspace.mount_path = "/home/op/agent-harbor".to_string();
            session.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
                clone_path: "/home/op/agent-harbor".to_string(),
                dataset: dataset.to_string(),
            });
            assert_eq!(
                isolated_line(&session),
                Some(format!(
                    "Isolated:  {provider} clone {dataset} at /home/op/agent-harbor, bound over \
                     the workspace path"
                )),
            );
            session.workspace.bound_clone = None;
            assert_eq!(isolated_line(&session), None, "{provider} without a clone");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_owner_rest_base_url_reads_structured_task_label() {
        let mut session = sample_session();
        assert_eq!(session_owner_rest_base_url(&session), None);

        session.task.labels.insert(
            OWNER_REST_BASE_URL_LABEL.to_string(),
            "http://127.0.0.1:3001".to_string(),
        );
        assert_eq!(
            session_owner_rest_base_url(&session),
            Some("http://127.0.0.1:3001")
        );

        session
            .task
            .labels
            .insert(OWNER_REST_BASE_URL_LABEL.to_string(), "   ".to_string());
        assert_eq!(session_owner_rest_base_url(&session), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn owner_rest_base_url_ignores_qemu_guest_gateway_from_host_loopback() {
        let current = url::Url::parse("http://127.0.0.1:36355/").unwrap();
        let owner = url::Url::parse("http://10.0.2.2:36355/").unwrap();

        assert!(owner_rest_base_url_is_guest_only_from_host(
            &current, &owner
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn owner_rest_base_url_allows_qemu_gateway_when_current_target_is_guest_gateway() {
        let current = url::Url::parse("http://10.0.2.2:36355/").unwrap();
        let owner = url::Url::parse("http://10.0.2.2:36355/").unwrap();

        assert!(!owner_rest_base_url_is_guest_only_from_host(
            &current, &owner
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn owner_rest_base_url_allows_normal_remote_owner_from_host_loopback() {
        let current = url::Url::parse("http://127.0.0.1:36355/").unwrap();
        let owner = url::Url::parse("http://192.0.2.10:36355/").unwrap();

        assert!(!owner_rest_base_url_is_guest_only_from_host(
            &current, &owner
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn format_session_logs_prints_each_entry_with_timestamp_and_level() {
        let response = SessionLogsResponse {
            items: vec![
                LogEntry {
                    level: LogLevel::Info,
                    message: "boot complete".to_string(),
                    ts: chrono::Utc.timestamp_opt(1_700_000_001, 0).unwrap(),
                },
                LogEntry {
                    level: LogLevel::Warn,
                    message: "model retry".to_string(),
                    ts: chrono::Utc.timestamp_opt(1_700_000_002, 0).unwrap(),
                },
            ],
            next_page: None,
        };

        let rendered = format_session_logs(&response);

        // Each message must appear.
        assert!(rendered.contains("boot complete"));
        assert!(rendered.contains("model retry"));

        // Timestamp + level must appear (this is what was missing — previously
        // empty for live sessions because messages were the only field shown
        // and the formatter was effectively unused).
        assert!(rendered.contains("INFO"));
        assert!(rendered.contains("WARN"));
        assert!(rendered.contains("2023-11-14"));

        // One line per entry plus a trailing newline.
        assert_eq!(rendered.lines().count(), 2);
        assert!(rendered.ends_with('\n'));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn format_session_logs_is_empty_for_empty_response() {
        let response = SessionLogsResponse {
            items: vec![],
            next_page: None,
        };
        assert!(format_session_logs(&response).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn format_session_participants_lists_the_roster_then_each_attachment() {
        let attachment =
            |id: &str, role, relayed, launch_terminal| ah_rest_api_contract::SessionAttachment {
                attachment_id: id.to_string(),
                role,
                relayed,
                launch_terminal,
                connected_at: chrono::Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
            };
        let response = SessionParticipantsResponse {
            session_id: "s".to_string(),
            participants: ah_rest_api_contract::SessionRoster::default().with_owner().participants,
            attachments: vec![
                attachment("launch-terminal", AttachmentRole::Driver, false, true),
                attachment("a1", AttachmentRole::Viewer, true, false),
                attachment("a2", AttachmentRole::Driver, false, false),
            ],
        };
        assert_eq!(
            format_session_participants(&response),
            "owner\tOwner\tActive\tOwner\n\
             attachment\tlaunch-terminal\tdriver\tlaunch-terminal\tsince 2023-11-14T22:13:20+00:00\n\
             attachment\ta1\tviewer\tthrough-server\tsince 2023-11-14T22:13:20+00:00\n\
             attachment\ta2\tdriver\tlocal\tsince 2023-11-14T22:13:20+00:00\n"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_empty_snapshot_list_says_why_it_is_empty() {
        let mut response = ListSessionFsSnapshotsResponse {
            snapshots: Vec::new(),
            total: 0,
            footprint: Default::default(),
            snapshots_disabled: true,
        };
        assert_eq!(
            empty_snapshots_note(&response, None),
            Some("no snapshots: filesystem snapshots are disabled for this session")
        );
        response.snapshots_disabled = false;
        assert_eq!(
            empty_snapshots_note(&response, None),
            Some("no snapshots recorded yet")
        );
        assert_eq!(
            empty_snapshots_note(&response, Some(true)),
            Some("no branchable snapshots recorded yet")
        );
    }

    /// `ah session logs --follow --json` is accepted and streams NDJSON: one
    /// `LogEntry` object per line — the record the non-follow `--json` lists
    /// under `items` — with the follower's de-duplication and `since` cursor
    /// behaving as they do for text.
    #[test]
    #[serial_test::parallel(env)]
    fn follow_session_logs_json_streams_one_items_record_per_line() {
        let entries = vec![
            LogEntry {
                level: LogLevel::Info,
                message: "boot complete".to_string(),
                ts: chrono::Utc.timestamp_opt(1_700_000_001, 0).unwrap(),
            },
            LogEntry {
                level: LogLevel::Warn,
                // A newline and quotes inside the message must not break the
                // one-object-per-line framing.
                message: "model \"retry\"\nsecond line".to_string(),
                ts: chrono::Utc.timestamp_opt(1_700_000_002, 0).unwrap(),
            },
            LogEntry {
                level: LogLevel::Error,
                message: "gave up".to_string(),
                ts: chrono::Utc.timestamp_opt(1_700_000_003, 0).unwrap(),
            },
        ];
        let mut seen = BTreeSet::new();
        let mut since = None;
        let mut out = Vec::new();
        // Two polls whose pages overlap on the second entry, as `since`-based
        // polling produces: the overlap prints once.
        write_followed_log_entries(&mut out, true, entries[..2].to_vec(), &mut seen, &mut since)
            .unwrap();
        write_followed_log_entries(&mut out, true, entries[1..].to_vec(), &mut seen, &mut since)
            .unwrap();

        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), entries.len(), "one line per entry:\n{text}");
        let batch = serde_json::to_value(SessionLogsResponse {
            items: entries.clone(),
            next_page: None,
        })
        .unwrap();
        for (line, item) in lines.iter().zip(batch["items"].as_array().unwrap()) {
            let record: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("not one JSON object: {line}: {e}"));
            assert_eq!(&record, item);
        }
        assert_eq!(since, Some(entries[2].ts));
    }

    /// Without `--json`, `--follow` prints exactly the lines `ah session logs`
    /// prints for the same entries.
    #[test]
    #[serial_test::parallel(env)]
    fn follow_session_logs_text_prints_the_batch_lines() {
        let response = SessionLogsResponse {
            items: vec![
                LogEntry {
                    level: LogLevel::Info,
                    message: "boot complete".to_string(),
                    ts: chrono::Utc.timestamp_opt(1_700_000_001, 0).unwrap(),
                },
                LogEntry {
                    level: LogLevel::Warn,
                    message: "model retry".to_string(),
                    ts: chrono::Utc.timestamp_opt(1_700_000_002, 0).unwrap(),
                },
            ],
            next_page: None,
        };
        let mut out = Vec::new();
        write_followed_log_entries(
            &mut out,
            false,
            response.items.clone(),
            &mut BTreeSet::new(),
            &mut None,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format_session_logs(&response)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn format_session_timeline_surfaces_moments_and_snapshots() {
        let response = SessionTimelineResponse {
            session_id: "demo-repo/feature".to_string(),
            duration_sec: 12.5,
            current_time: 7.0,
            recording: None,
            moments: vec![
                SessionMoment {
                    id: "moment-1".to_string(),
                    ts: 0.0,
                    label: "session start".to_string(),
                    kind: "event".to_string(),
                    type_: "lifecycle".to_string(),
                    description: Some("agent launched".to_string()),
                    fs_snapshot_id: None,
                    snapshot_id: None,
                    event_index: Some(0),
                    event_timestamp: Some(1_700_000_000),
                },
                SessionMoment {
                    id: "moment-2".to_string(),
                    ts: 6.5,
                    label: "first edit".to_string(),
                    kind: "user".to_string(),
                    type_: "checkpoint".to_string(),
                    description: None,
                    fs_snapshot_id: Some("snap-1".to_string()),
                    snapshot_id: None,
                    event_index: Some(7),
                    event_timestamp: Some(1_700_000_006),
                },
            ],
            fs_snapshots: vec![SessionFsSnapshot {
                id: "snap-1".to_string(),
                ts: 6.5,
                label: "auto".to_string(),
                provider: "agentharborfs".to_string(),
                snapshot: SessionFsSnapshotRef {
                    id: "snap-1".to_string(),
                    content_id: "ah1s:abc".to_string(),
                    mount: None,
                    size_bytes: 4096,
                    created_at: chrono::Utc.timestamp_opt(1_700_000_006, 0).unwrap(),
                },
                nominal_bytes: 4096,
                reclaimable_bytes: None,
                reportability: "nominalOnly".to_string(),
                pinned: false,
                pinned_reason: None,
                branchable: true,
                used_in_branches: vec![],
                description: None,
                kind: Some("snapshot".to_string()),
                moment_id: Some("moment-2".to_string()),
                event_index: None,
                event_timestamp: None,
            }],
        };

        let rendered = format_session_timeline(&response);

        // Session id and duration header (the bug: previously only id + counts
        // were shown — moments and snapshots themselves were hidden).
        assert!(rendered.contains("demo-repo/feature"));
        assert!(rendered.contains("12.5"));
        assert!(rendered.contains("7.0"));

        // Every moment surfaces its label, kind, type, and description.
        assert!(rendered.contains("session start"));
        assert!(rendered.contains("agent launched"));
        assert!(rendered.contains("lifecycle"));
        assert!(rendered.contains("first edit"));
        assert!(rendered.contains("checkpoint"));

        // The fs-snapshot link from the second moment is visible.
        assert!(rendered.contains("snap-1"));

        // Snapshot label, provider, size and branchability surface.
        assert!(rendered.contains("auto"));
        assert!(rendered.contains("agentharborfs"));
        assert!(rendered.contains("4096"));
        assert!(rendered.contains("branchable=true"));

        // The summary line still exists (counts are informative even with
        // detail expanded).
        assert!(rendered.contains("Moments (2)"));
        assert!(rendered.contains("Filesystem snapshots (1)"));
    }

    /// Higher-layer Issue B parity test (schema-coverage flavor).
    ///
    /// The hand-written assertions above pin specific fields. This test goes
    /// further: it serializes a fully-populated `Session` via serde (the
    /// same path the REST server uses to emit
    /// `GET /api/v1/sessions/{id}`), then walks every leaf value in the
    /// resulting JSON tree and asserts each *user-meaningful* leaf appears
    /// in the formatter's stdout. If the wire type gains a new field, the
    /// test fails until either the formatter is updated or the field is
    /// added to `OMITTED_PARITY_LEAVES` with a justification.
    ///
    /// The omit-list pins the deliberate exceptions: structural fields
    /// (`count: 1` already shows via the agent line, snapshot-provider
    /// strings are aliased, etc.) and fields whose value is identical to
    /// another asserted field. The list is checked against the leaf
    /// JSON-pointer path AND the leaf value to keep the policy explicit.
    #[test]
    #[serial_test::parallel(env)]
    fn format_session_detail_surfaces_every_rest_leaf_value() {
        let session = sample_session();
        let json = serde_json::to_value(&session).expect("Session serializes");
        let rendered = format_session_detail(&session).to_ascii_lowercase();

        // `(json-pointer, expected-value-or-None)`. None means "any value
        // at that path is intrinsically not surfaced by the human-readable
        // formatter and is OK to skip." Each entry must carry a reason.
        const OMITTED_PARITY_LEAVES: &[(&str, &str)] = &[
            // Numeric counts and lengths are already implied by the rendered
            // collection (e.g. agent count=1 shows as "(model: …, count: 1)"
            // and the formatter prefixes "Moments (N)" so the value `1` is
            // not also separately asserted as a free-standing leaf).
            (
                "/agent/count",
                "structural numeric; surfaces via agent line",
            ),
            // Status enum serializes as a string. Issue B already asserts
            // "running" appears; the serde value matches, so the omit-list
            // only documents that fact.
            ("/status", "asserted via lower-case 'running'"),
            // The flag renders as the shared awaiting-input phrase when true
            // (`Input:     awaiting input`) and as no line at all when
            // false, exactly as `ah session list` prints no column; the
            // literal `false` is not user-facing text.
            (
                "/awaiting_input",
                "false renders as the absence of the Input: line",
            ),
        ];

        let mut missing = Vec::new();
        walk_leaves(&json, String::new(), &mut |path, value| {
            // Skip null / empty containers — they don't have user-visible
            // content even at the REST layer.
            let value_str = match value {
                serde_json::Value::Null => return,
                serde_json::Value::String(s) if s.is_empty() => return,
                serde_json::Value::Array(arr) if arr.is_empty() => return,
                serde_json::Value::Object(obj) if obj.is_empty() => return,
                serde_json::Value::Bool(b) => b.to_string(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::String(s) => s.clone(),
                _ => return,
            };
            if OMITTED_PARITY_LEAVES.iter().any(|(p, _)| *p == path) {
                return;
            }
            // RFC 3339 timestamps have two equivalent forms: serde emits
            // `Z` for UTC ("2023-11-14T22:13:20Z"), chrono's
            // `Display`/`to_rfc3339` emits `+00:00`. Accept either by
            // matching only on the timestamp prefix up to the second.
            //
            // The suffix set must cover BOTH wire spellings this schema uses.
            // `Session` carries no `rename_all`, so `started_at`/`ended_at`
            // serialize snake_case while `created_at`/`updated_at` carry an
            // explicit `#[serde(rename = "createdAt"/"updatedAt")]`. Matching
            // only `_at` silently left the camelCase pair un-normalized, so
            // they were compared as raw `...Z` against the formatter's
            // `+00:00` rendering and reported as "missing" even though they
            // were on screen.
            let is_timestamp = path.ends_with("_at")
                || path.ends_with("At")
                || path.ends_with("/ts")
                || path.ends_with("/event_timestamp");
            let needle = if is_timestamp {
                // "2023-11-14T22:13:20" — drop the trailing timezone
                // designator. Both `Z` and `+00:00` start at the same
                // index after the seconds field.
                value_str
                    .split_once('Z')
                    .or_else(|| value_str.split_once('+'))
                    .map(|(prefix, _)| prefix.to_string())
                    .unwrap_or(value_str.clone())
            } else {
                value_str.clone()
            };
            if !rendered.contains(&needle.to_ascii_lowercase()) {
                missing.push(format!("{} = {:?}", path, value));
            }
        });

        assert!(
            missing.is_empty(),
            "format_session_detail did not surface every REST schema leaf; \
             missing:\n  {}\nrendered:\n{}",
            missing.join("\n  "),
            rendered
        );
    }

    /// Walk every JSON leaf via JSON-Pointer-style paths, invoking `f` for
    /// each scalar or empty value.
    fn walk_leaves<F: FnMut(&str, &serde_json::Value)>(
        value: &serde_json::Value,
        path: String,
        f: &mut F,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    walk_leaves(v, format!("{path}/{k}"), f);
                }
            }
            serde_json::Value::Array(arr) => {
                for (i, v) in arr.iter().enumerate() {
                    walk_leaves(v, format!("{path}/{i}"), f);
                }
            }
            scalar => f(&path, scalar),
        }
    }

    // ----------------------------------------------------------------------
    // Milestone M2: `ah session children` / `ah session tree`.
    // ----------------------------------------------------------------------

    /// A session in the list, with the parentage and status a case needs.
    ///
    /// Built from [`sample_session`] so the fixture is the real REST contract
    /// struct and a schema change breaks the test rather than sliding past it.
    fn child_of(id: &str, parents: &[&str], status: SessionStatus) -> Session {
        Session {
            id: id.to_string(),
            status,
            parent_session_ids: parents.iter().map(|parent| parent.to_string()).collect(),
            ..sample_session()
        }
    }

    /// `ah session list` folds a sub-session under its listed parent
    /// (`specs/CLI/session.md` § "ah session list"): children follow their
    /// parent in the page's order, a grandchild one level deeper, a merge node
    /// under its first listed parent, and a session whose parent is not on the
    /// page at its own place at top level. A cycle is entered once, and no
    /// session is dropped or printed twice. The printed row is the unchanged
    /// row behind two spaces per level.
    #[test]
    #[serial_test::parallel(env)]
    fn session_list_folds_sub_sessions_under_their_listed_parent() {
        use SessionStatus::Completed;
        let page = [
            child_of("late-child", &["root"], Completed),
            child_of("root", &[], Completed),
            child_of("orphan", &["not-on-this-page"], Completed),
            child_of("grandchild", &["early-child"], Completed),
            child_of("early-child", &["root"], Completed),
            child_of(
                "merge",
                &["not-on-this-page", "other-root", "root"],
                Completed,
            ),
            child_of("other-root", &[], Completed),
            child_of("self", &["self"], Completed),
            child_of("cycle-a", &["cycle-b"], Completed),
            child_of("cycle-b", &["cycle-a"], Completed),
        ];
        let folded: Vec<(usize, &str)> = fold_session_list(&page)
            .into_iter()
            .map(|(depth, session)| (depth, session.id.as_str()))
            .collect();
        assert_eq!(
            folded,
            [
                (0, "root"),
                (1, "late-child"),
                (1, "early-child"),
                (2, "grandchild"),
                (0, "orphan"),
                (0, "other-root"),
                (1, "merge"),
                (0, "self"),
                (0, "cycle-a"),
                (1, "cycle-b"),
            ]
        );
        assert!(fold_session_list(&[]).is_empty());

        // The printed lines: the unchanged row behind two spaces per level, so
        // whitespace splitting reads the same fields at any depth.
        let listed: Vec<&str> = page.iter().map(|session| session.id.as_str()).collect();
        let lines = session_list_lines(&page);
        assert_eq!(lines.len(), page.len(), "{lines:#?}");
        let row = format_session_list_row(&page[3], &listed, HandleForm::Short);
        assert_eq!(
            lines[3],
            format!("    {row}"),
            "the grandchild, two levels deep"
        );
        assert_eq!(
            lines[0],
            format_session_list_row(&page[1], &listed, HandleForm::Short)
        );
        assert_eq!(
            lines[3].split_whitespace().collect::<Vec<_>>(),
            row.split_whitespace().collect::<Vec<_>>()
        );
        assert_eq!(lines[3].trim_start().split('\t').next(), Some("grandchild"));
    }

    /// A session that is a *branch* of `parent` — the other DAG — and no child
    /// of it.
    fn branch_of(id: &str, parent: &str) -> Session {
        Session {
            id: id.to_string(),
            // The branch edge, and ONLY the branch edge: this is the row
            // `ah session branches` selects on
            // (`handlers/sessions.rs::list_session_branches` filters on
            // `forked_from.parent_session_id`).
            forked_from: Some(SessionForkPoint {
                parent_session_id: parent.to_string(),
                moment_id: None,
                snapshot: SnapshotReference {
                    kind: "snapshot".to_string(),
                    id: "snap-1".to_string(),
                    content_id: "ah1s:fixture".to_string(),
                },
                branch_id: Some("branch-1".to_string()),
            }),
            parent_session_ids: Vec::new(),
            ..sample_session()
        }
    }

    /// The resolver behind `children` derives its rows from
    /// `parent_session_ids`, and a session with branches but no children yields
    /// an empty list.
    ///
    /// ## Why both halves are one test
    ///
    /// The defect this closes is not "children are missing"; it is that two
    /// different DAGs were spoken of as one. `ah session branches` — "List
    /// child branches in the session DAG" — lists timeline FORKS, and a
    /// supervising agent that ran it looking for a fan-out read an empty list
    /// as "nothing was spawned". A resolver that answered the branch DAG would
    /// reproduce that confusion in the data instead of the help text, and a
    /// test that only checked "three children come back" would not notice.
    ///
    /// So the fixture holds both edges at once: one session parented to the
    /// run (`parentSessionIds`), one session FORKED from it
    /// (`forkedFrom.parentSessionId`). The first must appear and the second
    /// must not.
    ///
    /// @tag ah-cli
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/CLI/session.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_children_projection_reads_parentage_not_the_branch_dag() {
        let sessions = vec![
            child_of("run", &[], SessionStatus::Running),
            child_of("run.security", &["run"], SessionStatus::Running),
            branch_of("run-fork", "run"),
        ];

        let rows = resolve_session_children(&sessions, "run", false, None)
            .expect("an acyclic fixture resolves");
        assert_eq!(
            rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            vec!["run.security"],
            "children must come from parentSessionIds, and a timeline fork is \
             not a child: {rows:#?}"
        );
        assert_eq!(rows[0].depth, 1);
        assert_eq!(rows[0].parents, vec!["run".to_string()]);

        // The converse, with the same scaffolding minus the parented row: a
        // session with branches and no children yields an EMPTY list rather
        // than its forks.
        let only_branches = vec![
            child_of("run", &[], SessionStatus::Running),
            branch_of("run-fork", "run"),
        ];
        assert!(
            resolve_session_children(&only_branches, "run", true, None)
                .expect("an acyclic fixture resolves")
                .is_empty(),
            "a session with branches but no children has no children"
        );
    }

    /// A parentage cycle, however it arose, yields an error rather than an
    /// unbounded walk.
    ///
    /// ## Why a cycle is tested rather than argued away
    ///
    /// Nothing is supposed to write one: `parent_session_ids` records the
    /// spawner, and a session cannot spawn its own ancestor. But "supposed to"
    /// is the whole class — a restored backup, a derived child id that collided
    /// with its parent's, a projection merge that wrote the wrong column. The
    /// cost of trusting the ledger is the one failure an agent caller cannot
    /// tell from a slow answer: a command that never returns. So the walk
    /// carries its own path set and refuses.
    ///
    /// The second half is the case a naive "have I seen this node?" guard gets
    /// WRONG in the opposite direction: a diamond. `parent_session_ids` is
    /// plural precisely so a merge node can name several spawners
    /// (`SpawnParentage::SpawnedBy`), so reaching one node by two paths is
    /// ordinary and must not be reported as a cycle — nor emitted twice.
    ///
    /// @tag ah-cli
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/CLI/session.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_tree_terminates_on_a_cycle() {
        // root -> a -> b -> a. Reachable only by the recursive walk, which is
        // the walk that could run forever.
        let cyclic = vec![
            child_of("root", &[], SessionStatus::Running),
            child_of("a", &["root", "b"], SessionStatus::Running),
            child_of("b", &["a"], SessionStatus::Running),
        ];
        let error = resolve_session_children(&cyclic, "root", true, None)
            .expect_err("a parentage cycle must be refused, not walked");
        let message = format!("{error:#}");
        assert!(
            message.contains("parentage cycle") && message.contains('a'),
            "the error must name the cycle and the session it closes on: {message}"
        );

        // A one-node cycle: a session recorded as its own spawner.
        let self_parented = vec![child_of("root", &["root"], SessionStatus::Running)];
        assert!(
            resolve_session_children(&self_parented, "root", true, None).is_err(),
            "a session that names itself as its spawner is a cycle too"
        );

        // A DIAMOND is not a cycle: root spawns a and b, and c names both.
        // Emitted once, at the depth it was first reached.
        let diamond = vec![
            child_of("root", &[], SessionStatus::Running),
            child_of("a", &["root"], SessionStatus::Running),
            child_of("b", &["root"], SessionStatus::Running),
            child_of("c", &["a", "b"], SessionStatus::Completed),
        ];
        let rows = resolve_session_children(&diamond, "root", true, None)
            .expect("a merge node is not a cycle");
        assert_eq!(
            rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "c", "b"],
            "a merge node appears exactly once: {rows:#?}"
        );
        assert_eq!(
            rows.iter().find(|row| row.id == "c").map(|row| row.depth),
            Some(2)
        );

        // And `--max-depth` bounds the walk without needing a cycle to stop it.
        let bounded = resolve_session_children(&diamond, "root", true, Some(1))
            .expect("a bounded walk resolves");
        assert_eq!(
            bounded.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"],
            "--max-depth 1 is the direct children: {bounded:#?}"
        );
    }

    /// `show`'s child-count line distinguishes zero from unknown.
    ///
    /// A count the command could not compute must not render as `0`: that is
    /// the confident wrong answer in miniature, and it is the exact shape this
    /// milestone exists to remove.
    ///
    /// @tag ah-cli
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/CLI/session.md
    #[test]
    #[serial_test::parallel(env)]
    fn a_child_count_that_could_not_be_computed_is_not_zero() {
        assert!(format_session_child_count("run", Some(0)).contains("Children:  0"));
        assert!(format_session_child_count("run", Some(3)).contains("Children:  3"));
        let unknown = format_session_child_count("run", None);
        assert!(unknown.contains("unknown"), "{unknown}");
        assert!(!unknown.contains('0'), "{unknown}");
    }
}

/// `--top-up <level>=<delta>` on `ah session resume` (Spend Circuit-Breakers
/// M5 round D): clap takes it repeated, only beside `--approve-budget`, and
/// the request carries one explicit top-up per level and unit. No server is
/// involved: what is tested is the argv the operator types and the request it
/// becomes before anything is sent.
#[cfg(test)]
mod top_up_flag_tests {
    use super::*;
    use ah_rest_api_contract::{BudgetAncestorLevel, BudgetTopUpUnit};
    use clap::FromArgMatches;

    fn resume_args(argv: &[&str]) -> Result<SessionResumeArgs> {
        let mut full = vec!["resume"];
        full.extend_from_slice(argv);
        let matches = SessionResumeArgs::augment_args(clap::Command::new("resume"))
            .try_get_matches_from(full)?;
        Ok(SessionResumeArgs::from_arg_matches(&matches)?)
    }

    fn request_of(argv: &[&str]) -> Result<ah_rest_api_contract::ApproveBudgetRequest> {
        let args = resume_args(argv)?;
        budget_approval_request(
            args.approve_budget.as_deref().expect("--approve-budget"),
            &args.top_up,
            args.reason.clone(),
        )
    }

    #[test]
    fn every_ancestor_level_is_topped_up_explicitly() {
        let request = request_of(&[
            "s-1",
            "--approve-budget",
            "+$50",
            "--top-up",
            "campaign=+$50",
            "--top-up",
            "role=+$5",
            "--top-up",
            "department=+12.50usd",
            "--top-up",
            "org=+2M-tokens",
        ])
        .expect("parses");
        assert_eq!(request.amount, 50_000_000);
        let top_ups: Vec<_> = request
            .top_ups
            .iter()
            .map(|top_up| (top_up.level, top_up.unit, top_up.amount))
            .collect();
        assert_eq!(
            top_ups,
            vec![
                (
                    BudgetAncestorLevel::Campaign,
                    BudgetTopUpUnit::Usd,
                    50_000_000
                ),
                (BudgetAncestorLevel::Role, BudgetTopUpUnit::Usd, 5_000_000),
                (
                    BudgetAncestorLevel::Department,
                    BudgetTopUpUnit::Usd,
                    12_500_000
                ),
                (BudgetAncestorLevel::Org, BudgetTopUpUnit::Tokens, 2_000_000),
            ]
        );
        // Without --top-up the request carries none, as before.
        assert!(
            request_of(&["s-1", "--approve-budget", "+$50"])
                .expect("parses")
                .top_ups
                .is_empty()
        );
    }

    /// Round D's test, updated for round D2: `branch=+$5` (a narrower
    /// level) and `org=$150` (an absolute ceiling) were refusals in round D
    /// and are now valid flags (`absolute_top_ups_are_parsed_as_new_ceilings`).
    /// The refusals below are round D's otherwise, with an absolute token
    /// ceiling in place of `org=$150` as the refused delta.
    #[test]
    fn a_bad_level_a_bad_delta_or_a_duplicate_is_refused_before_sending() {
        let refused = |argv: &[&str]| {
            format!(
                "{:#}",
                request_of(argv).expect_err("refused before sending")
            )
        };
        let bad_level = refused(&["s-1", "--approve-budget", "+$5", "--top-up", "team=+$5"]);
        assert!(
            bad_level.contains("branch, campaign, role, department or org"),
            "{bad_level}"
        );
        let no_level = refused(&["s-1", "--approve-budget", "+$5", "--top-up", "+$5"]);
        assert!(no_level.contains("<level>=<delta>"), "{no_level}");
        let bad_delta = refused(&[
            "s-1",
            "--approve-budget",
            "+$5",
            "--top-up",
            "org=2M-tokens",
        ]);
        assert!(
            bad_delta.contains("its delta is") && bad_delta.contains("to raise a token ceiling"),
            "{bad_delta}"
        );
        let bad_unit = refused(&["s-1", "--approve-budget", "+$5", "--top-up", "org=+5eur"]);
        assert!(
            bad_unit.contains("its delta is") && bad_unit.contains("$150 or 150usd to set it"),
            "{bad_unit}"
        );
        let duplicate = refused(&[
            "s-1",
            "--approve-budget",
            "+$5",
            "--top-up",
            "org=+$5",
            "--top-up",
            "org=+$7",
        ]);
        assert!(
            duplicate.contains("org level is topped up twice in usd"),
            "{duplicate}"
        );
        // One amount per level and unit: an addition and a new ceiling of
        // one level in one unit are two top-ups of it.
        let mixed = refused(&[
            "s-1",
            "--approve-budget",
            "+$5",
            "--top-up",
            "org=+$5",
            "--top-up",
            "org=$150",
        ]);
        assert!(
            mixed.contains("org level is topped up twice in usd"),
            "{mixed}"
        );
        // A level may be topped up once in each unit.
        assert_eq!(
            request_of(&[
                "s-1",
                "--approve-budget",
                "+$5",
                "--top-up",
                "org=+$5",
                "--top-up",
                "org=+1M-tokens",
            ])
            .expect("two units")
            .top_ups
            .len(),
            2
        );
    }

    /// Round D2: `--top-up` takes `--approve-budget`'s whole grammar, so
    /// `$X` or `Xusd` is a new USD ceiling of the level (`mode: set` in the
    /// request), and the branch is a level. An absolute token ceiling is
    /// refused, as `--approve-budget` refuses one.
    #[test]
    fn absolute_top_ups_are_parsed_as_new_ceilings() {
        use ah_rest_api_contract::BudgetTopUpMode;
        let request = request_of(&[
            "s-1",
            "--approve-budget",
            "$150",
            "--top-up",
            "org=$10.05",
            "--top-up",
            "campaign=12.5usd",
            "--top-up",
            "branch=+$1",
        ])
        .expect("parses");
        assert_eq!(
            (request.mode, request.amount),
            (BudgetTopUpMode::Set, 150_000_000)
        );
        let top_ups: Vec<_> = request
            .top_ups
            .iter()
            .map(|top_up| (top_up.level, top_up.unit, top_up.mode, top_up.amount))
            .collect();
        assert_eq!(
            top_ups,
            vec![
                (
                    BudgetAncestorLevel::Org,
                    BudgetTopUpUnit::Usd,
                    BudgetTopUpMode::Set,
                    10_050_000
                ),
                (
                    BudgetAncestorLevel::Campaign,
                    BudgetTopUpUnit::Usd,
                    BudgetTopUpMode::Set,
                    12_500_000
                ),
                (
                    BudgetAncestorLevel::Branch,
                    BudgetTopUpUnit::Usd,
                    BudgetTopUpMode::Add,
                    1_000_000
                ),
            ]
        );
        for bad in ["org=2M-tokens", "org=$0", "org=$1.0000001"] {
            let error = request_of(&["s-1", "--approve-budget", "+$5", "--top-up", bad])
                .expect_err("refused before sending");
            assert!(
                format!("{error:#}").contains("its delta is"),
                "{bad}: {error:#}"
            );
        }
    }

    #[test]
    fn a_top_up_needs_an_approval() {
        let error = resume_args(&["s-1", "--top-up", "org=+$5"])
            .err()
            .expect("--top-up alone is refused by clap");
        assert!(
            format!("{error:#}").contains("--approve-budget"),
            "{error:#}"
        );
    }
}

/// `ah session resume <id> --approve-budget <delta>` against a real REST
/// server (Spend Circuit-Breakers M5, Verification
/// `test_ah_session_resume_approve_budget_enforces_org_envelope_and_resumes`).
///
/// No mocks. The server is the production `ah-rest-server` over its SQLite
/// database (read-only dependencies: no executor, so no agent process runs
/// and nothing has to be woken); the CLI runs its own command handler
/// against it with per-user API keys; the spend ledger is the server's own
/// database; the turn that "succeeds next" is the production turn gate
/// (`ah_spend_gate::SpendGate::admit`) over that ledger, as the proxy holds
/// it for the session. The trip reaches the server as the event the
/// session's recorder writes from the proxy's breaker signal, through the
/// session store, which is the seam the server tests use.
#[cfg(test)]
mod approve_budget_tests {
    use super::*;
    use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
    use ah_domain_types::{AgentChoice, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
        RuntimeType, SessionBudgetCircuitBreakerTrippedEvent, SessionEvent, SessionStatus,
    };
    use clap::FromArgMatches;
    use std::collections::HashMap;
    use std::sync::Arc;

    const OWNER_KEY: &str = "owner-key-m5b";
    const LEAD_KEY: &str = "lead-key-m5b";
    const MARIA_KEY: &str = "maria-key-m5b";
    const LEAD_ACCOUNT: &str = "44444444-4444-4444-8444-444444444444";
    const MARIA_ACCOUNT: &str = "55555555-5555-4555-8555-555555555555";
    /// The campaign's `per_campaign_usd` cap: $10.00.
    const CAP: u64 = 10_000_000;
    /// What the campaign spent when it tripped: $10.04.
    const SPENT: u64 = 10_040_000;

    /// A team lead with a $30 envelope and a product owner with $500, both
    /// holding `spend.approve`, the lead first in the chain.
    fn org() -> serde_json::Value {
        serde_json::json!({ "org": {
            "roles": [
                { "id": "team-lead", "grants": ["spend.approve", "task.create"] },
                { "id": "product-owner", "grants": ["spend.approve", "task.create"] }
            ],
            "people": [
                { "id": "lee", "roles": ["team-lead"], "ah-user-ids": [LEAD_ACCOUNT] },
                { "id": "maria", "roles": ["product-owner"], "ah-user-ids": [MARIA_ACCOUNT] }
            ],
            "escalation": { "spend.approve": ["team-lead", "product-owner"] },
            "spend": {
                "team-lead": { "monthly-usd": 30 },
                "product-owner": { "monthly-usd": 500 }
            }
        } })
    }

    fn task_request(workspace: &std::path::Path) -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "a campaign that trips its spend ceiling".to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            working_copy_mode: Some("in_place".to_string()),
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extensions: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        }
    }

    /// `ah session resume <argv…>` against `base_url`, through the command
    /// handler `ah` dispatches to.
    async fn ah_session_resume(base_url: &str, argv: &[&str]) -> Result<()> {
        let mut full = vec!["resume"];
        full.extend_from_slice(argv);
        let matches = SessionResumeArgs::augment_args(clap::Command::new("resume"))
            .try_get_matches_from(full)?;
        let mut args = SessionResumeArgs::from_arg_matches(&matches)?;
        args.rest.api_base_url = Some(base_url.to_string());
        let config: Config = serde_json::from_value(serde_json::json!({}))?;
        handle_session_command(SessionCommands::Resume(args), &config, false, None, None).await
    }

    async fn status(
        store: &Arc<dyn ah_rest_server::models::SessionStore>,
        session_id: &str,
    ) -> SessionStatus {
        store
            .get_session(session_id)
            .await
            .expect("the session reads")
            .expect("the session exists")
            .session
            .status
    }

    async fn wait_for(
        store: &Arc<dyn ah_rest_server::models::SessionStore>,
        session_id: &str,
        wanted: SessionStatus,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let now = status(store, session_id).await;
            if now == wanted {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "session {session_id} is {now}, not {wanted}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The audit rows: `(person, user, delta microdollars, scope kind,
    /// scope id, window, window id, reason)`.
    async fn audit_rows(
        db: &ah_local_db::Database,
    ) -> Vec<(
        Option<String>,
        Option<String>,
        Option<i64>,
        String,
        String,
        String,
        String,
        Option<String>,
    )> {
        sqlx::query_as(
            "SELECT approved_by_person_id, approved_by_user_id, delta_microdollars, scope_kind, \
             scope_id, window_kind, window_id, reason FROM spend_budget_overrides",
        )
        .fetch_all(db.pool())
        .await
        .expect("the audit rows read")
    }

    /// Run on `ah`'s own main-thread stack and a runtime whose workers have
    /// the entrypoint's stack, as `ah` itself runs: the in-process server's
    /// request handling and the CLI handler together overflow the default
    /// test-thread stack in a debug build (`ah_core::async_entrypoint`).
    #[test]
    #[serial_test::parallel(env)]
    fn test_ah_session_resume_approve_budget_enforces_org_envelope_and_resumes()
    -> anyhow::Result<()> {
        crate::on_ah_main_stack(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
                .enable_all()
                .build()?
                .block_on(Box::pin(approve_budget_enforces_org_envelope_and_resumes()))
        })
    }

    async fn approve_budget_enforces_org_envelope_and_resumes() -> anyhow::Result<()> {
        use ah_llm_cost::{SpendEnforcerPolicy, SpendLimit, TurnAdmission, TurnRequest};
        let temp = tempfile::tempdir()?;
        let db_path = temp.path().join("rest.sqlite");
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            database_path: db_path.to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            api_key: Some(OWNER_KEY.to_string()),
            api_keys: Some(HashMap::from([
                (LEAD_KEY.to_string(), LEAD_ACCOUNT.to_string()),
                (MARIA_KEY.to_string(), MARIA_ACCOUNT.to_string()),
            ])),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await?;
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let store = Arc::clone(&state.session_store);
        let server = ah_rest_server::Server::with_state(config, state).await?;
        let bound = server.bind().await?;
        let base_url = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });

        let db =
            ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
                .await?;
        let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        ah_local_db::ConfigFragmentsStore::for_database(&db)
            .upsert_fragment(
                &org_id,
                &ah_local_db::NewConfigFragment {
                    scope: ah_local_db::FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "m5b-org".to_string(),
                    // The campaign's $10.00 cap is the server's policy too:
                    // a pause no current cap blocks is released, not refused
                    // (`specs/Spend-Circuit-Breakers.md` § "Release when no
                    // cap blocks").
                    document: {
                        let mut document = org();
                        document["spend"] = serde_json::json!({ "per_campaign_usd": 10 });
                        document
                    },
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await?;

        // A campaign whose session runs.
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let owner = ah_rest_client::RestClient::from_url(
            &base_url,
            ah_rest_client::AuthConfig::with_api_key(OWNER_KEY),
        )?;
        let created: CreateTaskResponse = owner.create_task(&task_request(&workspace)).await?;
        let task_id = created.task_id.clone();
        let session_id = created
            .session_ids
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;
        // The read-only server runs no executor: the session is moved to
        // `running` as an executor's launch writes it.
        let mut running = store
            .get_session(&session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("session {session_id} exists"))?;
        running.session.status = SessionStatus::Running;
        store.update_session(&session_id, &running).await?;
        wait_for(&store, &session_id, SessionStatus::Running).await;

        // The campaign spends $10.04 against its $10.00 cap, as the proxy
        // settles the turn, and the turn gate the proxy holds for the
        // session refuses its next turn.
        let scopes = ah_local_db::SpendTurnScopes {
            org_id: org_id.clone(),
            team_id: None,
            campaign_id: Some(task_id.clone()),
            session_id: session_id.clone(),
            role: "implementation".to_string(),
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        ah_local_db::SpendLedgerStore::new(db.pool())
            .record_turn(&ah_local_db::SpendTurn {
                scopes: scopes.clone(),
                request_id: "turn-1".to_string(),
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4-5".to_string(),
                credential_account: None,
                usage: ah_domain_types::spend::SpendTurnUsage {
                    uncached_input: 1_000,
                    output: 1_000,
                    ..Default::default()
                },
                cost_microdollars: Some(SPENT),
                recorded_at_ms: now_ms,
            })
            .await?;
        let gate = ah_spend_gate::SpendGate::new(
            db.pool().clone(),
            Arc::new(ah_llm_cost::PriceTable::builtin()?),
            SpendEnforcerPolicy::default(),
            vec![SpendLimit {
                scope_kind: SpendScopeKind::Campaign,
                scope_id: task_id.clone(),
                window: SpendWindowKind::PerCampaign,
                usd_microdollars: Some(CAP),
                tokens: None,
                soft_warn_percent: 80,
                hard_limit_percent: 100,
            }],
            scopes,
        );
        let next_turn = TurnRequest {
            model: "claude-sonnet-4-5",
            prompt_tokens: 1_000,
            on: None,
            subscription: None,
        };
        let admitted =
            |admission: &TurnAdmission| matches!(admission, TurnAdmission::Admitted { .. });
        let refused = gate.admit(&next_turn, chrono::Utc::now().timestamp_millis()).await?;
        assert!(
            !admitted(&refused),
            "over the cap the next turn is refused: {refused:?}"
        );

        // The recorder writes the trip; the server pauses the session.
        store
            .add_session_event(
                &session_id,
                SessionEvent::BudgetCircuitBreakerTripped(
                    SessionBudgetCircuitBreakerTrippedEvent::new(
                        "campaign",
                        "per_campaign",
                        "usd",
                        CAP,
                        SPENT,
                        100,
                        u64::try_from(now_ms)?,
                    ),
                ),
            )
            .await?;
        wait_for(&store, &session_id, SessionStatus::PausedByBudget).await;

        // Negative control: a plain resume refuses and names the flag, in the
        // CLI and on the server.
        let plain = ah_session_resume(&base_url, &[&session_id, "--api-key", MARIA_KEY]).await;
        let message = format!(
            "{:#}",
            plain.expect_err("a plain resume of a budget pause refuses")
        );
        assert!(message.contains("--approve-budget"), "{message}");
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()?
            .post(format!("{base_url}/api/v1/sessions/{session_id}/resume"))
            .header("Authorization", format!("ApiKey {OWNER_KEY}"))
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = response.json().await?;
        assert_eq!(body["error"], "session_paused_by_budget", "{body}");
        assert!(
            body["detail"].as_str().unwrap_or_default().contains("--approve-budget"),
            "{body}"
        );
        assert_eq!(
            status(&store, &session_id).await,
            SessionStatus::PausedByBudget
        );

        // The $30-envelope team lead cannot approve +$50: 403, nothing
        // written, still paused, still refused, the product owner named.
        let lead = ah_session_resume(
            &base_url,
            &[
                &session_id,
                "--approve-budget",
                "+$50",
                "--api-key",
                LEAD_KEY,
            ],
        )
        .await;
        let message = format!("{:#}", lead.expect_err("the $30 envelope refuses +$50"));
        assert!(message.contains("403"), "{message}");
        assert!(message.contains("spend_envelope_exceeded"), "{message}");
        assert!(
            message.contains("product-owner"),
            "the next role is named: {message}"
        );
        assert!(
            audit_rows(&db).await.is_empty(),
            "a refused approval writes no audit row"
        );
        assert_eq!(
            status(&store, &session_id).await,
            SessionStatus::PausedByBudget
        );
        let still = gate.admit(&next_turn, chrono::Utc::now().timestamp_millis()).await?;
        assert!(!admitted(&still), "{still:?}");

        // The $500-envelope product owner approves +$50 with a note.
        ah_session_resume(
            &base_url,
            &[
                &session_id,
                "--approve-budget",
                "+$50",
                "--reason",
                "one more review round",
                "--api-key",
                MARIA_KEY,
            ],
        )
        .await?;
        let rows = audit_rows(&db).await;
        assert_eq!(
            rows,
            vec![(
                Some("maria".to_string()),
                Some(MARIA_ACCOUNT.to_string()),
                Some(50_000_000),
                "campaign".to_string(),
                task_id.clone(),
                "per_campaign".to_string(),
                task_id.clone(),
                Some("one more review round".to_string()),
            )],
        );
        assert_eq!(
            ah_local_db::SpendLedgerStore::new(db.pool())
                .approved_usd_microdollars_since(
                    &org_id,
                    "maria",
                    SpendWindowKind::Monthly.window_start_ms(now_ms),
                )
                .await?,
            50_000_000,
            "the approval is counted in maria's envelope"
        );
        wait_for(&store, &session_id, SessionStatus::Running).await;
        let events = store.get_session_events(&session_id).await?;
        let approved = events
            .iter()
            .find_map(|event| match event {
                SessionEvent::BudgetOverrideApproved(approved) => Some(approved.clone()),
                _ => None,
            })
            .expect("the approval is in the timeline");
        assert_eq!(
            (approved.delta, approved.new_limit),
            (50_000_000, CAP + 50_000_000)
        );
        assert_eq!(approved.approved_by, b"maria".to_vec());
        assert!(
            events.iter().any(|event| matches!(event, SessionEvent::SessionResumed(_))),
            "the session is resumed in its timeline"
        );
        // The ceiling the gate weighs is now $60: the next turn is admitted.
        let next = gate.admit(&next_turn, chrono::Utc::now().timestamp_millis()).await?;
        assert!(
            admitted(&next),
            "after the approval the next turn runs: {next:?}"
        );

        serving.abort();
        let _ = serving.await;
        Ok(())
    }

    /// Round G1 (the operator's answer M5-1 (b) of 2026-11-24):
    /// `--top-up org=$20` is the new ceiling of each of the organization's
    /// windows that would trip again. The day ($10.00) tripped at $10.04 and
    /// the week ($9.00) and the month ($8.00) would trip again. Vacuity guard:
    /// the approval without `--top-up` is refused naming the `org` gap.
    /// Negative control: `org=$9.50` is above the month's ceiling but not the
    /// week's spend, and is refused naming the week; nothing is written. Then
    /// `org=$20` writes +$11.00 on the week and +$12.00 on the month and
    /// resumes the session. Same harness and seams as the test above, in a
    /// solo workspace (no `[org]`) whose operator presents the server's API
    /// key.
    #[test]
    #[serial_test::parallel(env)]
    fn test_ah_session_resume_absolute_top_up_sets_each_window() -> anyhow::Result<()> {
        crate::on_ah_main_stack(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
                .enable_all()
                .build()?
                .block_on(Box::pin(absolute_top_up_sets_each_window()))
        })
    }

    async fn absolute_top_up_sets_each_window() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let db_path = temp.path().join("rest.sqlite");
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            database_path: db_path.to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            api_key: Some(OWNER_KEY.to_string()),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await?;
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let store = Arc::clone(&state.session_store);
        let server = ah_rest_server::Server::with_state(config, state).await?;
        let bound = server.bind().await?;
        let base_url = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });

        let db =
            ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
                .await?;
        let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        ah_local_db::ConfigFragmentsStore::for_database(&db)
            .upsert_fragment(
                &org_id,
                &ah_local_db::NewConfigFragment {
                    scope: ah_local_db::FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "g1-org-windows".to_string(),
                    document: serde_json::json!({ "spend": {
                        "daily_usd": 10, "weekly_usd": 9, "monthly_usd": 8
                    } }),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await?;

        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let owner = ah_rest_client::RestClient::from_url(
            &base_url,
            ah_rest_client::AuthConfig::with_api_key(OWNER_KEY),
        )?;
        let created: CreateTaskResponse = owner.create_task(&task_request(&workspace)).await?;
        let session_id = created
            .session_ids
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        ah_local_db::SpendLedgerStore::new(db.pool())
            .record_turn(&ah_local_db::SpendTurn {
                scopes: ah_local_db::SpendTurnScopes {
                    org_id: org_id.clone(),
                    team_id: None,
                    campaign_id: Some(created.task_id.clone()),
                    session_id: session_id.clone(),
                    role: "implementation".to_string(),
                },
                request_id: "turn-1".to_string(),
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4-5".to_string(),
                credential_account: None,
                usage: ah_domain_types::spend::SpendTurnUsage {
                    uncached_input: 1_000,
                    output: 1_000,
                    ..Default::default()
                },
                cost_microdollars: Some(SPENT),
                recorded_at_ms: now_ms,
            })
            .await?;
        store
            .add_session_event(
                &session_id,
                SessionEvent::BudgetCircuitBreakerTripped(
                    SessionBudgetCircuitBreakerTrippedEvent::new(
                        "org",
                        "daily",
                        "usd",
                        CAP,
                        SPENT,
                        100,
                        u64::try_from(now_ms)?,
                    ),
                ),
            )
            .await?;
        wait_for(&store, &session_id, SessionStatus::PausedByBudget).await;

        let resume = |top_up: Option<&'static str>| {
            let mut argv = vec![
                session_id.clone(),
                "--approve-budget".to_string(),
                "+$5".to_string(),
                "--api-key".to_string(),
                OWNER_KEY.to_string(),
            ];
            if let Some(top_up) = top_up {
                argv.extend(["--top-up".to_string(), top_up.to_string()]);
            }
            let base_url = base_url.clone();
            async move {
                let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                ah_session_resume(&base_url, &argv).await
            }
        };
        let refused = format!(
            "{:#}",
            resume(None).await.expect_err("the week and the month trip again")
        );
        assert!(refused.contains("--top-up org=+$2.05"), "{refused}");
        let refused = format!(
            "{:#}",
            resume(Some("org=$9.50")).await.expect_err("not above the week's spend")
        );
        for says in ["422", "spend_top_up_invalid", "org weekly", "already spent"] {
            assert!(refused.contains(says), "{says:?} in {refused}");
        }
        assert!(audit_rows(&db).await.is_empty(), "a refusal writes nothing");
        assert_eq!(
            status(&store, &session_id).await,
            SessionStatus::PausedByBudget
        );

        resume(Some("org=$20")).await?;
        let mut rows: Vec<(String, Option<i64>)> = audit_rows(&db)
            .await
            .into_iter()
            .map(|(_, _, delta, _, _, window, _, _)| (window, delta))
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            vec![
                ("daily".to_string(), Some(5_000_000)),
                ("monthly".to_string(), Some(12_000_000)),
                ("weekly".to_string(), Some(11_000_000)),
            ],
            "each window's new ceiling is $20.00, recorded as its own difference"
        );
        wait_for(&store, &session_id, SessionStatus::Running).await;

        serving.abort();
        let _ = serving.await;
        Ok(())
    }
}

/// The attach viewer's version popup reads its agent row from the session
/// record (`specs/Session-Viewer-Status-Bar.md` § The version popup in the
/// attach viewer).
///
/// The sessions are held by a real `ah-rest-server` on loopback, created
/// through its real task endpoint and read back through its real session
/// endpoint, as the attach asks it. The one mock is [`SilentListener`]: a
/// loopback listener that accepts and never answers, the only way to observe
/// the row while the answer is awaited (`checking…`) and the 3-second limit
/// that turns it `unknown`. Nothing it would answer is ever shown.
#[cfg(test)]
mod attach_version_sources_tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
        RuntimeType,
    };
    use ah_tui::view_model::version_popup::{VersionPopupModel, VersionRow};
    use std::collections::HashMap;

    const KEY: &str = "attach-version-key";
    /// A version no default produces.
    const FIXTURE_VERSION: &str = "9.8.7-fixture";

    /// A task for the `claude` agent at `version`.
    fn task_request(workspace: &std::path::Path, version: &str) -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "a session the attach viewer names the agent of".to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            working_copy_mode: Some("in_place".to_string()),
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: version.to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extensions: None,
            manager: None,
            labels: HashMap::new(),
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        }
    }

    /// The version popup's agent row (label, value) for `facts` as known now.
    fn agent_row(facts: &crate::session_attach_terminal::AttachSessionFacts) -> (String, String) {
        let rows = VersionPopupModel::new(facts.version_sources())
            .rows(&ah_tui::view_model::context_breakdown::SessionUsage::default());
        let heading = rows
            .iter()
            .position(|row| *row == VersionRow::Heading("Agentic software".to_string()))
            .expect("the agentic software group");
        match &rows[heading + 1] {
            VersionRow::Figure { label, value } => (label.clone(), value.clone()),
            other => panic!("not an agent row: {other:?}"),
        }
    }

    /// Wait until the agent row is no longer `checking…`, at most 10 s.
    async fn settled(
        facts: &crate::session_attach_terminal::AttachSessionFacts,
    ) -> (String, String) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let row = agent_row(facts);
            if row.1 != "checking\u{2026}" || tokio::time::Instant::now() >= deadline {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A loopback listener that accepts and never answers (see the module
    /// header for why it is the one mock).
    struct SilentListener {
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for SilentListener {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn silent_listener() -> (SilentListener, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        (SilentListener { task }, format!("http://{addr}"))
    }

    /// Run on `ah`'s own main-thread stack and a runtime whose workers have
    /// the entrypoint's stack, as `ah` itself runs (the in-process server's
    /// request handling overflows the default test-thread stack in a debug
    /// build: `ah_core::async_entrypoint`).
    #[test]
    #[serial_test::parallel(env)]
    fn attach_version_sources_read_the_session_record() -> anyhow::Result<()> {
        crate::on_ah_main_stack(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
                .enable_all()
                .build()?
                .block_on(Box::pin(read_the_session_record()))
        })
    }

    async fn read_the_session_record() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            api_key: Some(KEY.to_string()),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await?;
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let server = ah_rest_server::Server::with_state(config, state).await?;
        let bound = server.bind().await?;
        let base_url = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let client = ah_rest_client::RestClient::from_url(
            &base_url,
            ah_rest_client::AuthConfig::with_api_key(KEY),
        )?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let session_of = |created: CreateTaskResponse| {
            created
                .session_ids
                .first()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("the task has a session: {created:?}"))
        };
        let fixture =
            session_of(client.create_task(&task_request(&workspace, FIXTURE_VERSION)).await?)?;
        let stand_in = session_of(client.create_task(&task_request(&workspace, "latest")).await?)?;

        // Vacuity guard: the server's own session endpoint holds the fixture.
        let record = client.get_session(&fixture).await?;
        assert_eq!(record.agent.agent.version, FIXTURE_VERSION);

        let recorded = attach_session_facts_from(Some(client.clone()), &fixture);
        assert_eq!(
            settled(&recorded).await,
            ("Claude Code".to_string(), FIXTURE_VERSION.to_string())
        );

        // A record carrying the `latest` stand-in names the agent but not a
        // version.
        let latest = attach_session_facts_from(Some(client.clone()), &stand_in);
        assert_eq!(
            settled(&latest).await,
            ("Claude Code".to_string(), "unknown".to_string())
        );

        // A session the server does not hold: it answers 404.
        let missing = attach_session_facts_from(Some(client.clone()), "no-such-session");
        assert_eq!(
            settled(&missing).await,
            ("Agent".to_string(), "unknown".to_string())
        );

        // No server to ask: nothing is asked, `unknown` at once.
        let nobody = attach_session_facts_from(None, &fixture);
        assert_eq!(
            agent_row(&nobody),
            ("Agent".to_string(), "unknown".to_string())
        );
        assert!(nobody.snapshots.get().is_none());

        // A server that holds its answer: `checking…`, then `unknown` once
        // the 3-second limit passes.
        let (_silent, silent_url) = silent_listener().await;
        let silent = ah_rest_client::RestClient::from_url(
            &silent_url,
            ah_rest_client::AuthConfig::with_api_key(KEY),
        )?;
        let asked = tokio::time::Instant::now();
        let held = attach_session_facts_from(Some(silent), &fixture);
        assert_eq!(
            agent_row(&held),
            ("Agent".to_string(), "checking\u{2026}".to_string())
        );
        let row = settled(&held).await;
        let elapsed = asked.elapsed();
        assert_eq!(row, ("Agent".to_string(), "unknown".to_string()));
        assert!(
            elapsed >= Duration::from_millis(2_900) && elapsed < Duration::from_secs(8),
            "the limit is 3 seconds: settled after {elapsed:?}"
        );

        serving.abort();
        let _ = serving.await;
        Ok(())
    }
}

/// The popups a viewer can be asked to open (`specs/Intents.md` § "Open a
/// session popup"), as the command line names them.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum SessionPopupKind {
    Cost,
    Context,
    Account,
    Version,
}

impl From<SessionPopupKind> for ah_core::dashboard_wire::ViewerPopup {
    fn from(kind: SessionPopupKind) -> Self {
        match kind {
            SessionPopupKind::Cost => Self::Cost,
            SessionPopupKind::Context => Self::Context,
            SessionPopupKind::Account => Self::Account,
            SessionPopupKind::Version => Self::Version,
        }
    }
}

/// `ah session popup <SESSION> <POPUP>`.
#[derive(Debug, Clone, clap::Args)]
pub struct SessionPopupArgs {
    /// The session whose viewers receive the popup.
    pub session_id: String,
    /// The popup to open.
    #[arg(value_enum)]
    pub popup: SessionPopupKind,
}

/// `ah session switch-account <SESSION> [--to <ACCOUNT>]`.
#[derive(Debug, Clone, clap::Args)]
pub struct SessionSwitchAccountArgs {
    /// The session whose viewers receive the confirmation.
    pub session_id: String,
    /// The account to preselect in the picker, as the hub names it.
    #[arg(long, value_name = "ACCOUNT")]
    pub to: Option<String>,
}

/// Sends one intent to the viewers of a session through the daemon and prints
/// the daemon's answer as one JSON line. A daemon that is not running answers
/// `no-viewer`, which is the caller's cue to open the task page.
async fn deliver_session_intent(
    session_id: &str,
    intent: ah_core::dashboard_wire::ViewerIntent,
) -> Result<()> {
    let control_sock = ah_server::paths::control_socket_path_from_env_or_default();
    let outcome = crate::dashboard_lease::deliver_to_viewers(&control_sock, session_id, intent)
        .await
        .map_err(|reason| anyhow::anyhow!(reason))?;
    // One compact JSON line, as `ah tui open` prints its answer: the desktop
    // app reads exactly that line (`electron-app/src/main/session-intent.ts`).
    crate::rest_cli::write_stdout_line(&serde_json::to_string(&outcome)?)
}

async fn handle_session_popup(args: SessionPopupArgs) -> Result<()> {
    let intent = ah_core::dashboard_wire::ViewerIntent::Popup {
        popup: args.popup.into(),
    };
    deliver_session_intent(&args.session_id, intent).await
}

async fn handle_session_switch_account(args: SessionSwitchAccountArgs) -> Result<()> {
    let intent = ah_core::dashboard_wire::ViewerIntent::SwitchAccount { to: args.to };
    deliver_session_intent(&args.session_id, intent).await
}

#[cfg(test)]
mod origin_busy_tests {
    use super::*;

    fn refusal(status: u16, body: &str) -> anyhow::Error {
        anyhow::Error::new(ah_rest_client::RestClientError::ServerError {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "Too Many Requests".to_string(),
                status: Some(status),
                detail: body.to_string(),
                errors: Default::default(),
            }),
        })
    }

    /// G1 f4: the origin's `429 origin_busy` is recognized, with its retry
    /// time, and only that refusal.
    #[test]
    fn an_origin_busy_refusal_is_told_apart_with_its_retry_time() {
        let busy = refusal(
            429,
            r#"{"code":"origin_busy","retryAfterSeconds":5,"operationId":"op"}"#,
        );
        assert_eq!(origin_busy_retry_after(&busy), Some(5));
        assert!(origin_busy_message("s1", 5).contains("not sent"));
        assert_eq!(
            origin_busy_retry_after(&refusal(429, r#"{"code":"rate_limited"}"#)),
            None
        );
        assert_eq!(
            origin_busy_retry_after(&refusal(503, r#"{"code":"origin_busy"}"#)),
            None
        );
        assert_eq!(origin_busy_retry_after(&refusal(429, "not json")), None);
        assert_eq!(EXIT_PROMPT_ORIGIN_BUSY, 75);
    }
}
