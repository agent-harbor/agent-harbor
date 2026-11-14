// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a user-facing CLI subcommand; diagnostics go to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! The record of each external email thread an agent conducts, from the
//! command line (`specs/Communication-Channels.md` EML-AREQ3).
//!
//! Two front ends share these commands:
//!
//! - `ah inbox threads ...` is the person's view: the threads of the
//!   organization, those with a reply to act on first, read through the REST
//!   target the other `ah` commands use.
//! - `ah agent email-thread ...` is the agent's: the same commands over the
//!   task-scoped SDK credentials the agent's environment carries
//!   (`AH_SDK_BASE_URL`, `AH_SDK_TOKEN`); the server shows an agent only the
//!   threads it owns.
//!
//! Both speak the routes of `GET|PATCH /api/v1/email/threads/{id}`,
//! `PUT|DELETE .../follow-up`, `POST .../replies/{messageId}/record` and
//! `POST .../close`; neither computes anything of its own.

use std::io::Write;
use std::time::Duration;

use ah_rest_api_contract::{
    CloseThreadRequest, EmailReplyState, EmailThreadList, EmailThreadOutcome, EmailThreadTurn,
    EmailThreadView, RecordReplyRequest, ScheduleFollowUpRequest, UpdateThreadRequest,
};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Subcommand, ValueEnum};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::rest_cli::{RestTarget, encode_path_segment_path};

/// How a thread ended, as the command line spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutcomeArg {
    /// The counterparty quoted.
    Quote,
    /// An order was placed.
    Order,
    /// The counterparty declined.
    Refusal,
    /// The counterparty never answered.
    NoAnswer,
    /// Anything else (say what in `--note`).
    Other,
}

impl From<OutcomeArg> for EmailThreadOutcome {
    fn from(outcome: OutcomeArg) -> Self {
        match outcome {
            OutcomeArg::Quote => Self::Quote,
            OutcomeArg::Order => Self::Order,
            OutcomeArg::Refusal => Self::Refusal,
            OutcomeArg::NoAnswer => Self::NoAnswer,
            OutcomeArg::Other => Self::Other,
        }
    }
}

/// Whose turn, as the command line spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TurnArg {
    /// We wait for their answer.
    Them,
    /// A reply waits for us.
    Us,
    /// Done.
    Closed,
}

/// The thread commands.
#[derive(Subcommand, Clone, Debug)]
pub enum ThreadsCommand {
    /// The threads, those with a reply to act on first: counterparty, whose
    /// turn, new replies and the next follow-up
    List {
        /// Only threads on this turn
        #[arg(long, value_enum)]
        turn: Option<TurnArg>,
        /// Only threads that need attention: a reply to act on, or a reminder
        /// waiting on its approval
        #[arg(long)]
        needs_attention: bool,
    },
    /// One thread with its replies (each `new` until its summary is recorded)
    Show {
        /// The thread id (the Message-ID of its first message)
        id: String,
    },
    /// Set what was asked in the thread
    Asked {
        /// The thread id
        id: String,
        /// What was asked
        text: String,
    },
    /// Set the follow-up: a one-shot Scheduled Task that, when it passes with
    /// no reply, prepares a reminder under the approval rules
    FollowUp {
        /// The thread id
        id: String,
        /// When: an RFC 3339 instant with an explicit offset
        /// (2026-12-01T09:00:00+01:00)
        #[arg(long, value_name = "INSTANT")]
        at: String,
        /// The reminder to send (default: a short text the server writes)
        #[arg(long, value_name = "TEXT", conflicts_with = "reminder_file")]
        reminder: Option<String>,
        /// Read the reminder from this file
        #[arg(long, value_name = "PATH")]
        reminder_file: Option<std::path::PathBuf>,
    },
    /// Cancel the pending follow-up
    CancelFollowUp {
        /// The thread id
        id: String,
    },
    /// Record what a reply says: it stops being new
    RecordReply {
        /// The thread id
        id: String,
        /// The reply's Message-ID
        message_id: String,
        /// What the reply says
        #[arg(long, value_name = "TEXT")]
        summary: String,
    },
    /// Close the thread with its outcome
    Close {
        /// The thread id
        id: String,
        /// How it ended
        #[arg(long, value_enum)]
        outcome: OutcomeArg,
        /// A note
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
    },
}

/// The REST client of the thread routes over an agent's SDK credentials.
pub struct SdkHttp {
    base_url: String,
    token: String,
    http: reqwest::Client,
}

impl SdkHttp {
    /// The client of this process's task, from `AH_SDK_BASE_URL` and
    /// `AH_SDK_TOKEN`.
    pub fn from_env() -> Result<Self> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("{name} is not set: run this inside an agent session"))
        };
        Ok(Self {
            base_url: read("AH_SDK_BASE_URL")?.trim_end_matches('/').to_string(),
            token: read("AH_SDK_TOKEN")?,
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(60))
                .build()
                .context("build the HTTP client")?,
        })
    }
}

