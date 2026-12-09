// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent notification-hook` — the **hook-mediated reader** of the
//! per-session agent notification queue (`specs/Agent-Notification-Channel.md`
//! § "Tiers", `native-hook`; milestone M4).
//!
//! ```text
//! ah agent notification-hook --format codex|gemini|cline [--session=<id>] [--database=<path>] [--endpoint=<socket>]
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
//! ## Which session, which database
//!
//! The launcher **binds** the hook to its session when it installs it
//! (`ah_agents::notification_capability::hook`, "Binding the hook to its
//! session"), because the hook cannot rely on its environment: `ah agent start`
//! scrubs `AH_SESSION_ID`, `AH_HOME` and `AH_DAEMON_DB_PATH` from the agent.
//! The session and its database are resolved as a **pair**, from the first
//! source that names a session (`agent::monitor::locate_session`, shared with
//! `ah agent notifications`):
//!
//!   1. `--session` (Codex, Cline): the database is `--database`, else the
//!      default daemon database;
//!   2. `GEMINI_CLI_AH_NOTIFICATION_SESSION_ID` on the agent process (Gemini
//!      CLI, whose hook configuration is shared between sessions): the
//!      database is `--database`, else `GEMINI_CLI_AH_NOTIFICATION_DATABASE`,
//!      else the default, and the organization is
//!      `GEMINI_CLI_AH_NOTIFICATION_TENANT`, else `AH_TENANT_ID` (Gemini's
//!      strict hook-environment sanitization redacts the latter);
//!   3. `AH_SESSION_ID`, the session the process runs inside: the database is
//!      `--database`, else the default (`AH_DAEMON_DB_PATH`,
//!      `$AH_HOME/daemon.sqlite`, the platform default).
//!
//! A bound database or organization is never paired with a session from
//! another source, so a stray one cannot redirect an `AH_SESSION_ID` lookup.
//!
//! ## Which route
//!
//! Draining advances a cursor in the daemon database — a write the static
//! Linux sandbox posture denies to the agent. So when the launch bound a
//! **drain endpoint** ([`crate::notification_drain`]) the hook asks it for the
//! batch instead: `--endpoint` paired with `--session` (Codex, Cline), or
//! `GEMINI_CLI_AH_NOTIFICATION_ENDPOINT` paired with the Gemini session
//! variable, under the same pairing rule as the database. The endpoint is
//! scoped on the trusted side to the bound session and organization and
//! drains through the same cursor. Only when it **cannot be reached** (nothing
//! listening, so nothing was drained) does the hook fall back; a refusal or a
//! failed exchange delivers nothing in this run rather than risking a second
//! route.
//!
//! Outside an agent's sandbox the fallback is the direct database route.
//! Inside one (`AH_AGENT_SANDBOX=1`) the hook never opens the daemon database:
//! the file may be encrypted under the daemon key, which a sandbox never
//! holds (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon
//! key", item 9). Its fallback there is the daemon's session-queue route
//! (`POST /api/v1/session-queue/native-hook` on the session listener, with the
//! session's capability token; `ah_notification_routing::session_reader`),
//! and with neither route it delivers nothing.
//!
//! On a hub whose queue is in PostgreSQL, the daemon database holds no queue,
//! so outside a sandbox too the fallback is the daemon's session-queue route,
//! never the file. The hook knows from the daemon's queue-location marker
//! (`ah_notification_routing::queue_location`): only a clean "no marker"
//! means the file, and a marker it cannot read fails closed to the daemon
//! (`specs/Agent-Notification-Channel.md` § "The queue-location marker").
//!
//! ## Tenancy
//!
//! As for `ah agent notifications`: the session is resolved within the organization
//! the session environment names (the Gemini-bound
//! `GEMINI_CLI_AH_NOTIFICATION_TENANT` when the session came from that binding,
//! else `AH_TENANT_ID`, default tenant otherwise; never a flag),
//! and the queue is drained under the organization on the *session record*. A
//! session id belonging to another organization resolves to nothing, and the
//! hook delivers nothing.

use std::io::{Read, Write};
use std::path::PathBuf;

use ah_agents::notification_capability::hook::{render_context, render_output};
use ah_agents::notification_capability::{HookFormat, HookInvocation, HookNotice, NOOP_OUTPUT};
use anyhow::Result;

