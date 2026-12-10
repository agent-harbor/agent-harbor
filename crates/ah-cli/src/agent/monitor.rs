// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent notifications` — the **stream reader** of the per-session agent
//! notification queue (`specs/Agent-Notification-Channel.md` § "The
//! command", milestone M2).
//!
//! ```text
//! ah agent notifications [--session <id>] [--database <path>] [--since <event-id>] [--format json]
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
//! session's agent.
//!
//! The own monitor runs inside the agent's sandbox, which may deny it the
//! database write. So a launch that sandboxes the agent binds a **monitor
//! drain endpoint** outside the sandbox for the session and hands it to the
//! agent ([`crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET`]); the
//! monitor records its presence and deliveries through it
//! ([`OwnReaderPresence`]), so the session's Active Proxy note sees it there
//! as it would see an unsandboxed one. A launch that can hand no such route
//! to a monitor that cannot write the database gives the session no note
//! (`ah agent start`). Presence failures cost a log line, never the stream.
//!
//! ## Reading through the endpoint
//!
//! Every sandbox also hides the daemon database itself
//! (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every other
//! path"), so the own monitor inside one cannot read its queue there either.
//! When its launch handed it a monitor endpoint for exactly its session, it
//! reads the session's lifecycle and events through that endpoint
//! (`DrainOp::Read`), which reads them on the trusted side in the same order
//! the database route does — the lifecycle first — and falls back only when
//! nothing listens there.
//!
//! Outside an agent's sandbox the fallback is the database. Inside one
//! (`AH_AGENT_SANDBOX=1`) the monitor never opens the daemon database, which
//! may be encrypted under a key a sandbox never holds
//! (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
//! item 9): its own session's monitor falls back to the daemon's
//! session-queue route (`POST /api/v1/session-queue/monitor` on the session
//! listener, with the session's capability token), which answers the same
//! requests, and records its presence and deliveries there too. With neither
//! route, or for another session's queue, it refuses.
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

use ah_notification_routing::session_reader::{DaemonQueueReader, DrainRoute, exchange_route};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionRecords, DatabaseAgentSessionRecords, EventId,
    MONITOR_PRESENCE_HEARTBEAT, MonitorPresence, NO_EVENT_SEEN, ResolvedAgentSession,
    SessionLifecycle,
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

/// How long a monitor that holds waits on the daemon (RA-M7a) goes without
/// reading its queue when nothing signals a change.
///
/// While the daemon is up, every queue write wakes the waiting monitor: the
/// daemon signals the writes it makes, and its 1 s watch of the queue's file
/// signals the ones written straight to it, such as a write it declined
/// (`ah_rest_server::session_queue::spawn_foreign_queue_write_watch`).
/// An ended session answers the next wait at once. This read is the bound
/// for anything else. It is above the 60 s an idle monitor is shown to make
/// no read in (`a_queued_notification_reaches_an_idle_monitor_without_a_poll`).
/// A monitor whose wait is refused or fails polls at [`POLL_INTERVAL`].
const WAIT_BACKSTOP: Duration = Duration::from_secs(90);

/// Output framing.  JSON is the only format the channel defines: the sink's
/// `content_formats` is JSON and `supports_rich_content` is `false`,
/// precisely so a stream reader can frame it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum MonitorFormat {
    /// One JSON object per line.
    #[default]
    Json,
}

/// Arguments for `ah agent notifications`.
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

        let own_endpoint = own_monitor_read_endpoint(&session_id, |name| std::env::var(name).ok());
        // A process in an agent's sandbox never opens the daemon database: it
        // holds no daemon key, and the file may be encrypted under it (SDS3,
        // `specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon
        // key", item 9). It reads through its launch's endpoint, else through
        // the daemon's session-queue route, else not at all.
        let sandboxed = ah_local_db::daemon_db_key::process_runs_in_agent_sandbox();
        let fallback = (!sandboxed).then_some(database.as_path());
        if let Some(socket) = own_endpoint.as_deref() {
            if let Some(streamed) = self
                .run_through_endpoint(
                    &DrainRoute::Socket(socket.to_path_buf()),
                    &session_id,
                    &authenticated_org,
                    fallback,
                )
                .await
            {
                return streamed;
            }
        }
        if sandboxed {
            let own = enclosing_session_from(|name| std::env::var(name).ok())
                .is_some_and(|enclosing| enclosing == session_id);
            let daemon = own
                .then(|| crate::notification_drain::daemon_queue_route(DaemonQueueReader::Monitor))
                .flatten();
            if let Some(route) = daemon {
                if let Some(streamed) = self
                    .run_through_endpoint(
                        &DrainRoute::Daemon(route),
                        &session_id,
                        &authenticated_org,
                        None,
                    )
                    .await
                {
                    return streamed;
                }
            }
            let reader = if own {
                MonitorReader::Own {
                    endpoint: own_endpoint.as_deref(),
                }
            } else {
                MonitorReader::OtherSession
            };
            // A sandbox that hides the file says so: the refusal names how,
            // as it always has. Either way the file is not opened.
            return Err(match database_hidden_here(&database) {
                Some(hidden) => refusal_for_hidden_database(&session_id, &database, hidden, reader),
                None => refusal_in_sandbox(&session_id, reader),
            });
        }

        if let Some(hidden) = database_hidden_here(&database) {
            let reader = if enclosing_session_from(|name| std::env::var(name).ok())
                .is_some_and(|enclosing| enclosing == session_id)
            {
                MonitorReader::Own {
                    endpoint: own_endpoint.as_deref(),
                }
            } else {
                MonitorReader::OtherSession
            };
            return Err(refusal_for_hidden_database(
                &session_id,
                &database,
                hidden,
                reader,
            ));
        }

        // On a hub whose queue is in PostgreSQL the daemon database holds none
        // of it: read through the daemon, never the file.
        if monitor_route(&database) == MonitorRoute::Daemon {
            return self.run_through_daemon(&database, &session_id, &authenticated_org).await;
        }

        let pool = open_session_pool(&database).await?;
        let session_id = expand_session_id_prefix(&pool, &authenticated_org, &session_id).await?;
        let records = DatabaseAgentSessionRecords::new(pool.clone());
        let target = resolve_target(&records, &authenticated_org, &session_id).await?;
        // The reader gets an allowlist that admits nothing.  It never
        // appends, and an empty allowlist makes that structural rather than
        // a matter of which methods this file happens to call.
        let queue = AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new());

        let presence =
            own_reader_presence(&target, &database, pool, |name| std::env::var(name).ok());

        let since = match (self.since, presence.as_ref()) {
            (Some(since), _) => since,
            (None, Some(presence)) => own_monitor_start(Some(&queue), presence, &target).await,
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

    /// Stream the session's queue on a hub whose queue is in PostgreSQL (by
    /// its queue-location marker), through the daemon and never the daemon
    /// database (`specs/Agent-Notification-Channel.md` § "The daemon is the
    /// single writer", "Readers use the PostgreSQL queue too"):
    ///
    /// - the session's own monitor through the daemon's session-queue route,
    ///   which serves its presence and its held waits as on any host;
    /// - any other reader (a supervisor following a session it launched), or
    ///   the own monitor when that route does not answer, through the
    ///   control socket's forwarded read ([`QueueSource::Daemon`]), which
    ///   waits for the daemon rather than reading the file when none answers.
    async fn run_through_daemon(
        &self,
        database: &Path,
        session_id: &str,
        authenticated_org: &str,
    ) -> Result<()> {
        let own = enclosing_session_from(|name| std::env::var(name).ok())
            .is_some_and(|enclosing| enclosing == session_id);
        if own {
            if let Some(route) =
                crate::notification_drain::daemon_queue_route(DaemonQueueReader::Monitor)
            {
                if let Some(streamed) = self
                    .run_through_endpoint(
                        &DrainRoute::Daemon(route),
                        session_id,
                        authenticated_org,
                        None,
                    )
                    .await
                {
                    return streamed;
                }
            }
        }
        let forwarder = crate::queue_forwarder::DaemonQueueForwarder::for_database(database);
        let target = resolve_through_daemon(
            &forwarder,
            authenticated_org,
            session_id,
            DaemonReadState::for_database(database),
        )
        .await?;
        let state = std::sync::Mutex::new(DaemonReadState::for_database(database));
        let since = self.since.unwrap_or(NO_EVENT_SEEN);
        let mut stdout = std::io::stdout().lock();
        stream_from(
            &QueueSource::Daemon {
                forwarder: &forwarder,
                state: &state,
            },
            &target,
            since,
            &mut stdout,
            POLL_INTERVAL,
            None,
            &UNCONFIRMED_RECORDS,
        )
        .await
    }

    /// Stream the session's queue through `route`: the monitor endpoint its
    /// launch bound outside the sandbox, or the daemon's session-queue route
    /// (module docs, "Reading through the endpoint"). `None` when nothing
    /// listens there, so another route may be tried; otherwise the stream's
    /// outcome. `database` is the file the presence and the note position
    /// fall back to, `None` inside an agent's sandbox, which never opens it.
    async fn run_through_endpoint(
        &self,
        route: &DrainRoute,
        session_id: &str,
        authenticated_org: &str,
        database: Option<&Path>,
    ) -> Option<Result<()>> {
        use ah_notification_routing::drain_endpoint::{DrainClientError, DrainOp, DrainRequest};
        // A first read tells a live endpoint from a dead one before anything
        // is recorded through it.
        match exchange_route(
            route,
            &DrainRequest::monitor(DrainOp::Read, Some(NO_EVENT_SEEN)),
        )
        .await
        {
            Err(error @ DrainClientError::Unreachable { .. }) => {
                debug!(
                    component = "ah-cli",
                    operation = "agent_monitor",
                    session_id = %session_id,
                    "the monitor endpoint is unreachable; trying another route: {error}"
                );
                return None;
            }
            Err(error) => {
                return Some(Err(anyhow::Error::new(error).context(
                    "could not read the session's queue through its monitor endpoint",
                )));
            }
            Ok(_) => {}
        }
        info!(
            component = "ah-cli",
            operation = "agent_monitor",
            session_id = %session_id,
            route = %route.describe(),
            "reading the session's queue through its monitor route"
        );
        // The endpoint scopes the session, its organization and its database
        // on the trusted side; the target here only names them for the
        // database fallbacks below.
        let target = ResolvedAgentSession {
            session_id: session_id.to_string(),
            org_id: authenticated_org.to_string(),
            status: "unknown".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        // Opened lazily, and only outside an agent's sandbox: there the
        // presence's and the note position's database fallbacks may run. A
        // sandbox that hides the file makes them fail (logged) without the
        // stream depending on them. The pool is keyed with the daemon key when
        // the file is encrypted (SDS3, `ah_local_db::daemon_db_key`); a file
        // with no key to be had stays unkeyed, and those fallbacks fail the
        // same way.
        let fallback = match database {
            Some(database) => {
                let options = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(database)
                    .create_if_missing(false)
                    .busy_timeout(Duration::from_secs(5));
                let options = match ah_local_db::daemon_db_key::keyed_sqlite_connect_options(
                    database,
                    options.clone(),
                )
                .await
                {
                    Ok(keyed) => keyed,
                    Err(error) => {
                        debug!(%error, "the monitor's database fallbacks open without the daemon key");
                        options
                    }
                };
                let pool = sqlx::sqlite::SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect_lazy_with(options);
                Some((database, pool))
            }
            None => None,
        };
        let queue = fallback
            .as_ref()
            .map(|(_, pool)| AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new()));
        let presence = own_reader_presence_through(
            &target,
            fallback.as_ref().map(|(database, pool)| (*database, pool.clone())),
            Some(route.clone()),
            |name| std::env::var(name).ok(),
        );
        let since = match (self.since, presence.as_ref()) {
            (Some(since), _) => since,
            (None, Some(presence)) => own_monitor_start(queue.as_ref(), presence, &target).await,
            (None, None) => NO_EVENT_SEEN,
        };
        let mut stdout = std::io::stdout().lock();
        let streamed = stream_from(
            &QueueSource::Endpoint {
                route,
                queue: queue.as_ref(),
            },
            &target,
            since,
            &mut stdout,
            POLL_INTERVAL,
            presence.as_ref(),
            &UNCONFIRMED_RECORDS,
        )
        .await;
        if let Some(presence) = &presence {
            presence.withdraw().await;
        }
        Some(streamed)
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

/// The presence record of the monitor streaming `target`, when it is that
/// session's own (module docs, "Presence"), recorded through the monitor drain
/// endpoint the launch handed the agent for exactly that session
/// ([`crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET`]) when there
/// is one, and through the database behind `pool` otherwise. The environment
/// is read through `variable` so the choice is testable.
pub(crate) fn own_reader_presence(
    target: &ResolvedAgentSession,
    database: &Path,
    pool: sqlx::SqlitePool,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<OwnReaderPresence> {
    use crate::notification_drain::{DrainReader, inherited_endpoint_for};
    let socket = inherited_endpoint_for(DrainReader::Monitor, &target.session_id, &variable);
    if let Some(socket) = &socket {
        if enclosing_session_from(&variable).is_some_and(|enclosing| enclosing == target.session_id)
        {
            info!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %target.session_id,
                socket = %socket.display(),
                "recording this monitor's presence through the endpoint its launch bound"
            );
        }
    }
    own_reader_presence_through(
        target,
        Some((database, pool)),
        socket.map(DrainRoute::Socket),
        variable,
    )
}

/// The presence record of the monitor streaming `target`, when it is that
/// session's own (module docs, "Presence"): recorded through `route` when
/// there is one, with the database behind `fallback` as the fallback for an
/// unreachable route; with no `fallback` (inside an agent's sandbox, which
/// never opens the database) only through `route`, and with neither, not at
/// all.
pub(crate) fn own_reader_presence_through(
    target: &ResolvedAgentSession,
    fallback: Option<(&Path, sqlx::SqlitePool)>,
    route: Option<DrainRoute>,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<OwnReaderPresence> {
    enclosing_session_from(&variable).filter(|enclosing| *enclosing == target.session_id)?;
    let Some((database, pool)) = fallback else {
        return route.map(|route| OwnReaderPresence::route_only(route, target));
    };
    // The heartbeat runs every few seconds for the life of the session, so it
    // is the steadiest writer of the file a monitor can be: it goes to the daemon
    // that owns the file (`specs/Agent-Notification-Channel.md` § "The daemon is
    // the single writer") and is written here only when that daemon is
    // unavailable.
    let forwarder = std::sync::Arc::new(
        crate::queue_forwarder::DaemonQueueForwarder::for_database(database),
    );
    let presence =
        OwnReaderPresence::new(MonitorPresence::new(pool).with_forwarder(forwarder), target);
    Some(match route {
        Some(route) => presence.through_route(route),
        None => presence,
    })
}

/// The monitor endpoint to read `session_id`'s queue through: the one the
/// launch handed this process for exactly that session
/// ([`crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET`]), when the
/// session is the one this process runs inside. Every sandbox hides the daemon
/// database (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every
/// other path"), so a session's own monitor inside one reads through the
/// endpoint as it records through it.
fn own_monitor_read_endpoint(
    session_id: &str,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    use crate::notification_drain::{DrainReader, inherited_endpoint_for};
    enclosing_session_from(&variable).filter(|enclosing| enclosing == session_id)?;
    inherited_endpoint_for(DrainReader::Monitor, session_id, &variable)
}

/// How a sandbox hides the daemon database from this process, when it does
/// (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every other
/// path"): the Linux sandbox binds `/dev/null` over it, so the path is there
/// but is not a regular file; Seatbelt denies reading it, metadata included.
/// `None` for a database this process can see, and for a missing one (which
/// [`open_session_pool`] reports as such).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HiddenDatabase {
    /// The path is not a regular file here (a Linux sandbox's `/dev/null`).
    NotARegularFile,
    /// Reading it is denied here (a macOS Seatbelt deny rule).
    ReadDenied,
}

pub(crate) fn database_hidden_here(database: &Path) -> Option<HiddenDatabase> {
    match std::fs::metadata(database) {
        Ok(metadata) if metadata.is_file() => None,
        Ok(_) => Some(HiddenDatabase::NotARegularFile),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            Some(HiddenDatabase::ReadDenied)
        }
        Err(_) => None,
    }
}

/// The error `ah agent notifications` answers with when the daemon database is
/// hidden here and no monitor endpoint serves the session, instead of the
/// SQLite I/O error opening it would give
/// (`specs/Agent-Notification-Channel.md` § "The command").
///
/// A monitor inside a sandbox reads a queue only through the monitor
/// endpoint its launch binds, and that endpoint is scoped to the launch's own
/// session. Following **another** session from inside a sandbox is therefore
/// refused: no route reads another session's queue there, and none is given,
/// because the sessions an agent launches publish their progress to the
/// agent's own queue. The session's **own** monitor is refused only when its
/// launch handed it no endpoint.
pub(crate) fn refusal_for_hidden_database(
    session_id: &str,
    database: &Path,
    hidden: HiddenDatabase,
    reader: MonitorReader<'_>,
) -> anyhow::Error {
    let how = match hidden {
        HiddenDatabase::NotARegularFile => "it is not a regular file here",
        HiddenDatabase::ReadDenied => "reading it is denied here",
    };
    match reader {
        MonitorReader::Own {
            endpoint: Some(endpoint),
        } => anyhow::anyhow!(
            "cannot read session `{session_id}`'s notification queue: the sandbox hides the \
             daemon database ({} — {how}) and nothing listens on the monitor endpoint its \
             launch handed this monitor ({}); that launch has ended or never served it",
            database.display(),
            endpoint.display(),
        ),
        MonitorReader::Own { endpoint: None } => anyhow::anyhow!(
            "cannot read session `{session_id}`'s notification queue: the sandbox hides the \
             daemon database ({} — {how}) and the launch that built it handed this monitor no \
             monitor endpoint ({} with {}). Launch the agent through a launcher that hosts one: \
             `ah sandbox --session-id <ID>` on Linux, or `ah agent start`'s local sandbox on \
             Linux or macOS",
            database.display(),
            crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET,
            crate::notification_drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
        ),
        MonitorReader::OtherSession => anyhow::anyhow!(
            "cannot follow session `{session_id}` from inside this sandbox: the sandbox hides the \
             daemon database ({} — {how}), and a monitor inside a sandbox reads only its own \
             session's queue, through the monitor endpoint its launch binds. The sessions this \
             agent launched publish their progress (session.finished, session.slow, \
             issue.confirmed) to this agent's own queue: stream it with `ah agent notifications` and \
             no --session, or follow the session from outside the sandbox",
            database.display(),
        ),
    }
}

/// The error `ah agent notifications` answers with inside an agent's sandbox when
/// no route serves the session: its launch's monitor endpoint did not answer
/// (or none was handed) and the daemon's session-queue route is not
/// available. A process in an agent's sandbox never opens the daemon
/// database, whether or not the sandbox hides it: it holds no daemon key
/// (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
/// item 9).
pub(crate) fn refusal_in_sandbox(session_id: &str, reader: MonitorReader<'_>) -> anyhow::Error {
    use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV};
    match reader {
        MonitorReader::Own { endpoint } => anyhow::anyhow!(
            "cannot read session `{session_id}`'s notification queue from inside the agent's \
             sandbox: {} and the daemon's session-queue route is not reachable (it needs the \
             session's {SESSION_TOKEN_ENV} and {SESSION_URL_ENV}, and the daemon answering \
             there). A sandboxed monitor never opens the daemon database itself",
            match endpoint {
                Some(endpoint) => format!(
                    "nothing listens on the monitor endpoint its launch handed it ({})",
                    endpoint.display()
                ),
                None => "its launch handed it no monitor endpoint".to_string(),
            },
        ),
        MonitorReader::OtherSession => anyhow::anyhow!(
            "cannot follow session `{session_id}` from inside the agent's sandbox: a monitor \
             there reads only its own session's queue, through its launch's monitor endpoint \
             or the daemon's session-queue route, and never opens the daemon database. The \
             sessions this agent launched publish their progress (session.finished, \
             session.slow, issue.confirmed) to this agent's own queue: stream it with `ah \
             agent notifications` and no --session, or follow the session from outside the sandbox"
        ),
    }
}

