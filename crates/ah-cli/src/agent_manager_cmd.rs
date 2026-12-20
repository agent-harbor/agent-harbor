// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's AREQ and conversation tools: `ah agent areq …` and
//! `ah agent conversation …` (`specs/CLI/manager.md` § The Manager's
//! conversation and AREQ tools; `specs/Manager-Agent.md` `FM-AREQ41`..`FM-AREQ49`).
//!
//! `ah agent areq` works on the workspace directly: `list` and `show`
//! compute the ledger from the workspace's repositories (the same
//! `ah_areq_ledger` computation the server runs). `propose` and `withdraw`
//! edit the card in its spec file on an `areq/<kind>-<id>` branch and push
//! it the way that branch takes spec edits; `track` appends a Manager
//! Journal entry. Each then asks the local daemon to recompute, so the AREQ
//! is in every session's sidebar when the command returns. `ah agent conversation` goes through the daemon's REST
//! API, which keeps the conversation registry.
//!
//! The mutating commands run only inside an agent session, and talk to the
//! daemon through its token-only session listener with the session's
//! capability token; the daemon derives from the token whether the session is
//! the workspace's Manager, refusing any other session, and takes a turn's
//! author from it, never from the request (agent-upgrades P3). Outside a
//! session they are refused with exit status 2 ([`ManagerOnlyRefused`]).
//! `list`, `show` and `history` are read-only and allowed anywhere.

use std::path::{Path, PathBuf};

use ah_areq_ledger::card_edit::CardStatus;
use ah_areq_ledger::ops::{self, TrackChanges};
use ah_areq_ledger::writes::{self, Decision, NewProposal};
use ah_areq_ledger::{AreqFilter, LedgerPolicy, RolesSource, StageClock, WorkspaceReader, compute};
use ah_rest_api_contract::areq_ledger::{
    AreqEntry, AreqListResponse, AreqStage, Conversation, ConversationListResponse,
    ConversationOrigin, ConversationSummary, ConversationTurn, ConversationTurnsResponse,
    CreateConversationRequest, PostTurnRequest, SettleConversationRequest, TurnAuthor,
};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};

use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_TOKEN_SCHEME, SESSION_URL_ENV};

use crate::config::Config;
use crate::rest_cli::{RestTarget, RestTargetArgs, print_json, write_stdout_line};

/// The environment variable naming the session a command runs in.
const SESSION_ID_ENV: &str = "AH_SESSION_ID";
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
    /// Keep the milestones and sessions working on an AREQ current (FM-AREQ43)
    Track(TrackArgs),
    /// Retract your own proposal before the operator decides on it
    Withdraw(WithdrawArgs),
    /// The ledger: every AREQ and its stage (FM-AREQ40, FM-AREQ44)
    List(ListArgs),
    /// One AREQ of the ledger
    Show(ShowArgs),
    /// Hand an approved AREQ's prepared spec edit to its repository's landing
    /// route: the landing queue, or a pull request to `latest` (run it in the
    /// repository's dev shell: pushing runs its pre-push gate)
    Land(LandArgs),
}

#[derive(Args, Clone, Debug)]
pub struct LandArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// `<repo>:<ID>` of a card with a prepared write (an approval, an edit, …)
    pub key: String,
    /// The handle the landing queue sends its notices to, `<host>:<window>@<manager>`
    #[arg(long, value_name = "HANDLE", env = "AH_LAND_QUEUE_SESSION")]
    pub session: String,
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
    /// An active branch to write it on (default: the repository's agentic mainline)
    #[arg(long)]
    pub branch: Option<String>,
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
    /// The operator's words it came from
    #[arg(long)]
    pub origin: String,
    /// The conversation it was proposed in
    #[arg(long)]
    pub conversation: Option<String>,
    /// `approved` writes it approved by the approval policy (FM-AREQ50);
    /// refused under `[areq-ledger] approval = "manual"`
    #[arg(long, value_enum, default_value_t = ProposeStatus::Proposed)]
    pub status: ProposeStatus,
    /// The handle the landing queue sends its notices to; without one the
    /// card is prepared but not pushed
    #[arg(long, value_name = "HANDLE", env = "AH_LAND_QUEUE_SESSION")]
    pub session: Option<String>,
}

/// The status `ah agent areq propose` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ProposeStatus {
    Proposed,
    Approved,
}

