// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent monitor` — the **stream reader** of the per-session agent
//! notification queue (`specs/Agent-Notification-Channel.md` § "The
//! command", milestone M2).
//!
//! ```text
//! ah agent monitor [--session <id>] [--database <path>] [--since <event-id>] [--format json]
//! ```
//!
//! One JSON object per line on stdout, for an agent that can consume a
//! stream while it works.  The queue itself (M1) is the primitive; this is
//! one reader of it, the one a supervising Claude Code session arms a
//! background watcher on.
//!
//! Four properties make it usable, and each of them is a property a naive
//! implementation loses:
//!
//!   * **One JSON object per line.** A summary may contain newlines and
//!     quotes — it is free text quoted from somewhere — so the framing has
//!     to come from JSON escaping, not from hoping the text is tame.
//!   * **`--since <id>` replays from a known id.** A reader that restarts
//!     resumes exactly after the last id it saw: no gap (it would silently
//!     miss the event it restarted for) and no duplicate (it would act
//!     twice).
//!   * **It exits when the session ends.** A reader must be able to tell
//!     "finished" from "quiet".  A monitor that blocked forever on a
//!     completed session would turn the end of the work into silence, which
//!     is the exact failure this whole channel exists to remove.
//!   * **Only events on stdout.** Diagnostics go to the log per
//!     `specs/Logging-Guidelines.md` (the CLI logs to stderr by default and
//!     to a file when `--log-dir` / `--log-file` is given), because a stray
//!     log line on stdout would be parsed as an event by every reader.
//!
//! ## Presence: a session's own monitor says it is attached
//!
//! A monitor that streams the queue of the session it runs inside — its
//! `AH_SESSION_ID` (or the session an agent launch bound into its
//! environment) names the session it reads — is that session's own reader,
//! and records its presence while it streams
//! ([`ah_notification_routing::MonitorPresence`]): a heartbeat every
//! [`MONITOR_PRESENCE_HEARTBEAT`], withdrawn when the stream ends. The LLM API
//! proxy reads it before its first-response bootstrap, so a session whose own
//! monitor is already running is not given a second one (milestone M9). A
//! monitor watching another session — a supervisor following a session it
//! launched — records nothing: its stream reaches the supervisor, not that
//! session's agent. Presence is best effort: a database the reader cannot
//! write (a statically sandboxed session) costs a log line, never the stream.
//!
//! ## Tenancy
//!
//! `--session <id>` is a **request**, not an authorization.  The id is
//! resolved through
//! [`AgentSessionRecords`](ah_notification_routing::AgentSessionRecords)
//! *within the authenticated organization*, and the organization the queue
//! is then read under is the one on the **session record**, never the one
//! the caller asked about.  A session id belonging to organization B is
//! therefore not resolvable from organization A: it comes back
//! indistinguishable from "no such session", so a caller cannot even
//! confirm that another tenant's id exists.  See
//! `specs/Agent-Notification-Channel.md` § Security, and the M2 acceptance
//! criterion carried over from M1's review.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionRecords, EventId, MONITOR_PRESENCE_HEARTBEAT,
    MonitorPresence, NO_EVENT_SEEN, ResolvedAgentSession, SessionLifecycle,
    SqliteAgentSessionRecords,
};
use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use tracing::{debug, info, warn};

/// Environment variable carrying the active session id, exported by the
/// recording infrastructure into every process launched inside a session —
/// the same variable the other in-session `ah agent` commands resolve from
/// (see [`crate::agent::command`]).
pub(crate) const ENV_SESSION_ID: &str = "AH_SESSION_ID";

/// Environment variable carrying the organization the session was
/// bootstrapped for.  Projected by the session bootstrap alongside the rest
/// of the agent's environment (see
/// `ah-delegated-agent-session`'s `bootstrap_runtime_with_agent`).
///
/// In a local single-user installation there is no authentication to read an
/// organization from, and the default tenant is the only one that exists;
/// this variable is what a multi-tenant bootstrap sets so a session's
/// processes act inside their own organization.  An organization is named
/// only through the environment a launcher sets: there is no `--org` flag,
/// because a flag would make the caller's claim about its own tenancy part
/// of the command line, which is precisely the shape of the defect this
/// campaign found in nine chat-install endpoints.  The one other carrier is
/// the same kind — an environment variable set by the launcher: a Gemini CLI
/// launch's
/// [`BOUND_TENANT_ENV`](ah_agents::notification_capability::BOUND_TENANT_ENV),
/// honoured only together with the session it was bound to
/// ([`locate_session`]), because Gemini's strict hook-environment
/// sanitization redacts this variable.
const ENV_TENANT_ID: &str = "AH_TENANT_ID";

/// How often the reader looks for new events and re-checks the session's
/// lifecycle.
///
/// The queue is a SQLite table, so a poll is two indexed lookups; a quarter
/// second is below the latency at which a supervising agent would notice,
/// and far above the cost of the query.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Output framing.  JSON is the only format the channel defines: the sink's
/// `content_formats` is JSON and `supports_rich_content` is `false`,
/// precisely so a stream reader can frame it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum MonitorFormat {
    /// One JSON object per line.
    #[default]
    Json,
}

/// Arguments for `ah agent monitor`.
#[derive(Args, Clone, Debug)]
pub struct AgentMonitorArgs {
    /// Session whose notification queue to stream.
    ///
    /// Defaults to the session this process is running inside: the one an
    /// agent launch bound into the agent's environment
    /// (`GEMINI_CLI_AH_NOTIFICATION_SESSION_ID`), else `AH_SESSION_ID`. An id
    /// belonging to another organization is not resolvable: it is reported as
    /// "no such session".
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,