/// Whose queue a refused monitor was reading ([`refusal_for_hidden_database`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum MonitorReader<'a> {
    /// The session's own monitor, with the monitor endpoint its launch handed
    /// it, if any.
    Own { endpoint: Option<&'a Path> },
    /// A monitor following a session other than the one it runs inside.
    OtherSession,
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
/// the events the session's Active Proxy note (`proxy-inject`) or TUI
/// injection (`tui-inject`) has already delivered into this agent — the
/// furthest of the two (`ah_domain_types::tui_inject::AGENT_INJECTING_READERS`).
///
/// The presence heartbeat is recorded and the note's position read in one
/// write transaction ([`OwnReaderPresence::record_delivery`]). The note claims
/// its events in a write transaction that is refused while that heartbeat is
/// fresh (`AgentEventQueue::claim_unless_monitor_attached`), and SQLite admits
/// one writer at a time: a claim that commits first is seen here, and one that
/// would commit after it is refused. A record that could not be made (neither
/// the monitor endpoint nor the database took it) still leaves the note's
/// position readable; a database the monitor cannot read at all starts it at
/// the beginning, as a monitor always did.
pub(crate) async fn own_monitor_start(
    queue: Option<&AgentEventQueue>,
    presence: &OwnReaderPresence,
    target: &ResolvedAgentSession,
) -> EventId {
    let position = match (presence.record_delivery(NO_EVENT_SEEN).await, queue) {
        (DeliveryRecord::Recorded { note_position }, _) => Ok(note_position),
        // Nothing is written on this answer, so the note's position read on
        // its own is enough to start from; every later write is recorded.
        (DeliveryRecord::Unconfirmed | DeliveryRecord::Unrecordable, Some(queue)) => {
            queue
                .furthest_position(
                    &target.org_id,
                    &target.session_id,
                    &ah_domain_types::tui_inject::AGENT_INJECTING_READERS,
                )
                .await
        }
        // No database to read it from (inside an agent's sandbox): start at
        // the beginning, as a monitor always did; every write is recorded
        // before it is made.
        (DeliveryRecord::Unconfirmed | DeliveryRecord::Unrecordable, None) => Ok(NO_EVENT_SEEN),
    };
    match position {
        Ok(position) => {
            if position != NO_EVENT_SEEN {
                info!(
                    component = "ah-cli",
                    operation = "agent_monitor",
                    session_id = %target.session_id,
                    after = position,
                    "starting after the events the session's proxy note or TUI injection \
                     already delivered"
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
///
/// Recorded through the database directly, or — for a monitor in a sandbox
/// that denies it the database write — through the monitor drain endpoint
/// its launch bound outside the sandbox
/// ([`crate::notification_drain::DrainReader::Monitor`]), which runs the same
/// [`MonitorPresence`] calls on the trusted side. The endpoint is preferred;
/// the database is the fallback only when the endpoint is unreachable (nothing
/// was recorded), as for the notification hook, so an endpoint fault is never
/// masked by a second route.
pub struct OwnReaderPresence {
    /// The database route, `None` inside an agent's sandbox.
    presence: Option<MonitorPresence>,
    /// The launch's endpoint or the daemon's route.
    endpoint: Option<DrainRoute>,
    org_id: String,
    session_id: String,
    warned: std::sync::atomic::AtomicBool,
}

/// What [`OwnReaderPresence::record_delivery`] came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryRecord {
    /// The delivery is recorded, and the note and TUI injection had delivered
    /// through `note_position` when it was: the monitor may write the events
    /// past it.
    Recorded {
        /// How far the readers that write into the same agent had delivered.
        note_position: EventId,
    },
    /// The record may not have been made — the endpoint failed or refused, or
    /// the database write failed for a reason other than a database this
    /// monitor may never write. A note may be running beside this monitor,
    /// and without the record its claim is not refused, so the monitor writes
    /// **nothing** on this answer and asks again
    /// (`specs/Agent-Notification-Channel.md` § "No event twice, between the
    /// note and the monitor": before every write, the monitor records).
    Unconfirmed,
    /// No route can ever record here: the launch handed this monitor no
    /// endpoint and the database refuses it every write (`SQLITE_READONLY`).
    /// A launch withholds the note from exactly such a session (§ "No event
    /// twice …": a session whose monitor would have neither that endpoint nor
    /// the database write gets no note), so the monitor streams, skipping
    /// what the note's position — read on its own — says was delivered.
    Unrecordable,
}

/// Whether `error` is SQLite refusing a write because this connection may
/// never write the database (`SQLITE_READONLY` and its extended codes), as
/// opposed to a transient failure such as a lock held past the busy timeout.
///
/// See <https://www.sqlite.org/rescode.html#readonly>.
fn is_read_only_refusal(error: &ah_notification_routing::QueueError) -> bool {
    const SQLITE_READONLY: i32 = 8;
    match error {
        ah_notification_routing::QueueError::Db(sqlx::Error::Database(error)) => error
            .code()
            .and_then(|code| code.parse::<i32>().ok())
            .is_some_and(|code| code & 0xff == SQLITE_READONLY),
        _ => false,
    }
}

/// What one exchange with the monitor endpoint came to.
enum EndpointAnswer {
    /// The endpoint answered with this.
    Answered(ah_notification_routing::drain_endpoint::DrainResponse),
    /// Nothing listens there; nothing was recorded, so the database may be
    /// tried.
    Unreachable,
    /// The exchange failed after the connect (logged); the record may or may
    /// not have been made.
    Failed,
}

impl OwnReaderPresence {
    /// Presence for the monitor streaming `target`, recorded through
    /// `presence`.
    pub fn new(presence: MonitorPresence, target: &ResolvedAgentSession) -> Self {
        Self {
            presence: Some(presence),
            endpoint: None,
            org_id: target.org_id.clone(),
            session_id: target.session_id.clone(),
            warned: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The same presence, recorded through the monitor drain endpoint at
    /// `socket` (the database behind [`Self::new`]'s `presence` stays the
    /// fallback for an unreachable endpoint).
    #[must_use]
    pub fn through_endpoint(self, socket: PathBuf) -> Self {
        self.through_route(DrainRoute::Socket(socket))
    }

    /// The same presence, recorded through `route` (the database stays the
    /// fallback for an unreachable route, when there is one).
    #[must_use]
    pub fn through_route(mut self, route: DrainRoute) -> Self {
        self.endpoint = Some(route);
        self
    }

    /// Presence for the monitor streaming `target`, recorded only through
    /// `route`: inside an agent's sandbox, which never opens the database, so
    /// a record the route does not take is not made.
    #[must_use]
    pub fn route_only(route: DrainRoute, target: &ResolvedAgentSession) -> Self {
        Self {
            presence: None,
            endpoint: Some(route),
            org_id: target.org_id.clone(),
            session_id: target.session_id.clone(),
            warned: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Send one presence request to the endpoint, if there is one.
    async fn ask(
        &self,
        op: ah_notification_routing::drain_endpoint::DrainOp,
        through: Option<EventId>,
    ) -> Option<EndpointAnswer> {
        use ah_notification_routing::drain_endpoint::{DrainClientError, DrainRequest};
        let route = self.endpoint.as_ref()?;
        Some(
            match exchange_route(route, &DrainRequest::monitor(op, through)).await {
                Ok(response) => EndpointAnswer::Answered(response),
                Err(error @ DrainClientError::Unreachable { .. }) => {
                    debug!(
                        component = "ah-cli",
                        operation = "agent_monitor",
                        session_id = %self.session_id,
                        "the monitor endpoint is unreachable; recording through the database: \
                         {error}"
                    );
                    EndpointAnswer::Unreachable
                }
                Err(error) => {
                    self.warn_once(&error);
                    EndpointAnswer::Failed
                }
            },
        )
    }

    /// Refresh the heartbeat, at stream position `position`. A failure is
    /// logged once as a warning and afterwards at debug: the stream matters
    /// more than the record.
    async fn heartbeat(&self, position: EventId) {
        use ah_notification_routing::drain_endpoint::{DrainOp, DrainResponse};
        match self.ask(DrainOp::Heartbeat, Some(position)).await {
            Some(EndpointAnswer::Answered(DrainResponse::Acknowledged))
            | Some(EndpointAnswer::Failed) => return,
            Some(EndpointAnswer::Answered(other)) => {
                self.warn_once(&format_args!("the monitor endpoint refused: {other:?}"));
                return;
            }
            Some(EndpointAnswer::Unreachable) | None => {}
        }
        let Some(presence) = &self.presence else {
            self.warn_once(&"no route takes this monitor's heartbeat");
            return;
        };
        if let Err(error) = presence
            .heartbeat(&self.org_id, &self.session_id, position, chrono::Utc::now())
            .await
        {
            self.warn_once(&error);
        }
    }

    /// Record, before writing events out through `through`, that this monitor
    /// is about to deliver them, and return how far the session's Active
    /// Proxy note has already delivered into the same agent
    /// (`MonitorPresence::record_delivery`, one write transaction, on the
    /// trusted side when it goes through the endpoint). A record that could
    /// not be made is logged as for [`Self::heartbeat`] and answered as
    /// [`DeliveryRecord::Unconfirmed`] or [`DeliveryRecord::Unrecordable`].
    pub(crate) async fn record_delivery(&self, through: EventId) -> DeliveryRecord {
        use ah_notification_routing::drain_endpoint::{DrainOp, DrainResponse};
        match self.ask(DrainOp::RecordDelivery, Some(through)).await {
            Some(EndpointAnswer::Answered(DrainResponse::MonitorRecorded { note_position })) => {
                return DeliveryRecord::Recorded { note_position };
            }
            Some(EndpointAnswer::Answered(other)) => {
                self.warn_once(&format_args!("the monitor endpoint refused: {other:?}"));
                return DeliveryRecord::Unconfirmed;
            }
            Some(EndpointAnswer::Failed) => return DeliveryRecord::Unconfirmed,
            Some(EndpointAnswer::Unreachable) | None => {}
        }
        let Some(presence) = &self.presence else {
            // Inside an agent's sandbox the route is the only way to record:
            // nothing is written on this answer, and the monitor asks again.
            self.warn_once(&"no route takes this monitor's delivery record");
            return DeliveryRecord::Unconfirmed;
        };
        match presence
            .record_delivery_above(
                &self.org_id,
                &self.session_id,
                &ah_domain_types::tui_inject::AGENT_INJECTING_READERS,
                through,
                chrono::Utc::now(),
            )
            .await
        {
            Ok(note_position) => DeliveryRecord::Recorded { note_position },
            Err(error) => {
                self.warn_once(&error);
                // A launch that handed this monitor an endpoint may have handed
                // the session a note, whatever the database allows here.
                if self.endpoint.is_none() && is_read_only_refusal(&error) {
                    DeliveryRecord::Unrecordable
                } else {
                    DeliveryRecord::Unconfirmed
                }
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
        use ah_notification_routing::drain_endpoint::{DrainOp, DrainResponse};
        match self.ask(DrainOp::Withdraw, None).await {
            Some(EndpointAnswer::Answered(DrainResponse::Acknowledged))
            | Some(EndpointAnswer::Failed) => return,
            Some(EndpointAnswer::Answered(other)) => {
                debug!(
                    component = "ah-cli",
                    operation = "agent_monitor",
                    session_id = %self.session_id,
                    "the monitor endpoint refused the withdrawal; the presence expires on its \
                     own: {other:?}"
                );
                return;
            }
            Some(EndpointAnswer::Unreachable) | None => {}
        }
        let Some(presence) = &self.presence else {
            return;
        };
        if let Err(error) = presence.withdraw(&self.org_id, &self.session_id).await {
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
/// that names a session. Shared by `ah agent notifications` and `ah agent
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
pub(crate) async fn open_session_pool(database: &Path) -> Result<sqlx::SqlitePool> {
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
    // Keyed with the daemon key when the file is encrypted (SDS3); an
    // encrypted file this process has no key for is refused here, naming it.
    let options = ah_local_db::daemon_db_key::keyed_sqlite_connect_options(database, options)
        .await
        .with_context(|| format!("could not open {}", database.display()))?;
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
    stream_from(
        &QueueSource::Database { queue, records },
        target,
        since,
        out,
        poll_interval,
        presence,
        &UNCONFIRMED_RECORDS,
    )
    .await
}

/// How an unsandboxed monitor reaches its queue when it has no launch
/// endpoint ([`monitor_route`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorRoute {
    /// The daemon database: a host whose queue is in its SQLite file.
    File,
    /// The daemon ([`AgentMonitorArgs::run_through_daemon`]): a hub whose queue
    /// is in PostgreSQL, where the file holds none of it.
    Daemon,
}

/// The route of a monitor of the daemon whose database is `database`, by its
/// queue-location marker (`ah_notification_routing::queue_location`): the
/// file only when there is cleanly no marker; the daemon when the marker says
/// PostgreSQL, and when it cannot be read (fail closed, said once in the log).
/// `run` takes exactly this decision before it opens the file.
fn monitor_route(database: &Path) -> MonitorRoute {
    match ah_notification_routing::queue_location::read(database) {
        Ok(ah_notification_routing::queue_location::QueueLocation::DaemonFile) => {
            MonitorRoute::File
        }
        Ok(ah_notification_routing::queue_location::QueueLocation::Postgres { .. }) => {
            MonitorRoute::Daemon
        }
        Err(unreadable) => {
            warn!(
                component = "ah-cli",
                operation = "agent_monitor",
                "{unreadable}"
            );
            MonitorRoute::Daemon
        }
    }
}

/// Where a monitor reads its session's lifecycle and events.
enum QueueSource<'a> {
    /// The daemon database, directly.
    Database {
        queue: &'a AgentEventQueue,
        records: &'a dyn AgentSessionRecords,
    },
    /// The monitor endpoint the launch bound outside the sandbox, or the
    /// daemon's session-queue route, which reads the database on the trusted
    /// side (`DrainOp::Read`). `queue` is the (hidden, lazily opened)
    /// database, for the note position's fallback; `None` inside an agent's
    /// sandbox, which never opens it.
    Endpoint {
        route: &'a DrainRoute,
        queue: Option<&'a AgentEventQueue>,
    },
    /// The daemon's control socket, through the forwarded read
    /// (`ah_notification_routing::QueueWrite::Read`): an unsandboxed reader of
    /// another session on a hub whose queue is in PostgreSQL (by its
    /// queue-location marker). It holds no connection to the queue and never
    /// reads `daemon.sqlite`, which holds none of it
    /// (`specs/Agent-Notification-Channel.md` § "The forwarded read").
    Daemon {
        forwarder: &'a dyn ah_notification_routing::QueueWriteForwarder,
        state: &'a std::sync::Mutex<DaemonReadState>,
    },
}

/// How long a forwarded read may be held when the session is quiet: the most
/// the daemon allows.
const DAEMON_READ_WAIT: Duration = ah_notification_routing::READ_MAX_WAIT;

/// How often a reader through the daemon reads in full rather than waiting
/// on what it last saw: the backstop for a change the daemon's signals do not
/// see (another replica's write, before FHA-M10's change channel). It is
/// [`WAIT_BACKSTOP`] itself, so a follower over the socket costs no more than a
/// local monitor, and the two cannot drift (`specs/Agent-Notification-Channel.md`
/// § "The forwarded read").
const DAEMON_FULL_READ_EVERY: Duration = WAIT_BACKSTOP;

/// The longest a reader waits between attempts while no daemon answers.
const DAEMON_RETRY_MAX: Duration = Duration::from_secs(30);

/// A reader's state across its forwarded reads ([`QueueSource::Daemon`]).
#[derive(Debug)]
struct DaemonReadState {
    /// The change version of the last answer, sent as the next request's
    /// `since_version`.
    version: Option<u64>,
    /// When the last full read (a request with no version) was answered.
    last_full_read: std::time::Instant,
    /// The next wait while no daemon answers; reset once one does.
    retry: Duration,
    /// Whether "no daemon answers" has been said for the current outage.
    warned: bool,
    /// Why the monitor reads through the daemon, for that warning.
    why: String,
}

/// Why a monitor on a hub reads through the daemon, as the warning says it.
const POSTGRES_HUB: &str =
    "this hub keeps the notification queue in PostgreSQL and the daemon database holds none of it";

impl DaemonReadState {
    fn new() -> Self {
        Self::because(POSTGRES_HUB.to_string())
    }

    /// The state of a monitor that reads through the daemon for `why`.
    fn because(why: String) -> Self {
        Self {
            version: None,
            last_full_read: std::time::Instant::now(),
            retry: Duration::from_secs(1),
            warned: false,
            why,
        }
    }

    /// The state for the daemon whose database is `database`, saying why by
    /// its queue-location marker: a PostgreSQL hub, or a marker it cannot use
    /// (fail closed), such as a state directory that is not there.
    fn for_database(database: &Path) -> Self {
        match ah_notification_routing::queue_location::read(database) {
            Err(unreadable) => Self::because(format!(
                "it cannot tell where the notification queue is ({})",
                unreadable.reason
            )),
            Ok(_) => Self::new(),
        }
    }

    /// The `since_version` of the next request: none when a full read is due.
    fn since(&self) -> Option<u64> {
        if self.last_full_read.elapsed() >= DAEMON_FULL_READ_EVERY {
            None
        } else {
            self.version
        }
    }

    /// No daemon answered: say so once per outage, and how long to wait.
    /// The version goes: the daemon that answers next may be a new one, whose
    /// versions mean nothing beside the old one's, so its first answer is a
    /// full read.
    fn unavailable(&mut self, session_id: &str) -> Duration {
        self.version = None;
        if !self.warned {
            warn!(
                component = "ah-cli",
                operation = "agent_monitor",
                session_id = %session_id,
                "the daemon does not answer; {}, so the monitor waits for it rather than \
                 reading the daemon database",
                self.why
            );
            self.warned = true;
        }
        let delay = self.retry;
        self.retry = (self.retry * 2).min(DAEMON_RETRY_MAX);
        delay
    }

    /// A daemon answered with `version`, after a request with `since`.
    fn answered(&mut self, since: Option<u64>, version: u64) {
        if self.warned {
            info!(
                component = "ah-cli",
                operation = "agent_monitor",
                "the daemon answers again; the monitor resumes from its position"
            );
        }
        self.version = Some(version);
        self.retry = Duration::from_secs(1);
        self.warned = false;
        if since.is_none() {
            self.last_full_read = std::time::Instant::now();
        }
    }
}

/// One poll of a [`QueueSource`]: the lifecycle observed **before** the
/// events, the events after the cursor, and how many more wait beyond them.
struct Poll {
    lifecycle: SessionLifecycle,
    events: Vec<ah_notification_routing::NotificationEvent>,
    remaining: usize,
}

impl QueueSource<'_> {
    fn queue(&self) -> Option<&AgentEventQueue> {
        match self {
            Self::Database { queue, .. } => Some(queue),
            Self::Endpoint { queue, .. } => *queue,
            Self::Daemon { .. } => None,
        }
    }

    async fn poll(&self, target: &ResolvedAgentSession, cursor: EventId) -> Result<Poll> {
        match self {
            Self::Database { queue, records } => {
                let lifecycle = match records
                    .resolve_within_org(&target.org_id, &target.session_id)
                    .await
                    .context("could not re-read the session record")?
                {
                    Some(resolved) => resolved.lifecycle,
                    None => {
                        // The record was removed while we streamed.  For a
                        // reader that is termination, not an error: there is
                        // nothing left to produce events.
                        warn!(
                            component = "ah-cli",
                            operation = "agent_monitor",
                            session_id = %target.session_id,
                            "the session record disappeared; treating it as the end of the \
                             stream"
                        );
                        SessionLifecycle::Ended
                    }
                };
                let events = queue
                    .read_from(&target.org_id, &target.session_id, cursor)
                    .await
                    .context("could not read the session's notification queue")?;
                Ok(Poll {
                    lifecycle,
                    events,
                    remaining: 0,
                })
            }
            Self::Endpoint { route, .. } => {
                use ah_notification_routing::drain_endpoint::{
                    DrainOp, DrainRequest, DrainResponse,
                };
                match exchange_route(route, &DrainRequest::monitor(DrainOp::Read, Some(cursor)))
                    .await
                    .context("could not read the session's queue through its monitor endpoint")?
                {
                    DrainResponse::MonitorEvents {
                        ended,
                        events,
                        remaining,
                        ..
                    } => Ok(Poll {
                        lifecycle: if ended {
                            SessionLifecycle::Ended
                        } else {
                            SessionLifecycle::Live
                        },
                        events,
                        remaining,
                    }),
                    DrainResponse::Refused { reason } => {
                        bail!("the monitor endpoint refused to read the session's queue: {reason}")
                    }
                    other => bail!("the monitor endpoint answered a read with {other:?}"),
                }
            }
            Self::Daemon { forwarder, state } => {
                use ah_notification_routing::ReadLifecycle;
                let since = state.lock().unwrap_or_else(|poison| poison.into_inner()).since();
                let answer = ah_notification_routing::forward_read(
                    *forwarder,
                    &target.org_id,
                    &target.session_id,
                    cursor,
                    since,
                    DAEMON_READ_WAIT,
                )
                .await
                .context("the daemon could not read the session's queue")?;
                let Some(answer) = answer else {
                    let delay = state
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .unavailable(&target.session_id);
                    tokio::time::sleep(delay).await;
                    return Ok(Poll {
                        lifecycle: SessionLifecycle::Live,
                        events: Vec::new(),
                        remaining: 0,
                    });
                };
                state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .answered(since, answer.version);
                if answer.unchanged {
                    return Ok(Poll {
                        lifecycle: SessionLifecycle::Live,
                        events: Vec::new(),
                        remaining: 0,
                    });
                }
                Ok(Poll {
                    // A record removed while streaming ends the stream, as on
                    // the database route.
                    lifecycle: match answer.lifecycle {
                        ReadLifecycle::Live => SessionLifecycle::Live,
                        ReadLifecycle::Ended | ReadLifecycle::NoSuchSession => {
                            SessionLifecycle::Ended
                        }
                    },
                    events: answer.events,
                    remaining: usize::from(answer.more),
                })
            }
        }
    }
}

/// Resolve `session_id` within `org_id` through the daemon's forwarded read,
/// waiting (and saying so once, with `state`'s reason) while no daemon
/// answers: the resolution of a
/// reader on a hub whose queue is in PostgreSQL, which never reads the daemon
/// database. The organization is the authenticated one, which the daemon
/// resolves the session within, as [`resolve_target`] does.
async fn resolve_through_daemon(
    forwarder: &dyn ah_notification_routing::QueueWriteForwarder,
    org_id: &str,
    session_id: &str,
    mut state: DaemonReadState,
) -> Result<ResolvedAgentSession> {
    use ah_notification_routing::ReadLifecycle;
    loop {
        let answer = ah_notification_routing::forward_read(
            forwarder,
            org_id,
            session_id,
            // Past every event: the answer is the lifecycle, and no page.
            ah_notification_routing::EventId::MAX,
            None,
            Duration::ZERO,
        )
        .await
        .context("the daemon could not resolve the session")?;
        let Some(answer) = answer else {
            tokio::time::sleep(state.unavailable(session_id)).await;
            continue;
        };
        let lifecycle = match answer.lifecycle {
            ReadLifecycle::NoSuchSession => bail!(
                "no session `{session_id}` in this organization: an id that belongs to another \
                 organization is not readable from this one (on a hub whose queue is in \
                 PostgreSQL, give the session id in full)"
            ),
            ReadLifecycle::Live => SessionLifecycle::Live,
            ReadLifecycle::Ended => SessionLifecycle::Ended,
        };
        return Ok(ResolvedAgentSession {
            session_id: session_id.to_string(),
            org_id: org_id.to_string(),
            status: String::new(),
            lifecycle,
        });
    }
}

/// How a session's own monitor treats delivery records that are not
/// confirmed ([`DeliveryRecord::Unconfirmed`]).
#[derive(Debug, Clone, Copy)]
struct UnconfirmedRecordPolicy {
    /// How long, once the session has ended, the monitor keeps asking to
    /// record a delivery that was not confirmed before it gives up on the
    /// events it could not record (and exits with an error rather than
    /// writing them unrecorded). While the session is live it keeps asking.
    grace_after_end: Duration,
    /// How often, at most, a run of unconfirmed records is warned about while
    /// it lasts. Its first record is warned about at once.
    warning_interval: Duration,
}

/// The policy every monitor runs with (`specs/Agent-Notification-Channel.md`
/// § "No event twice, between the note and the monitor", and § "Logging").
const UNCONFIRMED_RECORDS: UnconfirmedRecordPolicy = UnconfirmedRecordPolicy {
    grace_after_end: Duration::from_secs(30),
    warning_interval: Duration::from_secs(60),
};

/// A run of consecutive delivery records that were not confirmed.
#[derive(Debug, Default)]
struct UnconfirmedRun {
    /// Unconfirmed records in this run.
    attempts: u32,
    /// When the run's first record was answered.
    started: Option<std::time::Instant>,
    /// When the run's first record answered after the session had ended was.
    since_end: Option<std::time::Instant>,
    /// When the run was last warned about, and its attempt count then.
    last_warning: Option<(std::time::Instant, u32)>,
}

/// What one more unconfirmed record means for its run.
#[derive(Debug, PartialEq, Eq)]
enum UnconfirmedStep {
    /// Keep asking, without a warning now.
    Retry,
    /// Keep asking, and warn: the run has lasted `withheld_for`, with
    /// `attempts_since_warning` records since the previous warning (all of
    /// them, on the first) and `attempts` in all.
    Warn {
        withheld_for: Duration,
        attempts: u32,
        attempts_since_warning: u32,
    },
    /// The session has ended and the grace has run out: give up.
    GiveUp { attempts: u32 },
}

impl UnconfirmedRun {
    /// Count one more unconfirmed record, answered at `now`.
    fn unconfirmed(
        &mut self,
        now: std::time::Instant,
        ended: bool,
        policy: &UnconfirmedRecordPolicy,
    ) -> UnconfirmedStep {
        self.attempts += 1;
        let started = *self.started.get_or_insert(now);
        if ended {
            let since_end = *self.since_end.get_or_insert(now);
            if now.duration_since(since_end) >= policy.grace_after_end {
                return UnconfirmedStep::GiveUp {
                    attempts: self.attempts,
                };
            }
        }
        let due = self
            .last_warning
            .is_none_or(|(at, _)| now.duration_since(at) >= policy.warning_interval);
        if !due {
            return UnconfirmedStep::Retry;
        }
        let attempts_since_warning =
            self.attempts - self.last_warning.map_or(0, |(_, attempts)| attempts);
        self.last_warning = Some((now, self.attempts));
        UnconfirmedStep::Warn {
            withheld_for: now.duration_since(started),
            attempts: self.attempts,
            attempts_since_warning,
        }
    }

    /// A record was confirmed at `now`: end the run, and return its attempt
    /// count and length if it was warned about (so its end is reported too).
    fn recorded(&mut self, now: std::time::Instant) -> Option<(u32, Duration)> {
        let run = std::mem::take(self);
        run.last_warning.map(|_| {
            (
                run.attempts,
                run.started.map_or(Duration::ZERO, |at| now.duration_since(at)),
            )
        })
    }
}

/// How the session's own monitor waits between reads (RA-M7a,
/// `specs/Auto-Daemonization.md` R9): it holds a [`DrainOp::Wait`] on a route
/// whose host writes the session's queue (the daemon's session-queue route),
/// which answers when the queue changed, so an idle monitor reads nothing.
/// The wait also records the monitor alive, so it needs no heartbeat of its
/// own while one is held ([`Self::holds_presence`]).
///
/// A route that refuses the wait (a launcher's endpoint, which does not see
/// the daemon's writes, or a daemon that predates it) is dropped; with none
/// left, or after a failed exchange, the monitor sleeps the backstop and
/// keeps its heartbeat, as before. Each wait is bounded by what is left of
/// the backstop, so the queue is still read at least that often: writes the
/// daemon does not make (another process's direct write, until RA-M1b)
/// signal nothing.
struct ChangeWaiter {
    /// The routes that may hold a wait, best first.
    routes: Vec<DrainRoute>,
    /// The queue version the last wait answered.
    version: u64,
    /// The last exchange was a wait the route held.
    held: bool,
    /// The longest the waits run without a change before the monitor reads.
    backstop: Duration,
}

impl ChangeWaiter {
    /// The waiter for a monitor reading through `source`. Only the session's
    /// own monitor (`own`) waits: the routes are scoped to its session.
    fn new(source: &QueueSource<'_>, own: bool) -> Self {
        let mut routes = Vec::new();
        if own {
            if let QueueSource::Endpoint { route, .. } = source {
                routes.push((*route).clone());
            }
            let daemon = crate::notification_drain::daemon_queue_route(DaemonQueueReader::Monitor)
                .map(DrainRoute::Daemon);
            if let Some(daemon) = daemon {
                if !routes.contains(&daemon) {
                    routes.push(daemon);
                }
            }
        }
        Self::with_routes(routes)
    }

    /// A waiter on `routes`, best first.
    fn with_routes(routes: Vec<DrainRoute>) -> Self {
        Self {
            routes,
            version: 0,
            held: false,
            backstop: WAIT_BACKSTOP,
        }
    }

    /// Whether the waits record the monitor alive (its own heartbeat may be
    /// skipped).
    fn holds_presence(&self) -> bool {
        self.held
    }

    /// Wait until the queue changed or the backstop passed; the monitor,
    /// which has written out events `through`, then reads. With no route
    /// that holds a wait, or when a wait fails, this is a poll: it sleeps
    /// `poll_interval` (the monitor keeps its own heartbeat meanwhile).
    async fn wait(&mut self, through: EventId, poll_interval: Duration) {
        let backstop = self.backstop;
        let started = std::time::Instant::now();
        while let Some(route) = self.routes.first() {
            let left = backstop.saturating_sub(started.elapsed());
            if left.is_zero() {
                return;
            }
            let request = ah_notification_routing::drain_endpoint::DrainRequest::wait(
                through,
                self.version,
                left,
            );
            match exchange_route(route, &request).await {
                Ok(ah_notification_routing::drain_endpoint::DrainResponse::Waited {
                    changed,
                    version,
                }) => {
                    self.held = true;
                    self.version = version;
                    if changed {
                        return;
                    }
                }
                Ok(answer) => {
                    debug!(
                        component = "ah-cli",
                        operation = "agent_monitor",
                        route = %route.describe(),
                        "the route does not hold a wait ({answer:?}); trying the next or polling"
                    );
                    self.routes.remove(0);
                    self.held = false;
                }
                Err(error) => {
                    debug!(
                        component = "ah-cli",
                        operation = "agent_monitor",
                        route = %route.describe(),
                        "a wait failed ({error}); polling this time"
                    );
                    // The route stays: the next wait tries it again (a
                    // daemon restarting comes back).
                    self.held = false;
                    tokio::time::sleep(poll_interval).await;
                    return;
                }
            }
        }
        tokio::time::sleep(poll_interval).await;
    }
}

/// [`stream_events_with_presence`] over either [`QueueSource`].
async fn stream_from<W: Write>(
    source: &QueueSource<'_>,
    target: &ResolvedAgentSession,
    since: EventId,
    out: &mut W,
    poll_interval: Duration,
    presence: Option<&OwnReaderPresence>,
    unconfirmed_policy: &UnconfirmedRecordPolicy,
) -> Result<()> {
    let waiter = ChangeWaiter::new(source, presence.is_some());
    stream_waiting(
        source,
        target,
        since,
        out,
        poll_interval,
        presence,
        unconfirmed_policy,
        waiter,
    )
    .await
}

/// [`stream_from`], waiting between reads with `waiter`.
#[allow(clippy::too_many_arguments)]
async fn stream_waiting<W: Write>(
    source: &QueueSource<'_>,
    target: &ResolvedAgentSession,
    since: EventId,
    out: &mut W,
    poll_interval: Duration,
    presence: Option<&OwnReaderPresence>,
    unconfirmed_policy: &UnconfirmedRecordPolicy,
    mut waiter: ChangeWaiter,
) -> Result<()> {
    let queue = source.queue();
    let mut cursor = since;
    let mut last_heartbeat: Option<std::time::Instant> = None;
    // The current run of delivery records that were not confirmed.
    let mut unconfirmed = UnconfirmedRun::default();
    loop {
        if let Some(presence) = presence.filter(|_| !waiter.holds_presence()) {
            if last_heartbeat.is_none_or(|at| at.elapsed() >= MONITOR_PRESENCE_HEARTBEAT) {
                presence.heartbeat(cursor).await;
                last_heartbeat = Some(std::time::Instant::now());
            }
        }
        let Poll {
            lifecycle,
            events,
            remaining,
        } = source.poll(target, cursor).await?;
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
                DeliveryRecord::Recorded { note_position } => {
                    if let Some((attempts, withheld_for)) =
                        unconfirmed.recorded(std::time::Instant::now())
                    {
                        info!(
                            component = "ah-cli",
                            operation = "agent_monitor",
                            session_id = %target.session_id,
                            through = last.id,
                            attempts,
                            withheld_secs = withheld_for.as_secs(),
                            "the delivery record is confirmed again; writing the events it \
                             withheld"
                        );
                    }
                    note_position
                }
                // The record may not have been made (a failed or refused
                // endpoint exchange, a lock held past the busy timeout), so
                // the note's claim of these events may not be refused: write
                // none of them, and record again after the poll interval. The
                // cursor stays, so nothing is skipped.
                DeliveryRecord::Unconfirmed => {
                    match unconfirmed.unconfirmed(
                        std::time::Instant::now(),
                        lifecycle.has_ended(),
                        unconfirmed_policy,
                    ) {
                        UnconfirmedStep::GiveUp { attempts } => bail!(
                            "could not record this monitor's delivery of session `{}`'s events \
                             after {} through {} before writing them ({attempts} attempts), and \
                             the session has ended; they are not written, so the session's \
                             proxy note may still deliver them, never both",
                            target.session_id,
                            cursor,
                            last.id
                        ),
                        // A record that stays unconfirmed withholds every
                        // event the session queues meanwhile, which must not
                        // go unnoticed for as long as it lasts.
                        UnconfirmedStep::Warn {
                            withheld_for,
                            attempts,
                            attempts_since_warning,
                        } => warn!(
                            component = "ah-cli",
                            operation = "agent_monitor",
                            session_id = %target.session_id,
                            after = cursor,
                            through = last.id,
                            attempts,
                            attempts_since_warning,
                            withheld_secs = withheld_for.as_secs(),
                            "the delivery record is not confirmed; this monitor writes none of \
                             the session's events until one is, and the session's proxy note \
                             may deliver them meanwhile"
                        ),
                        UnconfirmedStep::Retry => debug!(
                            component = "ah-cli",
                            operation = "agent_monitor",
                            session_id = %target.session_id,
                            after = cursor,
                            through = last.id,
                            attempt = unconfirmed.attempts,
                            "the delivery record was not confirmed; writing nothing and \
                             recording again"
                        ),
                    }
                    tokio::time::sleep(poll_interval).await;
                    continue;
                }
                // No route can ever record here, and such a session gets no
                // note: the note's position is still readable, if not
                // atomically.
                DeliveryRecord::Unrecordable => match queue {
                    Some(queue) => queue
                        .furthest_position(
                            &target.org_id,
                            &target.session_id,
                            &ah_domain_types::tui_inject::AGENT_INJECTING_READERS,
                        )
                        .await
                        .unwrap_or(NO_EVENT_SEEN),
                    None => NO_EVENT_SEEN,
                },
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

        if remaining > 0 {
            // More events already wait: read them before deciding anything,
            // so an ended session's stream still closes only after its last.
            continue;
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

        // Until the queue changes (a held wait), or the backstop passes.
        waiter.wait(cursor, poll_interval).await;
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    /// run (the seed is logged) without a dependency. Used only by the
    /// Unix-only drain-endpoint tests.
    #[cfg(unix)]
    struct Jitter(u64);

    #[cfg(unix)]
    impl Jitter {
        fn next(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound.max(1)
        }
    }

    /// Agent Notification Channel M5: the session's Active Proxy note and its
    /// own `ah agent notifications` deliver into the same agent, so **no event may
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
    /// started and stopped repeatedly; every other run is a **sandboxed**
    /// monitor — its database view read-only, so it records through the
    /// production monitor drain endpoint (`DrainReader::Monitor`), as one in
    /// a static sandbox does.
    ///
    /// Fails if a claim trusts the floor its peek saw, if a monitor writes an
    /// event a claim took while it was not looking, or if the endpoint does
    /// not record a sandboxed monitor's delivery and read the note's position
    /// in one write transaction.
    ///
    /// Unix-only: it binds a `notification_drain::NotificationDrainEndpoint`,
    /// which exists only on Unix, so the Windows test build did not compile.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 6)]
    #[serial_test::parallel(env)]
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
        // A failing run's seed (in its log) replays its jitter with
        // `AH_TEST_MONITOR_RACE_SEED=<seed>`; the interleaving still varies
        // with the scheduler.
        let seed = std::env::var("AH_TEST_MONITOR_RACE_SEED")
            .ok()
            .and_then(|seed| seed.trim().parse::<u64>().ok())
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0x9e37_79b9, |elapsed| elapsed.as_nanos() as u64)
            })
            | 1;
        let log_path = std::env::temp_dir().join(format!(
            "ah-monitor-note-concurrency-{}-{seed}.log",
            std::process::id()
        ));
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, SESSION).await;
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new("session.finished").expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        let appender = AgentEventQueue::new(store.pool().clone(), allowlist);
        // The sandboxed monitor's endpoint, bound "outside" on the real file.
        let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(
            crate::notification_drain::NotificationDrainScope::new(
                SESSION,
                ORG,
                path.clone(),
                crate::notification_drain::DrainReader::Monitor,
            ),
        )
        .expect("bind the monitor endpoint");
        let socket = endpoint.socket_path().to_path_buf();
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
                let mut failed_claims = 0_usize;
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
                                return (claimed, failed_claims);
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
                    // A claim whose write transaction failed (a lock held past
                    // the busy timeout, under load) committed nothing, and the
                    // note delivers nothing for it, as `NoteInjector` does.
                    match queue
                        .claim_unless_monitor_attached(
                            ORG,
                            SESSION,
                            PROXY_INJECT_READER,
                            BatchClaim::of(&peek, last),
                            now,
                        )
                        .await
                    {
                        Ok(ClaimOutcome::Claimed) => {
                            claimed.extend(peek.events.iter().map(|event| event.id));
                        }
                        Ok(_) => {}
                        Err(_) => failed_claims += 1,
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
                let read_only = read_only_pool(&path).await;
                let mut jitter = Jitter(seed.rotate_left(41) | 1);
                let mut written: Vec<u64> = Vec::new();
                let mut runs = 0;
                while !done.load(Ordering::SeqCst) || runs < 4 {
                    runs += 1;
                    // Odd runs: an unsandboxed monitor, writing the database.
                    // Even runs: a sandboxed one, whose database view is
                    // read-only and which records through its endpoint.
                    let (queue, presence) = if runs % 2 == 1 {
                        (
                            AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new()),
                            OwnReaderPresence::new(MonitorPresence::new(pool.clone()), &target),
                        )
                    } else {
                        (
                            AgentEventQueue::new(read_only.clone(), AdmissionAllowlist::new()),
                            OwnReaderPresence::new(
                                MonitorPresence::new(read_only.clone()),
                                &target,
                            )
                            .through_endpoint(socket.clone()),
                        )
                    };
                    let since = own_monitor_start(Some(&queue), &presence, &target).await;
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
        for (index, (claims, failed)) in note_claims.iter().enumerate() {
            report.push_str(&format!(
                "claimant {index} took {claims:?} ({failed} claims failed)\n"
            ));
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

    /// Append the three `session.finished` events the unconfirmed-record
    /// tests stream, as the session's spawned children would, and return
    /// their ids in order.
    async fn append_three_events(
        store: &NotificationStore,
        org: &str,
        session: &str,
    ) -> Vec<EventId> {
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new("session.finished").expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        let appender = AgentEventQueue::new(store.pool().clone(), allowlist);
        let mut appended = Vec::new();
        for summary in ["one", "two", "three"] {
            appended.push(appender.append(org, session, event(summary)).await.expect("append").id);
        }
        appended
    }

    /// Stream `target` (kept live, so the monitor keeps asking) through a
    /// monitor whose every delivery record is unconfirmed, stop it after
    /// many polls as a killed monitor is, and assert that it wrote nothing.
    async fn assert_an_unconfirmed_monitor_writes_nothing(
        queue: &AgentEventQueue,
        presence: &OwnReaderPresence,
        target: &ResolvedAgentSession,
    ) {
        let records = ScriptedRecords::new(
            &target.org_id,
            &target.session_id,
            &[SessionLifecycle::Live],
        );
        let mut out = Vec::new();
        let streamed = tokio::time::timeout(
            Duration::from_millis(500),
            stream_events_with_presence(
                queue,
                &records,
                target,
                NO_EVENT_SEEN,
                &mut out,
                Duration::from_millis(1),
                Some(presence),
            ),
        )
        .await;
        let written: Vec<u64> = String::from_utf8(out)
            .expect("utf8")
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).expect("event")["id"]
                    .as_u64()
                    .expect("id")
            })
            .collect();
        assert!(
            written.is_empty(),
            "the monitor wrote {written:?} without a confirmed record (stream: {streamed:?})"
        );
        assert!(
            streamed.is_err(),
            "a live stream whose records are not confirmed keeps asking: {streamed:?}"
        );
    }

    /// The note's side of an unconfirmed monitor record: nothing recorded the
    /// monitor's delivery, so the note's claim of the same events — judged
    /// with the monitor's presence absent — wins, and it delivers each event
    /// exactly once.
    async fn assert_the_note_delivers_every_event(
        path: &Path,
        target: &ResolvedAgentSession,
        appended: &[EventId],
    ) {
        use ah_domain_types::proxy_note::PROXY_INJECT_READER;
        use ah_notification_routing::{BatchClaim, ClaimOutcome, MONITOR_DELIVERED_READER};

        let (org, session) = (target.org_id.as_str(), target.session_id.as_str());
        let note = AgentEventQueue::new(
            open_session_pool(path).await.expect("note pool"),
            AdmissionAllowlist::new(),
        );
        let peek = note
            .peek_for_reader_above(
                org,
                session,
                PROXY_INJECT_READER,
                &[MONITOR_DELIVERED_READER],
                8,
            )
            .await
            .expect("peek");
        let noted: Vec<u64> = peek.events.iter().map(|event| event.id).collect();
        assert_eq!(
            noted, appended,
            "the note sees every event the monitor did not write"
        );
        let through = *appended.last().expect("events were appended");
        assert_eq!(
            note.claim_unless_monitor_attached(
                org,
                session,
                PROXY_INJECT_READER,
                BatchClaim::of(&peek, through),
                chrono::Utc::now(),
            )
            .await
            .expect("claim"),
            ClaimOutcome::Claimed
        );
    }

    /// The root cause the concurrency test above caught on a loaded Linux
    /// host, made deterministic: a session's own monitor whose delivery
    /// record is **not confirmed** — here its endpoint refuses every request,
    /// as it answers a record that failed on the trusted side (a lock held
    /// past the busy timeout) — must write nothing, because the
    /// `monitor-delivered` row did not move and the note's claim of the same
    /// events is not refused. The note then delivers every event exactly
    /// once.
    ///
    /// Fails if the monitor writes events after a record it could not make
    /// (the fallback that read the note's position on its own and wrote
    /// anyway: "the note and the monitor both delivered [1, 2, 3]").
    ///
    /// Unix-only: it binds a `notification_drain::NotificationDrainEndpoint`,
    /// which exists only on Unix. The same contract with no endpoint at all
    /// runs on every platform in
    /// `an_own_monitor_whose_delivery_record_meets_a_held_write_lock_writes_nothing`.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_own_monitor_whose_delivery_record_is_not_confirmed_writes_nothing() {
        use ah_notification_routing::MonitorPresence;

        const ORG: &str = "org-unconfirmed";
        const SESSION: &str = "ses-unconfirmed";
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, SESSION).await;
        let appended = append_three_events(&store, ORG, SESSION).await;
        // An endpoint that answers every monitor request with a refusal: it
        // is scoped to an organization the session is not recorded in.
        let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(
            crate::notification_drain::NotificationDrainScope::new(
                SESSION,
                "org-not-recording-it",
                path.clone(),
                crate::notification_drain::DrainReader::Monitor,
            ),
        )
        .expect("bind the monitor endpoint");
        let target = ResolvedAgentSession {
            session_id: SESSION.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let read_only = read_only_pool(&path).await;
        let queue = AgentEventQueue::new(read_only.clone(), AdmissionAllowlist::new());
        let presence = OwnReaderPresence::new(MonitorPresence::new(read_only.clone()), &target)
            .through_endpoint(endpoint.socket_path().to_path_buf());
        assert_eq!(
            presence.record_delivery(appended[2]).await,
            DeliveryRecord::Unconfirmed,
            "a refused record is not confirmed"
        );
        assert_an_unconfirmed_monitor_writes_nothing(&queue, &presence, &target).await;
        assert_the_note_delivers_every_event(&path, &target, &appended).await;
        drop(endpoint);
    }

    /// Output the test can watch while the monitor streams into it.
    #[derive(Clone, Default)]
    struct WatchedOutput(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for WatchedOutput {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("output").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl WatchedOutput {
        fn ids(&self) -> Vec<u64> {
            String::from_utf8(self.0.lock().expect("output").clone())
                .expect("utf-8")
                .lines()
                .map(|line| {
                    serde_json::from_str::<serde_json::Value>(line).expect("event")["id"]
                        .as_u64()
                        .expect("id")
                })
                .collect()
        }
    }

    /// RA-M7a (`specs/Auto-Daemonization.md` R9): the session's own monitor,
    /// idle, holds a wait on a host that writes its queue instead of reading
    /// the queue on a timer. With the production pacing ([`POLL_INTERVAL`],
    /// [`WAIT_BACKSTOP`]), a monitor idle for 60 s makes no queue read; an
    /// event queued then (by this process, whose change signals the endpoint
    /// holds the wait on) is written out within 100 ms, exactly once; and the
    /// session's end, written to its record and signalled to nothing, ends
    /// the stream within one wait.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_queued_notification_reaches_an_idle_monitor_without_a_poll() {
        const ORG: &str = "org-wait";
        const SESSION: &str = "ses-wait";
        const IDLE: Duration = Duration::from_secs(60);
        const {
            assert!(
                WAIT_BACKSTOP.as_secs() >= 30,
                "RA-M7: the backstop is at least 30 s"
            );
            assert!(
                WAIT_BACKSTOP.as_secs() > IDLE.as_secs() + 1,
                "the idle window is under it"
            );
        }
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, SESSION).await;
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new("session.finished").expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        let appender = AgentEventQueue::new(store.pool().clone(), allowlist);
        let scope = crate::notification_drain::NotificationDrainScope::new(
            SESSION,
            ORG,
            path.clone(),
            crate::notification_drain::DrainReader::Monitor,
        )
        .with_change_signals(ah_notification_routing::queue_signal::QueueSignals::global());
        let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(scope.clone())
            .expect("bind the monitor endpoint");
        let route = DrainRoute::Socket(endpoint.socket_path().to_path_buf());
        let target = ResolvedAgentSession {
            session_id: SESSION.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let read_only = read_only_pool(&path).await;
        let presence = OwnReaderPresence::new(MonitorPresence::new(read_only.clone()), &target)
            .through_endpoint(endpoint.socket_path().to_path_buf());
        // The monitor reads the queue from the database, as one outside a
        // sandbox does, and holds its waits on the endpoint, which stands in
        // for the daemon's session-queue route: it runs in this process, whose
        // appends signal. Every read resolves the session record first, so
        // counting those counts the reads.
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let records = CountingRecords {
            inner: DatabaseAgentSessionRecords::new(read_only.clone()),
            reads: std::sync::Arc::clone(&reads),
        };
        let queue = AgentEventQueue::new(read_only.clone(), AdmissionAllowlist::new());
        let output = WatchedOutput::default();
        let streaming = tokio::spawn({
            let route = route.clone();
            let target = target.clone();
            let mut output = output.clone();
            async move {
                stream_waiting(
                    &QueueSource::Database {
                        queue: &queue,
                        records: &records,
                    },
                    &target,
                    NO_EVENT_SEEN,
                    &mut output,
                    POLL_INTERVAL,
                    Some(&presence),
                    &UNCONFIRMED_RECORDS,
                    ChangeWaiter::with_routes(vec![route]),
                )
                .await
            }
        });
        let queue_reads = || reads.load(std::sync::atomic::Ordering::Relaxed);

        // The first read, then the monitor goes idle.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let reads_before = queue_reads();
        assert!(
            reads_before >= 1,
            "the monitor read its queue once when it started"
        );
        tokio::time::sleep(IDLE).await;
        let idle_reads = queue_reads() - reads_before;
        assert_eq!(
            idle_reads, 0,
            "an idle monitor read its queue {idle_reads} times in {IDLE:?}"
        );

        let queued_at = std::time::Instant::now();
        let id = appender.append(ORG, SESSION, event("queued")).await.expect("append").id;
        let delivered_after = loop {
            if output.ids().contains(&id) {
                break queued_at.elapsed();
            }
            assert!(
                queued_at.elapsed() < Duration::from_secs(5),
                "the event was not written"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        };
        assert!(
            delivered_after < Duration::from_millis(100),
            "the queued event was written {delivered_after:?} after it was queued"
        );

        // The session ends: only its record says so (nothing signals it), and
        // the monitor's next wait, answered at once for an ended session,
        // closes the stream: within one wait, not one backstop.
        sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
            .bind(SESSION)
            .execute(store.pool())
            .await
            .expect("end the session");
        let one_wait = ah_notification_routing::drain_endpoint::MAX_WAIT + Duration::from_secs(2);
        tokio::time::timeout(one_wait, streaming)
            .await
            .expect("the stream closed when the session ended")
            .expect("join")
            .expect("stream");
        assert_eq!(output.ids(), vec![id], "the event was written exactly once");
        assert_eq!(scope.queue_reads(), 0, "the endpoint only held waits");
        drop(endpoint);
    }

    /// RA-M7a, a write the daemon did not make: an event written straight to
    /// `daemon.sqlite` by another connection (as a writer does when the
    /// daemon declines its write with "write it yourself") signals nothing
    /// in-process. The daemon's 1 s watch of the queue's file
    /// (`ah_rest_server::session_queue::spawn_foreign_queue_write_watch`)
    /// finds the new row and wakes the session's waiting monitor, which
    /// writes it out within about 1.5 s, not one backstop.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_direct_write_to_the_file_reaches_a_waiting_monitor_within_the_watch() {
        const ORG: &str = "org-foreign";
        const SESSION: &str = "ses-foreign";
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, SESSION).await;
        // The daemon's watch, on its notification store's pool.
        let watch =
            ah_rest_server::session_queue::spawn_foreign_queue_write_watch(store.pool().clone());
        let scope = crate::notification_drain::NotificationDrainScope::new(
            SESSION,
            ORG,
            path.clone(),
            crate::notification_drain::DrainReader::Monitor,
        )
        .with_change_signals(ah_notification_routing::queue_signal::QueueSignals::global());
        let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(scope.clone())
            .expect("bind the monitor endpoint");
        let route = DrainRoute::Socket(endpoint.socket_path().to_path_buf());
        let target = ResolvedAgentSession {
            session_id: SESSION.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let read_only = read_only_pool(&path).await;
        let presence = OwnReaderPresence::new(MonitorPresence::new(read_only.clone()), &target)
            .through_endpoint(endpoint.socket_path().to_path_buf());
        let records = DatabaseAgentSessionRecords::new(read_only.clone());
        let queue = AgentEventQueue::new(read_only.clone(), AdmissionAllowlist::new());
        let output = WatchedOutput::default();
        let streaming = tokio::spawn({
            let target = target.clone();
            let mut output = output.clone();
            async move {
                stream_waiting(
                    &QueueSource::Database {
                        queue: &queue,
                        records: &records,
                    },
                    &target,
                    NO_EVENT_SEEN,
                    &mut output,
                    POLL_INTERVAL,
                    Some(&presence),
                    &UNCONFIRMED_RECORDS,
                    ChangeWaiter::with_routes(vec![route]),
                )
                .await
            }
        });
        // The monitor reads once, then holds its wait.
        tokio::time::sleep(Duration::from_secs(2)).await;

        // Another connection writes the row itself: nothing in this process
        // makes the write, so nothing here signals it.
        let writer = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .busy_timeout(Duration::from_secs(5)),
            )
            .await
            .expect("another connection");
        let queued_at = std::time::Instant::now();
        sqlx::query(
            "INSERT INTO agent_session_events \
             (org_id, session_id, id, ts, kind, severity, source, summary, trust) \
             VALUES (?, ?, 1, ?, 'session.finished', 'info', 'executor:builder-02', \
                     'written to the file', 'substrate')",
        )
        .bind(ORG)
        .bind(SESSION)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&writer)
        .await
        .expect("write the row directly");
        let delivered_after = loop {
            if output.ids() == vec![1] {
                break queued_at.elapsed();
            }
            assert!(
                queued_at.elapsed() < Duration::from_secs(10),
                "the event was not written"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(
            delivered_after < Duration::from_millis(1500),
            "the directly written event was written out {delivered_after:?} after it was queued"
        );

        sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
            .bind(SESSION)
            .execute(&writer)
            .await
            .expect("end the session");
        let one_wait = ah_notification_routing::drain_endpoint::MAX_WAIT + Duration::from_secs(2);
        tokio::time::timeout(one_wait, streaming)
            .await
            .expect("the stream closed when the session ended")
            .expect("join")
            .expect("stream");
        assert_eq!(output.ids(), vec![1], "written exactly once");
        watch.abort();
        drop(endpoint);
    }

    /// RA-M7a: a wait that fails (nothing listens on the route: a daemon
    /// restarting) costs one poll interval, not the backstop, and the route
    /// is kept to be tried again at the next wait.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_wait_polls_at_the_poll_interval() {
        let directory = tempfile::tempdir().expect("tempdir");
        let route = DrainRoute::Socket(directory.path().join("nobody-listens.sock"));
        let mut waiter = ChangeWaiter::with_routes(vec![route.clone()]);
        for _ in 0..2 {
            let started = std::time::Instant::now();
            waiter.wait(NO_EVENT_SEEN, Duration::from_millis(50)).await;
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "a failed wait took {:?}",
                started.elapsed()
            );
            assert!(
                !waiter.holds_presence(),
                "the monitor keeps its own heartbeat"
            );
            assert_eq!(waiter.routes, vec![route.clone()], "the route is kept");
        }
    }

    /// RA-M7a, the fallback: an endpoint that cannot hold a wait (a
    /// launcher's, which does not see the daemon's writes; an older daemon
    /// refuses the unknown fields the same way) refuses it, and the session's
    /// own monitor then polls and keeps its own heartbeat. Its presence never
    /// lapses, or the proxy's note and the TUI injection would deliver the
    /// events it delivers.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_monitor_whose_wait_is_refused_polls_and_keeps_its_heartbeat() {
        const ORG: &str = "org-wait-refused";
        const SESSION: &str = "ses-wait-refused";
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, SESSION).await;
        // No change signals: the endpoint refuses a wait.
        let scope = crate::notification_drain::NotificationDrainScope::new(
            SESSION,
            ORG,
            path.clone(),
            crate::notification_drain::DrainReader::Monitor,
        );
        let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(scope.clone())
            .expect("bind the monitor endpoint");
        let route = DrainRoute::Socket(endpoint.socket_path().to_path_buf());
        let target = ResolvedAgentSession {
            session_id: SESSION.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let read_only = read_only_pool(&path).await;
        let presence = OwnReaderPresence::new(MonitorPresence::new(read_only.clone()), &target)
            .through_endpoint(endpoint.socket_path().to_path_buf());
        let streaming = tokio::spawn({
            let route = route.clone();
            let target = target.clone();
            async move {
                let mut out = Vec::new();
                stream_from(
                    &QueueSource::Endpoint {
                        route: &route,
                        queue: None,
                    },
                    &target,
                    NO_EVENT_SEEN,
                    &mut out,
                    Duration::from_millis(200),
                    Some(&presence),
                    &UNCONFIRMED_RECORDS,
                )
                .await
            }
        });
        let heartbeat_at = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT updated_at FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
            )
            .bind(ORG)
            .bind(SESSION)
            .bind(ah_notification_routing::MONITOR_READER)
            .fetch_optional(store.pool())
            .await
            .expect("read the presence row")
        };
        // Three heartbeats at the 5 s cadence take just over 10 s; the
        // endpoint reopens the database per request, so on a loaded host
        // the loop is slower. Sample until three are seen, within a bound.
        let mut seen = std::collections::BTreeSet::new();
        let sampling = std::time::Instant::now();
        while seen.len() < 3 && sampling.elapsed() < Duration::from_secs(30) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some(at) = heartbeat_at().await {
                seen.insert(at);
            }
        }
        let sampled_for = sampling.elapsed();
        let reads = scope.queue_reads();
        sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
            .bind(SESSION)
            .execute(store.pool())
            .await
            .expect("end the session");
        tokio::time::timeout(Duration::from_secs(10), streaming)
            .await
            .expect("the stream closed when the session ended")
            .expect("join")
            .expect("stream");
        assert!(
            seen.len() >= 3,
            "the monitor's own heartbeat kept its presence fresh every 5 s while its waits were \
             refused: {seen:?}"
        );
        // Polling at 200 ms: well over one read a second.
        assert!(
            reads >= sampled_for.as_secs(),
            "the monitor polled its queue ({reads} reads in {sampled_for:?})"
        );
        drop(endpoint);
    }

    /// Session records that count their reads: a monitor resolves its
    /// session's record once per read of the queue.
    struct CountingRecords {
        inner: DatabaseAgentSessionRecords,
        reads: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    #[async_trait]
    impl AgentSessionRecords for CountingRecords {
        async fn resolve_within_org(
            &self,
            authenticated_org: &str,
            session_id: &str,
        ) -> Result<Option<ResolvedAgentSession>, SessionRecordError> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.resolve_within_org(authenticated_org, session_id).await
        }
    }

    /// The same contract for a monitor that records through the database
    /// itself — the only way on a platform with no drain endpoint (Windows),
    /// and the unsandboxed way everywhere: while another connection holds
    /// the database's write lock past the monitor's busy timeout (the root
    /// cause above, met directly), every delivery record fails without being
    /// a read-only refusal, so it is [`DeliveryRecord::Unconfirmed`] and the
    /// monitor writes nothing. Once the lock is released, the note delivers
    /// every event exactly once.
    ///
    /// Fails if the monitor writes events after a record that failed on a
    /// held lock, or if such a failure is taken for a database that refuses
    /// every write ([`DeliveryRecord::Unrecordable`], which streams without a
    /// record).
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_own_monitor_whose_delivery_record_meets_a_held_write_lock_writes_nothing() {
        use ah_notification_routing::MonitorPresence;
        use sqlx::Connection as _;

        const ORG: &str = "org-locked";
        const SESSION: &str = "ses-locked";
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, SESSION).await;
        let appended = append_three_events(&store, ORG, SESSION).await;
        let target = ResolvedAgentSession {
            session_id: SESSION.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        // The monitor's own writable pool, with a busy timeout short enough
        // that every record gives up within the stream's bound. The database
        // is in WAL mode (`NotificationStore`), so its reads go on under the
        // held write lock and only the records fail.
        let monitor_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(false)
                    .busy_timeout(Duration::from_millis(20)),
            )
            .await
            .expect("monitor pool");
        let queue = AgentEventQueue::new(monitor_pool.clone(), AdmissionAllowlist::new());
        let presence = OwnReaderPresence::new(MonitorPresence::new(monitor_pool), &target);

        let mut holder = sqlx::sqlite::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(false),
        )
        .await
        .expect("lock holder connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut holder)
            .await
            .expect("take the write lock");
        assert_eq!(
            presence.record_delivery(appended[2]).await,
            DeliveryRecord::Unconfirmed,
            "a record that failed on a held lock is not confirmed"
        );
        assert_an_unconfirmed_monitor_writes_nothing(&queue, &presence, &target).await;
        sqlx::query("ROLLBACK")
            .execute(&mut holder)
            .await
            .expect("release the write lock");
        holder.close().await.expect("close the lock holder");

        assert_the_note_delivers_every_event(&path, &target, &appended).await;
    }

    /// A session with three queued events, read by its own monitor through a
    /// monitor endpoint that refuses every request (so every delivery record
    /// is [`DeliveryRecord::Unconfirmed`]). The endpoint and the directory
    /// holding the database must outlive the stream.
    #[cfg(unix)]
    struct RefusedMonitorFixture {
        _directory: tempfile::TempDir,
        endpoint: crate::notification_drain::NotificationDrainEndpoint,
        target: ResolvedAgentSession,
        queue: AgentEventQueue,
        appended: Vec<EventId>,
    }

    #[cfg(unix)]
    impl RefusedMonitorFixture {
        const ORG: &str = "org-refused";
        const SESSION: &str = "ses-refused";

        async fn new() -> Self {
            let directory = tempfile::tempdir().expect("tempdir");
            let path = directory.path().join("daemon.sqlite");
            let store = daemon_database(&path, Self::ORG, Self::SESSION).await;
            let appended = append_three_events(&store, Self::ORG, Self::SESSION).await;
            // Scoped to an organization the session is not recorded in, the
            // endpoint refuses every monitor request.
            let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(
                crate::notification_drain::NotificationDrainScope::new(
                    Self::SESSION,
                    "org-not-recording-it",
                    path.clone(),
                    crate::notification_drain::DrainReader::Monitor,
                ),
            )
            .expect("bind the monitor endpoint");
            let target = ResolvedAgentSession {
                session_id: Self::SESSION.to_string(),
                org_id: Self::ORG.to_string(),
                status: "running".to_string(),
                lifecycle: SessionLifecycle::Live,
            };
            let queue =
                AgentEventQueue::new(read_only_pool(&path).await, AdmissionAllowlist::new());
            Self {
                _directory: directory,
                endpoint,
                target,
                queue,
                appended,
            }
        }

        async fn presence(&self) -> OwnReaderPresence {
            let pool = read_only_pool(&self._directory.path().join("daemon.sqlite")).await;
            OwnReaderPresence::new(
                ah_notification_routing::MonitorPresence::new(pool),
                &self.target,
            )
            .through_endpoint(self.endpoint.socket_path().to_path_buf())
        }

        /// Stream with `policy` for at most `bound`, as the session goes
        /// through `lifecycles`.
        async fn stream(
            &self,
            lifecycles: &[SessionLifecycle],
            policy: &UnconfirmedRecordPolicy,
            bound: Duration,
        ) -> (Result<Result<()>, tokio::time::error::Elapsed>, Vec<u8>) {
            let presence = self.presence().await;
            let records = ScriptedRecords::new(Self::ORG, Self::SESSION, lifecycles);
            let mut out = Vec::new();
            let streamed = tokio::time::timeout(
                bound,
                stream_from(
                    &QueueSource::Database {
                        queue: &self.queue,
                        records: &records,
                    },
                    &self.target,
                    NO_EVENT_SEEN,
                    &mut out,
                    Duration::from_millis(1),
                    Some(&presence),
                    policy,
                ),
            )
            .await;
            (streamed, out)
        }
    }

    /// Once the session has ended, a monitor whose delivery records stay
    /// unconfirmed gives up after the grace (30 s in production, a few
    /// milliseconds here) with an error naming the range of events it
    /// abandoned, and writes none of them; it keeps asking until then.
    ///
    /// Fails if the monitor gives up at once, never gives up on an ended
    /// session, writes the events unrecorded, or names no range.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_ended_sessions_monitor_gives_up_on_unconfirmed_events_naming_them() {
        let fixture = RefusedMonitorFixture::new().await;
        let grace = Duration::from_millis(150);
        let policy = UnconfirmedRecordPolicy {
            grace_after_end: grace,
            warning_interval: Duration::from_secs(3600),
        };
        let started = std::time::Instant::now();
        let (streamed, out) = fixture
            .stream(&[SessionLifecycle::Ended], &policy, Duration::from_secs(30))
            .await;
        let elapsed = started.elapsed();
        assert!(
            out.is_empty(),
            "the monitor wrote {:?}",
            String::from_utf8_lossy(&out)
        );
        let error = streamed
            .expect("an ended session's monitor gives up within its grace")
            .expect_err("giving up is an error");
        let message = format!("{error:#}");
        let range = format!("after {NO_EVENT_SEEN} through {}", fixture.appended[2]);
        assert!(
            message.contains(&range) && message.contains(RefusedMonitorFixture::SESSION),
            "the error names the session and the abandoned range ({range}): {message}"
        );
        assert!(
            elapsed >= grace,
            "the monitor gave up after {elapsed:?}, before its {grace:?} grace"
        );
        assert!(
            !message.contains("(1 attempts)"),
            "the monitor asked again before giving up: {message}"
        );
    }

    /// The warnings of a run of unconfirmed records: the first at once, then
    /// at most one per interval, counting the attempts since the previous
    /// one; the run's end is reported once it was warned about; and an ended
    /// session's run gives up after the grace.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn a_run_of_unconfirmed_records_is_warned_about_once_per_interval() {
        let policy = UnconfirmedRecordPolicy {
            grace_after_end: Duration::from_secs(30),
            warning_interval: Duration::from_secs(60),
        };
        let start = std::time::Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut run = UnconfirmedRun::default();
        assert_eq!(
            run.unconfirmed(at(0), false, &policy),
            UnconfirmedStep::Warn {
                withheld_for: Duration::ZERO,
                attempts: 1,
                attempts_since_warning: 1,
            }
        );
        for secs in 1..60 {
            assert_eq!(
                run.unconfirmed(at(secs), false, &policy),
                UnconfirmedStep::Retry
            );
        }
        assert_eq!(
            run.unconfirmed(at(60), false, &policy),
            UnconfirmedStep::Warn {
                withheld_for: Duration::from_secs(60),
                attempts: 61,
                attempts_since_warning: 60,
            }
        );
        assert_eq!(
            run.unconfirmed(at(61), false, &policy),
            UnconfirmedStep::Retry
        );
        assert_eq!(
            run.recorded(at(62)),
            Some((62, Duration::from_secs(62))),
            "the end of a warned-about run is reported"
        );
        assert_eq!(
            run.unconfirmed(at(63), false, &policy),
            UnconfirmedStep::Warn {
                withheld_for: Duration::ZERO,
                attempts: 1,
                attempts_since_warning: 1,
            },
            "a confirmed record starts a new run"
        );

        // Once the session has ended, the grace counts from the first record
        // answered after the end.
        let mut ended = UnconfirmedRun::default();
        assert!(matches!(
            ended.unconfirmed(at(0), false, &policy),
            UnconfirmedStep::Warn { .. }
        ));
        assert_eq!(
            ended.unconfirmed(at(10), true, &policy),
            UnconfirmedStep::Retry
        );
        assert_eq!(
            ended.unconfirmed(at(39), true, &policy),
            UnconfirmedStep::Retry
        );
        assert_eq!(
            ended.unconfirmed(at(40), true, &policy),
            UnconfirmedStep::GiveUp { attempts: 4 }
        );
    }

    /// While a live session's delivery records stay unconfirmed, the monitor
    /// says so at `warn` repeatedly — not only on the first failure — and
    /// otherwise logs each retry at `debug`.
    ///
    /// Fails if a persistent failure is warned about only once (the rest at
    /// `debug`), or if every retry is a warning.
    ///
    /// The log is captured by a thread-scoped subscriber, and `tracing`
    /// caches whether a callsite is enabled across every subscriber in the
    /// process: beside other tests' subscribers (a plain `cargo test` runs
    /// them all in one process) a scoped one can miss events. So the body runs
    /// in a child copy of the test binary that runs this test alone.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_live_monitor_keeps_warning_while_its_records_stay_unconfirmed() {
        const TEST_PATH: &str = "agent::monitor::tests::a_live_monitor_keeps_warning_while_its_records_stay_unconfirmed";
        const CHILD_ENV: &str = "AH_CLI_MONITOR_WARNING_TEST_ALONE";
        if std::env::var(CHILD_ENV).as_deref() != Ok(TEST_PATH) {
            let output =
                tokio::process::Command::new(std::env::current_exe().expect("current_exe"))
                    .args(["--exact", TEST_PATH, "--nocapture", "--test-threads=1"])
                    .env(CHILD_ENV, TEST_PATH)
                    .output()
                    .await
                    .expect("run the test alone in a child");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "the test failed alone (status {:?}):\nstdout:\n{stdout}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }
        #[derive(Clone, Default)]
        struct CapturedLog(std::sync::Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for CapturedLog {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("captured log").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
            type Writer = Self;
            fn make_writer(&self) -> Self::Writer {
                self.clone()
            }
        }

        let fixture = RefusedMonitorFixture::new().await;
        let policy = UnconfirmedRecordPolicy {
            grace_after_end: Duration::from_secs(30),
            warning_interval: Duration::from_secs(1),
        };
        let captured = CapturedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let (streamed, out) = fixture
            .stream(
                &[SessionLifecycle::Live],
                &policy,
                Duration::from_millis(3500),
            )
            .await;
        drop(guard);
        assert!(
            streamed.is_err(),
            "a live session's monitor keeps asking: {streamed:?}"
        );
        assert!(
            out.is_empty(),
            "the monitor wrote {:?}",
            String::from_utf8_lossy(&out)
        );
        let log =
            String::from_utf8(captured.0.lock().expect("captured log").clone()).expect("utf-8");
        let warnings = log
            .lines()
            .filter(|line| {
                line.contains("WARN") && line.contains("the delivery record is not confirmed")
            })
            .count();
        let retries = log
            .lines()
            .filter(|line| {
                line.contains("DEBUG") && line.contains("the delivery record was not confirmed")
            })
            .count();
        assert!(
            warnings >= 2,
            "a persistent failure is warned about more than once ({warnings} warnings, {retries} quiet retries):\n{log}"
        );
        assert!(
            retries > warnings,
            "retries within an interval stay at debug ({warnings} warnings, {retries} quiet retries)"
        );
    }

    /// A daemon database as `ah-server` keeps it — the local schema (the
    /// `sessions` record a drain endpoint resolves) and the notification
    /// store — holding `session` in `org`.
    async fn daemon_database(path: &Path, org: &str, session: &str) -> NotificationStore {
        let url = format!("sqlite:{}", path.display());
        drop(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("migrate the local database"),
        );
        let store = NotificationStore::open_at_url(&url).await.expect("migrate notifications");
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(session)
            .bind("running")
            .bind("2026-10-17T00:00:00Z")
            .bind(org)
            .execute(store.pool())
            .await
            .expect("record the session");
        store
    }

    /// The database as a monitor inside a static sandbox sees it: readable,
    /// every write refused. Used only by the Unix-only drain-endpoint tests.
    #[cfg(unix)]
    async fn read_only_pool(path: &Path) -> sqlx::SqlitePool {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(5));
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("read-only pool")
    }

    /// Agent Notification Channel M5, the sandboxed self-started monitor: the
    /// session's own monitor sees the daemon database read-only, as in a
    /// static sandbox, and the session's Active Proxy note claims beside it.
    ///
    /// The control is the defect: with nothing but its read-only database the
    /// monitor writes events 1 and 2 out without recording anything, and the
    /// note's next batch is those same two events — each would reach the agent
    /// twice. Through the monitor endpoint (`DrainReader::Monitor`, bound on
    /// the real file, as the launcher binds it outside the sandbox), the same
    /// monitor records its presence and deliveries: while it is attached the
    /// note's claim is `MonitorAttached`, its batch starts after event 2, and
    /// once the monitor withdraws the note takes only event 3.
    ///
    /// Fails if a monitor handed an endpoint records through its read-only
    /// database instead (the control's duplicate), or if the endpoint does not
    /// record the session's monitor rows.
    ///
    /// Unix-only: it binds a `notification_drain::NotificationDrainEndpoint`,
    /// which exists only on Unix, so the Windows test build did not compile.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_sandboxed_own_monitor_records_its_deliveries_through_its_endpoint() {
        use ah_domain_types::proxy_note::PROXY_INJECT_READER;
        use ah_notification_routing::{BatchClaim, ClaimOutcome, MONITOR_DELIVERED_READER};
        const ORG: &str = "org-sandboxed-monitor";
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        let store = daemon_database(&path, ORG, "ses-endpoint").await;
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind("ses-control")
            .bind("running")
            .bind("2026-10-17T00:00:00Z")
            .bind(ORG)
            .execute(store.pool())
            .await
            .expect("record the control session");
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            EventKind::new("session.finished").expect("kind"),
            AdmissionClass::SpawnedSessionProgress,
        );
        let appender = AgentEventQueue::new(store.pool().clone(), allowlist);
        // The note's claimant, on its own writable pool (the managed proxy,
        // or the trusted side of the note's endpoint).
        let note = AgentEventQueue::new(
            open_session_pool(&path).await.expect("note pool"),
            AdmissionAllowlist::new(),
        );
        let read_only = read_only_pool(&path).await;
        let endpoint = crate::notification_drain::NotificationDrainEndpoint::bind(
            crate::notification_drain::NotificationDrainScope::new(
                "ses-endpoint",
                ORG,
                path.clone(),
                crate::notification_drain::DrainReader::Monitor,
            ),
        )
        .expect("bind the monitor endpoint");

        // Stream the session's queue once, as its own sandboxed monitor.
        let stream = |session: &'static str, presence: OwnReaderPresence| {
            let queue = AgentEventQueue::new(read_only.clone(), AdmissionAllowlist::new());
            async move {
                let target = ResolvedAgentSession {
                    session_id: session.to_string(),
                    org_id: ORG.to_string(),
                    status: "running".to_string(),
                    lifecycle: SessionLifecycle::Live,
                };
                let since = own_monitor_start(Some(&queue), &presence, &target).await;
                let records = ScriptedRecords::new(ORG, session, &[SessionLifecycle::Ended]);
                let mut out = Vec::new();
                stream_events_with_presence(
                    &queue,
                    &records,
                    &target,
                    since,
                    &mut out,
                    Duration::from_millis(1),
                    Some(&presence),
                )
                .await
                .expect("stream");
                let written: Vec<u64> = String::from_utf8(out)
                    .expect("utf-8")
                    .lines()
                    .map(|line| {
                        serde_json::from_str::<serde_json::Value>(line).expect("event")["id"]
                            .as_u64()
                            .expect("id")
                    })
                    .collect();
                (written, presence)
            }
        };
        let note_batch = |session: &'static str| {
            let note = &note;
            async move {
                note.peek_for_reader_above(
                    ORG,
                    session,
                    PROXY_INJECT_READER,
                    &[MONITOR_DELIVERED_READER],
                    8,
                )
                .await
                .expect("peek")
            }
        };
        let ids = |peek: &ah_notification_routing::ReaderPeek| {
            peek.events.iter().map(|event| event.id).collect::<Vec<_>>()
        };

        // Control: no endpoint, so its records are denied.
        let target = |session: &str| ResolvedAgentSession {
            session_id: session.to_string(),
            org_id: ORG.to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let mut control_events = Vec::new();
        for summary in ["one", "two"] {
            control_events.push(
                appender.append(ORG, "ses-control", event(summary)).await.expect("append").id,
            );
        }
        let (written, _) = stream(
            "ses-control",
            OwnReaderPresence::new(
                MonitorPresence::new(read_only.clone()),
                &target("ses-control"),
            ),
        )
        .await;
        assert_eq!(written, control_events, "the control monitor streams both");
        assert_eq!(
            ids(&note_batch("ses-control").await),
            control_events,
            "control: a monitor that can record nothing is invisible to the note, which would \
             deliver both events again — or this test proves nothing"
        );

        // Through the endpoint.
        let mut session_events = Vec::new();
        for summary in ["one", "two"] {
            session_events.push(
                appender.append(ORG, "ses-endpoint", event(summary)).await.expect("append").id,
            );
        }
        let (written, presence) = stream(
            "ses-endpoint",
            OwnReaderPresence::new(
                MonitorPresence::new(read_only.clone()),
                &target("ses-endpoint"),
            )
            .through_endpoint(endpoint.socket_path().to_path_buf()),
        )
        .await;
        assert_eq!(written, session_events);
        let peek = note_batch("ses-endpoint").await;
        assert!(
            peek.events.is_empty(),
            "the note's batch starts after what the sandboxed monitor delivered: {:?}",
            ids(&peek)
        );
        assert_eq!(peek.start, session_events[1]);
        let third = appender.append(ORG, "ses-endpoint", event("three")).await.expect("append").id;
        let peek = note_batch("ses-endpoint").await;
        assert_eq!(ids(&peek), vec![third]);
        assert_eq!(
            note.claim_unless_monitor_attached(
                ORG,
                "ses-endpoint",
                PROXY_INJECT_READER,
                BatchClaim::of(&peek, third),
                chrono::Utc::now(),
            )
            .await
            .expect("claim"),
            ClaimOutcome::MonitorAttached,
            "the sandboxed monitor is attached, so the note leaves event 3 to it"
        );
        presence.withdraw().await;
        assert_eq!(
            note.claim_unless_monitor_attached(
                ORG,
                "ses-endpoint",
                PROXY_INJECT_READER,
                BatchClaim::of(&peek, third),
                chrono::Utc::now(),
            )
            .await
            .expect("claim"),
            ClaimOutcome::Claimed,
            "once it withdrew, the note takes only what it never wrote"
        );
    }

    /// A process environment holding exactly `pairs`, as the `variable`
    /// lookup the endpoint resolution reads.
    fn environment(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |name| pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    }

    /// The monitor endpoint a launch hands down, absolute on the platform the
    /// tests run on ([`ah_test_paths::platform_absolute`]): an endpoint is
    /// taken only when absolute
    /// ([`crate::notification_drain::inherited_endpoint_for`]), and on
    /// Windows a rooted path without a drive is not.
    fn monitor_socket() -> String {
        ah_test_paths::platform_absolute("/run/ah/mon-x/drain.sock")
    }

    /// The session's own monitor records through the monitor endpoint its
    /// launch handed the agent for exactly its session, and through the
    /// database otherwise; a monitor watching another session records nothing.
    ///
    /// Fails if a monitor ignores a handed-down endpoint (a sandboxed monitor
    /// would be invisible to the session's note), or uses one scoped to
    /// another session.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_own_monitor_records_through_the_endpoint_handed_for_its_session() {
        use crate::notification_drain::{
            ENV_NOTIFICATION_DRAIN_SESSION_ID, ENV_NOTIFICATION_MONITOR_SOCKET,
        };
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        let target = ResolvedAgentSession {
            session_id: "ses_own".to_string(),
            org_id: "org-a".to_string(),
            status: "running".to_string(),
            lifecycle: SessionLifecycle::Live,
        };
        let socket = monitor_socket();
        let handed = own_reader_presence(
            &target,
            Path::new("/unused/daemon.sqlite"),
            pool.clone(),
            environment(&[
                (ENV_SESSION_ID, "ses_own"),
                (ENV_NOTIFICATION_MONITOR_SOCKET, socket.as_str()),
                (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_own"),
            ]),
        )
        .expect("the session's own monitor records its presence");
        assert_eq!(
            handed.endpoint,
            Some(DrainRoute::Socket(PathBuf::from(&socket)))
        );
        // The database fallback of the heartbeat goes to the daemon too: a
        // monitor that dropped the forwarder would write the file itself every
        // five seconds for the life of the session.
        assert!(
            handed.presence.as_ref().is_some_and(MonitorPresence::has_forwarder),
            "the monitor's presence must be built with the daemon forwarder"
        );
        let elsewhere = own_reader_presence(
            &target,
            Path::new("/unused/daemon.sqlite"),
            pool.clone(),
            environment(&[
                (ENV_SESSION_ID, "ses_own"),
                (ENV_NOTIFICATION_MONITOR_SOCKET, socket.as_str()),
                (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_other"),
            ]),
        )
        .expect("still the session's own monitor");
        assert_eq!(
            elsewhere.endpoint, None,
            "an endpoint scoped to another session is not used"
        );
        assert!(
            own_reader_presence(
                &target,
                Path::new("/unused/daemon.sqlite"),
                pool,
                environment(&[
                    (ENV_SESSION_ID, "ses_supervisor"),
                    (ENV_NOTIFICATION_MONITOR_SOCKET, socket.as_str()),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_own"),
                ]),
            )
            .is_none(),
            "a monitor watching another session records nothing"
        );
    }

    /// The session's own monitor **reads** through the monitor endpoint its
    /// launch handed it for exactly its session — every sandbox hides the
    /// daemon database — and through the database otherwise: with no
    /// endpoint, with one scoped to another session, and when it watches a
    /// session other than its own.
    ///
    /// Fails if a sandboxed own monitor ignores its endpoint (it would open
    /// the hidden database and fail), or reads another session's queue
    /// through an endpoint not scoped to it.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn the_own_monitor_reads_through_the_endpoint_handed_for_its_session() {
        use crate::notification_drain::{
            ENV_NOTIFICATION_DRAIN_SESSION_ID, ENV_NOTIFICATION_MONITOR_SOCKET,
        };
        let socket = monitor_socket();
        assert_eq!(
            own_monitor_read_endpoint(
                "ses_own",
                environment(&[
                    (ENV_SESSION_ID, "ses_own"),
                    (ENV_NOTIFICATION_MONITOR_SOCKET, socket.as_str()),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_own"),
                ]),
            ),
            Some(PathBuf::from(&socket))
        );
        assert_eq!(
            own_monitor_read_endpoint(
                "ses_own",
                environment(&[
                    (ENV_SESSION_ID, "ses_own"),
                    (ENV_NOTIFICATION_MONITOR_SOCKET, socket.as_str()),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_other"),
                ]),
            ),
            None,
            "an endpoint scoped to another session is not read"
        );
        assert_eq!(
            own_monitor_read_endpoint(
                "ses_child",
                environment(&[
                    (ENV_SESSION_ID, "ses_own"),
                    (ENV_NOTIFICATION_MONITOR_SOCKET, socket.as_str()),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_own"),
                ]),
            ),
            None,
            "a monitor watching another session reads that session's queue, not its own endpoint"
        );
        assert_eq!(
            own_monitor_read_endpoint("ses_own", environment(&[(ENV_SESSION_ID, "ses_own")])),
            None,
            "no endpoint, the database"
        );
        // A rooted path without a drive is relative on Windows, so it names
        // no endpoint there.
        #[cfg(windows)]
        assert_eq!(
            own_monitor_read_endpoint(
                "ses_own",
                environment(&[
                    (ENV_SESSION_ID, "ses_own"),
                    (ENV_NOTIFICATION_MONITOR_SOCKET, "/run/ah/mon-x/drain.sock"),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses_own"),
                ]),
            ),
            None,
            "a drive-relative endpoint is not taken"
        );
    }

    /// How a sandbox hides the daemon database is told apart from a database
    /// this process can read and from one that does not exist: the Linux
    /// sandbox's `/dev/null` bind is not a regular file, and a path whose
    /// metadata cannot be read for permission (Seatbelt's deny) is denied.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_hidden_daemon_database_is_told_apart_from_a_missing_or_readable_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let readable = dir.path().join("daemon.sqlite");
        std::fs::write(&readable, b"").expect("write");
        assert_eq!(database_hidden_here(&readable), None, "a readable database");
        assert_eq!(
            database_hidden_here(&dir.path().join("missing.sqlite")),
            None,
            "a missing database is reported as missing, not as hidden"
        );
        assert_eq!(
            database_hidden_here(Path::new("/dev/null")),
            Some(HiddenDatabase::NotARegularFile),
            "the Linux sandbox's /dev/null bind"
        );
        let sealed = dir.path().join("sealed");
        std::fs::create_dir(&sealed).expect("mkdir");
        std::fs::write(sealed.join("daemon.sqlite"), b"").expect("write");
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let denied = database_hidden_here(&sealed.join("daemon.sqlite"));
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert_eq!(denied, Some(HiddenDatabase::ReadDenied), "a denied read");
    }

    /// A monitor that cannot read a hidden daemon database says why, and what
    /// route it lacks, instead of failing on SQLite's I/O error: following
    /// another session from inside a sandbox is refused (the monitor endpoint
    /// serves only the launch's own session), and the session's own monitor
    /// names the endpoint its launch did not hand it, or the one nothing
    /// serves.
    #[test]
    #[serial_test::parallel(env)]
    fn a_monitor_refused_by_a_hidden_database_names_the_route_it_lacks() {
        let database = Path::new("/home/u/.local/share/agent-harbor/daemon.sqlite");
        let other = refusal_for_hidden_database(
            "ses_child",
            database,
            HiddenDatabase::NotARegularFile,
            MonitorReader::OtherSession,
        )
        .to_string();
        assert!(
            other.contains("cannot follow session `ses_child` from inside this sandbox"),
            "{other}"
        );
        assert!(other.contains("this agent's own queue"), "{other}");
        assert!(other.contains(&database.display().to_string()), "{other}");

        let own = refusal_for_hidden_database(
            "ses_own",
            database,
            HiddenDatabase::ReadDenied,
            MonitorReader::Own { endpoint: None },
        )
        .to_string();
        assert!(
            own.contains("handed this monitor no monitor endpoint"),
            "{own}"
        );
        assert!(own.contains("AH_NOTIFICATION_MONITOR_SOCKET"), "{own}");
        assert!(own.contains("reading it is denied here"), "{own}");

        let dead = refusal_for_hidden_database(
            "ses_own",
            database,
            HiddenDatabase::NotARegularFile,
            MonitorReader::Own {
                endpoint: Some(Path::new("/run/ah/mon-x/drain.sock")),
            },
        )
        .to_string();
        assert!(
            dead.contains("nothing listens on the monitor endpoint"),
            "{dead}"
        );
        assert!(dead.contains("/run/ah/mon-x/drain.sock"), "{dead}");
    }
}