/// Where the thread commands send their requests.
pub enum Transport<'a> {
    /// A person's REST target.
    Rest(&'a RestTarget),
    /// An agent's task-scoped SDK credentials.
    Sdk(&'a SdkHttp),
}

impl Transport<'_> {
    async fn call<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T> {
        match self {
            Transport::Rest(target) => match (method.as_str(), body) {
                ("GET", _) => target.get_json(path).await,
                ("PATCH", Some(body)) => target.patch_json(path, body).await,
                ("PUT", Some(body)) => target.put_json(path, body).await,
                ("POST", Some(body)) => target.post_json(path, body).await,
                ("DELETE", _) => target.delete_json(path).await,
                (other, _) => bail!("unsupported request {other} {path}"),
            },
            Transport::Sdk(sdk) => {
                let url = format!("{}{path}", sdk.base_url);
                let mut request = sdk
                    .http
                    .request(method, &url)
                    .header("Authorization", format!("AhSdkToken {}", sdk.token));
                if let Some(body) = body {
                    request = request.json(body);
                }
                let response = request.send().await.with_context(|| format!("request {url}"))?;
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                if !status.is_success() {
                    bail!("{url} answered {status}: {}", text.trim());
                }
                serde_json::from_str(&text)
                    .with_context(|| format!("{url} answered unreadable JSON"))
            }
        }
    }
}

fn thread_path(id: &str, tail: &str) -> String {
    format!(
        "/api/v1/email/threads/{}{tail}",
        encode_path_segment_path(id).replace('/', "%2F")
    )
}

/// The request path of `command` and its body, when it is a request.
fn plan(command: &ThreadsCommand) -> Result<(reqwest::Method, String, Option<serde_json::Value>)> {
    use reqwest::Method;
    let json = |value: &dyn erased::Json| value.to_value();
    Ok(match command {
        ThreadsCommand::List {
            turn,
            needs_attention,
        } => {
            let mut query = Vec::new();
            if let Some(turn) = turn {
                let turn = match turn {
                    TurnArg::Them => EmailThreadTurn::Them,
                    TurnArg::Us => EmailThreadTurn::Us,
                    TurnArg::Closed => EmailThreadTurn::Closed,
                };
                query.push(format!(
                    "turn={}",
                    serde_json::to_value(turn)?.as_str().unwrap_or_default()
                ));
            }
            if *needs_attention {
                query.push("needsAttention=true".to_string());
            }
            let suffix = if query.is_empty() {
                String::new()
            } else {
                format!("?{}", query.join("&"))
            };
            (Method::GET, format!("/api/v1/email/threads{suffix}"), None)
        }
        ThreadsCommand::Show { id } => (Method::GET, thread_path(id, ""), None),
        ThreadsCommand::Asked { id, text } => (
            Method::PATCH,
            thread_path(id, ""),
            Some(json(&UpdateThreadRequest {
                asked: Some(text.clone()),
            })),
        ),
        ThreadsCommand::FollowUp {
            id,
            at,
            reminder,
            reminder_file,
        } => {
            let reminder_text = match (reminder, reminder_file) {
                (Some(text), _) => Some(text.clone()),
                (None, Some(path)) => Some(
                    std::fs::read_to_string(path)
                        .with_context(|| format!("read the reminder from {}", path.display()))?,
                ),
                (None, None) => None,
            };
            // The server validates the instant too; refusing an offset-less one
            // here names the flag.
            chrono::DateTime::parse_from_rfc3339(at.trim()).map_err(|error| {
                anyhow!(
                    "--at {at:?} is not an RFC 3339 instant with an explicit offset \
                     (2026-12-01T09:00:00+01:00 or ...Z): {error}"
                )
            })?;
            (
                Method::PUT,
                thread_path(id, "/follow-up"),
                Some(json(&ScheduleFollowUpRequest {
                    at: at.trim().to_string(),
                    reminder_text,
                })),
            )
        }
        ThreadsCommand::CancelFollowUp { id } => {
            (Method::DELETE, thread_path(id, "/follow-up"), None)
        }
        ThreadsCommand::RecordReply {
            id,
            message_id,
            summary,
        } => (
            Method::POST,
            thread_path(
                id,
                &format!(
                    "/replies/{}/record",
                    encode_path_segment_path(message_id.trim_matches(['<', '>']))
                        .replace('/', "%2F")
                ),
            ),
            Some(json(&RecordReplyRequest {
                summary: summary.clone(),
            })),
        ),
        ThreadsCommand::Close { id, outcome, note } => (
            Method::POST,
            thread_path(id, "/close"),
            Some(json(&CloseThreadRequest {
                outcome: (*outcome).into(),
                note: note.clone(),
            })),
        ),
    })
}