    /// The daemon database holding the session's queue.
    ///
    /// Defaults to the database bound into the agent's environment when that
    /// is where the session came from, else `AH_DAEMON_DB_PATH`,
    /// `$AH_HOME/daemon.sqlite` or the platform default. `ah agent start`
    /// scrubs `AH_HOME` and `AH_DAEMON_DB_PATH` from the agent, so inside a
    /// session launched with a custom `AH_HOME` this is the way to name it.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,

    /// Resume **after** this event id, replaying everything the reader has
    /// not seen.
    ///
    /// Event ids are monotonic per session for exactly this: a reader that
    /// restarts passes the last id it processed and receives the events
    /// after it — no gap, no duplicate. Omitted, the stream starts at the
    /// beginning of the queue — except for the session's **own** monitor,
    /// which starts after the events the session's Active Proxy note already
    /// delivered into the same agent (the `proxy-inject` reader's position),
    /// so no event reaches the agent twice through the two readers. With or
    /// without `--since`, the own monitor never writes an event the note
    /// has already delivered (it checks before every write).
    #[arg(long, value_name = "EVENT_ID")]
    pub since: Option<EventId>,

    /// Output format. Only `json` is defined for this channel.
    #[arg(long, value_enum, default_value_t = MonitorFormat::Json)]
    pub format: MonitorFormat,
}

impl AgentMonitorArgs {
    /// Stream the resolved session's queue to stdout until the session ends.
    pub async fn run(self) -> Result<()> {
        let (session_id, database, bound_tenant) =
            self.resolve_location_from(|name| std::env::var(name).ok())?;
        let authenticated_org = bound_tenant.unwrap_or_else(authenticated_org);
        let database = match database {
            Some(database) => database,
            None => session_database_path()?,
        };

        // Diagnostics belong in the log, never on stdout: a reader frames
        // stdout by lines and would parse this as an event.
        info!(
            component = "ah-cli",
            operation = "agent_monitor",
            session_id = %session_id,
            database = %database.display(),
            "attaching to the agent notification queue"
        );

        let pool = open_session_pool(&database).await?;
        let session_id = expand_session_id_prefix(&pool, &authenticated_org, &session_id).await?;
        let records = SqliteAgentSessionRecords::new(pool.clone());
        let target = resolve_target(&records, &authenticated_org, &session_id).await?;
        // The reader gets an allowlist that admits nothing.  It never
        // appends, and an empty allowlist makes that structural rather than
        // a matter of which methods this file happens to call.
        let queue = AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new());

        let presence = enclosing_session_from(|name| std::env::var(name).ok())
            .filter(|enclosing| *enclosing == target.session_id)
            .map(|_| OwnReaderPresence::new(MonitorPresence::new(pool), &target));

        let since = match (self.since, presence.as_ref()) {
            (Some(since), _) => since,
            (None, Some(presence)) => own_monitor_start(&queue, presence, &target).await,
            (None, None) => NO_EVENT_SEEN,
        };
        let mut stdout = std::io::stdout().lock();
        let streamed = stream_events_with_presence(
            &queue,
            &records,
            &target,
            since,
            &mut stdout,
            POLL_INTERVAL,
            presence.as_ref(),
        )
        .await;
        if let Some(presence) = &presence {
            presence.withdraw().await;
        }
        streamed
    }

    /// The session to stream and, when something names them, the database
    /// holding its queue and the organization it was bound in
    /// ([`locate_session`]); `None` for the database means the default daemon
    /// database, and for the organization [`authenticated_org`].
    ///
    /// The environment is read through `variable` so the precedence is
    /// testable without mutating the process environment — a test that sets a
    /// variable for itself sets it for every test sharing the binary.
    fn resolve_location_from(
        &self,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<(String, Option<PathBuf>, Option<String>)> {
        let location = locate_session(self.session.as_deref(), self.database.as_deref(), variable);
        let session_id = location.session_id.with_context(|| {
            format!(
                "no session to monitor: pass --session <id>, or run inside a session \
                 (the session bootstrap exports {ENV_SESSION_ID})"
            )
        })?;
        Ok((session_id, location.database, location.tenant))
    }
}

