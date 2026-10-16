// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent notification-hook` — the **hook-mediated reader** of the
//! per-session agent notification queue (`specs/Agent-Notification-Channel.md`
//! § "Tiers", `native-hook`; milestone M4).
//!
//! ```text
//! ah agent notification-hook --format codex|gemini|cline [--session <id>]
//! ```
//!
//! Agent Harbor installs this command into the coding agent's own hook
//! configuration (`ah_agents::notification_capability::hook`). The agent runs
//! it at each tool call or model step with its hook payload on stdin; it
//! drains the events the session has not yet been handed and prints the
//! agent's hook output carrying them, framed so a `trust: external` event is
//! visibly untrusted. Delivery therefore happens **at the agent's next tool
//! call or model step**, never at the instant an event is produced.
//!
//! Three properties make it safe to run inside someone else's tool loop:
//!
//!   * **Never twice.** The drain goes through the queue's persisted
//!     per-reader cursor
//!     ([`AgentEventQueue::drain_for_reader`](ah_notification_routing::AgentEventQueue::drain_for_reader)),
//!     which reads and advances it in one write transaction. A later tool call
//!     is handed only what arrived since, and two tool calls running the hook
//!     in parallel split the queue between them rather than both delivering it.
//!   * **Never breaks the tool call.** Every failure — no session, no
//!     database, an unresolvable session, a database error — is logged and
//!     answered with the agent's "no effect" output (`{}`), exit status 0.
//!     An agent that treats a failing hook as a blocked tool call (Gemini CLI
//!     reads a non-zero exit with plain output as a deny) must not lose its
//!     tool result because a notification could not be read.
//!   * **Only the agent's format on stdout.** Diagnostics go to the log file
//!     (`main.rs` routes this command's logging to a file), because the agent
//!     parses stdout — Codex rejects the whole output on one unknown field —
//!     and Gemini CLI reads *stderr* as the output when stdout is empty.
//!
//! An invocation for an event the hook does not answer drains nothing, so an
//! event is never consumed by an invocation that cannot deliver it.
//!
//! ## Tenancy
//!
//! As for `ah agent monitor`: the session is resolved within the organization
//! the session environment names (`AH_TENANT_ID`, default tenant otherwise),
//! and the queue is drained under the organization on the *session record*. A
//! session id belonging to another organization resolves to nothing, and the
//! hook delivers nothing.

use std::io::{Read, Write};
use std::path::PathBuf;

use ah_agents::notification_capability::hook::{render_context, render_output};
use ah_agents::notification_capability::{
    HOOK_READER, HookFormat, HookInvocation, HookNotice, MAX_EVENTS_PER_DELIVERY, NOOP_OUTPUT,
    NoticeTrust,
};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionRecords, NotificationEvent, NotificationStore,
    SqliteAgentSessionRecords, Trust,
};
use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use tracing::{debug, info, warn};

/// The largest hook payload read from stdin. Payloads carry the tool's input
/// and response, which can be large; the hook needs only the event name, but
/// it must consume what the agent writes so the agent never blocks on a full
/// pipe.
const MAX_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// `--format`: the agent whose hook contract to speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NotificationHookFormat {
    /// Codex: `hookSpecificOutput.additionalContext` on `PostToolUse` and
    /// `UserPromptSubmit`.
    Codex,
    /// Gemini CLI: `hookSpecificOutput.additionalContext` on `AfterTool`,
    /// appended to the tool result.
    Gemini,
    /// Cline: `contextModification` on `PostToolUse`, injected as a
    /// `<hook_context>` block.
    Cline,
}

impl From<NotificationHookFormat> for HookFormat {
    fn from(format: NotificationHookFormat) -> Self {
        match format {
            NotificationHookFormat::Codex => HookFormat::Codex,
            NotificationHookFormat::Gemini => HookFormat::Gemini,
            NotificationHookFormat::Cline => HookFormat::Cline,
        }
    }
}

/// Arguments for `ah agent notification-hook`.
#[derive(Args, Clone, Debug)]
pub struct AgentNotificationHookArgs {
    /// The hook contract to speak: the agent that runs this hook.
    #[arg(long, value_enum)]
    pub format: NotificationHookFormat,

    /// Session whose notification queue to drain. Defaults to the session
    /// this process runs inside (`AH_SESSION_ID`), which the agent's hooks
    /// inherit from the agent.
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
}

/// Where the hook finds its session, its organization and its queue —
/// resolved from the process environment in production and passed in by
/// tests.
#[derive(Debug, Clone)]
pub struct HookEnvironment {
    /// The session to drain, if one is known.
    pub session_id: Option<String>,
    /// The organization the caller acts inside.
    pub org_id: String,
    /// The daemon database holding the session records and the queue.
    pub database: Option<PathBuf>,
}

/// What one hook run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// The bytes for stdout: the agent's output format.
    pub output: String,
    /// The ids handed to the agent by this run.
    pub delivered: Vec<u64>,
}

impl HookOutcome {
    fn noop() -> Self {
        Self {
            output: NOOP_OUTPUT.to_string(),
            delivered: Vec::new(),
        }
    }
}

