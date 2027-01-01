// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud list|status|log|send|land`
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Commands (`list`,
//! `status`, `log`, `send`)", § "Access token" and § "Registry
//! (CLD-AREQ1)"; milestone CLD-M2; `land`: § "`ah cloud land` (CLD-AREQ9)",
//! milestone CLD-M5, run by [`super::land`]).
//!
//! Each command reads the cloud-session API through `ah_claude_cloud`, maps
//! the session to its CLD-AREQ2 state with
//! [`ah_claude_cloud::derive_state`], and writes the session's record through
//! the [`Registry`] (the local table first, then the hub). `list --registry`
//! reads only the registry.
//!
//! Failures are returned as [`CloudCommandFailed`], which names the stable
//! error code; the `ah` binary prints it (`{"error": {"code", "message"}}`
//! on stdout under `--json`, a sentence on stderr otherwise) and exits with
//! [`CloudCommandFailed::exit_status`]. Nothing here exits the process, and no
//! output, error or record holds the access token: the client keeps it
//! behind [`ah_claude_cloud::AccessToken`].

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_claude_cloud::api::{Event, Session, SortOrder, timestamp_ms};
use ah_claude_cloud::client::DEFAULT_MAX_LIST_PAGES;
use ah_claude_cloud::state::{DerivedState, EventFacts};
use ah_claude_cloud::token::account_label;
use ah_claude_cloud::{CloudClient, CloudEnv, CloudError, derive_state};
use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionLand, CloudSessionRecord, CloudSessionState, MAX_BRANCHES,
    MAX_FACT_CHARS, MAX_STATE_DETAIL_CHARS, MAX_TEXT_CHARS, MAX_URL_CHARS,
};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};

use super::registry::{Registry, RegistryError, Sharing};
use crate::config::Config;
use crate::rest_cli::write_stdout_line;
use crate::server_access::ServerAccessContext;

/// The account label when neither `--account`, the session's local record
/// nor the config dir's `.claude.json` names one.
pub const DEFAULT_ACCOUNT: &str = "default";
/// A tool result longer than this many characters is cut in `log`'s text
/// output unless `--raw` is given.
pub const TOOL_RESULT_MAX_CHARS: usize = 2000;
/// The default `log --follow` poll interval, in seconds.
pub const DEFAULT_FOLLOW_INTERVAL_SECS: u64 = 5;

/// `ah cloud` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum CloudCommands {
    /// One row per cloud session: id, state, title, repository, branch, last
    /// event
    ///
    /// Archived sessions are left out unless `--all` (or `--state archived`)
    /// is given. `--registry` reads only the session registry (the hub when
    /// one is configured and reachable, else this device's table) and needs
    /// no Claude login.
    List(ListArgs),
    /// The state of one session: pending tool and command, status line,
    /// branches, URL and rate-limit windows
    Status(StatusArgs),
    /// The session's events in ascending order
    ///
    /// User and assistant text, tool calls with their command, tool results
    /// (cut at 2000 characters unless `--raw`), and system and rate-limit
    /// lines. `--json` prints one event per line (NDJSON).
    Log(LogArgs),
    /// Send one user message to a session (`-` reads it from stdin)
    ///
    /// Prints the event's sequence number and whether the server already
    /// held it. An archived session is refused (exit 7) before anything is
    /// sent.
    Send(SendArgs),
    /// Land a stopped session's branch, or a patch bundle it wrote, on the
    /// landing branch of a checkout's remote
    ///
    /// Runs in the checkout given by `--checkout`: fetches the landing branch
    /// and the session's branch (or reads the bundle), merges or applies it
    /// on a work branch, and pushes with the repository's pre-push gates,
    /// never with force and never skipping a hook. Each step is recorded in
    /// the session registry. A refusal exits 10 and names its code.
    Land(LandArgs),
    /// Watch every session and publish its state changes as events
    ///
    /// Publishes waiting-approval (with the pending command), waiting-limit,
    /// waiting-github, finished, failed, unknown, silent and batch-complete
    /// events to the coordinator (`cloud.events.coordinator-command`) and
    /// fleet-attention (`cloud.events.attention-log`), sends the follow-up
    /// to a session whose usage limit has reset, and answers approvals an
    /// `auto` rule of `[cloud.approval]` allows. `--json` prints each event
    /// as one JSON line.
    Watch(super::watch::WatchArgs),
    /// Answer a session's pending tool approval under the repository policy
    ///
    /// Allowing needs a `[[cloud.approval.rules]]` entry of the user
    /// configuration matching the repository, the tool and the command
    /// (exit 8 otherwise); `--deny` is always permitted. Exit 9 when nothing
    /// is pending. The answer is recorded with who gave it.
    Approve(super::watch::ApproveArgs),
    /// Check that accounts can run a batch: login, GitHub connection,
    /// repository access, a canary push and delete, and usage headroom
    ///
    /// Each account's checks run in order and stop at the first failure,
    /// which is named; the result is recorded in the registry. Exit 12 when
    /// an account failed.
    Preflight(super::launch::PreflightArgs),
    /// Launch one cloud session through this host's launcher
    ///
    /// Refuses (exit 13) without a passing preflight of the account that is
    /// recent enough and covers the repositories, above the host's load
    /// threshold, or when the account waits on its usage limit. `--account
    /// auto` lets the depletion policy choose. The session is recorded in the
    /// registry with its batch, task, repository, revision, account and host.
    Launch(super::launch::LaunchArgs),
    /// Claude's banked resets: read, claim (CLD-AREQ17), log and clear
    ///
    /// A claim is made only while cloud work is queued, the account can
    /// launch, a window is at its limit and would not reset by itself within
    /// 4 hours, and a grant usable now clears it; every attempt is in the
    /// claim log. Exit 15 when a claim was not made, 16 when its outcome is
    /// unknown (the account is then frozen until `clear`).
    Resets {
        #[command(subcommand)]
        command: super::resets::ResetsCommands,
    },
    /// The AWS account contract's tools: `doctor`, `audit` and `reap`
    ///
    /// `doctor` checks the account against the contract and stores the
    /// result for the launch gate; `audit` lists every `ah:managed` resource
    /// in the allowed regions and what the local run ledgers hold open;
    /// `reap` deletes the expired ones (`--all-expired`) or one run's
    /// (`--run`). `specs/CLI/cloud-aws.md` is the reference, including the
    /// JSON documents and exit codes.
    Aws {
        #[command(subcommand)]
        command: super::aws::AwsCommands,
    },
    /// Codex Cloud: environment configurations (`env list|show|create|update`)
    ///
    /// Reads the Codex CLI's ChatGPT login and never refreshes it.
    /// `specs/Browser-Automation/Codex.md` § Environment operations is the
    /// reference.
    Codex {
        #[command(subcommand)]
        command: super::codex::CodexCommands,
    },
    /// Cloud environments declared in `.agents/cloud-environments.toml`:
    /// `render` (one service's artifacts, nothing written remote)
    ///
    /// `specs/Cloud-Environments.md` § Commands is the reference.
    Env {
        #[command(subcommand)]
        command: super::env::EnvCommands,
    },
    /// Whether an environment's bundle selection (or a selector) fits each
    /// service's plan tier: the verdict and the measured and tier figures
    ///
    /// Reads Track B's fit baseline (`--baseline`, `$AH_CLOUD_FIT_BASELINE`,
    /// or reprobuild-pm's `Measurements/` beside the workspace). With
    /// `--service`, that service only; with `--tier`, that tier's service.
    /// `specs/Cloud-Environments.md` § Fit (CENV-AREQ5).
    Fit(super::fit::FitArgs),
    /// Capture an existing remote session's activity live on an Agent Harbor
    /// server, by its id or web URL
    ///
    /// The server answers the Agent Harbor session whose event stream
    /// carries the capture (history first, then live); attaching again joins
    /// the running capture. Runs on every `--service`.
    /// `specs/Cloud-Session-Event-Capture.md` (CACP-AREQ2).
    Attach(super::attach::AttachArgs),
    /// Stop the server's live capture of a remote session; the remote
    /// session keeps running
    Detach(super::attach::AttachArgs),
}

