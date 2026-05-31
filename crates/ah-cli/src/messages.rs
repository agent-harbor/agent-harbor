// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah messages` — channel message history tools.
//!
//! The Telegram-chat dispatcher (see ah-rest-server) tells the agent it is
//! chatting with a user and to use `ah messages list` to read prior turns
//! in the current conversation.  This command is the agent-facing surface
//! over the `GET /api/v1/messages` REST endpoint.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json_value};
use clap::{Args, Subcommand};

#[derive(Args)]
pub struct MessagesArgs {
    #[command(subcommand)]
    pub command: MessagesCommands,
}

#[derive(Subcommand)]
pub enum MessagesCommands {
    /// List messages in the current conversation (or filter by channel/chat).
    List(MessagesListArgs),
}

#[derive(Args)]
pub struct MessagesListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Channel type filter (e.g. `telegram`).  Defaults to `AH_CHAT_CHANNEL`
    /// when the dispatcher launched the agent.
    #[arg(long)]
    pub channel: Option<String>,

    /// Conversation id filter (Telegram `chat_id`).  Defaults to
    /// `AH_CHAT_ID`.
    #[arg(long = "chat-id", alias = "conversation-id")]
    pub chat_id: Option<String>,

    /// Restrict to one session id.  Defaults to `AH_CHAT_SESSION_ID`.
    #[arg(long)]
    pub session: Option<String>,

    /// Inclusive lower bound on the message timestamp (unix seconds).
    /// Mutually exclusive with `--all`.
    #[arg(long = "since-timestamp")]
    pub since_timestamp: Option<i64>,

    /// Show full history for this chat instead of just the current session.
    #[arg(long, conflicts_with = "session")]
    pub all: bool,

    /// Cap on the number of rows returned (most recent first).
    #[arg(long)]
    pub limit: Option<i64>,
}

pub async fn run(args: &MessagesArgs, config: &Config, json: bool) -> anyhow::Result<()> {
    match &args.command {
        MessagesCommands::List(list_args) => run_list(list_args, config, json).await,
    }
}

async fn run_list(args: &MessagesListArgs, config: &Config, json: bool) -> anyhow::Result<()> {
    let target = args.rest.client(config)?;

    let channel = args.channel.clone().or_else(|| std::env::var("AH_CHAT_CHANNEL").ok());
    let chat_id = args.chat_id.clone().or_else(|| std::env::var("AH_CHAT_ID").ok());
    // `--all` widens to the whole conversation; otherwise default to the
    // dispatcher-injected session id so the agent sees only the current chat
    // turn-cluster.
    let session_id = if args.all {
        None
    } else {
        args.session.clone().or_else(|| std::env::var("AH_CHAT_SESSION_ID").ok())
    };

    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(c) = channel {
        pairs.push(("channel".to_string(), c));
    }
    if let Some(id) = chat_id {
        pairs.push(("conversation_id".to_string(), id));
    }
    if let Some(s) = session_id {
        pairs.push(("session_id".to_string(), s));
    }
    if let Some(ts) = args.since_timestamp {
        pairs.push(("since_timestamp".to_string(), ts.to_string()));
    }
    if let Some(limit) = args.limit {
        pairs.push(("limit".to_string(), limit.to_string()));
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .finish();
    let path = if query.is_empty() {
        "/api/v1/messages".to_string()
    } else {
        format!("/api/v1/messages?{query}")
    };

    let response: serde_json::Value = target.get_json(&path).await?;
    if json {
        print_json_value(response)?;
    } else {
        let messages = response.as_array().cloned().unwrap_or_default();
        if messages.is_empty() {
            println!("(no messages)");
        } else {
            for msg in &messages {
                print_one_message(msg);
            }
        }
    }
    Ok(())
}

fn print_one_message(msg: &serde_json::Value) {
    let direction = msg.get("direction").and_then(|v| v.as_str()).unwrap_or("?");
    let sender = msg.get("sender").and_then(|v| v.as_str()).unwrap_or("?");
    let content = msg.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let ts = msg.get("timestamp").and_then(|v| v.as_i64()).unwrap_or(0);
    let marker = match direction {
        "inbound" => "← ",
        "outbound" => "→ ",
        _ => "? ",
    };
    println!("[{ts}] {marker}{sender}: {content}");
}