#[derive(Args, Clone, Debug)]
pub struct TrackArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// `<repo>:<ID>`
    pub key: String,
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
    /// `<repo>:<ID>` of the caller's own proposed card
    pub key: String,
    #[arg(long)]
    pub reason: Option<String>,
    /// The handle the landing queue sends its notices to; without one the
    /// edit is prepared but not pushed
    #[arg(long, value_name = "HANDLE", env = "AH_LAND_QUEUE_SESSION")]
    pub session: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ListArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Only this stage (repeatable)
    #[arg(long = "stage", value_parser = parse_stage)]
    pub stages: Vec<AreqStage>,
    /// Only the undelivered inventory (FM-AREQ44)
    #[arg(long)]
    pub undelivered: bool,
    /// Only agent-added AREQs awaiting the operator's post-hoc review (FM-AREQ50)
    #[arg(long)]
    pub approved_by_policy: bool,
    #[arg(long)]
    pub stuck: bool,
    #[arg(long)]
    pub repo: Option<String>,
    /// Only AREQs whose card is on this branch
    #[arg(long)]
    pub branch: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ShowArgs {
    #[command(flatten)]
    pub root: WorkspaceRootArg,
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub key: String,
}

fn parse_stage(value: &str) -> Result<AreqStage, String> {
    AreqStage::parse(value).ok_or_else(|| {
        let names: Vec<&str> = AreqStage::ALL.iter().map(|s| s.as_str()).collect();
        format!("unknown stage `{value}`; one of {}", names.join(", "))
    })
}