/// The flags every `ah cloud` command takes (besides the global `--json`).
#[derive(Args, Clone, Debug, Default)]
pub struct CloudCommonArgs {
    /// The account label recorded on the session's record (default: the
    /// label already recorded for the session in the local registry, else
    /// the `oauthAccount.emailAddress` of `<dir>/.claude.json` for a given
    /// config dir, or of `~/.claude.json` for the default one, else
    /// `default`). Only a given label that differs from the recorded
    /// one is a conflict (exit 5).
    #[arg(long, value_name = "LABEL")]
    pub account: Option<String>,
    /// The Claude config dir holding `.credentials.json` (default:
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`). When given,
    /// `CLAUDE_CODE_OAUTH_TOKEN` is not used.
    #[arg(long, value_name = "DIR")]
    pub claude_config_dir: Option<PathBuf>,
}

/// `ah cloud list`.
#[derive(Args, Clone, Debug)]
pub struct ListArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// Include archived sessions
    #[arg(long)]
    pub all: bool,
    /// Only sessions in this state (running, waiting-approval, waiting-limit,
    /// waiting-github, idle, finished, archived, failed, unknown)
    #[arg(long, value_name = "STATE", value_parser = parse_state)]
    pub state: Option<CloudSessionState>,
    /// Read only the session registry, not the API
    #[arg(long)]
    pub registry: bool,
}

/// `ah cloud status`.
#[derive(Args, Clone, Debug)]
pub struct StatusArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// The session id (`session_…` or `cse_…`)
    pub id: String,
}

/// `ah cloud log`.
#[derive(Args, Clone, Debug)]
pub struct LogArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// The session id (`session_…` or `cse_…`)
    pub id: String,
    /// Only events after this sequence number
    #[arg(long, value_name = "SEQ")]
    pub since: Option<u64>,
    /// Keep polling for new events until the session is archived or failed
    #[arg(long)]
    pub follow: bool,
    /// Print tool results in full
    #[arg(long)]
    pub raw: bool,
    /// Seconds between `--follow` polls
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_FOLLOW_INTERVAL_SECS,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub interval: u64,
}

/// `ah cloud land`.
#[derive(Args, Clone, Debug)]
pub struct LandArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// The session id (`session_…` or `cse_…`)
    pub id: String,
    /// The checkout of the repository to land in (landed in place; it must
    /// have no uncommitted change)
    #[arg(long, value_name = "DIR")]
    pub checkout: PathBuf,
    /// The checkout's remote to land on
    #[arg(long, value_name = "NAME", default_value = "origin")]
    pub remote: String,
    /// The landing branch (default: `agents` when the remote has it). A
    /// pull-request-gated mainline (`dev`, `stable`, `live`) is refused
    #[arg(long, value_name = "BRANCH")]
    pub to: Option<String>,
    /// The session's branch to land, or to read `--bundle-from-session`
    /// from (default: the session's one pushed branch)
    #[arg(long, value_name = "BRANCH")]
    pub branch: Option<String>,
    /// Land the patch bundle in this file instead of the session's branch
    #[arg(long, value_name = "FILE", conflicts_with = "bundle_from_session")]
    pub bundle: Option<PathBuf>,
    /// Land the patch bundle at this path of the session's branch (in the
    /// session's repository) instead of the branch itself
    #[arg(long, value_name = "PATH")]
    pub bundle_from_session: Option<String>,
}

/// `ah cloud send`.
#[derive(Args, Clone, Debug)]
pub struct SendArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// The session id (`session_…` or `cse_…`)
    pub id: String,
    /// The message, or `-` to read it from stdin
    pub text: String,
    /// Send even while the session waits on an approval (a message
    /// supersedes the pending request, and the session may ask again); by
    /// default such a send is refused (exit 17) so the approval is answered
    /// first with `ah cloud approve`
    #[arg(long)]
    pub supersede_approval: bool,
    /// Seconds to follow a session that was not running after the message,
    /// until its sandbox is provisioned or refused (0: do not follow)
    #[arg(long, value_name = "SECS", default_value_t = 60)]
    pub provision_wait: u64,
}

fn parse_state(value: &str) -> Result<CloudSessionState, String> {
    CloudSessionState::parse(value).ok_or_else(|| {
        let all: Vec<&str> = CloudSessionState::ALL.iter().map(|s| s.as_str()).collect();
        format!(
            "unknown state {value:?}; expected one of {}",
            all.join(", ")
        )
    })
}

/// A failed `ah cloud` command: the stable error code and its message. The
/// message never holds the access token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct CloudCommandFailed {
    /// The stable code (`invalid_session_id`, `login_expired`, `not_found`,
    /// `session_archived`, `registry`, `usage`, …).
    pub code: String,
    /// What went wrong, one sentence.
    pub message: String,
    /// Whether the command ran under `--json` (the error is then printed as
    /// JSON on stdout).
    pub json: bool,
    /// Whether the command already printed its answer (`land` prints its
    /// report, refusals included), so only the exit status is left to give.
    pub answered: bool,
}

impl CloudCommandFailed {
    pub(super) fn new(code: &str, message: impl Into<String>, json: bool) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            json,
            answered: false,
        }
    }

    fn from_cloud(error: &CloudError, json: bool) -> Self {
        Self::new(error.code(), error.to_string(), json)
    }

    /// The process exit status of this failure (spec § Commands, the exit
    /// code table): 2 usage (with `invalid_session_id` and
    /// `invalid_base_url`), 3 `login_missing` / `login_expired`, 4
    /// `not_found`, 6 `device_bound_session`, 7 `session_archived`, 8
    /// `policy_refused`, 9 `no_pending_approval`, 10 `land_refused`, 11
    /// `trusted_device_required`, 12 `preflight_failed`, 13 `launch_refused`
    /// (and Copilot's `copilot_agent_disabled`),
    /// 15 `reset_not_claimed` and 16 `reset_claim_unknown` (`ah cloud resets`,
    /// CLD-M11), 17 `approval_pending` (`send` to a session waiting on an
    /// approval), 14 `aws_incomplete` and 1 `aws_doctor_failed` (`ah cloud aws`,
    /// `specs/CLI/cloud-aws.md`), 18 `unsupported`, 19 `unfit` (a selection
    /// the fit gate refuses, CENV-AREQ5), 2 `invalid_baseline`, and 5
    /// for every other API, transport, git or registry error.
    pub fn exit_status(&self) -> i32 {
        match self.code.as_str() {
            "usage"
            | "invalid_session_id"
            | "invalid_base_url"
            | "invalid_declaration"
            | super::fit::INVALID_BASELINE => 2,
            "login_missing" | "login_expired" => 3,
            "not_found" => 4,
            "device_bound_session" => 6,
            "session_archived" => 7,
            "policy_refused" => 8,
            "no_pending_approval" => 9,
            "land_refused" => 10,
            "trusted_device_required" => 11,
            "preflight_failed" => 12,
            "launch_refused" | "capacity_refused" | "copilot_agent_disabled" => 13,
            "reset_not_claimed" => 15,
            "reset_claim_unknown" => 16,
            "aws_incomplete" => 14,
            "aws_doctor_failed" => 1,
            "approval_pending" => 17,
            UNSUPPORTED => 18,
            super::fit::UNFIT => 19,
            _ => 5,
        }
    }

    /// The JSON error form, `{"error": {"code", "message"}}`.
    pub fn to_json(&self) -> Value {
        json!({"error": {"code": self.code, "message": self.message}})
    }
}

pub(super) type CmdResult<T> = Result<T, CloudCommandFailed>;

/// What every command runs with.
pub(super) struct Ctx {
    pub(super) json: bool,
    /// The global `--service` of `ah cloud` (`None`: not given, which is
    /// Claude Code); `list --registry` and `env` read it, Cursor's commands
    /// run through [`super::cursor`] (CENV-M5), and every other service's
    /// session commands are refused until their milestone.
    pub(super) service: Option<ah_cloud_sessions::ServiceId>,
    pub(super) env: CloudEnv,
    pub(super) access: ServerAccessContext,
}

impl Ctx {
    pub(super) fn fail_cloud(&self, error: &CloudError) -> CloudCommandFailed {
        CloudCommandFailed::from_cloud(error, self.json)
    }

    pub(super) fn fail_registry(&self, error: &RegistryError) -> CloudCommandFailed {
        CloudCommandFailed::new(
            "registry",
            format!("the cloud-session registry: {error}"),
            self.json,
        )
    }

    pub(super) fn fail_output(&self, error: &anyhow::Error) -> CloudCommandFailed {
        CloudCommandFailed::new("output", format!("{error:#}"), self.json)
    }

    pub(super) fn client(&self, common: &CloudCommonArgs) -> CmdResult<CloudClient> {
        CloudClient::from_env(common.claude_config_dir.as_deref(), &self.env)
            .map_err(|e| self.fail_cloud(&e))
    }

    /// The account label a read records ([`AccountChoice`]).
    pub(super) fn account(&self, common: &CloudCommonArgs) -> AccountChoice {
        AccountChoice {
            explicit: common.account.clone().filter(|a| !a.trim().is_empty()),
            fallback: account_label(common.claude_config_dir.as_deref(), &self.env)
                .unwrap_or_else(|| DEFAULT_ACCOUNT.to_owned()),
        }
    }

    pub(super) async fn registry(&self) -> CmdResult<Registry> {
        Registry::from_config(&self.access).await.map_err(|e| self.fail_registry(&e))
    }

    pub(super) fn print_json<T: Serialize>(&self, value: &T) -> CmdResult<()> {
        let text = serde_json::to_string_pretty(value)
            .map_err(|e| self.fail_output(&anyhow::Error::new(e)))?;
        write_stdout_line(text).map_err(|e| self.fail_output(&e))
    }

    pub(super) fn print_line(&self, text: impl AsRef<str>) -> CmdResult<()> {
        write_stdout_line(text).map_err(|e| self.fail_output(&e))
    }
}

/// The account label a read records on a session (spec § Commands, first
/// paragraph): `--account` when given; else the label the local registry
/// already holds for the session, so a plain read never conflicts with the
/// label the launcher recorded; else `oauthAccount.emailAddress` of the
/// `.claude.json` [`ah_claude_cloud::token::account_file`] finds, else
/// [`DEFAULT_ACCOUNT`]. Only an explicit
/// `--account` that differs from the recorded one is a launch-fact conflict.
pub(super) struct AccountChoice {
    /// `--account`, when given and not blank.
    explicit: Option<String>,
    /// The config dir's label, else [`DEFAULT_ACCOUNT`].
    fallback: String,
}

impl AccountChoice {
    /// The label to record on the session whose local copy is `local`.
    pub(super) fn for_session(&self, local: Option<&CloudSessionRecord>) -> String {
        self.explicit
            .clone()
            .or_else(|| local.map(|l| l.account.clone()).filter(|a| !a.is_empty()))
            .unwrap_or_else(|| self.fallback.clone())
    }
}

/// A malformed session id is a usage error (exit 2), refused before the
/// login is read or any request is made.
pub(super) fn validate_id(ctx: &Ctx, id: &str) -> CmdResult<()> {
    ah_claude_cloud::client::validate_session_id(id).map_err(|e| ctx.fail_cloud(&e))
}

/// Reports a registry write that did not reach the hub (spec § Registry: "a
/// refused record stays unshared and its reason is reported").
pub(super) fn warn_unshared(sharing: &Sharing) {
    if let Sharing::NotYetShared { reason } = sharing {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "warning: cloud-session records not yet shared with the hub: {reason}"
        );
    }
}

/// Run `ah cloud <subcommand>` on Claude Code. `json` is the global `--json`.
pub async fn handle_cloud_command(
    command: CloudCommands,
    config: &Config,
    json: bool,
) -> Result<(), CloudCommandFailed> {
    handle_cloud_command_on(command, None, config, json).await
}

/// The name a refusal gives a subcommand.
pub(super) fn command_name(command: &CloudCommands) -> &'static str {
    match command {
        CloudCommands::List(_) => "list",
        CloudCommands::Status(_) => "status",
        CloudCommands::Log(_) => "log",
        CloudCommands::Send(_) => "send",
        CloudCommands::Land(_) => "land",
        CloudCommands::Watch(_) => "watch",
        CloudCommands::Approve(_) => "approve",
        CloudCommands::Preflight(_) => "preflight",
        CloudCommands::Launch(_) => "launch",
        CloudCommands::Resets { .. } => "resets",
        CloudCommands::Aws { .. } => "aws",
        CloudCommands::Codex { .. } => "codex",
        CloudCommands::Env { .. } => "env",
        CloudCommands::Fit(_) => "fit",
        CloudCommands::Attach(_) => "attach",
        CloudCommands::Detach(_) => "detach",
    }
}

/// Whether `command` runs on `service` (spec Cloud-Environments.md §
/// Commands: every command takes `--service`, default `claude`). `None`
/// when it does; otherwise the refusal.
fn refuse_service(
    command: &CloudCommands,
    service: Option<ah_cloud_sessions::ServiceId>,
    json: bool,
) -> Option<CloudCommandFailed> {
    use ah_cloud_sessions::ServiceId;
    let service = service?;
    let name = command_name(command);
    match command {
        // The registry is service-neutral, and env renders every service.
        CloudCommands::Env { .. } | CloudCommands::Fit(_) => None,
        // The server's capture runs every service (its driver decides).
        CloudCommands::Attach(_) | CloudCommands::Detach(_) => None,
        CloudCommands::List(args) if args.registry => None,
        // Not a cloud coding service: the flag has no meaning there.
        CloudCommands::Aws { .. } => Some(CloudCommandFailed::new(
            "usage",
            "`--service` does not apply to `ah cloud aws`",
            json,
        )),
        CloudCommands::Codex { .. } if service == ServiceId::Codex => None,
        CloudCommands::Codex { .. } => Some(CloudCommandFailed::new(
            "usage",
            format!("`ah cloud codex` is Codex's; `--service {service}` does not apply"),
            json,
        )),
        _ if service == ServiceId::Claude => None,
        // Codex Cloud (CENV-M7): status, send and land run on it; a launch
        // needs a bound environment (`ah cloud codex launch <env>`); the
        // rest have no Codex route.
        CloudCommands::Status(_) | CloudCommands::Send(_) | CloudCommands::Land(_)
            if service == ServiceId::Codex =>
        {
            None
        }
        _ if service == ServiceId::Codex => Some(CloudCommandFailed::new(
            UNSUPPORTED,
            super::codex::unsupported_command(name),
            json,
        )),
        // Cursor's own commands (CENV-M5); the ones it has no route for are
        // refused here, naming why.
        _ if service == ServiceId::Cursor => super::cursor::refusal(command, json),
        // Copilot's own routes (`super::copilot`, CENV-M6).
        CloudCommands::Launch(_) | CloudCommands::Status(_) | CloudCommands::Land(_)
            if service == ServiceId::Copilot =>
        {
            None
        }
        _ if service == ServiceId::Copilot => Some(CloudCommandFailed::new(
            UNSUPPORTED,
            format!(
                "`ah cloud {name}` has no Copilot route; on copilot, `ah cloud` runs launch, \
                 status and land"
            ),
            json,
        )),
        // Antigravity's own routes (`super::antigravity`, CENV-M8).
        _ if service == ServiceId::Antigravity => super::antigravity::refusal(command, json),
        _ => Some(CloudCommandFailed::new(
            UNSUPPORTED,
            format!(
                "`ah cloud {name}` cannot run on {service} yet: its CloudService is milestone {}",
                ah_cloud_sessions::cloud_service::implementing_milestone(service)
            ),
            json,
        )),
    }
}

/// The stable code of a command a service cannot run (yet): exit 18.
pub const UNSUPPORTED: &str = "unsupported";

/// Run `ah cloud <subcommand>` with the global `--service` (`None`: not
/// given). A command a service cannot run is refused before anything is
/// read ([`UNSUPPORTED`], exit 18).
pub async fn handle_cloud_command_on(
    command: CloudCommands,
    service: Option<ah_cloud_sessions::ServiceId>,
    config: &Config,
    json: bool,
) -> Result<(), CloudCommandFailed> {
    if let Some(refusal) = refuse_service(&command, service, json) {
        return Err(refusal);
    }
    let ctx = Ctx {
        json,
        service,
        env: CloudEnv::from_process(),
        access: ServerAccessContext::for_config(config),
    };
    let sends_a_prompt = matches!(
        &command,
        CloudCommands::Launch(_)
            | CloudCommands::Send(_)
            | CloudCommands::Codex {
                command: super::codex::CodexCommands::Launch(_)
            }
    );
    if sends_a_prompt {
        crate::shield_refusal::refuse_an_agent_without_the_proxy(None, "a cloud session").map_err(
            |refusal| CloudCommandFailed::new("launch_refused", format!("{refusal:#}"), json),
        )?;
    }
    // Attach and detach are the server's, for every service.
    match &command {
        CloudCommands::Attach(args) => return super::attach::attach(&ctx, args).await,
        CloudCommands::Detach(args) => return super::attach::detach(&ctx, args).await,
        _ => {}
    }
    // The session commands `refuse_service` lets through for Codex Cloud
    // (CENV-M7); `env`, `list --registry` and `codex` are service-neutral
    // or Codex's own and run below.
    if service == Some(ah_cloud_sessions::ServiceId::Codex) {
        match &command {
            CloudCommands::Status(args) => return super::codex::status(&ctx, args).await,
            CloudCommands::Send(args) => return super::codex::send(&ctx, args).await,
            CloudCommands::Land(args) => return super::codex::land(&ctx, args).await,
            _ => {}
        }
    }
    if service == Some(ah_cloud_sessions::ServiceId::Cursor) && super::cursor::routes(&command) {
        return super::cursor::run(&ctx, command).await;
    }
    if service == Some(ah_cloud_sessions::ServiceId::Copilot)
        && matches!(
            command,
            CloudCommands::Launch(_) | CloudCommands::Status(_) | CloudCommands::Land(_)
        )
    {
        return super::copilot::run(&ctx, command).await;
    }
    if service == Some(ah_cloud_sessions::ServiceId::Antigravity)
        && super::antigravity::routes(&command)
    {
        return super::antigravity::run(&ctx, command).await;
    }
    match command {
        CloudCommands::List(args) => list(&ctx, &args).await,
        CloudCommands::Status(args) => status(&ctx, &args).await,
        CloudCommands::Log(args) => log(&ctx, &args).await,
        CloudCommands::Send(args) => send(&ctx, &args).await,
        CloudCommands::Land(args) => land(&ctx, &args).await,
        CloudCommands::Watch(args) => super::watch::watch(&ctx, &args).await,
        CloudCommands::Approve(args) => super::watch::approve(&ctx, &args).await,
        CloudCommands::Preflight(args) => super::launch::preflight(&ctx, &args).await,
        CloudCommands::Launch(args) => super::launch::launch(&ctx, &args).await,
        CloudCommands::Resets { command } => super::resets::run(&ctx, &command).await,
        CloudCommands::Aws { command } => super::aws::run(command, json).await,
        CloudCommands::Codex { command } => super::codex::run(&ctx, command).await,
        CloudCommands::Env { command } => super::env::run(command, service, json).await,
        CloudCommands::Fit(args) => super::fit::run(&args, service, json),
        CloudCommands::Attach(args) => super::attach::attach(&ctx, &args).await,
        CloudCommands::Detach(args) => super::attach::detach(&ctx, &args).await,
    }
}

// ---------------------------------------------------------------------------
// Records

/// `text` fitted to a registry text field: control characters become spaces,
/// it is cut to `max` characters, and text that looks like it holds a secret
/// is dropped (spec § Registry, "Validation": the record refuses such
/// text, and a read must still record the session).
pub(super) fn fit_text(text: &str, max: usize) -> String {
    let one_line: String =
        text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(max).collect();
    if ah_domain_types::secret_patterns::contains_secret(&one_line) {
        String::new()
    } else {
        one_line
    }
}

/// The record's `state_detail`: the pending action (`tool: command`), the
/// cause of `unknown` (`field=value`), or an idle, blocked session's detail.
pub(super) fn state_detail(derived: &DerivedState) -> String {
    if let Some(pending) = &derived.pending_action {
        let tool = pending.tool_name.as_deref().unwrap_or("tool");
        return match &pending.command {
            Some(command) => format!("{tool}: {command}"),
            None => tool.to_owned(),
        };
    }
    if let Some(cause) = &derived.unknown_cause {
        return match &cause.value {
            Some(value) => format!("{}={value}", cause.field),
            None => format!("{} absent", cause.field),
        };
    }
    derived.state_detail.clone().unwrap_or_default()
}

/// The registry state of a derived state (the two enums share their
/// spelling).
pub(super) fn registry_state(derived: &DerivedState) -> CloudSessionState {
    CloudSessionState::parse(derived.state.as_str()).unwrap_or(CloudSessionState::Unknown)
}

/// The record of one read: the observed facts of `session` and `derived`,
/// `account`, and `last_event_seq` when events were read. Facts the read did
/// not give (`url` from a list row, the sequence when no events were read)
/// are kept from `local`, so a later read without them still wins the merge
/// by its newer `observed_at_ms` without erasing them. The launch facts
/// other than `account` are the launcher's and stay empty.
pub(super) fn record_of(
    session: &Session,
    derived: &DerivedState,
    account: &str,
    last_event_seq: Option<u64>,
    local: Option<&CloudSessionRecord>,
) -> CloudSessionRecord {
    let read_seq = last_event_seq.and_then(|s| i64::try_from(s).ok());
    let local_seq = local.and_then(|l| l.last_event_seq);
    let url = session
        .session_url
        .as_deref()
        .map(|u| fit_text(u, MAX_URL_CHARS))
        .filter(|u| !u.is_empty())
        .or_else(|| local.map(|l| l.url.clone()))
        .unwrap_or_default();
    let mut branches: Vec<String> = session
        .external_metadata
        .branches()
        .into_iter()
        .filter(|b| b.chars().count() <= MAX_FACT_CHARS && !b.chars().any(char::is_control))
        .collect();
    branches.sort();
    branches.dedup();
    branches.truncate(MAX_BRANCHES);
    CloudSessionRecord {
        session_id: session.id.clone(),
        url,
        account: fit_text(account, MAX_FACT_CHARS),
        branches,
        state: registry_state(derived),
        state_detail: fit_text(&state_detail(derived), MAX_STATE_DETAIL_CHARS),
        worker_status: fit_text(
            session.worker_status.as_deref().unwrap_or_default(),
            MAX_FACT_CHARS,
        ),
        status_line: fit_text(
            session.status_line.as_deref().unwrap_or_default(),
            MAX_TEXT_CHARS,
        ),
        title: fit_text(session.title.as_deref().unwrap_or_default(), MAX_TEXT_CHARS),
        created_at_ms: session.created_at.as_deref().and_then(timestamp_ms),
        last_event_at_ms: session.last_event_at.as_deref().and_then(timestamp_ms),
        observed_at_ms: chrono::Utc::now().timestamp_millis(),
        last_event_seq: read_seq.max(local_seq),
        ..CloudSessionRecord::default()
    }
}

/// Writes the record of one read (local first, then the hub) and reports a
/// record that did not reach the hub.
pub(super) async fn write_record(
    ctx: &Ctx,
    registry: &Registry,
    session: &Session,
    derived: &DerivedState,
    account: &AccountChoice,
    last_event_seq: Option<u64>,
) -> CmdResult<Sharing> {
    let local = registry.get_local(&session.id).await.map_err(|e| ctx.fail_registry(&e))?;
    let account = account.for_session(local.as_ref());
    let record = record_of(session, derived, &account, last_event_seq, local.as_ref());
    let written = registry.record(&record).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    Ok(written.sharing)
}

// ---------------------------------------------------------------------------
// list

/// The repository a session works on: its first `config.sources` URL.
pub(super) fn repository(session: &Session) -> Option<String> {
    session.config.as_ref()?.pointer("/sources/0/url")?.as_str().map(str::to_owned)
}

/// One row of `ah cloud list --json`.
#[derive(Debug, Serialize)]
struct ListRow {
    id: String,
    state: CloudSessionState,
    #[serde(skip_serializing_if = "String::is_empty")]
    state_detail: String,
    title: Option<String>,
    repository: Option<String>,
    branches: Vec<String>,
    last_event_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

async fn list(ctx: &Ctx, args: &ListArgs) -> CmdResult<()> {
    if args.registry {
        return list_registry(ctx, args).await;
    }
    let client = ctx.client(&args.common)?;
    let account = ctx.account(&args.common);
    let walk = client
        .list_all_sessions(&[], DEFAULT_MAX_LIST_PAGES)
        .await
        .map_err(|e| ctx.fail_cloud(&e))?;
    let registry = ctx.registry().await?;

    let mut rows = Vec::new();
    let mut records = Vec::new();
    for session in &walk.sessions {
        let derived = derive_state(session, &EventFacts::default());
        let local = registry.get_local(&session.id).await.map_err(|e| ctx.fail_registry(&e))?;
        let label = account.for_session(local.as_ref());
        let record = record_of(session, &derived, &label, None, local.as_ref());
        let state = record.state;
        records.push(record);
        let wanted = match args.state {
            Some(want) => want == state,
            None => args.all || state != CloudSessionState::Archived,
        };
        if wanted {
            rows.push(ListRow {
                id: session.id.clone(),
                state,
                state_detail: state_detail(&derived),
                title: session.title.clone(),
                repository: repository(session),
                branches: session.external_metadata.branches(),
                last_event_at: session.last_event_at.clone(),
                url: session.session_url.clone(),
            });
        }
    }
    // Every session read is recorded, shown or not (one local write each,
    // then one push to the hub).
    let sharing = registry.record_all(&records).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&sharing);

    if ctx.json {
        return ctx.print_json(&json!({
            "sessions": rows,
            "complete": walk.complete,
            "registry": sharing,
        }));
    }
    for row in &rows {
        ctx.print_line(format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            row.id,
            row.state,
            one_line(row.title.as_deref().unwrap_or("-")),
            row.repository.as_deref().unwrap_or("-"),
            row.branches.first().map_or("-", String::as_str),
            row.last_event_at.as_deref().unwrap_or("-"),
        ))?;
    }
    if !walk.complete {
        ctx.print_line(format!(
            "(stopped after {DEFAULT_MAX_LIST_PAGES} pages; more sessions exist)"
        ))?;
    }
    Ok(())
}

async fn list_registry(ctx: &Ctx, args: &ListArgs) -> CmdResult<()> {
    let registry = ctx.registry().await?;
    let filter = CloudSessionFilter {
        account: args.common.account.clone(),
        batch_id: None,
        state: args.state,
        service: ctx.service.map(|s| s.as_str().to_owned()),
    };
    let mut listing = registry.list_registry(&filter).await.map_err(|e| ctx.fail_registry(&e))?;
    if args.state.is_none() && !args.all {
        listing.records.retain(|r| r.state != CloudSessionState::Archived);
    }
    if ctx.json {
        return ctx.print_json(&listing);
    }
    let view = match listing.view {
        super::registry::RegistryView::Hub => "hub".to_owned(),
        super::registry::RegistryView::Local => match listing.local_age_ms {
            Some(age) => format!("local, newest observation {}s old", age / 1000),
            None => "local, empty".to_owned(),
        },
    };
    ctx.print_line(format!("registry view: {view}"))?;
    if let Some(reason) = &listing.hub_unavailable {
        ctx.print_line(format!("hub unavailable: {reason}"))?;
    }
    for r in &listing.records {
        ctx.print_line(format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            r.session_id,
            r.state,
            if r.title.is_empty() { "-" } else { &r.title },
            if r.repo.is_empty() { "-" } else { &r.repo },
            r.branches.first().map_or("-", String::as_str),
            r.last_event_seq.map_or_else(|| "-".to_owned(), |s| format!("seq {s}")),
        ))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// status

/// The rate-limit windows of a `rate_limit_info`: its `unifiedWindows`
/// entries, plus the `rateLimitType` window it reports when that is not
/// among them.
fn rate_limit_windows(info: &Value) -> BTreeMap<String, Value> {
    let mut windows: BTreeMap<String, Value> = info
        .get("unifiedWindows")
        .and_then(Value::as_object)
        .map(|w| w.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    if let Some(kind) = info.get("rateLimitType").and_then(Value::as_str) {
        windows.entry(kind.to_owned()).or_insert_with(|| {
            let mut entry = serde_json::Map::new();
            for key in ["utilization", "resetsAt", "status"] {
                if let Some(v) = info.get(key) {
                    entry.insert(key.to_owned(), v.clone());
                }
            }
            Value::Object(entry)
        });
    }
    windows
}

async fn status(ctx: &Ctx, args: &StatusArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    let client = ctx.client(&args.common)?;
    let account = ctx.account(&args.common);
    let session = client.get_session(&args.id).await.map_err(|e| ctx.fail_cloud(&e))?;
    let page = client
        .events_page(&args.id, SortOrder::Desc, None, None)
        .await
        .map_err(|e| ctx.fail_cloud(&e))?;
    let facts = EventFacts::from_events(&page.data);
    let derived = derive_state(&session, &facts);
    let newest_seq = page.data.iter().filter_map(|e| e.sequence_num).max();
    let registry = ctx.registry().await?;
    let sharing = write_record(ctx, &registry, &session, &derived, &account, newest_seq).await?;
    // The newest rate-limit event is the account's usage reading (CLD-M3,
    // spec § Usage readings), recorded under the session's account label.
    if let Ok(Some(local)) = registry.get_local(&session.id).await {
        let reading = super::launch::reading_of_events(
            &local.account,
            &session.id,
            &page.data,
            &super::watch::host_name(),
        );
        super::launch::record_readings(&registry, reading.into_iter().collect()).await;
    }

    let rate_limit_info = facts
        .latest_rate_limit
        .as_ref()
        .map(|r| r.info.clone())
        .or_else(|| session.external_metadata.rate_limit_info.clone())
        .unwrap_or(Value::Null);
    let rate_status = rate_limit_info.get("status").and_then(Value::as_str);
    let windows = rate_limit_windows(&rate_limit_info);
    let branches = session.external_metadata.branches();
    let state = registry_state(&derived);

    if ctx.json {
        return ctx.print_json(&json!({
            "id": session.id,
            "state": state,
            "state_detail": state_detail(&derived),
            "pending_action": derived.pending_action,
            "unknown_cause": derived.unknown_cause,
            "title": session.title,
            "status_line": session.status_line,
            "worker_status": session.worker_status,
            "branches": branches,
            "url": session.session_url,
            "rate_limit": {"status": rate_status, "windows": windows},
            "last_event_seq": newest_seq,
            "registry": sharing,
        }));
    }
    ctx.print_line(format!("session:     {}", session.id))?;
    ctx.print_line(format!("state:       {state}"))?;
    let detail = state_detail(&derived);
    if !detail.is_empty() {
        ctx.print_line(format!("detail:      {}", one_line(&detail)))?;
    }
    if let Some(pending) = &derived.pending_action {
        ctx.print_line(format!(
            "pending:     {}{}",
            pending.tool_name.as_deref().unwrap_or("(tool not named)"),
            pending
                .command
                .as_deref()
                .map(|c| format!(" — {}", one_line(c)))
                .unwrap_or_default()
        ))?;
    }
    if let Some(title) = &session.title {
        ctx.print_line(format!("title:       {}", one_line(title)))?;
    }
    if let Some(line) = &session.status_line {
        ctx.print_line(format!("status line: {}", one_line(line)))?;
    }
    ctx.print_line(format!(
        "branches:    {}",
        if branches.is_empty() {
            "-".to_owned()
        } else {
            branches.join(", ")
        }
    ))?;
    ctx.print_line(format!(
        "url:         {}",
        session.session_url.as_deref().unwrap_or("-")
    ))?;
    ctx.print_line(format!("rate limit:  {}", rate_status.unwrap_or("-")))?;
    for (name, window) in &windows {
        ctx.print_line(format!("  {name}: {}", window_text(window)))?;
    }
    Ok(())
}

/// `utilization 0.42, resets 2026-11-24T10:00:00Z, allowed` for one window.
fn window_text(window: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(u) = window.get("utilization").and_then(Value::as_f64) {
        parts.push(format!("utilization {u}"));
    }
    if let Some(reset) = window.get("resetsAt").and_then(Value::as_i64) {
        let ms = if reset < 100_000_000_000 {
            reset * 1000
        } else {
            reset
        };
        let shown = chrono::DateTime::from_timestamp_millis(ms)
            .map_or_else(|| reset.to_string(), |t| t.to_rfc3339());
        parts.push(format!("resets {shown}"));
    }
    if let Some(s) = window.get("status").and_then(Value::as_str) {
        parts.push(s.to_owned());
    }
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(", ")
    }
}

// ---------------------------------------------------------------------------
// log

/// The events `derive_state` needs from a stream read in parts: the
/// `rate_limit_event`s and the control requests and their answers.
fn keeps_for_facts(event: &Event) -> bool {
    matches!(
        event.kind(),
        Some(
            "rate_limit_event" | "control_request" | "control_response" | "control_cancel_request"
        )
    )
}

async fn log(ctx: &Ctx, args: &LogArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    let client = ctx.client(&args.common)?;
    let account = ctx.account(&args.common);
    let registry = ctx.registry().await?;
    let mut after = args.since;
    let mut highest: Option<u64> = None;
    let mut fact_events: Vec<Event> = Vec::new();
    // Each `--follow` poll resumes at the page the previous one reached,
    // instead of reading the whole stream again every interval.
    let mut resume: Option<String> = None;
    loop {
        let walk = client
            .events_walk(&args.id, after, resume.as_deref())
            .await
            .map_err(|e| ctx.fail_cloud(&e))?;
        if walk.resume_cursor.is_some() {
            resume = walk.resume_cursor;
        }
        let events = walk.events;
        for event in &events {
            if ctx.json {
                let line = serde_json::to_string(event)
                    .map_err(|e| ctx.fail_output(&anyhow::Error::new(e)))?;
                ctx.print_line(line)?;
            } else {
                for line in render_event(event, args.raw) {
                    ctx.print_line(line)?;
                }
            }
            if let Some(seq) = event.sequence_num {
                highest = highest.max(Some(seq));
            }
        }
        fact_events.extend(events.into_iter().filter(keeps_for_facts));
        if highest.is_some() {
            after = highest;
        }
        let session = client.get_session(&args.id).await.map_err(|e| ctx.fail_cloud(&e))?;
        let derived = derive_state(&session, &EventFacts::from_events(&fact_events));
        write_record(ctx, &registry, &session, &derived, &account, highest).await?;
        let done = matches!(
            registry_state(&derived),
            CloudSessionState::Archived | CloudSessionState::Failed
        );
        if !args.follow || done {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(args.interval)).await;
    }
}

/// `text` on one line (newlines and other control characters as spaces).
pub(super) fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// `text` cut to [`TOOL_RESULT_MAX_CHARS`] characters unless `raw`.
fn cap(text: &str, raw: bool) -> String {
    let count = text.chars().count();
    if raw || count <= TOOL_RESULT_MAX_CHARS {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(TOOL_RESULT_MAX_CHARS).collect();
    out.push_str(&format!(
        "… [{} more characters; --raw shows all]",
        count - TOOL_RESULT_MAX_CHARS
    ));
    out
}

/// The text of a `content` value: a string, or the `text` of its blocks.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.clone()),
                _ => b.get("text").and_then(Value::as_str).map(str::to_owned),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A tool call's input as shown: its `command` when it has one, else the
/// input as JSON.
fn tool_input_text(input: &Value) -> String {
    input
        .get("command")
        .and_then(Value::as_str)
        .map_or_else(|| input.to_string(), str::to_owned)
}

/// The text lines of one event (spec § Commands, `log`).
fn render_event(event: &Event, raw: bool) -> Vec<String> {
    let seq = event.sequence_num.map_or_else(|| "?".to_owned(), |s| s.to_string());
    let p = &event.payload;
    let mut lines = Vec::new();
    match event.kind() {
        Some(kind @ ("user" | "assistant")) => {
            let content = p.pointer("/message/content").unwrap_or(&Value::Null);
            let blocks: Vec<Value> = match content {
                Value::Array(blocks) => blocks.clone(),
                other => vec![json!({"type": "text", "text": content_text(other)})],
            };
            for block in &blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = block.get("text").and_then(Value::as_str).unwrap_or_default();
                        if !text.is_empty() {
                            lines.push(format!("[{seq}] {kind}: {text}"));
                        }
                    }
                    Some("tool_use") => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let input = block.get("input").unwrap_or(&Value::Null);
                        lines.push(format!(
                            "[{seq}] tool call {name}: {}",
                            cap(&tool_input_text(input), raw)
                        ));
                    }
                    Some("tool_result") => {
                        let text = content_text(block.get("content").unwrap_or(&Value::Null));
                        let error = block.get("is_error").and_then(Value::as_bool) == Some(true);
                        lines.push(format!(
                            "[{seq}] tool result{}: {}",
                            if error { " (error)" } else { "" },
                            cap(&text, raw)
                        ));
                    }
                    // Thinking and other blocks are not part of the log.
                    _ => {}
                }
            }
        }
        Some("system") => {
            let subtype = p.get("subtype").and_then(Value::as_str).unwrap_or("system");
            let text = p
                .get("content")
                .or_else(|| p.get("message"))
                .map(content_text)
                .unwrap_or_default();
            lines.push(format!("[{seq}] system {subtype}{}", suffix(&text, raw)));
        }
        Some("rate_limit_event") => {
            let info = p.get("rate_limit_info").unwrap_or(&Value::Null);
            let status = info.get("status").and_then(Value::as_str).unwrap_or("-");
            let windows = rate_limit_windows(info)
                .iter()
                .map(|(name, w)| format!("{name} {}", window_text(w)))
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!(
                "[{seq}] rate limit {status}{}",
                suffix(&windows, raw)
            ));
        }
        Some("control_request") => {
            let request = p.get("request").unwrap_or(&Value::Null);
            let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("-");
            let tool = request.get("tool_name").and_then(Value::as_str);
            let input = request.get("input").map(tool_input_text);
            lines.push(format!(
                "[{seq}] control request {subtype}{}{}",
                tool.map(|t| format!(" {t}")).unwrap_or_default(),
                input.map(|i| format!(": {}", cap(&i, raw))).unwrap_or_default()
            ));
        }
        Some(other) => lines.push(format!("[{seq}] {other}")),
        None => lines.push(format!("[{seq}] (event without a type)")),
    }
    lines
}

fn suffix(text: &str, raw: bool) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!(": {}", cap(text, raw))
    }
}

// ---------------------------------------------------------------------------
// send

async fn send(ctx: &Ctx, args: &SendArgs) -> CmdResult<()> {
    // Usage first: a bad id or an empty message is refused before anything
    // else is read.
    validate_id(ctx, &args.id)?;
    let text = if args.text == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text).map_err(|e| {
            CloudCommandFailed::new(
                "usage",
                format!("cannot read the message from stdin: {e}"),
                ctx.json,
            )
        })?;
        text
    } else {
        args.text.clone()
    };
    if text.trim().is_empty() {
        return Err(CloudCommandFailed::new(
            "usage",
            "the message is empty",
            ctx.json,
        ));
    }
    let client = ctx.client(&args.common)?;
    let account = ctx.account(&args.common);
    let session = client.get_session(&args.id).await.map_err(|e| ctx.fail_cloud(&e))?;
    let derived = derive_state(&session, &EventFacts::default());
    let registry = ctx.registry().await?;
    write_record(ctx, &registry, &session, &derived, &account, None).await?;
    if registry_state(&derived) == CloudSessionState::Archived {
        return Err(ctx.fail_cloud(&CloudError::SessionArchived {
            session_id: args.id.clone(),
        }));
    }
    // A pending approval wins (spec § Commands, `send`): a message posted
    // while a request waits supersedes it, and the session may ask again.
    if !args.supersede_approval
        && matches!(
            derived.state,
            ah_claude_cloud::CloudState::WaitingApproval
                | ah_claude_cloud::CloudState::WaitingGithub
        )
    {
        let pending = state_detail(&derived);
        return Err(CloudCommandFailed::new(
            "approval_pending",
            format!(
                "session {} waits on an approval{}; answer it with `ah cloud approve` first, or pass --supersede-approval",
                args.id,
                if pending.is_empty() {
                    String::new()
                } else {
                    format!(" ({pending})")
                }
            ),
            ctx.json,
        ));
    }
    let outcome = client
        .post_user_message(&args.id, &text)
        .await
        .map_err(|e| ctx.fail_cloud(&e))?;
    // A message to a session that is not running needs a new sandbox, which
    // the organization's container limit can refuse while the message is
    // accepted (spec § "Provisioning and the container limit").
    let was_running = derived.state == ah_claude_cloud::CloudState::Running;
    if !was_running && args.provision_wait > 0 {
        if let Some(ah_claude_cloud::provision::ProvisionOutcome::Failed {
            capacity,
            category,
            detail,
        }) = super::launch::await_provision(
            &client,
            &args.id,
            outcome.sequence_num,
            std::time::Duration::from_secs(args.provision_wait),
        )
        .await
        {
            let message = format!(
                "the message reached {} but its sandbox was not provisioned ({}): {detail}",
                args.id,
                category.as_deref().unwrap_or("?")
            );
            let failed = if capacity {
                CloudCommandFailed::new(
                    "capacity_refused",
                    format!(
                        "{message}; the account is at its organization's container limit, so \
                         send it again when one of its sessions ends"
                    ),
                    ctx.json,
                )
            } else {
                CloudCommandFailed::new("provision_failed", message, ctx.json)
            };
            return Err(failed);
        }
    }
    if ctx.json {
        return ctx.print_json(&json!({
            "session_id": args.id,
            "sequence_num": outcome.sequence_num,
            "duplicate": outcome.duplicate,
        }));
    }
    ctx.print_line(format!(
        "sent to {}: sequence {}{}",
        args.id,
        outcome.sequence_num.map_or_else(|| "unknown".to_owned(), |s| s.to_string()),
        if outcome.duplicate {
            " (duplicate: the server already held it)"
        } else {
            ""
        }
    ))
}

// ---------------------------------------------------------------------------
// land

/// The states a session may be landed in: it has stopped, so its branch no
/// longer moves (spec § "`ah cloud land` (CLD-AREQ9)").
const LANDABLE_STATES: [CloudSessionState; 3] = [
    CloudSessionState::Finished,
    CloudSessionState::Idle,
    CloudSessionState::Archived,
];

/// Records each land step as the session's `lands` entry: a record holding
/// only the session id and that entry, merged into the registry like every
/// other write (it carries no observed fact, so it never wins over a read).
struct RegistryLandRecorder<'a> {
    registry: &'a Registry,
    session_id: String,
    /// The session's service as the registry names it (empty: Claude
    /// Code); the record's id is validated against it.
    service: String,
    sharing: Option<Sharing>,
}

#[async_trait::async_trait]
impl super::land::LandRecorder for RegistryLandRecorder<'_> {
    async fn record(&mut self, land: &CloudSessionLand) -> Result<(), String> {
        let record = CloudSessionRecord {
            session_id: self.session_id.clone(),
            service: self.service.clone(),
            lands: vec![land.clone()],
            ..CloudSessionRecord::default()
        };
        let written = self.registry.record(&record).await.map_err(|e| e.to_string())?;
        self.sharing = Some(written.sharing);
        Ok(())
    }
}

/// The landing `args` ask for, checked before anything is read: what is
/// landed, where, and from which checkout. The session's repository and
/// branches are filled in by the service's read.
pub(super) fn land_request(ctx: &Ctx, args: &LandArgs) -> CmdResult<super::land::LandRequest> {
    use super::land::{LandRequest, LandSource};

    let source = match (&args.bundle, &args.bundle_from_session) {
        (Some(file), _) => LandSource::BundleFile(file.clone()),
        (None, Some(path)) => LandSource::BundleInSession(path.clone()),
        (None, None) => LandSource::Branch(args.branch.clone()),
    };
    let request = LandRequest {
        session_id: args.id.clone(),
        checkout: args.checkout.clone(),
        remote: args.remote.clone(),
        to: args.to.clone(),
        source,
        session_repo: None,
        session_branches: Vec::new(),
        host: gethostname::gethostname().to_string_lossy().trim().to_owned(),
        echo_push_output: !ctx.json,
    };
    super::land::validate_request(&request)
        .map_err(|e| CloudCommandFailed::new("usage", e.to_string(), ctx.json))?;
    Ok(request)
}

/// The refusal of a session that has not stopped (it is printed as the
/// command's answer under `--json`).
pub(super) fn refuse_unstopped(
    ctx: &Ctx,
    id: &str,
    state: CloudSessionState,
    sharing: &Sharing,
) -> CmdResult<()> {
    if LANDABLE_STATES.contains(&state) {
        return Ok(());
    }
    let message = format!(
        "session_not_stopped: session {id} is {state}; only a finished, idle or archived \
         session is landed"
    );
    if ctx.json {
        ctx.print_json(&json!({
            "session_id": id,
            "status": "refused",
            "refusal": "session_not_stopped",
            "state": state,
            "steps": [],
            "registry": sharing,
        }))?;
    }
    Err(CloudCommandFailed {
        answered: true,
        ..CloudCommandFailed::new("land_refused", message, ctx.json)
    })
}

async fn land(ctx: &Ctx, args: &LandArgs) -> CmdResult<()> {
    use super::land::LandSource;

    validate_id(ctx, &args.id)?;
    let mut request = land_request(ctx, args)?;

    // Read the session (and record the read, as `status` does).
    let client = ctx.client(&args.common)?;
    let account = ctx.account(&args.common);
    let session = client.get_session(&args.id).await.map_err(|e| ctx.fail_cloud(&e))?;
    let page = client
        .events_page(&args.id, SortOrder::Desc, None, None)
        .await
        .map_err(|e| ctx.fail_cloud(&e))?;
    let facts = EventFacts::from_events(&page.data);
    let derived = derive_state(&session, &facts);
    let newest_seq = page.data.iter().filter_map(|e| e.sequence_num).max();
    let registry = ctx.registry().await?;
    let sharing = write_record(ctx, &registry, &session, &derived, &account, newest_seq).await?;
    refuse_unstopped(ctx, &args.id, registry_state(&derived), &sharing)?;
    request.session_repo = repository(&session);
    request.session_branches = session.external_metadata.branches();
    if let Some(branch) = &args.branch {
        // `--branch` also names the branch a bundle is read from.
        if !matches!(request.source, LandSource::Branch(_)) {
            request.session_branches = vec![branch.clone()];
        }
    }
    run_land(ctx, &request, &registry, "").await
}

/// Runs `request` in its checkout, recording each step on the session's
/// registry record, and prints the report (any service: the landing is
/// git's, the session only names what is landed). `service` is the
/// registry's name of the session's service (empty for Claude Code).
pub(super) async fn run_land(
    ctx: &Ctx,
    request: &super::land::LandRequest,
    registry: &Registry,
    service: &str,
) -> CmdResult<()> {
    let mut recorder = RegistryLandRecorder {
        registry,
        session_id: request.session_id.clone(),
        service: service.to_owned(),
        sharing: None,
    };
    let report = super::land::land(request, &mut recorder)
        .await
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?;
    let sharing = recorder.sharing.clone().unwrap_or(Sharing::LocalOnly);
    print_land_report(ctx, &report, &sharing)
}

/// Prints `land`'s report (JSON or lines) and answers its exit: `Ok` when
/// landed, else `land_refused` or `git_failed`, already answered.
pub(super) fn print_land_report(
    ctx: &Ctx,
    report: &super::land::LandReport,
    sharing: &Sharing,
) -> CmdResult<()> {
    use super::land::LandStatus;
    if ctx.json {
        let mut answer =
            serde_json::to_value(report).map_err(|e| ctx.fail_output(&anyhow::Error::new(e)))?;
        answer["registry"] =
            serde_json::to_value(sharing).map_err(|e| ctx.fail_output(&anyhow::Error::new(e)))?;
        ctx.print_json(&answer)?;
    } else {
        ctx.print_line(format!(
            "land {} ({} {}) -> {} {}",
            report.session_id,
            report.source.kind,
            report.source.name,
            report.target.url,
            report.target.branch
        ))?;
        for step in &report.steps {
            ctx.print_line(format!(
                "  {:<9} {:<8} {}",
                step.step.as_str(),
                step.status.as_str(),
                one_line(&step.detail)
            ))?;
        }
        if let Some(commit) = &report.landed_commit {
            ctx.print_line(format!("landed {commit}"))?;
        }
        if let Some(branch) = &report.work_branch {
            ctx.print_line(format!("work branch kept: {branch}"))?;
        }
    }
    let last = report.steps.last().map(|s| s.detail.clone()).unwrap_or_default();
    let failure = match report.status {
        LandStatus::Landed => return Ok(()),
        LandStatus::Refused => CloudCommandFailed::new("land_refused", last, ctx.json),
        LandStatus::Failed => CloudCommandFailed::new("git_failed", last, ctx.json),
    };
    Err(CloudCommandFailed {
        answered: true,
        ..failure
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_statuses_follow_the_spec_table() {
        let status = |code: &str| CloudCommandFailed::new(code, "x", false).exit_status();
        assert_eq!(status("usage"), 2);
        assert_eq!(status("invalid_session_id"), 2);
        assert_eq!(status("invalid_base_url"), 2);
        assert_eq!(status("login_missing"), 3);
        assert_eq!(status("login_expired"), 3);
        assert_eq!(status("not_found"), 4);
        assert_eq!(status("api"), 5);
        assert_eq!(status("transport"), 5);
        assert_eq!(status("registry"), 5);
        assert_eq!(status("device_bound_session"), 6);
        assert_eq!(status("session_archived"), 7);
        assert_eq!(status("policy_refused"), 8);
        assert_eq!(status("no_pending_approval"), 9);
        assert_eq!(status("land_refused"), 10);
        assert_eq!(status("trusted_device_required"), 11);
        assert_eq!(status("preflight_failed"), 12);
        assert_eq!(status("launch_refused"), 13);
        assert_eq!(status("aws_incomplete"), 14);
        assert_eq!(status("aws_doctor_failed"), 1);
        assert_eq!(status("aws"), 5);
        assert_eq!(status("unfit"), 19);
        assert_eq!(status("invalid_baseline"), 2);
    }

    #[test]
    fn tool_results_are_capped_unless_raw() {
        let long = "x".repeat(TOOL_RESULT_MAX_CHARS + 10);
        let capped = cap(&long, false);
        assert!(capped.starts_with(&"x".repeat(TOOL_RESULT_MAX_CHARS)));
        assert!(capped.contains("10 more characters"));
        assert_eq!(cap(&long, true), long);
    }

    #[test]
    fn fitted_text_is_one_line_bounded_and_secret_free() {
        assert_eq!(fit_text("a\nb", 10), "a b");
        assert_eq!(fit_text("abcdef", 3), "abc");
        assert_eq!(
            fit_text(
                "token sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123456789",
                500
            ),
            ""
        );
    }
}