/// The session this process runs inside, as an agent launch told it: the
/// session bound into the agent's environment
/// ([`BOUND_SESSION_ENV`](ah_agents::notification_capability::BOUND_SESSION_ENV)),
/// else `AH_SESSION_ID`. A monitor reading this session's queue is the
/// session's own reader (module docs, "Presence").
fn enclosing_session_from(variable: impl Fn(&str) -> Option<String>) -> Option<String> {
    use ah_agents::notification_capability::BOUND_SESSION_ENV;
    [BOUND_SESSION_ENV, ENV_SESSION_ID].into_iter().find_map(|name| {
        variable(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

/// Where the session's own monitor starts when no `--since` is given: after
/// the events the session's Active Proxy note (`proxy-inject`) has already
/// delivered into this agent.
///
/// The presence heartbeat is recorded and the note's position read in one
/// write transaction ([`OwnReaderPresence::record_delivery`]). The note claims
/// its events in a write transaction that is refused while that heartbeat is
/// fresh (`AgentEventQueue::claim_unless_monitor_attached`), and SQLite admits
/// one writer at a time: a claim that commits first is seen here, and one that
/// would commit after it is refused. A database this monitor cannot write
/// (a sandbox) still lets it read the note's position; one it cannot read at
/// all starts at the beginning, as a monitor always did.
pub(crate) async fn own_monitor_start(
    queue: &AgentEventQueue,
    presence: &OwnReaderPresence,
    target: &ResolvedAgentSession,
) -> EventId {
    let position = match presence.record_delivery(NO_EVENT_SEEN).await {
        Some(position) => Ok(position),
        None => {
            queue
                .reader_position(
                    &target.org_id,
                    &target.session_id,
                    ah_domain_types::proxy_note::PROXY_INJECT_READER,
                )
                .await
        }
    };
    match position {
        Ok(position) => {
            if position != NO_EVENT_SEEN {
                info!(
                    component = "ah-cli",
                    operation = "agent_monitor",
                    session_id = %target.session_id,
                    after = position,
                    "starting after the events the session's proxy note already delivered"
                );
            }
            position
        }
        Err(error) => {
            debug!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %target.session_id,
                "could not read the proxy note's position; starting at the beginning: {error}"
            );
            NO_EVENT_SEEN
        }
    }
}

/// The presence record of a session's own monitor (module docs, "Presence").
pub struct OwnReaderPresence {
    presence: MonitorPresence,
    org_id: String,
    session_id: String,
    warned: std::sync::atomic::AtomicBool,
}

impl OwnReaderPresence {
    /// Presence for the monitor streaming `target`, recorded through
    /// `presence`.
    pub fn new(presence: MonitorPresence, target: &ResolvedAgentSession) -> Self {
        Self {
            presence,
            org_id: target.org_id.clone(),
            session_id: target.session_id.clone(),
            warned: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Refresh the heartbeat, at stream position `position`. A failure is
    /// logged once as a warning and afterwards at debug: the stream matters
    /// more than the record.
    async fn heartbeat(&self, position: EventId) {
        if let Err(error) = self
            .presence
            .heartbeat(&self.org_id, &self.session_id, position, chrono::Utc::now())
            .await
        {
            self.warn_once(&error);
        }
    }

    /// Record, before writing events out through `through`, that this monitor
    /// is about to deliver them, and return how far the session's Active
    /// Proxy note has already delivered into the same agent
    /// (`MonitorPresence::record_delivery`, one write transaction). `None`
    /// when the record could not be written — logged as for
    /// [`Self::heartbeat`].
    pub(crate) async fn record_delivery(&self, through: EventId) -> Option<EventId> {
        match self
            .presence
            .record_delivery(
                &self.org_id,
                &self.session_id,
                ah_domain_types::proxy_note::PROXY_INJECT_READER,
                through,
                chrono::Utc::now(),
            )
            .await
        {
            Ok(position) => Some(position),
            Err(error) => {
                self.warn_once(&error);
                None
            }
        }
    }

    fn warn_once(&self, error: &dyn std::fmt::Display) {
        if self.warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
            debug!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %self.session_id,
                "could not refresh this monitor's presence: {error}"
            );
        } else {
            warn!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %self.session_id,
                "could not record this monitor's presence; the stream continues, but the \
                 session's proxy cannot see that a monitor is attached: {error}"
            );
        }
    }

    /// Withdraw the presence when the stream ends.
    pub async fn withdraw(&self) {
        if let Err(error) = self.presence.withdraw(&self.org_id, &self.session_id).await {
            debug!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %self.session_id,
                "could not withdraw this monitor's presence; it expires on its own: {error}"
            );
        }
    }
}

/// Where an in-session reader of the notification queue finds its session and
/// the database holding the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionLocation {
    /// The session, if any source names one.
    pub session_id: Option<String>,
    /// The database, if any source names one; `None` means the default daemon
    /// database ([`session_database_path`]).
    pub database: Option<PathBuf>,
    /// The organization the launch bound, when the session came from the
    /// launch-bound environment; `None` means [`authenticated_org`].
    pub tenant: Option<String>,
    /// The drain endpoint the launch bound, when the session came from the
    /// launch-bound environment
    /// ([`BOUND_ENDPOINT_ENV`](ah_agents::notification_capability::BOUND_ENDPOINT_ENV)).
    /// Only `ah agent notification-hook` uses it.
    pub endpoint: Option<PathBuf>,
}

/// Resolve the session and its database **as a pair**, from the first source
/// that names a session. Shared by `ah agent monitor` and `ah agent
/// notification-hook`, so the two readers of one queue always look in the
/// same place:
///
///   1. `--session`: the database is `--database`, else the default;
///   2. the binding an agent launch put in the agent's environment
///      ([`BOUND_SESSION_ENV`](ah_agents::notification_capability::BOUND_SESSION_ENV)
///      — set where the hook configuration is shared between sessions, so
///      it cannot carry flags): the database is `--database`, else
///      [`BOUND_DATABASE_ENV`](ah_agents::notification_capability::BOUND_DATABASE_ENV),
///      else the default; and the organization is
///      [`BOUND_TENANT_ENV`](ah_agents::notification_capability::BOUND_TENANT_ENV),
///      else `AH_TENANT_ID` (Gemini CLI's strict sanitization redacts the
///      latter, never a `GEMINI_CLI_` name);
///   3. `AH_SESSION_ID`: the database is `--database`, else the default.
///
/// A bound database or organization is never paired with a session from
/// another source, so a stray one cannot redirect an `AH_SESSION_ID` lookup.
/// Blank values name nothing.
///
/// `ah agent start` scrubs `AH_SESSION_ID`, `AH_HOME` and `AH_DAEMON_DB_PATH`
/// from the agent (re-adding only the session id, on its sandbox and recorder
/// paths), which is why sources 1 and 2 exist: the default database the agent
/// would compute is not the session's whenever the launch used a custom
/// `AH_HOME`.
pub(crate) fn locate_session(
    session_flag: Option<&str>,
    database_flag: Option<&Path>,
    variable: impl Fn(&str) -> Option<String>,
) -> SessionLocation {
    use ah_agents::notification_capability::{
        BOUND_DATABASE_ENV, BOUND_ENDPOINT_ENV, BOUND_SESSION_ENV, BOUND_TENANT_ENV,
    };
    let non_empty = |value: Option<String>| {
        value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
    };
    let (session_id, bound_database, tenant, endpoint) =
        if let Some(session) = non_empty(session_flag.map(str::to_string)) {
            (Some(session), None, None, None)
        } else if let Some(session) = non_empty(variable(BOUND_SESSION_ENV)) {
            (
                Some(session),
                non_empty(variable(BOUND_DATABASE_ENV)).map(PathBuf::from),
                non_empty(variable(BOUND_TENANT_ENV)),
                non_empty(variable(BOUND_ENDPOINT_ENV)).map(PathBuf::from),
            )
        } else {
            (non_empty(variable(ENV_SESSION_ID)), None, None, None)
        };
    SessionLocation {
        session_id,
        database: database_flag.map(Path::to_path_buf).or(bound_database),
        tenant,
        endpoint,
    }
}

