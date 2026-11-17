// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah proposals` (`specs/CLI/proposals.md`): inspect and act on the write-gated
//! SaaS tool calls the Connector Tool Gateway held for approval
//! (`specs/Department-SaaS-Connectors.md`, milestone M3).
//!
//! Every command goes through the server's `/api/v1/proposals` endpoints; none
//! reads the proposal store or the artifacts itself, so a proposal is listed, decided
//! and executed by the one component that owns it. `approve` is the only command
//! that causes an external effect, and it does so on the server, once, under the
//! proposal id as the idempotency key; a replay is refused there.

use std::fmt::Write as _;
use std::path::PathBuf;

use ah_rest_api_contract::{Proposal, ProposalStatus};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use url::Url;

use crate::config::Config;
use crate::rest_cli::{
    RestTarget, RestTargetArgs, describe_rest_client_error, print_json, write_stdout_line,
};

/// `ah proposals` subcommands.
#[derive(Subcommand, Clone)]
pub enum ProposalsCommands {
    /// List held write-gated tool calls, oldest first
    List(ListArgs),
    /// Show one proposal: the exact call, its approval route, the decision and
    /// where its effect stands
    Show(ShowArgs),
    /// Approve a proposal and execute the held call once (a replay is refused)
    Approve(ApproveArgs),
    /// Reject a proposal; it will never run
    Reject(RejectArgs),
}

/// Arguments of `ah proposals list`.
#[derive(Args, Clone)]
pub struct ListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Only proposals of this department (`finance`, `marketing`, `legal`, ...)
    #[arg(long, value_name = "DEPT")]
    pub department: Option<String>,
    /// Only proposals in this state
    #[arg(long, value_name = "STATUS", value_parser = ["pending", "approved", "rejected"])]
    pub status: Option<String>,
    /// Print the proposals as a JSON array
    #[arg(long)]
    pub json: bool,
}

/// Arguments of `ah proposals show`.
#[derive(Args, Clone)]
pub struct ShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The proposal id (`prop_<ULID>`)
    #[arg(value_name = "PROPOSAL_ID")]
    pub id: String,
}

/// Arguments of `ah proposals approve`.
#[derive(Args, Clone)]
pub struct ApproveArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The proposal id (`prop_<ULID>`)
    #[arg(value_name = "PROPOSAL_ID")]
    pub id: String,
    /// A note recorded with the decision
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,
}

/// Arguments of `ah proposals reject`.
#[derive(Args, Clone)]
pub struct RejectArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The proposal id (`prop_<ULID>`)
    #[arg(value_name = "PROPOSAL_ID")]
    pub id: String,
    /// Why it is rejected (recorded with the decision and shown to the team)
    #[arg(long, value_name = "REASON")]
    pub note: String,
}

/// This machine's running daemon, as its PID file advertises it: its REST base
/// URL and its connector proposal directory (beside the database the daemon
/// opened). `None` when no live daemon advertises a REST endpoint.
fn local_daemon() -> Option<(Url, PathBuf)> {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    let pid_file = crate::daemon::read_pid_file_opt(&pid_file_path).ok()??;
    if !crate::daemon::is_pid_alive(pid_file.pid) {
        return None;
    }
    let rest = pid_file.rest.as_ref()?;
    let base = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file_path, rest).ok()?;
    let url = Url::parse(&base).ok()?;
    let proposal_dir = pid_file
        .database
        .as_deref()
        .map(ah_rest_server::handlers::proposals::proposal_dir_beside)
        .or_else(ah_rest_server::handlers::proposals::default_proposal_dir)?;
    Some((url, proposal_dir))
}