impl AgentNotificationHookArgs {
    /// Read the agent's payload, deliver, print, exit 0.
    pub async fn run(self) -> Result<()> {
        let mut payload = String::new();
        if let Err(error) = std::io::stdin().take(MAX_PAYLOAD_BYTES).read_to_string(&mut payload) {
            // An unreadable payload names no event; `deliver` answers it with
            // the no-op output.
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                "could not read the hook payload from stdin: {error}"
            );
            payload.clear();
        }
        let environment = HookEnvironment {
            session_id: self
                .session
                .clone()
                .or_else(|| std::env::var(super::monitor::ENV_SESSION_ID).ok())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            org_id: super::monitor::authenticated_org(),
            database: super::monitor::session_database_path().ok(),
        };
        let outcome = deliver(self.format.into(), &payload, &environment).await;
        let mut stdout = std::io::stdout().lock();
        // The batch is already marked delivered: a write failure here loses it
        // rather than delivering it twice (see `drain_for_reader`).
        if let Err(error) = writeln!(stdout, "{}", outcome.output).and_then(|()| stdout.flush()) {
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                delivered = ?outcome.delivered,
                "could not write the hook output; these events are lost to this agent: {error}"
            );
        }
        Ok(())
    }
}

/// One hook run: decide what the agent's payload asks for, drain, render.
/// Never fails — every failure is logged and becomes the no-op output.
pub async fn deliver(
    format: HookFormat,
    payload: &str,
    environment: &HookEnvironment,
) -> HookOutcome {
    let invocation = HookInvocation::parse(format, payload);
    let event = match invocation.output_event(format) {
        Ok(event) => event,
        Err(unsupported) => {
            debug!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                "{unsupported}; delivering nothing and draining nothing"
            );
            return HookOutcome::noop();
        }
    };
    match drain(format, event, environment).await {
        Ok(outcome) => outcome,
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                format = format.as_str(),
                "could not drain the session's notification queue; delivering nothing: {error:#}"
            );
            HookOutcome::noop()
        }
    }
}

async fn drain(
    format: HookFormat,
    event: &str,
    environment: &HookEnvironment,
) -> Result<HookOutcome> {
    let Some(session_id) = environment.session_id.as_deref() else {
        debug!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            "not running inside an Agent Harbor session; nothing to deliver"
        );
        return Ok(HookOutcome::noop());
    };
    let Some(database) = environment.database.as_deref().filter(|path| path.exists()) else {
        debug!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            session_id,
            "no session database; nothing to deliver"
        );
        return Ok(HookOutcome::noop());
    };
    // `open_at_url` migrates idempotently, as the producers' path does
    // (`session_progress`): the hook writes its cursor, so it may be the
    // first writer on a database a pre-0004 binary created. The file exists
    // (checked above), so nothing is conjured.
    let store = NotificationStore::open_at_url(&format!("sqlite:{}", database.display()))
        .await
        .with_context(|| {
            format!(
                "could not open the notification store at {}",
                database.display()
            )
        })?;
    let records = SqliteAgentSessionRecords::new(store.pool().clone());
    let Some(target) = records
        .resolve_within_org(&environment.org_id, session_id)
        .await
        .context("could not resolve the session record")?
    else {
        debug!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            session_id,
            "no such session in this organization; nothing to deliver"
        );
        return Ok(HookOutcome::noop());
    };
    // A reader appends nothing; an empty allowlist makes that structural.
    let queue = AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new());
    let drained = queue
        .drain_for_reader(
            &target.org_id,
            &target.session_id,
            HOOK_READER,
            MAX_EVENTS_PER_DELIVERY,
        )
        .await
        .context("could not drain the session's notification queue")?;
    let notices: Vec<HookNotice> = drained.events.iter().map(notice_of).collect();
    let delivered: Vec<u64> = drained.events.iter().map(|event| event.id).collect();
    let context = render_context(format, &notices, drained.remaining);
    if !delivered.is_empty() {
        info!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            format = format.as_str(),
            session_id = %target.session_id,
            event,
            delivered = ?delivered,
            remaining = drained.remaining,
            "delivered notifications into the agent's context"
        );
    }
    Ok(HookOutcome {
        output: render_output(format, event, context.as_deref()),
        delivered,
    })
}

fn notice_of(event: &NotificationEvent) -> HookNotice {
    HookNotice {
        id: event.id,
        kind: event.kind.as_str().to_string(),
        severity: event.severity.as_str().to_string(),
        source: event.source.clone(),
        summary: event.summary.clone(),
        follow_up: event.follow_up.clone(),
        trust: match event.trust {
            Trust::Substrate => NoticeTrust::Substrate,
            Trust::External => NoticeTrust::External,
        },
        retracted: event.retracted,
        supersedes: event.supersedes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No session, no database, or an event the hook does not answer: the
    /// agent gets its no-op output and nothing is drained.
    #[tokio::test]
    async fn every_unanswerable_invocation_is_a_noop() {
        let environment = HookEnvironment {
            session_id: None,
            org_id: "org".to_string(),
            database: None,
        };
        let post_tool_use = r#"{"hook_event_name":"PostToolUse"}"#;
        assert_eq!(
            deliver(HookFormat::Codex, post_tool_use, &environment).await,
            HookOutcome::noop()
        );
        let with_session = HookEnvironment {
            session_id: Some("ses".to_string()),
            database: Some(PathBuf::from("/nonexistent/daemon.sqlite")),
            ..environment
        };
        assert_eq!(
            deliver(HookFormat::Codex, post_tool_use, &with_session).await,
            HookOutcome::noop()
        );
        assert_eq!(
            deliver(HookFormat::Gemini, "garbage", &with_session).await,
            HookOutcome::noop()
        );
    }
}