use crate::notification_drain::{
    DrainClientError, DrainRequest, DrainResponse, QueueDrain, drain_session_queue, request_drain,
};
use ah_notification_routing::session_reader::{
    DaemonQueueReader, DaemonQueueRoute, DrainRoute, exchange_route,
};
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

    /// Session whose notification queue to drain. Agent Harbor writes it into
    /// the installed hook. Without it the session is the one bound in the
    /// agent's environment (`GEMINI_CLI_AH_NOTIFICATION_SESSION_ID`), else
    /// the one this process runs inside (`AH_SESSION_ID`).
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,

    /// The daemon database holding the session's queue. Agent Harbor writes it
    /// into the installed hook next to `--session`. Without it: the database
    /// bound in the agent's environment when that is where the session came
    /// from, else `AH_DAEMON_DB_PATH`, `$AH_HOME/daemon.sqlite` or the platform
    /// default.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,

    /// The session-scoped drain endpoint the launch bound outside the agent's
    /// sandbox. Agent Harbor writes it into the installed hook next to
    /// `--session`, and it is honoured only with `--session`. Without it: the
    /// endpoint bound in the agent's environment when that is where the
    /// session came from, else none (the direct database route).
    #[arg(long, value_name = "SOCKET")]
    pub endpoint: Option<PathBuf>,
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
    /// The drain endpoint bound for the session, preferred over `database`
    /// (module docs, "Which route").
    pub endpoint: Option<PathBuf>,
    /// Whether this process runs in an agent's sandbox
    /// (`ah_local_db::daemon_db_key::process_runs_in_agent_sandbox`): it then
    /// never takes the database route.
    pub sandboxed: bool,
    /// The daemon's session-queue route of the session this process runs
    /// inside, the route inside a sandbox when `endpoint` is absent or
    /// unreachable.
    pub daemon: Option<DaemonQueueRoute>,
}

impl HookEnvironment {
    /// Resolve the session and its database as a pair (module docs, "Which
    /// session, which database"), reading variables through `variable` and
    /// falling back to `default_database`, and `org_id` unless the launch
    /// bound an organization with the session — split from the process
    /// environment so the precedence is testable without mutating it.
    pub fn resolve(
        args: &AgentNotificationHookArgs,
        variable: impl Fn(&str) -> Option<String>,
        default_database: Option<PathBuf>,
        org_id: String,
    ) -> Self {
        let location = super::monitor::locate_session(
            args.session.as_deref(),
            args.database.as_deref(),
            variable,
        );
        // `--endpoint` travels only with `--session`, the environment endpoint
        // only with the environment session (`locate_session`), so an endpoint
        // is never paired with a session from another source.
        let flag_named_session = args.session.as_deref().is_some_and(|s| !s.trim().is_empty());
        let endpoint = if flag_named_session {
            args.endpoint.clone()
        } else {
            location.endpoint
        };
        Self {
            session_id: location.session_id,
            org_id: location.tenant.unwrap_or(org_id),
            database: location.database.or(default_database),
            endpoint,
            sandboxed: false,
            daemon: None,
        }
    }

    /// The same environment as a process in an agent's sandbox sees it: no
    /// database route, and `daemon` as the route after the endpoint.
    #[must_use]
    pub fn in_sandbox(mut self, daemon: Option<DaemonQueueRoute>) -> Self {
        self.sandboxed = true;
        self.daemon = daemon;
        self
    }