/// Whether two base URLs name the same server (scheme, host and port).
fn same_server(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// The local approver credential to present to `target`, read from the
/// connector proposal directory of this machine's daemon, **only when `target`
/// is that daemon**: the credential is the owner's secret for their own
/// daemon and is never sent to another server. It is only read, never created
/// (the daemon creates it at startup, before any session can launch), and the
/// directory is hidden from every sandbox, so a sandboxed agent running
/// `ah proposals approve` cannot present it.
///
/// A target that is this daemon with no credential readable is an error,
/// unless the caller authenticates explicitly (`--api-key`/`--bearer-token`),
/// in which case the server checks that principal instead.
pub(crate) fn approver_token_for(
    target: &RestTarget,
    rest: &RestTargetArgs,
) -> Result<Option<String>> {
    let Some((daemon_url, proposal_dir)) = local_daemon() else {
        return Ok(None);
    };
    if !same_server(target.base_url(), &daemon_url) {
        return Ok(None);
    }
    let explicit_auth = rest.api_key.is_some() || rest.bearer_token.is_some();
    match ah_rest_server::handlers::proposals::read_approver_token(&proposal_dir) {
        Ok(Some(token)) => Ok(Some(token)),
        Ok(None) | Err(_) if explicit_auth => Ok(None),
        Ok(None) => bail!(
            "the local approver credential ({}) does not exist. The daemon creates it when it \
             starts, so restart the daemon. Run from inside a sandbox, the connector \
             proposal directory is hidden and a proposal cannot be decided without signing in",
            proposal_dir
                .join(ah_rest_server::handlers::proposals::APPROVER_TOKEN_FILE)
                .display()
        ),
        Err(err) => bail!("the local approver credential cannot be read: {err}"),
    }
}

fn failed(action: &str, error: &ah_rest_client::RestClientError) -> anyhow::Error {
    anyhow::anyhow!("{action} failed: {}", describe_rest_client_error(error))
}

/// Run `ah proposals <subcommand>`.
pub async fn handle_proposals_command(
    command: ProposalsCommands,
    config: &Config,
    json: bool,
) -> Result<()> {
    match command {
        ProposalsCommands::List(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let listed = target
                .rest_client()
                .list_proposals(args.department.as_deref(), args.status.as_deref())
                .await
                .map_err(|error| failed("listing proposals", &error))?;
            if json || args.json {
                print_json(&listed.proposals)
            } else {
                for line in list_lines(&listed.proposals) {
                    write_stdout_line(line)?;
                }
                if listed.proposals.is_empty() {
                    crate::rest_cli::write_stderr_line("No proposals.")?;
                }
                Ok(())
            }
        }
        ProposalsCommands::Show(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let proposal = target
                .rest_client()
                .get_proposal(&args.id)
                .await
                .map_err(|error| failed("showing the proposal", &error))?;
            if json {
                print_json(&proposal)
            } else {
                write_stdout_line(show_text(&proposal))
            }
        }
        ProposalsCommands::Approve(args) => {
            let target = args.rest.client_or_start_local_daemon(config).await?;
            let token = approver_token_for(&target, &args.rest)?;
            let proposal = target
                .rest_client()
                .approve_proposal(&args.id, args.note.as_deref(), token.as_deref())
                .await
                .map_err(|error| failed("approving the proposal", &error))?;
            report_decision(&proposal, json)
        }
        ProposalsCommands::Reject(args) => {
            let target = args.rest.client_or_start_local_daemon(config).await?;
            let token = approver_token_for(&target, &args.rest)?;
            let proposal = target
                .rest_client()
                .reject_proposal(&args.id, Some(&args.note), token.as_deref())
                .await
                .map_err(|error| failed("rejecting the proposal", &error))?;
            report_decision(&proposal, json)
        }
    }
}

/// Print what a decision did. An approval whose effect did not complete is
/// reported and is an error (a non-zero exit): the decision is recorded, but
/// the call did not run, and a script must not read that as success.
fn report_decision(proposal: &Proposal, json: bool) -> Result<()> {
    if json {
        print_json(proposal)?;
    } else {
        write_stdout_line(decision_line(proposal))?;
    }
    match (proposal.status, proposal.execution.state.as_str()) {
        (ProposalStatus::Approved, "failed") => bail!(
            "proposal {} was approved but its call failed{}",
            proposal.id,
            if proposal.execution.retryable == Some(true) {
                "; nothing was sent, approve it again to retry"
            } else {
                "; the connector refused it and it is not retried"
            }
        ),
        (ProposalStatus::Approved, "ambiguous") => bail!(
            "proposal {} was approved but it is unknown whether its call reached the connector \
             ({}); it is not re-sent, because that could do the effect twice",
            proposal.id,
            proposal.execution.reason.as_deref().unwrap_or("no answer")
        ),
        (ProposalStatus::Approved, "executing") => bail!(
            "proposal {} was approved and its call is still being executed",
            proposal.id
        ),
        _ => Ok(()),
    }
}

/// The one-line outcome of a decision.
pub fn decision_line(proposal: &Proposal) -> String {
    match proposal.status {
        ProposalStatus::Rejected => format!("Rejected {}.", proposal.id),
        ProposalStatus::Pending => format!("{} is still pending.", proposal.id),
        ProposalStatus::Approved => match &proposal.execution.receipt {
            Some(receipt) if proposal.execution.state == "executed" => format!(
                "Approved {} and executed {}: {}{} (idempotency key {}).",
                proposal.id,
                proposal.tool,
                receipt.outcome,
                receipt.status.map(|status| format!(", HTTP {status}")).unwrap_or_default(),
                receipt.idempotency_key
            ),
            _ => format!(
                "Approved {}; its call is {}.",
                proposal.id, proposal.execution.state
            ),
        },
    }
}

fn status_label(proposal: &Proposal) -> String {
    match proposal.status {
        ProposalStatus::Pending => "pending".to_string(),
        ProposalStatus::Rejected => "rejected".to_string(),
        ProposalStatus::Approved => format!("approved/{}", proposal.execution.state),
    }
}

fn amount_label(amount: Option<f64>) -> String {
    amount.map_or_else(|| "-".to_string(), |amount| format!("{amount:.2}"))
}

/// The human rows of `ah proposals list`:
/// `ID  STATUS  DEPARTMENT  CATEGORY  AMOUNT_USD  TOOL`.
pub fn list_lines(proposals: &[Proposal]) -> Vec<String> {
    proposals
        .iter()
        .map(|proposal| {
            format!(
                "{}  {:<20} {:<10} {:<20} {:>12}  {}",
                proposal.id,
                status_label(proposal),
                proposal.department,
                proposal.approval_category,
                amount_label(proposal.amount_usd),
                proposal.tool
            )
        })
        .collect()
}

/// The text of `ah proposals show`.
pub fn show_text(proposal: &Proposal) -> String {
    let mut out = String::new();
    let mut line = |label: &str, value: String| {
        let _ = writeln!(out, "{label:<12} {value}");
    };
    line("Proposal:", proposal.id.clone());
    line("Status:", status_label(proposal));
    line(
        "Connector:",
        format!(
            "{} (department {})",
            proposal.extension, proposal.department
        ),
    );
    line("Tool:", proposal.tool.clone());
    line("Category:", proposal.approval_category.clone());
    if let Some(amount) = proposal.amount_usd {
        line("Amount:", format!("{amount:.2} USD"));
    }
    if let Some(session) = &proposal.session_id {
        line("Session:", session.clone());
    }
    line("Created:", proposal.created_at.clone());
    line("Artifact:", proposal.artifact_path.clone());
    let routing = &proposal.routing;
    let chain = if routing.chain.is_empty() {
        "none".to_string()
    } else {
        routing.chain.join(" > ")
    };
    let routed = match routing.notify_level.and_then(|index| routing.levels.get(index)) {
        Some(level) if level.covering.is_empty() => format!("{} (by role)", level.role),
        Some(level) => format!("{} ({})", level.role, level.covering.join(", ")),
        None => routing.outcome.replace('_', " "),
    };
    line("Routing:", format!("chain {chain}; {routed}"));
    if let Some(decision) = &proposal.decision {
        let who = decision.person.clone().unwrap_or_else(|| decision.subject.clone());
        let mut text = format!("{} by {who} at {}", proposal.status_word(), decision.at);
        if let Some(note) = &decision.note {
            let _ = write!(text, ": {note}");
        }
        line("Decision:", text);
    }
    for escalation in &proposal.escalations {
        let from = escalation
            .from_person
            .clone()
            .unwrap_or_else(|| escalation.from_subject.clone());
        line(
            "Escalated:",
            format!(
                "{from} tried to approve over their envelope; {}",
                escalation.to_role.as_ref().map_or_else(
                    || "no level covers the amount".to_string(),
                    |role| format!("escalated to {role}")
                )
            ),
        );
    }
    let execution = &proposal.execution;
    let mut effect = execution.state.clone();
    if let Some(receipt) = &execution.receipt {
        let _ = write!(
            effect,
            " ({}{}, {} attempt{}, idempotency key {})",
            receipt.outcome,
            receipt.status.map(|status| format!(", HTTP {status}")).unwrap_or_default(),
            receipt.attempts,
            if receipt.attempts == 1 { "" } else { "s" },
            receipt.idempotency_key
        );
    }
    if let Some(reason) = &execution.reason {
        let _ = write!(effect, " ({reason})");
    }
    line("Execution:", effect);
    let _ = writeln!(out, "\n{}", proposal.summary);
    let _ = writeln!(
        out,
        "\nPayload (sent to the connector if approved):\n{}",
        serde_json::to_string_pretty(&proposal.arguments).unwrap_or_default()
    );
    out.trim_end().to_string()
}

trait StatusWord {
    fn status_word(&self) -> &'static str;
}

impl StatusWord for Proposal {
    fn status_word(&self) -> &'static str {
        match self.status {
            ProposalStatus::Pending => "pending",
            ProposalStatus::Approved => "approved",
            ProposalStatus::Rejected => "rejected",
        }
    }
}
