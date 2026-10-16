// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent monitor` — the **stream reader** of the per-session agent
//! notification queue (`specs/Agent-Notification-Channel.md` § "The
//! command", milestone M2).
//!
//! ```text
//! ah agent monitor [--session <id>] [--since <event-id>] [--format json]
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
    AdmissionAllowlist, AgentEventQueue, AgentSessionRecords, EventId, NO_EVENT_SEEN,
    ResolvedAgentSession, SessionLifecycle, SqliteAgentSessionRecords,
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
/// processes act inside their own organization.  It is deliberately the
/// *only* way to name a non-default organization: there is no `--org` flag,
/// because a flag would make the caller's claim about its own tenancy part
/// of the command line, which is precisely the shape of the defect this
/// campaign found in nine chat-install endpoints.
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
    /// Defaults to the session this process is running inside, resolved from
    /// `AH_SESSION_ID`. An id belonging to another organization is not
    /// resolvable: it is reported as "no such session".
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,

    /// Resume **after** this event id, replaying everything the reader has
    /// not seen.
    ///
    /// Event ids are monotonic per session for exactly this: a reader that
    /// restarts passes the last id it processed and receives the events
    /// after it — no gap, no duplicate. Omitted, the stream starts at the
    /// beginning of the queue.
    #[arg(long, value_name = "EVENT_ID")]
    pub since: Option<EventId>,

    /// Output format. Only `json` is defined for this channel.
    #[arg(long, value_enum, default_value_t = MonitorFormat::Json)]
    pub format: MonitorFormat,
}

impl AgentMonitorArgs {
    /// Stream the resolved session's queue to stdout until the session ends.
    pub async fn run(self) -> Result<()> {
        let session_id = self.resolve_session_id()?;
        let authenticated_org = authenticated_org();
        let database = session_database_path()?;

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
        let queue = AgentEventQueue::new(pool, AdmissionAllowlist::new());

        let since = self.since.unwrap_or(NO_EVENT_SEEN);
        let mut stdout = std::io::stdout().lock();
        stream_events(&queue, &records, &target, since, &mut stdout, POLL_INTERVAL).await
    }

    /// The session to stream: the explicit `--session`, else the session
    /// this process runs inside.
    fn resolve_session_id(&self) -> Result<String> {
        self.resolve_session_id_from(std::env::var(ENV_SESSION_ID).ok())
    }

    /// The resolution itself, with the environment passed in.
    ///
    /// Split from [`Self::resolve_session_id`] so the precedence is testable
    /// without mutating the process environment — a test that sets a variable
    /// for itself sets it for every test sharing the binary.
    fn resolve_session_id_from(&self, from_environment: Option<String>) -> Result<String> {
        if let Some(session) = self.session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(session.to_string());
        }
        from_environment
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .with_context(|| {
                format!(
                    "no session to monitor: pass --session <id>, or run inside a session \
                     (the session bootstrap exports {ENV_SESSION_ID})"
                )
            })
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
    let mut cursor = since;
    loop {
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
        for event in &events {
            // `to_string` (not `to_string_pretty`): serde_json emits no raw
            // newline, and escapes every newline and quote inside the
            // summary, so one event is exactly one line and one line is
            // exactly one event.
            let line = serde_json::to_string(event).context("could not encode an event")?;
            writeln!(out, "{line}").context("could not write an event to stdout")?;
            cursor = event.id;
        }
        if !events.is_empty() {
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
        let explicit = AgentMonitorArgs {
            session: Some("  ses_explicit  ".to_string()),
            since: None,
            format: MonitorFormat::Json,
        };
        assert_eq!(
            explicit
                .resolve_session_id_from(Some("ses_from_env".to_string()))
                .expect("explicit"),
            "ses_explicit",
            "an explicit --session wins over the session environment",
        );

        let implicit = AgentMonitorArgs {
            session: None,
            since: None,
            format: MonitorFormat::Json,
        };
        assert_eq!(
            implicit
                .resolve_session_id_from(Some(" ses_from_env ".to_string()))
                .expect("env"),
            "ses_from_env",
        );
        assert!(
            implicit.resolve_session_id_from(None).is_err(),
            "with no flag and no session environment there is nothing to monitor",
        );
        assert!(
            implicit.resolve_session_id_from(Some("   ".to_string())).is_err(),
            "a blank session environment is not a session id",
        );
    }
}