/// `ah agent monitor` on a hub whose queue is in PostgreSQL reads through the
/// daemon, never the daemon database (`specs/Agent-Notification-Channel.md`
/// § "Readers use the PostgreSQL queue too", § "The forwarded read"; FHA-M4).
///
/// The daemon side is the real hub writer on a real PostgreSQL (`DATABASE_URL`;
/// the tests refuse to pass without it), and the reader is the monitor's own
/// stream. The one stand-in is the transport (`InProcess`, for the reason its
/// module gives); `Refusing` wraps it to answer as a daemon of an older build
/// would.
#[cfg(test)]
mod postgres_hub_monitor_tests {
    use super::*;
    use crate::daemon::queue_writer::DaemonQueueWriter;
    use crate::daemon::queue_writer::test_support::{
        CountingReads, DEFAULT_ORG, InProcess, postgres_hub_with_session,
    };
    use ah_notification_routing::{
        AdmissionClass, EventSeverity, ForwardUnavailable, NewEvent, NotificationStore, QueueWrite,
        QueueWriteForwarder, QueueWriteReply, RefusalKind,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ORG: &str = DEFAULT_ORG;
    const FOLLOWED: &str = "ses_followed";

    /// A hub with the followed session recorded `status` and two events in its
    /// queue, the hub writer, and a state directory holding the hub's marker.
    async fn hub(status: &str) -> (Arc<DaemonQueueWriter>, tempfile::TempDir, PathBuf) {
        let url = postgres_hub_with_session(FOLLOWED, status).await;
        let store = NotificationStore::open_postgres_hub(&url).await.expect("hub store");
        let feed = ah_local_db::Database::open_single_owner_postgres(
            &url,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the hub's database");
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            ah_notification_routing::session_finished_kind(),
            AdmissionClass::SpawnedSessionProgress,
        );
        let queue = AgentEventQueue::new(store.queue_pool(), allowlist);
        for summary in ["first", "second"] {
            queue
                .append(
                    ORG,
                    FOLLOWED,
                    NewEvent::substrate(
                        ah_notification_routing::session_finished_kind(),
                        EventSeverity::Info,
                        "executor:test",
                        summary,
                    ),
                )
                .await
                .expect("append");
        }
        let dir = tempfile::tempdir().expect("state directory");
        let database = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
            .expect("the hub's marker");
        (
            DaemonQueueWriter::for_hub(&database, store.queue_pool(), feed),
            dir,
            database,
        )
    }

    /// Stream `FOLLOWED` through `forwarder` as a supervisor would, and the
    /// lines it wrote.
    async fn follow(forwarder: &dyn QueueWriteForwarder) -> Vec<String> {
        let target = resolve_through_daemon(forwarder, ORG, FOLLOWED, DaemonReadState::new())
            .await
            .expect("resolve");
        let state = std::sync::Mutex::new(DaemonReadState::new());
        let mut out = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(60),
            stream_from(
                &QueueSource::Daemon {
                    forwarder,
                    state: &state,
                },
                &target,
                NO_EVENT_SEEN,
                &mut out,
                POLL_INTERVAL,
                None,
                &UNCONFIRMED_RECORDS,
            ),
        )
        .await
        .expect("the stream ends with its session")
        .expect("streamed");
        String::from_utf8(out).expect("utf-8").lines().map(str::to_string).collect()
    }