    /// Whether the fallback after the endpoint is the daemon's session-queue
    /// route rather than the database file (module docs, "Which route"):
    /// inside a sandbox, and wherever the queue-location marker beside the
    /// database does not cleanly say the file holds the queue.
    pub fn drains_through_daemon(&self) -> bool {
        self.sandboxed
            || self.database.as_deref().is_some_and(|database| {
                !ah_notification_routing::queue_location::holds_the_queue(database)
            })
    }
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
        let mut environment = HookEnvironment::resolve(
            &self,
            |name| std::env::var(name).ok(),
            super::monitor::session_database_path().ok(),
            super::monitor::authenticated_org(),
        );
        if ah_local_db::daemon_db_key::process_runs_in_agent_sandbox() {
            environment = environment.in_sandbox(crate::notification_drain::daemon_queue_route(
                DaemonQueueReader::Hook,
            ));
        } else if environment.drains_through_daemon() {
            // A hub whose queue is in PostgreSQL (module docs, "Which route").
            environment.daemon =
                crate::notification_drain::daemon_queue_route(DaemonQueueReader::Hook);
        }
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
    if let Some(socket) = environment.endpoint.as_deref() {
        match request_drain(socket).await {
            Ok(DrainResponse::Drained {
                session_id,
                notices,
                remaining,
            }) => {
                return Ok(delivered(
                    format,
                    event,
                    &session_id,
                    &notices,
                    remaining,
                    "endpoint",
                ));
            }
            Ok(DrainResponse::Refused { reason }) => {
                warn!(
                    component = "ah-cli",
                    operation = "agent_notification_hook",
                    session_id,
                    socket = %socket.display(),
                    "the notification drain endpoint refused the request; delivering nothing: \
                     {reason}"
                );
                return Ok(HookOutcome::noop());
            }
            Ok(
                other @ (DrainResponse::Peeked { .. }
                | DrainResponse::Claimed { .. }
                | DrainResponse::Released { .. }
                | DrainResponse::MonitorRecorded { .. }
                | DrainResponse::MonitorEvents { .. }
                | DrainResponse::Waited { .. }
                | DrainResponse::Acknowledged),
            ) => {
                // A single-shot drain is never answered with a phase of the
                // two-phase or the monitor protocol; an endpoint that does is
                // not the hook's.
                warn!(
                    component = "ah-cli",
                    operation = "agent_notification_hook",
                    session_id,
                    socket = %socket.display(),
                    "the notification drain endpoint answered with another reader's reply; \
                     delivering nothing: {other:?}"
                );
                return Ok(HookOutcome::noop());
            }
            Err(error @ DrainClientError::Exchange { .. }) => {
                // The endpoint may already have drained a batch; taking the
                // database route now could not duplicate it (one cursor), but
                // it would mask an endpoint fault, so this run delivers nothing.
                warn!(
                    component = "ah-cli",
                    operation = "agent_notification_hook",
                    session_id,
                    "delivering nothing: {error}"
                );
                return Ok(HookOutcome::noop());
            }
            Err(error @ DrainClientError::Unreachable { .. }) => {
                // Nothing was drained. Inside an agent's sandbox, or on a hub
                // whose queue is in PostgreSQL, the daemon's route is tried
                // next; otherwise the database route, which the agent's own
                // privileges allow.
                warn!(
                    component = "ah-cli",
                    operation = "agent_notification_hook",
                    session_id,
                    sandboxed = environment.sandboxed,
                    "the drain endpoint is unreachable; trying the next route: {error}"
                );
            }
        }
    }
    if environment.drains_through_daemon() {
        return Ok(drain_through_daemon(format, event, environment, session_id).await);
    }
    let Some(database) = environment.database.as_deref() else {
        debug!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            session_id,
            "no session database; nothing to deliver"
        );
        return Ok(HookOutcome::noop());
    };
    match drain_session_queue(database, &environment.org_id, session_id).await? {
        QueueDrain::Drained {
            session_id,
            notices,
            remaining,
        } => Ok(delivered(
            format,
            event,
            &session_id,
            &notices,
            remaining,
            "database",
        )),
        QueueDrain::NoDatabase => {
            debug!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                session_id,
                "no session database; nothing to deliver"
            );
            Ok(HookOutcome::noop())
        }
        QueueDrain::NoSuchSession => {
            debug!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                session_id,
                "no such session in this organization; nothing to deliver"
            );
            Ok(HookOutcome::noop())
        }
    }
}

/// The route inside an agent's sandbox after the endpoint: the daemon's
/// session-queue route, scoped by the session's capability token. A process
/// in a sandbox never opens the daemon database
/// (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
/// item 9), so without this route the run delivers nothing.
async fn drain_through_daemon(
    format: HookFormat,
    event: &str,
    environment: &HookEnvironment,
    session_id: &str,
) -> HookOutcome {
    let Some(route) = environment.daemon.clone() else {
        warn!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            session_id,
            sandboxed = environment.sandboxed,
            "no drain endpoint answering and no daemon session listener to reach; delivering \
             nothing (inside a sandbox, or on a hub whose queue is in PostgreSQL, the hook never \
             opens the daemon database)"
        );
        return HookOutcome::noop();
    };
    let route = DrainRoute::Daemon(route);
    match exchange_route(&route, &DrainRequest::current()).await {
        Ok(DrainResponse::Drained {
            session_id: drained_for,
            notices,
            remaining,
        }) if drained_for == session_id => {
            delivered(format, event, &drained_for, &notices, remaining, "daemon")
        }
        Ok(DrainResponse::Drained {
            session_id: drained_for,
            notices,
            ..
        }) => {
            // The token names another session than the hook was bound to:
            // those events are that session's, not this agent's.
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                session_id,
                token_session = %drained_for,
                lost = ?notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
                "the daemon drained the capability token's session, not the hook's; delivering \
                 nothing"
            );
            HookOutcome::noop()
        }
        Ok(DrainResponse::Refused { reason }) => {
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                session_id,
                "the daemon's session-queue route refused the drain; delivering nothing: {reason}"
            );
            HookOutcome::noop()
        }
        Ok(other) => {
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                session_id,
                "the daemon's session-queue route answered with another reader's reply; \
                 delivering nothing: {other:?}"
            );
            HookOutcome::noop()
        }
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "agent_notification_hook",
                session_id,
                "delivering nothing: {error}"
            );
            HookOutcome::noop()
        }
    }
}