/// The organization the caller acts inside.
///
/// Read from the environment the session bootstrap projects, falling back to
/// the single-user default tenant — the same tenant every other local `ah`
/// command operates in ([`ah_local_db::DEFAULT_TENANT_ID`]).
pub(crate) fn authenticated_org() -> String {
    std::env::var(ENV_TENANT_ID)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string())
}

/// Where the session records and the event queue live.
///
/// The queue is written by the router running inside `ah-server`, which opens
/// the notification tables against its own database path, so the reader has
/// to look at the same file: the unified daemon/server database
/// (`AH_DAEMON_DB_PATH`, or `$AH_HOME/daemon.sqlite`, or the platform default).
pub(crate) fn session_database_path() -> Result<PathBuf> {
    ah_local_db::Database::default_daemon_path()
        .context("could not determine the Agent Harbor daemon database path")
}

/// Open the daemon database read/write, but never create it.
///
/// A reader is not a schema owner: it does not run migrations, and it must
/// not conjure an empty database that would make a missing queue look like a
/// quiet one.  A missing file is a diagnosable error naming the path.
async fn open_session_pool(database: &Path) -> Result<sqlx::SqlitePool> {
    if !database.exists() {
        bail!(
            "no Agent Harbor session database at {}: nothing has recorded a session on \
             this machine yet, so there is no notification queue to stream",
            database.display()
        );
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(database)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(5));
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .with_context(|| format!("could not open {}", database.display()))
}

/// Expand a session id prefix (`specs/CLI/session.md` § "Session id
/// prefixes") against the session records of `authenticated_org`.
///
/// Only that organization's ids are candidates, so a prefix can neither
/// resolve to nor be made ambiguous by another tenant's session — the same
/// non-disclosure [`resolve_target`] keeps for full ids. A full id is returned
/// without a query; an id nothing matches is returned unchanged, so
/// [`resolve_target`] reports it as "no such session".
pub async fn expand_session_id_prefix(
    pool: &sqlx::SqlitePool,
    authenticated_org: &str,
    session_id: &str,
) -> Result<String> {
    use crate::session_id_resolve::{is_full_session_id, match_session_id};
    if is_full_session_id(session_id) {
        return Ok(session_id.to_string());
    }
    // Every candidate begins with the argument's parent segment, so the LIKE
    // narrows the scan; `match_session_id` makes the actual decision. `%`,
    // `_` and the escape character itself are literal in an id.
    let head = session_id.split_once('.').map_or(session_id, |(head, _)| head);
    let pattern = format!(
        "{}%",
        head.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    );
    let candidates: Vec<String> = match sqlx::query_scalar(
        "SELECT CAST(id AS TEXT) FROM sessions \
         WHERE CAST(org_id AS TEXT) = ? AND CAST(id AS TEXT) LIKE ? ESCAPE '\\'",
    )
    .bind(authenticated_org)
    .bind(pattern)
    .fetch_all(pool)
    .await
    {
        Ok(candidates) => candidates,
        // Not fatal here: `resolve_target` reads the same table and reports
        // the failure with the diagnostic it has always given.
        Err(error) => {
            debug!(
                component = "ah-cli",
                operation = "agent_monitor",
                "could not list session records to resolve a session id prefix: {error}"
            );
            return Ok(session_id.to_string());
        }
    };
    Ok(
        match_session_id(session_id, candidates.iter().map(String::as_str))?
            .unwrap_or_else(|| session_id.to_string()),
    )
}

/// Resolve the requested session inside the authenticated organization.
///
/// The error deliberately does not distinguish "no such session" from
/// "belongs to another organization": the refusal must not confirm that
/// another tenant holds the id.
pub async fn resolve_target(
    records: &dyn AgentSessionRecords,
    authenticated_org: &str,
    session_id: &str,
) -> Result<ResolvedAgentSession> {
    let resolved = records
        .resolve_within_org(authenticated_org, session_id)
        .await
        .context("could not resolve the session record")?;
    let Some(resolved) = resolved else {
        bail!(
            "no session `{session_id}` in this organization: an id that belongs to another \
             organization is not readable from this one"
        );
    };
    debug!(
        component = "ah-cli",
        operation = "agent_monitor",
        session_id = %resolved.session_id,
        status = %resolved.status,
        "resolved the session record"
    );
    Ok(resolved)
}

/// Write every event after `since` to `out`, one JSON object per line, until
/// the session ends.
///
/// ## Why the lifecycle is checked *before* the drain
///
/// A reader that drained first and then checked would lose any event
/// appended between the two: it would see the terminal state, exit, and
/// never come back for the row that landed in between. Checking first and
/// breaking *after* the drain means the last drain is strictly newer than
/// the observation that the session had ended, so nothing appended before
/// termination is missed.
pub async fn stream_events<W: Write>(
    queue: &AgentEventQueue,
    records: &dyn AgentSessionRecords,
    target: &ResolvedAgentSession,
    since: EventId,
    out: &mut W,
    poll_interval: Duration,
) -> Result<()> {
    stream_events_with_presence(queue, records, target, since, out, poll_interval, None).await
}

