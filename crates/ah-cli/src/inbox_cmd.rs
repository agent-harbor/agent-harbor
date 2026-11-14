// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah inbox` (`specs/CLI/inbox.md`): the server's ordered inbox for scripts,
//! terminals and managers. Every command reads the order the server's
//! next-item selector computes (`GET /api/v1/inbox`); none computes its own.
//!
//! Implemented: `ah inbox list`. `watch`, `next` and `prev` need the inbox
//! stream and the server cursors (Fleet-and-Campaign-Manager FM9,
//! Front-End-Surfaces FES-M13).

use ah_rest_api_contract::{InboxItem, InboxItemKind, InboxResponse};
use anyhow::Result;
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout_line};

#[derive(Subcommand, Clone)]
pub enum InboxCommands {
    /// The inbox in selector order: one row per item with its position,
    /// kind, session, priority, boost and its one-line explanation
    List(InboxListArgs),
    /// The email threads agents conduct (EML-AREQ3): whose turn, new replies,
    /// follow-ups; record a reply, set a follow-up or close a thread
    Threads {
        #[command(flatten)]
        rest: RestTargetArgs,
        #[command(subcommand)]
        command: crate::email_threads_cmd::ThreadsCommand,
    },
}

#[derive(Args, Clone)]
pub struct InboxListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Only items of sessions in that lifecycle status (`running`, `paused`, ...)
    #[arg(long, value_name = "STATUS")]
    pub status: Option<String>,
    /// Only items of this kind (repeatable): blocked_question, ended_turn,
    /// permission_gate, login_request, approval_request, async_feedback
    #[arg(long, value_name = "KIND", value_parser = parse_kind)]
    pub kind: Vec<InboxItemKind>,
}

fn parse_kind(value: &str) -> Result<InboxItemKind, String> {
    serde_json::from_value(serde_json::Value::String(value.to_string())).map_err(|_| {
        format!(
            "unknown inbox item kind {value:?}: expected blocked_question, ended_turn, \
             permission_gate, login_request, approval_request or async_feedback"
        )
    })
}

/// Run `ah inbox <subcommand>`.
pub async fn handle_inbox_command(
    command: InboxCommands,
    config: &Config,
    json: bool,
) -> Result<()> {
    match command {
        InboxCommands::Threads { rest, command } => {
            let target = rest.client_or_observe_local_daemon(config).await?;
            crate::email_threads_cmd::run(
                command,
                crate::email_threads_cmd::Transport::Rest(&target),
                json,
            )
            .await
        }
        InboxCommands::List(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let inbox = target.rest_client().get_inbox().await?;
            let inbox = filter(inbox, &args)?;
            if json {
                // A JSON array of the items, each the object `ah inbox watch`
                // events carry.
                print_json(&inbox.items)
            } else {
                for line in list_lines(&inbox.items) {
                    write_stdout_line(line)?;
                }
                if inbox.items.is_empty() {
                    crate::rest_cli::write_stderr_line("Nothing waits for you.")?;
                }
                Ok(())
            }
        }
    }
}

/// Keep the items `args` selects, in the server's order and with its
/// positions (a filtered list still says where each item stands overall).
fn filter(mut inbox: InboxResponse, args: &InboxListArgs) -> Result<InboxResponse> {
    if let Some(status) = &args.status {
        let wanted: ah_rest_api_contract::SessionStatus =
            serde_json::from_value(serde_json::Value::String(status.clone()))
                .map_err(|_| anyhow::anyhow!("unknown session status {status:?}"))?;
        inbox.items.retain(|item| item.session.status == wanted);
    }
    if !args.kind.is_empty() {
        inbox.items.retain(|item| args.kind.contains(&item.kind));
    }
    Ok(inbox)
}

/// The human-readable rows: `position. [kind] label · priority · explanation`,
/// then the item's question, if any, on its own indented line.
pub fn list_lines(items: &[InboxItem]) -> Vec<String> {
    let mut lines = Vec::new();
    for item in items {
        // An item a daemon relays from a connected server names it.
        let label = match &item.server {
            Some(server) => format!("{} [{server}]", item.session.label()),
            None => item.session.label(),
        };
        lines.push(format!(
            "{:>2}. {:<16} {}  {}  {}",
            item.position,
            kind_label(item.kind),
            label,
            item.session.id,
            item.explanation
        ));
        if let Some(question) = &item.question {
            let first = question.lines().next().unwrap_or_default();
            lines.push(format!("    ? {first}"));
        }
    }
    lines
}

fn kind_label(kind: InboxItemKind) -> &'static str {
    match kind {
        InboxItemKind::BlockedQuestion => "question",
        InboxItemKind::EndedTurn => "turn ended",
        InboxItemKind::PermissionGate => "permission",
        InboxItemKind::LoginRequest => "login",
        InboxItemKind::ApprovalRequest => "approval",
        InboxItemKind::AsyncFeedback => "feedback",
    }
}