/// Render a drained batch as the agent's hook output; `route` names which
/// route served it, for the log.
fn delivered(
    format: HookFormat,
    event: &str,
    session_id: &str,
    notices: &[HookNotice],
    remaining: usize,
    route: &str,
) -> HookOutcome {
    let delivered: Vec<u64> = notices.iter().map(|notice| notice.id).collect();
    let context = render_context(format, notices, remaining);
    if !delivered.is_empty() {
        info!(
            component = "ah-cli",
            operation = "agent_notification_hook",
            format = format.as_str(),
            session_id,
            event,
            route,
            delivered = ?delivered,
            remaining,
            "delivered notifications into the agent's context"
        );
    }
    HookOutcome {
        output: render_output(format, event, context.as_deref()),
        delivered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_agents::notification_capability::{
        BOUND_DATABASE_ENV, BOUND_ENDPOINT_ENV, BOUND_SESSION_ENV, BOUND_TENANT_ENV,
    };

    /// No session, no database, or an event the hook does not answer: the
    /// agent gets its no-op output and nothing is drained.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn every_unanswerable_invocation_is_a_noop() {
        let environment = HookEnvironment {
            session_id: None,
            org_id: "org".to_string(),
            database: None,
            endpoint: None,
            sandboxed: false,
            daemon: None,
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

    fn args(session: Option<&str>, database: Option<&str>) -> AgentNotificationHookArgs {
        AgentNotificationHookArgs {
            format: NotificationHookFormat::Gemini,
            session: session.map(str::to_string),
            database: database.map(PathBuf::from),
            endpoint: None,
        }
    }

    fn resolve(
        args: &AgentNotificationHookArgs,
        variables: &[(&str, &str)],
    ) -> (Option<String>, Option<PathBuf>) {
        let environment = HookEnvironment::resolve(
            args,
            |name| {
                variables
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            },
            Some(PathBuf::from("/default/daemon.sqlite")),
            "org".to_string(),
        );
        assert_eq!(environment.org_id, "org");
        (environment.session_id, environment.database)
    }

    /// The installed binding wins over the environment, and a session and its
    /// database always come from the same source: a bound database never
    /// redirects a session named by `AH_SESSION_ID`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_session_and_database_resolve_as_a_pair() {
        let bound = [
            (BOUND_SESSION_ENV, "ses_bound"),
            (BOUND_DATABASE_ENV, "/bound/daemon.sqlite"),
            (super::super::monitor::ENV_SESSION_ID, "ses_ambient"),
        ];
        let some = |session: &str, database: &str| {
            (Some(session.to_string()), Some(PathBuf::from(database)))
        };

        // 1. Flags (Codex, Cline) beat everything in the environment.
        assert_eq!(
            resolve(&args(Some("ses_flag"), Some("/flag/db")), &bound),
            some("ses_flag", "/flag/db")
        );
        assert_eq!(
            resolve(&args(Some("ses_flag"), None), &bound),
            some("ses_flag", "/default/daemon.sqlite"),
            "a flag-named session never takes the bound database"
        );
        // 2. The agent-environment binding (Gemini CLI), as a pair.
        assert_eq!(
            resolve(&args(None, None), &bound),
            some("ses_bound", "/bound/daemon.sqlite")
        );
        assert_eq!(
            resolve(&args(None, Some("/flag/db")), &bound),
            some("ses_bound", "/flag/db")
        );
        // 3. The ambient session, with the default database even when a
        // stray bound database is present.
        assert_eq!(
            resolve(
                &args(None, None),
                &[
                    (BOUND_DATABASE_ENV, "/bound/daemon.sqlite"),
                    (super::super::monitor::ENV_SESSION_ID, " ses_ambient "),
                ]
            ),
            some("ses_ambient", "/default/daemon.sqlite")
        );
        // Blank values name nothing.
        assert_eq!(
            resolve(
                &args(Some("  "), None),
                &[
                    (BOUND_SESSION_ENV, ""),
                    (super::super::monitor::ENV_SESSION_ID, "")
                ]
            ),
            (None, Some(PathBuf::from("/default/daemon.sqlite")))
        );
    }

    /// The organization a Gemini launch bound travels with its session: it
    /// replaces the ambient `AH_TENANT_ID` (which Gemini CLI's strict
    /// sanitization redacts) only when the bound session is what named the
    /// session, and is never paired with a session from another source.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bound_tenant_travels_only_with_its_bound_session() {
        let org = |args: &AgentNotificationHookArgs, variables: &[(&str, &str)]| {
            HookEnvironment::resolve(
                args,
                |name| {
                    variables
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| value.to_string())
                },
                None,
                "org_ambient".to_string(),
            )
            .org_id
        };
        let bound = [
            (BOUND_SESSION_ENV, "ses_bound"),
            (BOUND_TENANT_ENV, "org_bound"),
            (super::super::monitor::ENV_SESSION_ID, "ses_ambient"),
        ];
        assert_eq!(org(&args(None, None), &bound), "org_bound");
        assert_eq!(
            org(&args(Some("ses_flag"), None), &bound),
            "org_ambient",
            "a flag-named session never takes the bound organization"
        );
        assert_eq!(
            org(
                &args(None, None),
                &[
                    (BOUND_TENANT_ENV, "org_bound"),
                    (super::super::monitor::ENV_SESSION_ID, "ses_ambient"),
                ]
            ),
            "org_ambient",
            "a stray bound organization redirects nothing"
        );
        assert_eq!(
            org(
                &args(None, None),
                &[(BOUND_SESSION_ENV, "ses_bound"), (BOUND_TENANT_ENV, "  ")]
            ),
            "org_ambient",
            "a blank bound organization names nothing"
        );
    }

    /// The drain endpoint is paired with its session exactly like the
    /// database: `--endpoint` only with `--session`, the Gemini environment
    /// endpoint only with the Gemini environment session, and never with
    /// `AH_SESSION_ID`.
    ///
    /// Fails if a stray endpoint could serve a session named by another
    /// source, or if a bound endpoint stops reaching the hook (the statically
    /// sandboxed hook would then fall back to the denied database write).
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn the_endpoint_resolves_only_with_its_own_session() {
        let endpoint = |args: &AgentNotificationHookArgs, variables: &[(&str, &str)]| {
            HookEnvironment::resolve(
                args,
                |name| {
                    variables
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| value.to_string())
                },
                None,
                "org".to_string(),
            )
            .endpoint
        };
        let with_endpoint = |session: Option<&str>| AgentNotificationHookArgs {
            endpoint: Some(PathBuf::from("/run/flag/drain.sock")),
            ..args(session, None)
        };
        let bound = [
            (BOUND_SESSION_ENV, "ses_bound"),
            (BOUND_ENDPOINT_ENV, "/run/bound/drain.sock"),
            (super::super::monitor::ENV_SESSION_ID, "ses_ambient"),
        ];
        assert_eq!(
            endpoint(&with_endpoint(Some("ses_flag")), &bound),
            Some(PathBuf::from("/run/flag/drain.sock"))
        );
        assert_eq!(
            endpoint(&args(Some("ses_flag"), None), &bound),
            None,
            "a flag-named session never takes the environment's endpoint"
        );
        assert_eq!(
            endpoint(&with_endpoint(None), &bound),
            Some(PathBuf::from("/run/bound/drain.sock")),
            "an --endpoint without --session pairs with nothing; the bound pair wins"
        );
        assert_eq!(
            endpoint(
                &with_endpoint(None),
                &[
                    (BOUND_ENDPOINT_ENV, "/run/bound/drain.sock"),
                    (super::super::monitor::ENV_SESSION_ID, "ses_ambient"),
                ]
            ),
            None,
            "an ambient AH_SESSION_ID session takes no endpoint from any source"
        );
    }

    /// A bound endpoint nothing listens at is unreachable, so the hook falls
    /// back to the database route — here absent — and answers the no-op
    /// output instead of failing the tool call.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unreachable_endpoint_falls_back_and_never_breaks_the_tool_call() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let environment = HookEnvironment {
            session_id: Some("ses".to_string()),
            org_id: "org".to_string(),
            database: Some(scratch.path().join("absent.sqlite")),
            endpoint: Some(scratch.path().join("nobody-listens.sock")),
            sandboxed: false,
            daemon: None,
        };
        assert_eq!(
            deliver(
                HookFormat::Codex,
                r#"{"hook_event_name":"PostToolUse"}"#,
                &environment
            )
            .await,
            HookOutcome::noop()
        );
    }

    /// A daemon session listener that answers one drain with `answer`, and
    /// counts the requests it was sent.
    async fn daemon_answering(
        answer: DrainResponse,
    ) -> (
        DaemonQueueRoute,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}/", listener.local_addr().expect("address"));
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&requests);
        let body = serde_json::to_vec(&answer).expect("the answer");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the head and the body its Content-Length names.
                loop {
                    let Ok(read) = stream.read(&mut chunk).await else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            }
        });
        (
            DaemonQueueRoute::new(base, "token", DaemonQueueReader::Hook),
            requests,
        )
    }

    fn notice(id: u64) -> HookNotice {
        HookNotice {
            id,
            kind: "session.finished".to_string(),
            severity: "info".to_string(),
            source: "test".to_string(),
            summary: "the child session finished".to_string(),
            follow_up: None,
            trust: ah_domain_types::notification_notice::NoticeTrust::Substrate,
            retracted: false,
            supersedes: None,
            supersession: None,
        }
    }

    /// Outside a sandbox, on a hub whose queue is in PostgreSQL (by the
    /// queue-location marker), the hook drains through the daemon's
    /// session-queue route and never opens or creates `daemon.sqlite`, which
    /// holds no queue there.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unsandboxed_hook_on_a_postgres_hub_drains_through_the_daemon() {
        let state = tempfile::tempdir().expect("state directory");
        let database = state.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
            .expect("the hub's marker");
        let (route, requests) = daemon_answering(DrainResponse::Drained {
            session_id: "ses".to_string(),
            notices: vec![notice(7)],
            remaining: 0,
        })
        .await;
        let environment = HookEnvironment {
            session_id: Some("ses".to_string()),
            org_id: "org".to_string(),
            database: Some(database.clone()),
            endpoint: None,
            sandboxed: false,
            daemon: Some(route),
        };
        let outcome = deliver(
            HookFormat::Codex,
            r#"{"hook_event_name":"PostToolUse"}"#,
            &environment,
        )
        .await;
        assert_eq!(
            outcome.delivered,
            vec![7],
            "the daemon's batch is delivered"
        );
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            !database.exists(),
            "the hook created daemon.sqlite on a PostgreSQL hub"
        );
    }

    /// The same hub with no daemon listener to reach: the hook delivers
    /// nothing and still never creates the file. With no marker (a SQLite
    /// host) the route stays the file and the daemon is not asked.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_hooks_route_follows_the_queue_location_marker() {
        let hub = tempfile::tempdir().expect("hub state directory");
        let hub_database = hub.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&hub_database, "hub-test")
            .expect("the hub's marker");
        let on_hub = HookEnvironment {
            session_id: Some("ses".to_string()),
            org_id: "org".to_string(),
            database: Some(hub_database.clone()),
            endpoint: None,
            sandboxed: false,
            daemon: None,
        };
        assert!(on_hub.drains_through_daemon());
        assert_eq!(
            deliver(
                HookFormat::Codex,
                r#"{"hook_event_name":"PostToolUse"}"#,
                &on_hub
            )
            .await,
            HookOutcome::noop()
        );
        assert!(
            !hub_database.exists(),
            "the hook created daemon.sqlite on a PostgreSQL hub"
        );

        let host = tempfile::tempdir().expect("SQLite host state directory");
        let (route, requests) = daemon_answering(DrainResponse::Drained {
            session_id: "ses".to_string(),
            notices: vec![notice(9)],
            remaining: 0,
        })
        .await;
        let on_sqlite_host = HookEnvironment {
            session_id: Some("ses".to_string()),
            org_id: "org".to_string(),
            database: Some(host.path().join("daemon.sqlite")),
            endpoint: None,
            sandboxed: false,
            daemon: Some(route),
        };
        assert!(!on_sqlite_host.drains_through_daemon());
        assert_eq!(
            deliver(
                HookFormat::Codex,
                r#"{"hook_event_name":"PostToolUse"}"#,
                &on_sqlite_host
            )
            .await,
            HookOutcome::noop(),
            "no file, no queue: nothing to deliver"
        );
        assert_eq!(
            requests.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a SQLite host's unsandboxed hook does not ask the daemon"
        );
    }
}