/// [`stream_events`] for a session's own monitor, which also keeps its
/// presence record fresh (module docs, "Presence"): a heartbeat when the
/// stream starts and every [`MONITOR_PRESENCE_HEARTBEAT`] after.
pub async fn stream_events_with_presence<W: Write>(
    queue: &AgentEventQueue,
    records: &dyn AgentSessionRecords,
    target: &ResolvedAgentSession,
    since: EventId,
    out: &mut W,
    poll_interval: Duration,
    presence: Option<&OwnReaderPresence>,
) -> Result<()> {
    let mut cursor = since;
    let mut last_heartbeat: Option<std::time::Instant> = None;
    loop {
        if let Some(presence) = presence {
            if last_heartbeat.is_none_or(|at| at.elapsed() >= MONITOR_PRESENCE_HEARTBEAT) {
                presence.heartbeat(cursor).await;
                last_heartbeat = Some(std::time::Instant::now());
            }
        }
        let lifecycle = match records
            .resolve_within_org(&target.org_id, &target.session_id)
            .await
            .context("could not re-read the session record")?
        {
            Some(resolved) => resolved.lifecycle,
            None => {
                // The record was removed while we streamed.  For a reader
                // that is termination, not an error: there is nothing left
                // to produce events.
                warn!(
                    component = "ah-cli",
                    operation = "agent_monitor",
                    session_id = %target.session_id,
                    "the session record disappeared; treating it as the end of the stream"
                );
                SessionLifecycle::Ended
            }
        };

        let events = queue
            .read_from(&target.org_id, &target.session_id, cursor)
            .await
            .context("could not read the session's notification queue")?;
        // The session's own monitor records how far it is about to write
        // **before** it writes, and in the same transaction learns how far the
        // session's Active Proxy note has delivered into the same agent. The
        // note skips what the monitor delivered (`MONITOR_DELIVERED_READER`),
        // so a monitor that dies after writing never has those events
        // delivered again; and the monitor skips what the note claimed, so a
        // claim that won while this monitor stalled is not written twice.
        let mut note_position = NO_EVENT_SEEN;
        if let (Some(presence), Some(last)) = (presence, events.last()) {
            note_position = match presence.record_delivery(last.id).await {
                Some(position) => position,
                // A database this monitor cannot write (a sandbox): the
                // note's position is still readable, if not atomically.
                None => queue
                    .reader_position(
                        &target.org_id,
                        &target.session_id,
                        ah_domain_types::proxy_note::PROXY_INJECT_READER,
                    )
                    .await
                    .unwrap_or(NO_EVENT_SEEN),
            };
            last_heartbeat = Some(std::time::Instant::now());
        }
        let mut written = 0_usize;
        for event in &events {
            if event.id <= note_position {
                cursor = event.id;
                continue;
            }
            written += 1;
            // `to_string` (not `to_string_pretty`): serde_json emits no raw
            // newline, and escapes every newline and quote inside the
            // summary, so one event is exactly one line and one line is
            // exactly one event.
            let line = serde_json::to_string(event).context("could not encode an event")?;
            writeln!(out, "{line}").context("could not write an event to stdout")?;
            cursor = event.id;
        }
        if written < events.len() {
            info!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %target.session_id,
                skipped = events.len() - written,
                through = note_position,
                "skipped events the session's proxy note already delivered into this agent"
            );
        }
        if written > 0 {
            out.flush().context("could not flush stdout")?;
        }

        if lifecycle.has_ended() {
            info!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %target.session_id,
                last_event_id = cursor,
                "the session has ended; closing the stream"
            );
            return Ok(());
        }

        tokio::time::sleep(poll_interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_notification_routing::{
        AdmissionClass, EventKind, EventSeverity, NewEvent, NotificationStore, SessionRecordError,
    };
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// A records double whose lifecycle the test drives directly, so the
    /// exit contract can be tested without a real session table.
    struct ScriptedRecords {
        session: ResolvedAgentSession,
        /// One answer per call; the last one repeats.
        lifecycles: Mutex<std::collections::VecDeque<SessionLifecycle>>,
    }

    impl ScriptedRecords {
        fn new(org_id: &str, session_id: &str, lifecycles: &[SessionLifecycle]) -> Self {
            Self {
                session: ResolvedAgentSession {
                    session_id: session_id.to_string(),
                    org_id: org_id.to_string(),
                    status: "running".to_string(),
                    lifecycle: SessionLifecycle::Live,
                },
                lifecycles: Mutex::new(lifecycles.iter().copied().collect()),
            }
        }
    }

    #[async_trait]
    impl AgentSessionRecords for ScriptedRecords {
        async fn resolve_within_org(
            &self,
            authenticated_org: &str,
            session_id: &str,
        ) -> Result<Option<ResolvedAgentSession>, SessionRecordError> {
            if authenticated_org != self.session.org_id || session_id != self.session.session_id {
                return Ok(None);
            }
            let mut queue = self.lifecycles.lock().expect("lifecycles");
            let lifecycle = if queue.len() > 1 {
                queue.pop_front().expect("non-empty")
            } else {
                *queue.front().expect("at least one lifecycle")
            };
            Ok(Some(ResolvedAgentSession {
                lifecycle,
                ..self.session.clone()
            }))
        }
    }

    struct QueueFixture {
        queue: AgentEventQueue,
        _store: NotificationStore,
        _directory: tempfile::TempDir,
    }

    async fn queue_fixture() -> QueueFixture {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("migrate notification schema");
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new("session.finished").expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        QueueFixture {
            queue,
            _store: store,
            _directory: directory,
        }
    }

    /// `--session` takes a prefix, resolved only among the authenticated
    /// organization's own sessions: another tenant's session neither resolves
    /// nor makes the prefix ambiguous, and a missing table or an unmatched
    /// prefix leaves the id to `resolve_target`'s "no such session".
    #[tokio::test]
    async fn a_session_prefix_expands_only_within_the_authenticated_organization() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        assert_eq!(
            expand_session_id_prefix(&pool, "org-a", "a7342e21").await.expect("no table"),
            "a7342e21"
        );
        sqlx::query("CREATE TABLE sessions (id TEXT NOT NULL, org_id TEXT NOT NULL)")
            .execute(&pool)
            .await
            .expect("create sessions");
        let parent = "a7342e21-62c3-45fc-9459-c1ae60dcfe47";
        for (org, id) in [
            ("org-a", parent.to_string()),
            ("org-a", format!("{parent}.corner-cases")),
            ("org-b", "a7342e21-ffff-4fff-8fff-ffffffffffff".to_string()),
            ("org-a", "a7_4e21-0000-4000-8000-000000000000".to_string()),
        ] {
            sqlx::query("INSERT INTO sessions (id, org_id) VALUES (?, ?)")
                .bind(id)
                .bind(org)
                .execute(&pool)
                .await
                .expect("insert");
        }
        assert_eq!(
            expand_session_id_prefix(&pool, "org-a", "a7342e21").await.expect("unique"),
            parent
        );
        assert_eq!(
            expand_session_id_prefix(&pool, "org-a", "a7342e21.corner")
                .await
                .expect("child"),
            format!("{parent}.corner-cases")
        );
        // From org-b the same prefix names org-b's session only.
        assert_eq!(
            expand_session_id_prefix(&pool, "org-b", "a7342e21").await.expect("unique"),
            "a7342e21-ffff-4fff-8fff-ffffffffffff"
        );
        // `_` is literal, not a LIKE wildcard: `a7_4` names only the id that
        // really contains an underscore.
        assert_eq!(
            expand_session_id_prefix(&pool, "org-a", "a7_4").await.expect("unique"),
            "a7_4e21-0000-4000-8000-000000000000"
        );
        assert_eq!(
            expand_session_id_prefix(&pool, "org-c", "a7342e21").await.expect("none"),
            "a7342e21"
        );
        let error = expand_session_id_prefix(&pool, "org-a", "a7").await.expect_err("short");
        assert!(error.to_string().contains("too short"), "{error:#}");
    }

    fn event(summary: &str) -> NewEvent {
        NewEvent::substrate(
            EventKind::new("session.finished").expect("kind"),
            EventSeverity::Info,
            "executor:builder-02",
            summary,
        )
    }

    /// Lowest layer for `test_monitor_emits_one_json_object_per_line`: a
    /// summary carrying newlines and quotes still occupies exactly one line.
    #[tokio::test]
    async fn one_line_per_event_even_when_the_summary_is_hostile_to_framing() {
        let fixture = queue_fixture().await;
        let summaries = [
            "reviewer \"alpha\" exited 1",
            "first line\nsecond line\nthird",
            "{\"looks\":\"like an event\"}\n{\"but\":\"is a summary\"}",
        ];
        for summary in summaries {
            fixture.queue.append("org-a", "ses_1", event(summary)).await.expect("append");
        }
        let records = ScriptedRecords::new("org-a", "ses_1", &[SessionLifecycle::Ended]);
        let mut out = Vec::new();
        stream_events(
            &fixture.queue,
            &records,
            &records.session,
            NO_EVENT_SEEN,
            &mut out,
            Duration::from_millis(1),
        )
        .await
        .expect("stream");

        let text = String::from_utf8(out).expect("utf-8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            summaries.len(),
            "one line per event, whatever the summary contains: {text:?}"
        );
        for (line, summary) in lines.iter().zip(summaries) {
            let value: serde_json::Value =
                serde_json::from_str(line).expect("each line parses on its own");
            assert_eq!(value["summary"], serde_json::json!(summary));
        }
    }

    /// Lowest layer for `test_monitor_since_resumes_without_gap_or_duplicate`.
    #[tokio::test]
    async fn since_returns_exactly_the_events_after_the_given_id() {
        let fixture = queue_fixture().await;
        for index in 1..=4 {
            fixture
                .queue
                .append("org-a", "ses_1", event(&format!("event {index}")))
                .await
                .expect("append");
        }
        let records = ScriptedRecords::new("org-a", "ses_1", &[SessionLifecycle::Ended]);

        let ids = |text: &str| -> Vec<u64> {
            text.lines()
                .map(|line| {
                    serde_json::from_str::<serde_json::Value>(line).expect("json")["id"]
                        .as_u64()
                        .expect("id")
                })
                .collect()
        };

        let mut all = Vec::new();
        stream_events(
            &fixture.queue,
            &records,
            &records.session,
            NO_EVENT_SEEN,
            &mut all,
            Duration::from_millis(1),
        )
        .await
        .expect("stream");
        assert_eq!(
            ids(&String::from_utf8(all).expect("utf-8")),
            vec![1, 2, 3, 4]
        );

        let mut resumed = Vec::new();
        stream_events(
            &fixture.queue,
            &records,
            &records.session,
            2,
            &mut resumed,
            Duration::from_millis(1),
        )
        .await
        .expect("stream");
        assert_eq!(
            ids(&String::from_utf8(resumed).expect("utf-8")),
            vec![3, 4],
            "resuming from 2 must yield 3 and 4: no gap, no duplicate",
        );
    }

    /// Lowest layer for `test_monitor_exits_when_the_session_ends`: the loop
    /// keeps polling while the session is live and returns once it is not,
    /// and an event appended in the final pass is still delivered.
    #[tokio::test]
    async fn the_stream_returns_once_the_session_has_ended() {
        let fixture = queue_fixture().await;
        fixture
            .queue
            .append("org-a", "ses_1", event("before the end"))
            .await
            .expect("append");
        let records = ScriptedRecords::new(
            "org-a",
            "ses_1",
            &[
                SessionLifecycle::Live,
                SessionLifecycle::Live,
                SessionLifecycle::Ended,
            ],
        );
        let mut out = Vec::new();
        stream_events(
            &fixture.queue,
            &records,
            &records.session,
            NO_EVENT_SEEN,
            &mut out,
            Duration::from_millis(1),
        )
        .await
        .expect("stream returns rather than blocking");
        assert_eq!(String::from_utf8(out).expect("utf-8").lines().count(), 1);
    }

    /// `--session` wins over the environment, and with neither the command
    /// refuses rather than guessing.
    #[test]
    fn the_session_comes_from_the_flag_or_the_environment() {
        let ambient = |value: &'static str| {
            move |name: &str| (name == ENV_SESSION_ID).then(|| value.to_string())
        };
        let explicit = AgentMonitorArgs {
            session: Some("  ses_explicit  ".to_string()),
            database: None,
            since: None,
            format: MonitorFormat::Json,
        };
        assert_eq!(
            explicit.resolve_location_from(ambient("ses_from_env")).expect("explicit"),
            ("ses_explicit".to_string(), None, None),
            "an explicit --session wins over the session environment",
        );

        let implicit = AgentMonitorArgs {
            session: None,
            database: None,
            since: None,
            format: MonitorFormat::Json,
        };
        assert_eq!(
            implicit.resolve_location_from(ambient(" ses_from_env ")).expect("env"),
            ("ses_from_env".to_string(), None, None),
        );
        assert!(
            implicit.resolve_location_from(|_| None).is_err(),
            "with no flag and no session environment there is nothing to monitor",
        );
        assert!(
            implicit.resolve_location_from(ambient("   ")).is_err(),
            "a blank session environment is not a session id",
        );
    }

    /// The monitor finds its session and database exactly as the
    /// notification hook does: `--database` names the database for any
    /// session source, and a launch-bound pair in the agent's environment
    /// beats `AH_SESSION_ID` — whose database is the default, never the bound
    /// one.
    #[test]
    fn the_database_travels_with_the_session_source() {
        use ah_agents::notification_capability::{
            BOUND_DATABASE_ENV, BOUND_SESSION_ENV, BOUND_TENANT_ENV,
        };
        let variables = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| value.to_string())
            }
        };
        let args = |database: Option<&str>| AgentMonitorArgs {
            session: None,
            database: database.map(PathBuf::from),
            since: None,
            format: MonitorFormat::Json,
        };
        const BOUND: &[(&str, &str)] = &[
            (BOUND_SESSION_ENV, "ses_bound"),
            (BOUND_DATABASE_ENV, "/bound/daemon.sqlite"),
            (BOUND_TENANT_ENV, "org_bound"),
            (ENV_SESSION_ID, "ses_ambient"),
        ];
        assert_eq!(
            args(None).resolve_location_from(variables(BOUND)).unwrap(),
            (
                "ses_bound".to_string(),
                Some(PathBuf::from("/bound/daemon.sqlite")),
                Some("org_bound".to_string())
            )
        );
        assert_eq!(
            args(Some("/flag/db")).resolve_location_from(variables(BOUND)).unwrap(),
            (
                "ses_bound".to_string(),
                Some(PathBuf::from("/flag/db")),
                Some("org_bound".to_string())
            )
        );
        const STRAY: &[(&str, &str)] = &[
            (BOUND_DATABASE_ENV, "/bound/daemon.sqlite"),
            (BOUND_TENANT_ENV, "org_bound"),
            (ENV_SESSION_ID, "ses_ambient"),
        ];
        assert_eq!(
            args(None).resolve_location_from(variables(STRAY)).unwrap(),
            ("ses_ambient".to_string(), None, None),
            "a bound database or tenant without its session redirects nothing"
        );
        assert_eq!(
            args(Some("/flag/db")).resolve_location_from(variables(STRAY)).unwrap(),
            (
                "ses_ambient".to_string(),
                Some(PathBuf::from("/flag/db")),
                None
            )
        );
    }

    /// A tiny deterministic generator, so the interleaving below varies per
    /// run (the seed is logged) without a dependency.
    struct Jitter(u64);

    impl Jitter {
        fn next(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound.max(1)
        }
    }

    /// Agent Notification Channel M5: the session's Active Proxy note and its
    /// own `ah agent monitor` deliver into the same agent, so **no event may
    /// reach it through both**, under real concurrency: one SQLite file, an
    /// appender, two note claimants and a stream of own-monitor runs, each on
    /// its own connection pool (as the proxy, the endpoint and the monitor are
    /// separate processes), interleaved at random. The claimants run the
    /// note's two phases exactly as `NoteInjector` does (peek above the
    /// monitor's delivery record, render, claim), with a random delay between
    /// them; a third of their claims are judged at a clock past the presence
    /// TTL, as when the monitor stalls (a stopped process, a blocked stdout) —
    /// so the presence heartbeat alone cannot keep them apart. The monitors
    /// are the production `own_monitor_start` + `stream_events_with_presence`,
    /// started and stopped repeatedly.
    ///
    /// Fails if a claim trusts the floor its peek saw, or if a monitor writes
    /// an event a claim took while it was not looking.
    #[tokio::test(flavor = "multi_thread", worker_threads = 6)]
    async fn the_note_and_the_own_monitor_never_deliver_one_event_twice_under_concurrency() {
        use ah_domain_types::proxy_note::PROXY_INJECT_READER;
        use ah_notification_routing::{
            BatchClaim, ClaimOutcome, MONITOR_DELIVERED_READER, MONITOR_PRESENCE_TTL,
            MonitorPresence,
        };
        use std::collections::BTreeSet;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const ORG: &str = "org-race";
        const SESSION: &str = "ses-race";
        const EVENTS: u64 = 240;
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9, |elapsed| elapsed.as_nanos() as u64)
            | 1;
        let log_path = std::env::temp_dir().join(format!(
            "ah-monitor-note-concurrency-{}-{seed}.log",
            std::process::id()
        ));
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("migrate notification schema");
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new("session.finished").expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        let appender = AgentEventQueue::new(store.pool().clone(), allowlist);
        let target = ResolvedAgentSession {
            session_id: SESSION.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let done = Arc::new(AtomicBool::new(false));

        let append_task = {
            let done = done.clone();
            tokio::spawn(async move {
                let mut jitter = Jitter(seed ^ 0xa5a5);
                for n in 0..EVENTS {
                    appender
                        .append(ORG, SESSION, event(&format!("event {n}")))
                        .await
                        .expect("append");
                    tokio::time::sleep(Duration::from_micros(200 + jitter.next(1500))).await;
                }
                done.store(true, Ordering::SeqCst);
            })
        };

        let mut claimants = Vec::new();
        for index in 0..2_u64 {
            let path = path.clone();
            let done = done.clone();
            claimants.push(tokio::spawn(async move {
                let pool = open_session_pool(&path).await.expect("claimant pool");
                let queue = AgentEventQueue::new(pool, AdmissionAllowlist::new());
                let mut jitter = Jitter(seed.rotate_left(17 + index as u32) | 1);
                let mut claimed: Vec<u64> = Vec::new();
                let mut idle_after_done = 0;
                loop {
                    let peek = queue
                        .peek_for_reader_above(
                            ORG,
                            SESSION,
                            PROXY_INJECT_READER,
                            &[MONITOR_DELIVERED_READER],
                            8,
                        )
                        .await
                        .expect("peek");
                    let Some(last) = peek.events.last().map(|event| event.id) else {
                        if done.load(Ordering::SeqCst) {
                            idle_after_done += 1;
                            if idle_after_done > 40 {
                                return claimed;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        continue;
                    };
                    // Rendering the note, an endpoint round trip.
                    tokio::time::sleep(Duration::from_micros(jitter.next(3000))).await;
                    let stalled_monitor = jitter.next(3) == 0;
                    let now = if stalled_monitor {
                        chrono::Utc::now()
                            + chrono::Duration::from_std(MONITOR_PRESENCE_TTL).expect("ttl")
                            + chrono::Duration::seconds(1)
                    } else {
                        chrono::Utc::now()
                    };
                    let outcome = queue
                        .claim_unless_monitor_attached(
                            ORG,
                            SESSION,
                            PROXY_INJECT_READER,
                            BatchClaim::of(&peek, last),
                            now,
                        )
                        .await
                        .expect("claim");
                    if outcome == ClaimOutcome::Claimed {
                        claimed.extend(peek.events.iter().map(|event| event.id));
                    }
                }
            }));
        }

        let monitor_task = {
            let path = path.clone();
            let done = done.clone();
            let target = target.clone();
            tokio::spawn(async move {
                let pool = open_session_pool(&path).await.expect("monitor pool");
                let queue = AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new());
                let mut jitter = Jitter(seed.rotate_left(41) | 1);
                let mut written: Vec<u64> = Vec::new();
                let mut runs = 0;
                while !done.load(Ordering::SeqCst) || runs < 3 {
                    runs += 1;
                    let presence =
                        OwnReaderPresence::new(MonitorPresence::new(pool.clone()), &target);
                    let since = own_monitor_start(&queue, &presence, &target).await;
                    let polls = 1 + jitter.next(25) as usize;
                    let mut lifecycles = vec![SessionLifecycle::Live; polls];
                    lifecycles.push(SessionLifecycle::Ended);
                    let records = ScriptedRecords::new(ORG, SESSION, &lifecycles);
                    let mut out = Vec::new();
                    stream_events_with_presence(
                        &queue,
                        &records,
                        &target,
                        since,
                        &mut out,
                        Duration::from_millis(1 + jitter.next(3)),
                        Some(&presence),
                    )
                    .await
                    .expect("stream");
                    presence.withdraw().await;
                    for line in String::from_utf8(out).expect("utf8").lines() {
                        let event: serde_json::Value = serde_json::from_str(line).expect("event");
                        written.push(event["id"].as_u64().expect("id"));
                    }
                    tokio::time::sleep(Duration::from_millis(jitter.next(15))).await;
                }
                (written, runs)
            })
        };

        append_task.await.expect("appender");
        let (monitor_written, runs) = monitor_task.await.expect("monitor");
        let mut note_claims = Vec::new();
        for claimant in claimants {
            note_claims.push(claimant.await.expect("claimant"));
        }

        let mut report =
            format!("seed={seed} monitor runs={runs}\nmonitor wrote {monitor_written:?}\n");
        let monitor: BTreeSet<u64> = monitor_written.iter().copied().collect();
        let mut noted = BTreeSet::new();
        let mut twice_by_notes = Vec::new();
        for (index, claims) in note_claims.iter().enumerate() {
            report.push_str(&format!("claimant {index} took {claims:?}\n"));
            for id in claims {
                if !noted.insert(*id) {
                    twice_by_notes.push(*id);
                }
            }
        }
        let both: Vec<u64> = noted.intersection(&monitor).copied().collect();
        std::fs::write(&log_path, &report).expect("write the test log");
        assert!(
            twice_by_notes.is_empty(),
            "two notes delivered {twice_by_notes:?}; log: {} ({} bytes)",
            log_path.display(),
            report.len()
        );
        assert!(
            both.is_empty(),
            "the note and the monitor both delivered {both:?}; log: {} ({} bytes)",
            log_path.display(),
            report.len()
        );
        assert!(
            !noted.is_empty() && !monitor.is_empty(),
            "both readers must have delivered for the run to prove anything; log: {}",
            log_path.display()
        );
        let _ = std::fs::remove_file(&log_path);
    }
}