    /// A supervisor's monitor of another session reads that session's events
    /// through the daemon's forwarded read, and creates no daemon database.
    #[tokio::test]
    async fn a_supervisor_monitor_on_a_postgres_hub_reads_another_session_through_the_daemon() {
        let (writer, dir, database) = hub("completed").await;
        let lines = follow(&InProcess::of(writer, &database)).await;
        assert_eq!(lines.len(), 2, "both events, then the end: {lines:?}");
        assert!(
            lines[0].contains("\"first\"") && lines[1].contains("\"second\""),
            "{lines:?}"
        );
        assert!(
            !database.exists(),
            "the monitor created {}",
            database.display()
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("list").count(),
            1,
            "only the marker"
        );
    }

    /// Resolving the session asks the daemon for its lifecycle and reads none
    /// of its events (ra-cli-start's review of the readers, item 2): the
    /// stream that follows reads them.
    #[tokio::test]
    async fn resolving_through_the_daemon_reads_no_events() {
        let (writer, _dir, database) = hub("running").await;
        let counting = CountingReads::of(InProcess::of(writer, &database));
        let target = resolve_through_daemon(&counting, ORG, FOLLOWED, DaemonReadState::new())
            .await
            .expect("resolve");
        assert_eq!(target.lifecycle, SessionLifecycle::Live);
        assert_eq!(
            counting.events_per_read(),
            vec![0],
            "the session holds two events"
        );
    }