/// The ledger as the daemon serves it, which carries the stage ages and the
/// stuck flag its stage clock keeps; computed from the workspace here when
/// `--workspace-root` names one, when no daemon answers, or when the daemon
/// reads no workspace.
async fn ledger_for(
    root: &WorkspaceRootArg,
    rest: &RestTargetArgs,
    config: &Config,
) -> Result<AreqListResponse> {
    if root.workspace_root.is_none() {
        let served = async {
            Daemon::connect(rest, config)
                .await?
                .get_json::<AreqListResponse>("/api/v1/areqs")
                .await
        }
        .await;
        match served {
            Ok(ledger) if ledger.complete || !ledger.items.is_empty() => return Ok(ledger),
            Ok(_) => tracing::info!("the daemon reads no workspace; computing the ledger here"),
            Err(error) => {
                tracing::info!(error = %format!("{error:#}"), "no daemon ledger; computing it here")
            }
        }
    }
    Ok(ledger_at(&root.resolve()?))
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

/// Refuse a mutating command outside an agent session. Inside one the
/// session holds its capability token ([`SESSION_TOKEN_ENV`]); the daemon
/// derives from it whether the session is the workspace's Manager and
/// refuses any other (agent-upgrades P3). Outside a session the caller is the
/// operator, who has the WebUI for this. Returns the session id.
fn require_manager_session(command: &str) -> Result<String> {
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
    if ah_proc_contain::server_secrets::var(SESSION_TOKEN_ENV).map_or(true, |v| v.trim().is_empty())
    {
        return Err(refuse(format!(
            "{SESSION_TOKEN_ENV} is not set, so the daemon cannot tell which session this is"
        )));
    }
    Ok(session_id)
}

/// How this command reaches the daemon: inside a session, its token-only
/// session listener with the session's capability token (the only daemon port
/// a sandbox reaches, and how the daemon knows the caller); outside one, the
/// ordinary REST target.
enum Daemon {
    // Boxed: a REST target is far larger than the session listener's parts.
    Rest(Box<RestTarget>),
    Session {
        http: reqwest::Client,
        api_base: String,
        token: String,
    },
}

impl Daemon {
    async fn connect(rest: &RestTargetArgs, config: &Config) -> Result<Self> {
        let token = ah_proc_contain::server_secrets::var(SESSION_TOKEN_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty());
        let Some(token) = token else {
            return Ok(Daemon::Rest(Box::new(
                rest.client_or_observe_local_daemon(config).await?,
            )));
        };
        let url = std::env::var(SESSION_URL_ENV).map_err(|_| {
            anyhow!(
                "this session holds a capability token ({SESSION_TOKEN_ENV}) but no daemon session \
                 listener ({SESSION_URL_ENV})"
            )
        })?;
        let parsed =
            url::Url::parse(&url).with_context(|| format!("{SESSION_URL_ENV} is not a URL"))?;
        if parsed.scheme() != "http" {
            bail!("{SESSION_URL_ENV} must be a plain http:// URL of the daemon's session listener");
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .context("build the HTTP client")?;
        Ok(Daemon::Session {
            http,
            api_base: url.trim_end_matches('/').to_string(),
            token,
        })
    }

    /// `path` is `/api/v1/...`; the session listener's URL already ends in `/api/v1`.
    fn session_url(api_base: &str, path: &str) -> String {
        format!("{api_base}{}", path.strip_prefix("/api/v1").unwrap_or(path))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        match self {
            Daemon::Rest(target) => Ok(target.rest_client().get_json(path).await?),
            Daemon::Session {
                http,
                api_base,
                token,
            } => {
                let response = http
                    .get(Self::session_url(api_base, path))
                    .header(
                        reqwest::header::AUTHORIZATION,
                        format!("{SESSION_TOKEN_SCHEME} {token}"),
                    )
                    .send()
                    .await
                    .with_context(|| format!("GET {path}"))?;
                Self::decode(path, response).await
            }
        }
    }

    async fn post_json<T: serde::de::DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        match self {
            Daemon::Rest(target) => Ok(target.rest_client().post_json(path, body).await?),
            Daemon::Session {
                http,
                api_base,
                token,
            } => {
                let response = http
                    .post(Self::session_url(api_base, path))
                    .header(
                        reqwest::header::AUTHORIZATION,
                        format!("{SESSION_TOKEN_SCHEME} {token}"),
                    )
                    .json(body)
                    .send()
                    .await
                    .with_context(|| format!("POST {path}"))?;
                Self::decode(path, response).await
            }
        }
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        path: &str,
        response: reqwest::Response,
    ) -> Result<T> {
        let status = response.status();
        let body = response.text().await.with_context(|| format!("read the answer to {path}"))?;
        if !status.is_success() {
            bail!("{path}: {status}: {}", body.trim());
        }
        serde_json::from_str(&body).with_context(|| format!("decode the answer to {path}"))
    }
}

/// Ask the daemon to recompute, so a write is in the ledger when the command
/// returns. A daemon that cannot be reached still sees the record at its
/// next periodic recomputation, so this only warns.
async fn refresh_daemon(rest: &RestTargetArgs, config: &Config) {
    let refreshed = async {
        Daemon::connect(rest, config)
            .await?
            .get_json::<AreqListResponse>("/api/v1/areqs?refresh=true&stage=proposed")
            .await
    };
    if let Err(error) = refreshed.await {
        tracing::warn!(error = %format!("{error:#}"), "the daemon will see the record at its next recomputation");
    }
}

/// `zahary/founder`, `zahary`, or `policy:judgement`.
fn approver_text(approver: &ah_rest_api_contract::areq_ledger::AreqApprover) -> String {
    use ah_rest_api_contract::areq_ledger::AreqApprover;
    match approver {
        AreqApprover::Person(p) => person_text(p),
        AreqApprover::Policy { policy } => format!("policy:{policy}"),
    }
}

fn person_text(p: &ah_rest_api_contract::areq_ledger::AreqPerson) -> String {
    match &p.role {
        Some(role) => format!("{}/{role}", p.person),
        None => p.person.clone(),
    }
}

/// One override as its card writes it.
fn override_text(o: &ah_rest_api_contract::areq_ledger::AreqOverride) -> String {
    match (&o.by, &o.over, &o.at) {
        (Some(by), Some(over), Some(at)) => format!(
            "{} over {}, {at}: {}",
            person_text(by),
            person_text(over),
            o.message
        ),
        _ => o.message.clone(),
    }
}

fn entry_line(entry: &AreqEntry) -> String {
    let id = entry.id.clone().unwrap_or_else(|| entry.key.clone());
    let stuck = if entry.stuck { " STUCK" } else { "" };
    // An agent-added AREQ carries its own badge (FM-AREQ50).
    let by_policy = match &entry.approved_by {
        Some(ah_rest_api_contract::areq_ledger::AreqApprover::Policy { policy }) => {
            format!(" (by policy:{policy})")
        }
        _ => String::new(),
    };
    let place = match &entry.active_branch {
        Some(branch) => format!("{}@{branch}", entry.repo),
        None => entry.repo.clone(),
    };
    format!(
        "{:<20} {:<24} {}{by_policy}{stuck}  [{place}]",
        entry.stage.as_str(),
        id,
        entry.title,
    )
}

/// Append the journal entry a write leaves for the Manager's next fork. A
/// failure is reported on stderr: the write itself stands.
fn journal_write(root: &std::path::Path, prepared: &writes::Prepared) {
    let slug = format!("areq-{}-{}", prepared.kind.as_str(), prepared.id);
    if let Err(error) = ah_areq_ledger::journal::append_entry(
        root,
        &prepared.journal_entry(),
        &slug,
        chrono::Utc::now(),
    ) {
        tracing::warn!(areq = %prepared.id, %error, "the journal entry for this AREQ write was not written");
    }
}

/// Push the write just prepared on `key` along its route, when a landing
/// queue handle is given; otherwise leave it prepared, as the result says.
fn push_write(
    root: &std::path::Path,
    key: &str,
    session: Option<&str>,
) -> Result<Option<ah_areq_ledger::landing::Landed>> {
    let Some(session) = session.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let input = WorkspaceReader::new(root, RolesSource::Repro).read();
    Ok(Some(ah_areq_ledger::landing::land(&input, key, session)?))
}

fn show_write_result(
    json: bool,
    key: &str,
    prepared: &writes::Prepared,
    landed: Option<&ah_areq_ledger::landing::Landed>,
    verb: &str,
) -> Result<()> {
    if json {
        return print_json(&serde_json::json!({
            "key": key,
            "id": prepared.id,
            "result": verb,
            "branch": prepared.branch,
            "target": prepared.target,
            "landing": landed.map(|l| serde_json::json!({ "state": l.state, "url": l.url, "message": l.message })),
        }));
    }
    write_stdout_line(format!("{verb} {key}"))?;
    match landed {
        Some(landed) => write_stdout_line(&landed.message),
        None => write_stdout_line(format!(
            "prepared {} for {}; `ah agent areq land {key} --session <handle>` pushes it",
            prepared.branch, prepared.target
        )),
    }
}

pub async fn run_areq(command: AreqCommands, config: &Config, json: bool) -> Result<()> {
    match command {
        AreqCommands::List(args) => {
            let ledger = ledger_for(&args.root, &args.rest, config).await?;
            let filter = AreqFilter {
                stages: args.stages,
                repo: args.repo,
                undelivered: args.undelivered,
                approved_by_policy: args.approved_by_policy,
                branch: args.branch,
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
            let ledger = ledger_for(&args.root, &args.rest, config).await?;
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
            if let Some(branch) = &entry.active_branch {
                write_stdout_line(format!("active branch: {branch}"))?;
            }
            if let Some(approver) = &entry.approved_by {
                write_stdout_line(format!("approved by: {}", approver_text(approver)))?;
            }
            for o in &entry.overrides {
                write_stdout_line(format!("overridden: {}", override_text(o)))?;
            }
            if let Some(origin) = &entry.origin {
                write_stdout_line(format!("origin: {origin}"))?;
            }
            write_stdout_line("")?;
            write_stdout_line(&entry.text)
        }
        AreqCommands::Propose(args) => {
            let session = require_manager_session("areq propose")?;
            let root = args.root.resolve()?;
            let text = match (&args.text, &args.text_file) {
                (Some(text), _) => text.clone(),
                (None, Some(file)) => std::fs::read_to_string(file)
                    .with_context(|| format!("reading {}", file.display()))?,
                (None, None) => bail!("give --text or --text-file"),
            };
            let policy =
                crate::areq_ledger_settings::configured_approval_policy_for(&args.repo, &args.spec);
            let status = match args.status {
                ProposeStatus::Proposed => CardStatus::Proposed,
                ProposeStatus::Approved => {
                    if policy == "manual" {
                        bail!(
                            "the approval policy is `manual` ([areq-ledger] approval): every AREQ an agent writes waits for the operator; propose it without --status approved"
                        );
                    }
                    CardStatus::ApprovedByPolicy(policy.clone())
                }
            };
            let input = WorkspaceReader::new(&root, RolesSource::Repro).read();
            let prepared = writes::propose(
                &input,
                NewProposal {
                    repo: args.repo,
                    spec: args.spec,
                    branch: args.branch,
                    namespace: args.namespace,
                    title: args.title,
                    text,
                    words: args.origin,
                    conversation: args.conversation,
                    status,
                    by: session,
                    policy: Some(policy),
                },
                chrono::Utc::now(),
            )?;
            journal_write(&root, &prepared);
            let key = format!("{}:{}", prepared.repo, prepared.id);
            let landed = push_write(&root, &key, args.session.as_deref())?;
            refresh_daemon(&args.rest, config).await;
            show_write_result(json, &key, &prepared, landed.as_ref(), "proposed")
        }
        AreqCommands::Track(args) => {
            require_manager_session("areq track")?;
            let root = args.root.resolve()?;
            let (tracking, entry) = ops::track(
                &root,
                &args.key,
                &TrackChanges {
                    milestones: args.milestones,
                    sessions: args.sessions,
                    remove: args.remove,
                },
                chrono::Utc::now(),
            )?;
            refresh_daemon(&args.rest, config).await;
            if json {
                return print_json(&serde_json::json!({
                    "key": tracking.key,
                    "milestones": tracking.milestones,
                    "sessions": tracking.sessions,
                    "entry": entry,
                }));
            }
            write_stdout_line(format!("tracked {} in {}", tracking.key, entry.display()))
        }
        AreqCommands::Land(args) => {
            let root = args.root.resolve()?;
            let input = WorkspaceReader::new(&root, RolesSource::Repro).read();
            let landed = ah_areq_ledger::landing::land(&input, &args.key, &args.session)?;
            refresh_daemon(&args.rest, config).await;
            if json {
                return print_json(&serde_json::json!({
                    "key": args.key,
                    "state": landed.state,
                    "branch": landed.branch,
                    "target": landed.target,
                    "url": landed.url,
                    "message": landed.message,
                }));
            }
            write_stdout_line(format!("{:?}: {}", landed.state, landed.message))
        }
        AreqCommands::Withdraw(args) => {
            let session = require_manager_session("areq withdraw")?;
            let root = args.root.resolve()?;
            let input = WorkspaceReader::new(&root, RolesSource::Repro).read();
            let prepared = writes::decide(
                &input,
                &args.key,
                Decision::Withdraw {
                    reason: args.reason,
                },
                &session,
                chrono::Utc::now(),
            )?;
            journal_write(&root, &prepared);
            let landed = push_write(&root, &args.key, args.session.as_deref())?;
            refresh_daemon(&args.rest, config).await;
            show_write_result(json, &args.key, &prepared, landed.as_ref(), "withdrawn")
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
    /// The conversation the calling Manager session is serving, if any
    /// (its `currentSessionId`, FM-AREQ27)
    Current {
        #[command(flatten)]
        rest: RestTargetArgs,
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

/// The conversation whose current session (the one that answered its
/// latest Manager turn, and gets its next message while it is live) is
/// `session`.
fn current_conversation<'a>(
    list: &'a ConversationListResponse,
    session: &str,
) -> Option<&'a ConversationSummary> {
    list.items.iter().find(|c| c.current_session_id.as_deref() == Some(session))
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
        TurnAuthor::Agent => "agent",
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
            require_manager_session("conversation start")?;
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
                origin_event: None,
                mandate: None,
                asker: None,
            };
            let created: Conversation =
                Daemon::connect(&rest, config).await?.post_json(BASE, &request).await?;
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
            let session = require_manager_session("conversation reply")?;
            let request = PostTurnRequest {
                text: message_text(message, message_file)?,
                author: Some(TurnAuthor::Manager),
                fork_session_id: Some(session),
            };
            let turn: ConversationTurn = Daemon::connect(&rest, config)
                .await?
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
            require_manager_session("conversation settle")?;
            let summary: ConversationSummary = Daemon::connect(&rest, config)
                .await?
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
            require_manager_session("conversation reopen")?;
            let summary: ConversationSummary = Daemon::connect(&rest, config)
                .await?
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
            let list: ConversationListResponse = Daemon::connect(&rest, config)
                .await?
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
        ConversationCommands::Current { rest } => {
            let session =
                std::env::var(SESSION_ID_ENV).ok().filter(|v| !v.trim().is_empty()).ok_or_else(
                    || anyhow!("{SESSION_ID_ENV} is not set: only a session serves a conversation"),
                )?;
            let list: ConversationListResponse = Daemon::connect(&rest, config)
                .await?
                .get_json(&format!("{BASE}?state=all"))
                .await?;
            let current = current_conversation(&list, &session);
            if json {
                return print_json(&current);
            }
            match current {
                Some(item) => write_stdout_line(summary_line(item)),
                None => write_stdout_line(format!("session {session} serves no conversation")),
            }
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
                Daemon::connect(&rest, config).await?.get_json(&path).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(id: &str, current: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": id, "title": id, "origin": "operator", "originReason": null,
            "splitFrom": null, "state": "active",
            "createdAt": "2026-11-25T09:00:00Z", "lastActivityAt": "2026-11-25T09:00:00Z",
            "settledAt": null, "settleNote": null, "hidesAt": null, "unread": false,
            "turnCount": 2, "lastTurn": null,
            "waiting": { "proposedAreqs": 0, "feedbackRequests": 0 },
            "summary": null, "currentSessionId": current
        })
    }

    #[test]
    fn the_current_conversation_is_the_one_the_session_answered_last() {
        let list: ConversationListResponse = serde_json::from_value(serde_json::json!({
            "items": [summary("conv_a", Some("ses_1")), summary("conv_b", Some("ses_2")), summary("conv_c", None)],
            "hideSettledAfterSecs": 259200
        }))
        .unwrap();
        assert_eq!(
            current_conversation(&list, "ses_2").map(|c| c.id.as_str()),
            Some("conv_b")
        );
        assert!(current_conversation(&list, "ses_9").is_none());
    }
}