/// A tiny object-safe way to turn a request body into JSON inside [`plan`].
mod erased {
    pub trait Json {
        fn to_value(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Json for T {
        fn to_value(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
        }
    }
}

fn turn_label(turn: EmailThreadTurn) -> &'static str {
    match turn {
        EmailThreadTurn::Them => "waiting on them",
        EmailThreadTurn::Us => "waiting on us",
        EmailThreadTurn::Closed => "closed",
    }
}

/// One row of the thread list.
pub fn list_row(thread: &EmailThreadView) -> String {
    let follow_up = thread
        .follow_up
        .as_ref()
        .map(|follow_up| format!(", follow up {}", follow_up.at))
        .unwrap_or_default();
    let reminder = thread
        .reminder
        .as_ref()
        .filter(|_| thread.needs_attention && thread.turn != EmailThreadTurn::Us)
        .map(|reminder| format!(", reminder {:?}", reminder.state))
        .unwrap_or_default();
    let outcome = thread
        .outcome
        .and_then(|outcome| serde_json::to_value(outcome).ok())
        .and_then(|value| value.as_str().map(str::to_string))
        .map(|outcome| format!(", outcome {outcome}"))
        .unwrap_or_default();
    format!(
        "{} {:<16} {}  {}  new replies {}, last sent {}{follow_up}{reminder}{outcome}",
        if thread.needs_attention { "!" } else { " " },
        turn_label(thread.turn),
        thread.counterparty,
        thread.subject,
        thread.new_replies,
        thread.last_sent_at,
    ) + &format!("  [{}]", thread.id)
}

/// The lines of one thread with its replies.
pub fn show_lines(thread: &EmailThreadView) -> Vec<String> {
    let mut lines = vec![
        list_row(thread),
        format!("  asked: {}", thread.asked),
        format!("  owner: {} {}", thread.owner.kind, thread.owner.id),
    ];
    if let Some(note) = &thread.outcome_note {
        lines.push(format!("  note: {note}"));
    }
    if let Some(reminder) = &thread.reminder {
        lines.push(format!(
            "  reminder {} ({:?}){}",
            reminder.request_id,
            reminder.state,
            reminder.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default()
        ));
    }
    for reply in &thread.replies {
        let state = match reply.state {
            EmailReplyState::New => "NEW",
            EmailReplyState::Recorded => "recorded",
        };
        lines.push(format!(
            "  reply <{}> from {} at {} [{state}]",
            reply.message_id, reply.from, reply.received_at
        ));
        match &reply.summary {
            Some(summary) => lines.push(format!("    summary: {summary}")),
            None => lines.push(format!(
                "    {}",
                reply.excerpt.lines().next().unwrap_or_default()
            )),
        }
    }
    lines
}

/// Run `command` over `transport` and print the result (JSON with `json`).
pub async fn run(command: ThreadsCommand, transport: Transport<'_>, json: bool) -> Result<()> {
    let (method, path, body) = plan(&command)?;
    let mut out = std::io::stdout().lock();
    if matches!(command, ThreadsCommand::List { .. }) {
        let list: EmailThreadList = transport.call(method, &path, body.as_ref()).await?;
        if json {
            writeln!(out, "{}", serde_json::to_string(&list.items)?)?;
        } else {
            for thread in &list.items {
                writeln!(out, "{}", list_row(thread))?;
            }
            if list.items.is_empty() {
                eprintln!("No email threads.");
            }
        }
        return Ok(());
    }
    let thread: EmailThreadView = transport.call(method, &path, body.as_ref()).await?;
    if json {
        writeln!(out, "{}", serde_json::to_string(&thread)?)?;
    } else {
        for line in show_lines(&thread) {
            writeln!(out, "{line}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_name_the_routes_and_encode_ids() {
        let (method, path, body) = plan(&ThreadsCommand::Show {
            id: "a1+b@acme.test".to_string(),
        })
        .unwrap();
        assert_eq!(method, reqwest::Method::GET);
        assert_eq!(path, "/api/v1/email/threads/a1%2Bb%40acme.test");
        assert!(body.is_none());

        let (method, path, body) = plan(&ThreadsCommand::RecordReply {
            id: "t@acme.test".to_string(),
            message_id: "<m/1@dealer.example.test>".to_string(),
            summary: "quoted".to_string(),
        })
        .unwrap();
        assert_eq!(method, reqwest::Method::POST);
        assert_eq!(
            path,
            "/api/v1/email/threads/t%40acme.test/replies/m%2F1%40dealer.example.test/record"
        );
        assert_eq!(body.unwrap()["summary"], "quoted");

        let (_, path, _) = plan(&ThreadsCommand::List {
            turn: Some(TurnArg::Us),
            needs_attention: true,
        })
        .unwrap();
        assert_eq!(path, "/api/v1/email/threads?turn=us&needsAttention=true");
    }

    #[test]
    fn a_follow_up_instant_needs_an_offset() {
        let make = |at: &str| ThreadsCommand::FollowUp {
            id: "t".to_string(),
            at: at.to_string(),
            reminder: None,
            reminder_file: None,
        };
        assert!(plan(&make("2026-12-01T09:00:00+01:00")).is_ok());
        assert!(plan(&make("2026-12-01T09:00:00")).is_err());
        assert!(plan(&make("tomorrow")).is_err());
    }
}