    /// A daemon that stops answering takes its version with it: the next
    /// request, to whichever daemon answers, is a full read.
    #[test]
    fn an_outage_forgets_the_daemons_version() {
        let mut state = DaemonReadState::new();
        state.answered(None, 42);
        assert_eq!(state.since(), Some(42));
        state.unavailable(FOLLOWED);
        assert_eq!(
            state.since(),
            None,
            "the first request after an outage is a full read"
        );
    }

    /// A monitor that reads through the daemon because it cannot use the
    /// marker says that, not that the hub keeps its queue in PostgreSQL
    /// (ra-cli-start's review of the readers, 4b).
    #[test]
    fn the_daemon_outage_warning_says_why_the_monitor_waits() {
        let dir = tempfile::tempdir().expect("state directory");
        let unbound = dir.path().join("state").join("daemon.sqlite");
        let why = DaemonReadState::for_database(&unbound).why;
        assert!(
            why.starts_with("it cannot tell where the notification queue is (")
                && why.contains("not visible"),
            "{why}"
        );
        let database = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
            .expect("marker");
        assert_eq!(DaemonReadState::for_database(&database).why, POSTGRES_HUB);
    }

    /// The monitor's choice of route follows the queue-location marker beside
    /// the daemon database (`monitor_route`, which `run` takes before it opens
    /// the file): the daemon when the marker says PostgreSQL (or cannot be
    /// read), the file when there is none, including once a start on SQLite
    /// has removed it.
    #[test]
    fn the_monitor_reads_through_the_daemon_exactly_when_the_marker_says_postgres() {
        let dir = tempfile::tempdir().expect("state directory");
        let database = dir.path().join("daemon.sqlite");
        assert_eq!(
            monitor_route(&database),
            MonitorRoute::File,
            "no marker: the file"
        );
        ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
            .expect("marker");
        assert_eq!(
            monitor_route(&database),
            MonitorRoute::Daemon,
            "a PostgreSQL hub"
        );
        ah_notification_routing::queue_location::remove(&database).expect("removed");
        assert_eq!(
            monitor_route(&database),
            MonitorRoute::File,
            "back on SQLite: the file"
        );
        std::fs::write(
            ah_notification_routing::queue_location::marker_path(&database),
            "garbage",
        )
        .expect("write");
        assert_eq!(
            monitor_route(&database),
            MonitorRoute::Daemon,
            "unreadable: fail closed"
        );
    }

    /// Answers the requests whose index (from 0) is in `refused` as a daemon
    /// of an older build would (`unsupported`, "write it yourself"), and
    /// forwards the others.
    #[derive(Debug)]
    struct Refusing {
        inner: InProcess,
        refused: &'static [usize],
        seen: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl QueueWriteForwarder for Refusing {
        async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            if self.refused.contains(&self.seen.fetch_add(1, Ordering::SeqCst)) {
                return Ok(QueueWriteReply::Refused {
                    kind: RefusalKind::Unsupported,
                    replaces: None,
                    message: "this daemon cannot decode the queue write".to_string(),
                });
            }
            self.inner.forward(write).await
        }
    }

    /// An `unsupported` answer on a PostgreSQL hub makes the monitor wait and
    /// retry; it never falls back to the daemon database, and it resumes when
    /// the daemon answers. Refused: the first request (the session's
    /// resolution) and the second and third reads of the stream, so both
    /// retries are exercised; a stream that took a refusal for the end would
    /// write no event.
    #[tokio::test]
    async fn an_unsupported_answer_on_a_postgres_hub_retries_and_never_opens_the_file() {
        let (writer, _dir, database) = hub("completed").await;
        let refusing = Refusing {
            inner: InProcess::of(writer, &database),
            refused: &[0, 2, 3],
            seen: AtomicUsize::new(0),
        };
        let lines = follow(&refusing).await;
        assert!(
            refusing.seen.load(Ordering::SeqCst) > 4,
            "it retried past the refusals"
        );
        assert_eq!(lines.len(), 2, "it resumed and read both events: {lines:?}");
        assert!(
            !database.exists(),
            "the monitor fell back to {}",
            database.display()
        );
    }
}
