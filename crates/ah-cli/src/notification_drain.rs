// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **drain endpoint** a sandboxed agent's notification hook drains its
//! session's queue through (`specs/Agent-Notification-Channel.md` § "The drain
//! endpoint"; milestone M4).
//!
//! ## Why it exists
//!
//! `ah agent notification-hook` hands the agent the events its session has
//! not yet been given, at most [`MAX_EVENTS_PER_DELIVERY`] per run, through the
//! queue's persisted per-reader cursor
//! ([`AgentEventQueue::drain_for_reader`]). Advancing that cursor is a
//! **write** to the daemon database, and the hook runs inside the agent's
//! sandbox with the agent's privileges. In the static Linux posture every write
//! outside the workspace and `mount_rw` is denied
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1), so the drain
//! failed and every hook run answered `{}`: no hook delivery at all.
//!
//! Granting the agent write access to the database is not the fix. A database
//! path is a read-write handle to every session's ledger, so a sandboxed agent
//! holding one could drain, advance or rewrite another session's queue. This
//! endpoint is the narrow alternative, shaped like the supervisor channel's
//! append-only endpoint ([`crate::supervisor_notify`]): a Unix socket bound
//! **outside** the sandbox by the process that builds it, whose whole capability
//! is "drain *this* session's queue once".
//!
//! ## The capability, stated exactly
//!
//! Everything the endpoint acts on is fixed when it is bound
//! ([`NotificationDrainScope`]) and cannot be named in a request:
//!
//!   * the **session** is the one the launch was given;
//!   * the **organization** is the launch's, and the session is resolved within
//!     it, so a session id belonging to another organization drains nothing;
//!   * the **database** is the one the launcher resolved before it scrubbed
//!     `AH_HOME`/`AH_DAEMON_DB_PATH` from the agent;
//!   * the **reader** is the one the endpoint was bound for ([`DrainReader`]):
//!     the hook's ([`HOOK_READER`], at most [`MAX_EVENTS_PER_DELIVERY`] per
//!     drain), the `proxy-inject` reader of the Active Proxy note (M5), whose
//!     transparent-capture proxy runs in the sandbox with the agent and is denied
//!     the same write, the session's own `ah agent notifications`
//!     ([`DrainReader::Monitor`]), which records its presence and its deliveries
//!     through it so the note never delivers what the monitor streams, or the
//!     `tui-inject` reader of TUI injection (M6, [`DrainReader::TuiInject`]),
//!     for a recorder that runs inside the sandbox. `ah sandbox` hosts one
//!     endpoint of each for a declared session; `ah agent start` binds the ones
//!     its session needs.
//!
//! A request ([`DrainRequest`]) carries only the protocol version, the phase and
//! the positions that phase moves, and `deny_unknown_fields` refuses any key
//! that would try to name a session, an organization, a database, a reader or a
//! limit. What a holder can do: take the next batch of its own session's
//! events, or — on a monitor endpoint — record its own session's monitor
//! presence and deliveries. What it cannot do: read another session's queue,
//! see an event twice, append, retract, rewind its cursor, mark events delivered
//! that do not exist yet, or reach any other table or reader.
//!
//! **At most once.** The drain runs on the trusted side through the same
//! transactional cursor the direct path uses, so a batch is marked delivered
//! when it is handed out. Answers are additionally serialized per endpoint, so
//! two tool calls running the hook in parallel split the queue between them
//! rather than contending on the database. The hook and this endpoint advance
//! the **same** cursor, so mixing the two routes cannot duplicate an event.
//!
//! **Bounded against its peer.** The peer is the untrusted agent, so a request
//! is limited to [`MAX_REQUEST_BYTES`], a connection that says nothing is
//! dropped after [`REQUEST_READ_DEADLINE`] (on its own task, so it never holds
//! the endpoint), at most
//! [`MAX_CONCURRENT_CONNECTIONS`](crate::line_endpoint::MAX_CONCURRENT_CONNECTIONS)
//! connections are held at once (further peers wait to be accepted, in
//! arrival order), and exactly one request is answered per connection. Those
//! bounds, the private directory and the serialized answers live in the
//! serving half shared with the supervisor endpoint ([`crate::line_endpoint`]).
//!
//! ## Hosted by the launcher that builds the sandbox
//!
//! The endpoint only helps if its host is **outside** the sandbox whose policy
//! denies the write, so it is bound by whichever process builds that sandbox
//! and outlives the agent in it:
//!
//!   * **`ah sandbox`** (the only launcher of the static posture: `ah sandbox
//!     --mode static -- ah agent start|codex|gemini …`, and the daemon's
//!     sandbox jobs, which re-enter it). When the workload runs as a known
//!     session it binds an endpoint for it ([`sandbox_drain_scope`]), carries
//!     the socket's directory in read-only, and hands it to the workload as
//!     [`ENV_NOTIFICATION_DRAIN_SOCKET`] / [`ENV_NOTIFICATION_DRAIN_SESSION_ID`].
//!     The nested `ah agent start` — itself inside the sandbox, where an
//!     endpoint of its own would be denied the same write — reuses it
//!     ([`inherited_endpoint`]) when it is scoped to its own session.
//!   * **`ah agent start`'s Linux local-sandbox arm**, when no enclosing
//!     launcher handed it one: it binds its own before installing the hook.
//!
//! Either way the socket path goes into the hook's install-time binding, the
//! directory is carried into the sandbox read-only, and the endpoint is
//! dropped — closing the socket and removing its directory — when its host's
//! launch returns. It is used in both the dynamic and the static posture: one
//! route keeps the hook's behaviour independent of the posture, and the hook
//! never writes the ledger from inside any sandbox.

use std::path::{Path, PathBuf};

use ah_agents::notification_capability::{HOOK_READER, HookNotice, MAX_EVENTS_PER_DELIVERY};
use ah_domain_types::notification_readers::{HOOK_FLOORS, PROXY_INJECT_FLOORS, TUI_INJECT_FLOORS};
use ah_domain_types::proxy_note::{MAX_EVENTS_PER_NOTE, PROXY_INJECT_READER};
use ah_domain_types::tui_inject::{MAX_EVENTS_PER_INJECTION, TUI_INJECT_READER};
use ah_notification_routing::drain_endpoint::notice_of;
// A session's queue, resolved within its organization: the lookup every
// reader shares.
use ah_notification_routing::SessionQueueLookup as SessionQueue;
use ah_notification_routing::session_reader;
use ah_notification_routing::{AgentEventQueue, MONITOR_READER, MonitorPresence};
use anyhow::{Context, Result};
use std::sync::{Arc, Mutex};

/// The wire protocol and its client, shared with every reader that drains
/// through an endpoint — the hook here, and the transparent-capture proxy's
/// response note in `llm-api-proxy` (`ah_notification_routing::drain_endpoint`).
pub use ah_notification_routing::drain_endpoint::{
    CLIENT_DEADLINE, ClaimAnswer, DrainClientError, DrainOp, DrainRequest, DrainResponse,
    MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, PROTOCOL_VERSION, REQUEST_READ_DEADLINE, exchange,
    request_drain,
};

/// Which reader of the session's queue an endpoint drains for: fixed when the
/// endpoint is bound, like the session, so a request can never choose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainReader {
    /// The `native-hook` reader (`ah agent notification-hook`, M4).
    Hook,
    /// The `proxy-inject` reader: the response note of a transparent-capture
    /// proxy that runs inside the sandbox with its agent (M5).
    ProxyInject,
    /// The session's own `ah agent notifications`, inside the sandbox with its
    /// agent: it drains nothing, and records through the endpoint its
    /// presence and, before every write, how far it is about to deliver
    /// ([`MonitorPresence`]), so the Active Proxy note sees it (M5).
    Monitor,
    /// The `tui-inject` reader: TUI injection (M6), when the recorder that
    /// types the session's events into its agent runs inside a sandbox that
    /// denies it the database write. It speaks the same two phases as the
    /// note's.
    TuiInject,
}

impl DrainReader {
    /// The reader name its cursor (or, for the monitor, its presence row) is
    /// kept under.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Hook => HOOK_READER,
            Self::ProxyInject => PROXY_INJECT_READER,
            Self::Monitor => MONITOR_READER,
            Self::TuiInject => TUI_INJECT_READER,
        }
    }

    /// Whether the reader claims in two phases (peek, claim, release) rather
    /// than draining in one shot.
    #[must_use]
    pub fn is_two_phase(self) -> bool {
        matches!(self, Self::ProxyInject | Self::TuiInject)
    }

    /// The readers whose deliveries the reader's batch skips
    /// (`ah_domain_types::notification_readers`). For a two-phase reader they
    /// also refuse its claim once they have moved past the batch's start; the
    /// hook's drain only starts after them. Empty for the monitor.
    #[must_use]
    pub fn floors(self) -> &'static [&'static str] {
        match self {
            Self::ProxyInject => &PROXY_INJECT_FLOORS,
            Self::TuiInject => &TUI_INJECT_FLOORS,
            Self::Hook => &HOOK_FLOORS,
            Self::Monitor => &[],
        }
    }

    /// The most events one drain hands this reader; the monitor's endpoint
    /// hands out none.
    #[must_use]
    pub fn batch(self) -> usize {
        match self {
            Self::Hook => MAX_EVENTS_PER_DELIVERY,
            Self::ProxyInject => MAX_EVENTS_PER_NOTE,
            Self::Monitor => 0,
            Self::TuiInject => MAX_EVENTS_PER_INJECTION,
        }
    }

    /// The variable that hands an endpoint of this reader to a nested launch
    /// (and, for the monitor, to the agent whose monitor uses it).
    #[must_use]
    pub fn socket_env(self) -> &'static str {
        match self {
            Self::Hook => ENV_NOTIFICATION_DRAIN_SOCKET,
            Self::ProxyInject => ENV_NOTIFICATION_PROXY_DRAIN_SOCKET,
            Self::Monitor => ENV_NOTIFICATION_MONITOR_SOCKET,
            Self::TuiInject => ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
        }
    }
}

/// What one drain of a session's queue found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueDrain {
    /// The database file does not exist, so there is no queue to drain.
    NoDatabase,
    /// No session of that id exists in the organization.
    NoSuchSession,
    /// The batch handed over (possibly empty), already marked delivered.
    Drained {
        /// The session's id, as its record spells it.
        session_id: String,
        /// The events, oldest first.
        notices: Vec<HookNotice>,
        /// How many further events wait for the next drain.
        remaining: usize,
    },
}

/// Drain the next batch of `session_id`'s queue for the hook reader: resolve
/// the session within `org_id`, then take at most [`MAX_EVENTS_PER_DELIVERY`]
/// events through the persisted cursor, which is read and advanced in one write
/// transaction.
///
/// The one implementation of the drain, shared by the hook's direct route and
/// by the endpoint, so the two routes cannot disagree about scoping, the
/// cursor or the bound.
///
/// # Errors
///
/// Returns an error when the store cannot be opened, the session record
/// cannot be read, or the drain transaction fails (for example because the
/// database is read-only to the caller).
pub async fn drain_session_queue(
    database: &Path,
    org_id: &str,
    session_id: &str,
) -> Result<QueueDrain> {
    drain_session_queue_for(database, org_id, session_id, DrainReader::Hook).await
}

/// [`drain_session_queue`] for any [`DrainReader`]: the same resolution, the
/// same transactional cursor, under that reader's name and batch bound.
///
/// # Errors
///
/// As [`drain_session_queue`].
pub async fn drain_session_queue_for(
    database: &Path,
    org_id: &str,
    session_id: &str,
    reader: DrainReader,
) -> Result<QueueDrain> {
    let (queue, target) = match open_session_queue(database, org_id, session_id).await? {
        SessionQueue::Found { queue, target, .. } => (queue, target),
        SessionQueue::NoDatabase => return Ok(QueueDrain::NoDatabase),
        SessionQueue::NoSuchSession => return Ok(QueueDrain::NoSuchSession),
    };
    let drained = queue
        .drain_for_reader_above(
            &target.org_id,
            &target.session_id,
            reader.name(),
            reader.floors(),
            reader.batch(),
        )
        .await
        .context("could not drain the session's notification queue")?;
    Ok(QueueDrain::Drained {
        session_id: target.session_id,
        notices: drained.events.iter().map(notice_of).collect(),
        remaining: drained.remaining,
    })
}

/// Whether this process can write the daemon database at `database`: a
/// `BEGIN IMMEDIATE` (SQLite's write lock) and a page write that changes
/// nothing — the header's `user_version` set to its own value, refused with
/// `SQLITE_READONLY` on a read-only file or mount — rolled back at once.
///
/// `ah agent start` asks it for the privileges the agent it launches inherits,
/// before it hands the session an Active Proxy note that relies on the
/// session's own monitor recording its deliveries
/// (`specs/Agent-Notification-Channel.md` § "Active Proxy delivery"). A
/// missing database denies nothing yet (the queue does not exist, so neither
/// reader delivers), and a busy or locked one is writable — another writer
/// holds the lock this process could take. Every other failure counts as not
/// writable, because the cost of a wrong "yes" is a duplicated delivery.
///
/// See <https://www.sqlite.org/lang_transaction.html> (`BEGIN IMMEDIATE`) and
/// <https://www.sqlite.org/rescode.html> (result codes).
pub async fn database_accepts_writes(database: &Path) -> bool {
    use sqlx::Connection as _;
    if !database.exists() {
        return true;
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(database)
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::from_millis(500));
    // Keyed as the agent's monitor would key it (SDS3): with the daemon key
    // this process holds or loads, which a process inheriting its privileges
    // loads too. An encrypted file with no key to be had (inside an enclosing
    // sandbox) is not writable here.
    let options =
        match ah_local_db::daemon_db_key::keyed_sqlite_connect_options(database, options).await {
            Ok(options) => options,
            Err(error) => {
                tracing::debug!(
                    component = "ah-cli",
                    operation = "proxy_note",
                    database = %database.display(),
                    "the daemon database cannot be opened for writing here: {error}"
                );
                return false;
            }
        };
    let outcome = async {
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut connection).await?;
        // `BEGIN IMMEDIATE` alone succeeds on a connection SQLite opened
        // read-only; rewriting the header's `user_version` to its own value
        // is a page write, refused there with `SQLITE_READONLY`, and is rolled
        // back either way.
        let written = async {
            let version: i64 =
                sqlx::query_scalar("PRAGMA user_version").fetch_one(&mut connection).await?;
            sqlx::query(&format!("PRAGMA user_version = {version}"))
                .execute(&mut connection)
                .await?;
            Ok::<(), sqlx::Error>(())
        }
        .await;
        sqlx::query("ROLLBACK").execute(&mut connection).await?;
        written?;
        connection.close().await
    }
    .await;
    match outcome {
        Ok(()) => true,
        Err(sqlx::Error::Database(error)) => {
            // The primary result code is the low byte of an extended one.
            let primary =
                error.code().and_then(|code| code.parse::<i32>().ok()).map(|code| code & 0xff);
            const SQLITE_BUSY: i32 = 5;
            const SQLITE_LOCKED: i32 = 6;
            let writable = matches!(primary, Some(SQLITE_BUSY | SQLITE_LOCKED));
            tracing::debug!(
                component = "ah-cli",
                operation = "proxy_note",
                database = %database.display(),
                writable,
                "probed whether the daemon database is writable here: {error}"
            );
            writable
        }
        Err(error) => {
            tracing::debug!(
                component = "ah-cli",
                operation = "proxy_note",
                database = %database.display(),
                "the daemon database cannot be opened for writing here: {error}"
            );
            false
        }
    }
}

/// [`ah_notification_routing::open_session_queue`], as an `anyhow` result.
async fn open_session_queue(
    database: &Path,
    org_id: &str,
    session_id: &str,
) -> Result<SessionQueue> {
    // The endpoint's drains, claims and cursor moves are writes of the daemon
    // database; they go to the daemon that owns it, and are made here only when
    // it is unavailable (`specs/Agent-Notification-Channel.md` § "The daemon is
    // the single writer").
    Ok(
        match ah_notification_routing::open_session_queue(database, org_id, session_id).await? {
            SessionQueue::Found {
                queue,
                target,
                pool,
            } => SessionQueue::Found {
                queue: queue.with_forwarder(daemon_forwarder(database)),
                target,
                pool,
            },
            other => other,
        },
    )
}

/// The forwarder of this process's writes to `database` to its daemon.
fn daemon_forwarder(database: &Path) -> Arc<crate::queue_forwarder::DaemonQueueForwarder> {
    Arc::new(crate::queue_forwarder::DaemonQueueForwarder::for_database(
        database,
    ))
}

/// Everything one endpoint is scoped to, fixed when it is bound.
#[derive(Debug, Clone)]
pub struct NotificationDrainScope {
    /// The only session whose queue this endpoint drains.
    pub session_id: String,
    /// The organization the session is resolved within.
    pub org_id: String,
    /// The daemon database holding the session record and its queue.
    pub database: PathBuf,
    /// The reader whose cursor the endpoint advances.
    pub reader: DrainReader,
    /// The last claim this endpoint granted (`from`, `to`), the only one a
    /// release may undo, once.
    last_claim: Arc<Mutex<Option<(u64, u64)>>>,
    /// The last batch this endpoint showed: the only one a claim may take.
    last_peek: Arc<Mutex<Option<ShownBatch>>>,
    /// The change signals of the process that writes the session's queue,
    /// when this endpoint runs in it ([`Self::with_change_signals`]): then a
    /// monitor's wait is held here. A launcher's endpoint has none (the
    /// daemon writes the queue): on a hub whose queue is in PostgreSQL it
    /// holds the wait at the daemon as a forwarded read, and otherwise it
    /// refuses a wait, so its monitor polls.
    signals: Option<&'static ah_notification_routing::queue_signal::QueueSignals>,
    /// The store's pool, kept between requests by an endpoint with change
    /// signals. That endpoint runs in the process that writes the database,
    /// as the daemon's route does, so it holds the database open anyway and
    /// writes directly. A launcher's endpoint opens the database per request
    /// and holds nothing between them.
    kept_pool: Arc<tokio::sync::OnceCell<ah_notification_routing::QueuePool>>,
    /// How many monitor reads of the queue this endpoint answered.
    queue_reads: Arc<std::sync::atomic::AtomicU64>,
    /// The route to the daemon that owns the queue; `None` dials the running
    /// daemon of `database` (tests give an in-process one,
    /// [`Self::with_daemon_forwarder`]).
    forwarder: Option<Arc<dyn ah_notification_routing::QueueWriteForwarder>>,
}

/// A batch a peek showed: the reader's position it was read from, where it
/// starts, and its events' ids.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShownBatch {
    cursor: u64,
    start: u64,
    events: Vec<u64>,
}

impl NotificationDrainScope {
    /// The scope of an endpoint for `reader` of `session_id`'s queue, resolved
    /// within `org_id`, in `database`.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        org_id: impl Into<String>,
        database: impl Into<PathBuf>,
        reader: DrainReader,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            org_id: org_id.into(),
            database: database.into(),
            reader,
            last_claim: Arc::default(),
            last_peek: Arc::default(),
            signals: None,
            kept_pool: Arc::default(),
            queue_reads: Arc::default(),
            forwarder: None,
        }
    }

    /// The same scope, reaching its daemon through `forwarder`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_daemon_forwarder(
        mut self,
        forwarder: Arc<dyn ah_notification_routing::QueueWriteForwarder>,
    ) -> Self {
        self.forwarder = Some(forwarder);
        self
    }

    /// The route to the daemon that owns the queue.
    fn daemon_route(&self) -> Arc<dyn ah_notification_routing::QueueWriteForwarder> {
        match &self.forwarder {
            Some(forwarder) => Arc::clone(forwarder),
            None => daemon_forwarder(&self.database),
        }
    }

    /// The same scope, answering a monitor's wait on `signals`: for an
    /// endpoint that runs in the process writing the session's queue.
    #[must_use]
    pub fn with_change_signals(
        mut self,
        signals: &'static ah_notification_routing::queue_signal::QueueSignals,
    ) -> Self {
        self.signals = Some(signals);
        self
    }

    /// How many monitor reads of the queue this endpoint has answered.
    #[must_use]
    pub fn queue_reads(&self) -> u64 {
        self.queue_reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The same scope for another reader, with no claim of its own yet.
    #[must_use]
    pub fn with_reader(&self, reader: DrainReader) -> Self {
        Self::new(
            self.session_id.clone(),
            self.org_id.clone(),
            self.database.clone(),
            reader,
        )
    }

    /// Answer one request line.
    ///
    /// Infallible by design: every failure is a [`DrainResponse::Refused`],
    /// logged here on the trusted side, so the hook can log why it delivered
    /// nothing and still answer its agent with the no-op output.
    pub async fn answer(&self, line: &str) -> DrainResponse {
        let refuse = |reason: String| {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_drain",
                session_id = %self.session_id,
                "refused a notification drain request: {reason}"
            );
            DrainResponse::Refused { reason }
        };
        let request: DrainRequest = match serde_json::from_str(line.trim()) {
            Ok(request) => request,
            Err(error) => {
                return refuse(format!(
                    "the notification drain endpoint admits one JSON object per line, in the \
                     shape it documents, and this was not one: {error}"
                ));
            }
        };
        // The hook and the monitor are the stateless readers: their phases are
        // validated and answered by the code the daemon's session-queue route
        // runs too (`ah_notification_routing::session_reader`), so the two
        // routes cannot disagree.
        if let Some(stateless) = self.stateless_reader() {
            let phase = match session_reader::phase_of(stateless, &request) {
                Ok(phase) => phase,
                Err(reason) => return refuse(reason),
            };
            if matches!(phase, session_reader::ReaderPhase::Read(_)) {
                self.queue_reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let answered = async {
                let (queue, target, pool) = self.queue().await?;
                let presence = self.presence(pool);
                let daemon = self.queue_through_daemon().then(|| self.daemon_route());
                let waits = match (self.signals, &daemon) {
                    (Some(signals), _) => session_reader::ChangeWaits::Signals(signals),
                    // A hub whose queue is in PostgreSQL: the wait is held at
                    // the daemon, which sees every write to it.
                    (None, Some(daemon)) => session_reader::ChangeWaits::Daemon(daemon.as_ref()),
                    // A launcher does not see the daemon's writes to its
                    // file: a monitor's wait is refused here, and it polls.
                    (None, None) => session_reader::ChangeWaits::Refused,
                };
                session_reader::answer(
                    &session_reader::ScopedSessionQueue {
                        queue: &queue,
                        presence: &presence,
                        target: &target,
                        waits,
                    },
                    stateless,
                    phase,
                )
                .await
            }
            .await;
            if let Ok(DrainResponse::Drained {
                session_id,
                notices,
                remaining,
            }) = &answered
            {
                if !notices.is_empty() {
                    tracing::debug!(
                        component = "ah-cli",
                        operation = "notification_drain",
                        session_id = %session_id,
                        delivered = ?notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
                        remaining,
                        reader = self.reader.name(),
                        "drained a notification batch for the session's reader"
                    );
                }
            }
            return answered.unwrap_or_else(&refuse);
        }
        if request.protocol != PROTOCOL_VERSION {
            return refuse(format!(
                "this endpoint speaks protocol {PROTOCOL_VERSION} and the request announced {}",
                request.protocol
            ));
        }
        // A two-phase reader admits exactly its own phases, each with exactly
        // the positions that phase moves: a field another phase uses is
        // refused, not ignored.
        match (request.op, request.from, request.to, request.through) {
            (Some(DrainOp::Peek), None, None, None) => self.peek().await.unwrap_or_else(&refuse),
            (Some(DrainOp::Claim), Some(from), Some(to), None) => {
                self.claim(from, to).await.unwrap_or_else(&refuse)
            }
            (Some(DrainOp::Release), Some(from), Some(to), None) => {
                self.release(from, to).await.unwrap_or_else(&refuse)
            }
            _ => refuse(format!(
                "the {} reader's endpoint admits a peek, or a claim or release naming both \
                 positions",
                self.reader.name()
            )),
        }
    }

    /// The monitor presence rows behind `pool`, whose writes go to the daemon
    /// that owns the database (`specs/Agent-Notification-Channel.md` § "The
    /// daemon is the single writer").
    fn presence(&self, pool: ah_notification_routing::QueuePool) -> MonitorPresence {
        if self.queue_through_daemon() {
            return MonitorPresence::forward_only(self.daemon_route());
        }
        if self.signals.is_some() {
            // In the writing process, which owns the file (as the daemon's
            // route does): written directly.
            return MonitorPresence::new(pool);
        }
        MonitorPresence::new(pool).with_forwarder(daemon_forwarder(&self.database))
    }

    /// The stateless reader this endpoint serves, `None` for a two-phase one.
    fn stateless_reader(&self) -> Option<session_reader::StatelessReader<'static>> {
        match self.reader {
            DrainReader::Hook => Some(session_reader::StatelessReader::Drain {
                name: DrainReader::Hook.name(),
                floors: DrainReader::Hook.floors(),
                batch: DrainReader::Hook.batch(),
            }),
            DrainReader::Monitor => Some(session_reader::StatelessReader::Monitor),
            DrainReader::ProxyInject | DrainReader::TuiInject => None,
        }
    }
}

impl NotificationDrainScope {
    /// Whether this endpoint reaches the queue only through the daemon: it
    /// runs outside the daemon (a launcher's), on a hub whose queue is in
    /// PostgreSQL by its queue-location marker, or whose marker cannot be read
    /// (fail closed). The daemon database holds none of such a hub's queue
    /// (`specs/Agent-Notification-Channel.md` § "Readers use the PostgreSQL
    /// queue too").
    fn queue_through_daemon(&self) -> bool {
        self.signals.is_none()
            && !matches!(
                ah_notification_routing::queue_location::read(&self.database),
                Ok(ah_notification_routing::queue_location::QueueLocation::DaemonFile)
            )
    }

    /// The session's queue through the daemon ([`Self::queue_through_daemon`]):
    /// a forward-only queue (its reads are the forwarded `read` and `peek`),
    /// and the session resolved within the scope's organization through a
    /// forwarded read. With no daemon answering it refuses, and the reader
    /// retries; it never opens the daemon database.
    async fn daemon_session_queue(
        &self,
    ) -> Result<
        (
            AgentEventQueue,
            ah_notification_routing::ResolvedAgentSession,
            ah_notification_routing::QueuePool,
        ),
        String,
    > {
        use ah_notification_routing::{ReadLifecycle, SessionLifecycle};
        let forwarder = self.daemon_route();
        let answer = ah_notification_routing::forward_read(
            forwarder.as_ref(),
            &self.org_id,
            &self.session_id,
            // Past every event: the answer is the lifecycle, and no page.
            ah_notification_routing::EventId::MAX,
            None,
            std::time::Duration::ZERO,
        )
        .await
        .map_err(|error| format!("the session queue cannot be read through the daemon: {error}"))?
        .ok_or_else(|| {
            "the daemon does not answer, and this hub keeps the notification queue in \
             PostgreSQL, so this endpoint does not read the daemon database; retry"
                .to_string()
        })?;
        let lifecycle = match answer.lifecycle {
            ReadLifecycle::NoSuchSession => {
                return Err(format!(
                    "the session this endpoint is bound to is not recorded in organization {}",
                    self.org_id
                ));
            }
            ReadLifecycle::Live => SessionLifecycle::Live,
            ReadLifecycle::Ended => SessionLifecycle::Ended,
        };
        let target = ah_notification_routing::ResolvedAgentSession {
            session_id: self.session_id.clone(),
            org_id: self.org_id.clone(),
            status: String::new(),
            lifecycle,
        };
        // Never connected to: a forward-only queue's presence is forward-only
        // too (`Self::presence`), so nothing reads or writes through it.
        let unused = sqlx::sqlite::SqlitePoolOptions::new()
            .min_connections(0)
            .max_connections(1)
            .connect_lazy("sqlite::memory:")
            .map_err(|error| format!("could not make the endpoint's placeholder pool: {error}"))?;
        Ok((
            AgentEventQueue::forward_only(forwarder),
            target,
            ah_notification_routing::QueuePool::Sqlite(unused),
        ))
    }

    /// The session's queue, or why the endpoint cannot reach it.
    async fn queue(
        &self,
    ) -> Result<
        (
            AgentEventQueue,
            ah_notification_routing::ResolvedAgentSession,
            ah_notification_routing::QueuePool,
        ),
        String,
    > {
        if self.queue_through_daemon() {
            return self.daemon_session_queue().await;
        }
        let lookup = if self.signals.is_none() {
            open_session_queue(&self.database, &self.org_id, &self.session_id).await
        } else {
            // In the writing process: no forwarder to itself, and no reopen
            // (and migration pass) per request, which would delay every held
            // wait's renewal by the open.
            self.kept_session_queue().await
        };
        match lookup {
            Ok(SessionQueue::Found {
                queue,
                target,
                pool,
            }) => Ok((queue, target, pool)),
            Ok(SessionQueue::NoDatabase) => Err(format!(
                "the session database at {} does not exist",
                self.database.display()
            )),
            Ok(SessionQueue::NoSuchSession) => Err(format!(
                "the session this endpoint is bound to is not recorded in organization {}",
                self.org_id
            )),
            Err(error) => Err(format!("the session queue cannot be read: {error:#}")),
        }
    }

    /// The session's queue on the kept pool, opened (and migrated) by the
    /// first request that finds the session, then only resolved.
    async fn kept_session_queue(&self) -> Result<SessionQueue> {
        if let Some(pool) = self.kept_pool.get() {
            return Ok(ah_notification_routing::resolve_session_queue_in(
                pool.clone(),
                &self.org_id,
                &self.session_id,
            )
            .await?);
        }
        let lookup = ah_notification_routing::open_session_queue(
            &self.database,
            &self.org_id,
            &self.session_id,
        )
        .await?;
        if let SessionQueue::Found { pool, .. } = &lookup {
            // Two first requests may both open; the second pool is dropped.
            let _ = self.kept_pool.set(pool.clone());
        }
        Ok(lookup)
    }

    /// The next batch for this endpoint's reader, after what it and the
    /// session's own monitor have delivered, not consumed.
    async fn peek_batch(
        &self,
        queue: &AgentEventQueue,
        target: &ah_notification_routing::ResolvedAgentSession,
    ) -> Result<ah_notification_routing::ReaderPeek, String> {
        queue
            .peek_for_reader_above(
                &target.org_id,
                &target.session_id,
                self.reader.name(),
                self.reader.floors(),
                self.reader.batch(),
            )
            .await
            .map_err(|error| format!("the session queue cannot be read: {error}"))
    }

    async fn peek(&self) -> Result<DrainResponse, String> {
        let (queue, target, _) = self.queue().await?;
        let peek = self.peek_batch(&queue, &target).await?;
        if let Ok(mut last) = self.last_peek.lock() {
            *last = Some(ShownBatch {
                cursor: peek.cursor,
                start: peek.start,
                events: peek.events.iter().map(|event| event.id).collect(),
            });
        }
        Ok(DrainResponse::Peeked {
            session_id: target.session_id,
            cursor: peek.cursor,
            start: peek.start,
            notices: peek.events.iter().map(notice_of).collect(),
            remaining: peek.remaining,
        })
    }

    /// Take the batch the last peek showed (read from `from`), up to the
    /// event `to` in it.
    ///
    /// The claim is checked against what this endpoint actually showed, not
    /// a fresh read: the batch's start goes into the claim's transaction,
    /// which refuses it if the session's own monitor has delivered past that
    /// start since (`AgentEventQueue::claim_unless_monitor_attached`).
    async fn claim(&self, from: u64, to: u64) -> Result<DrainResponse, String> {
        let shown = self.last_peek.lock().ok().and_then(|last| last.clone());
        let Some(shown) = shown.filter(|shown| shown.events.contains(&to)) else {
            return Err(format!(
                "a claim may only take events of the batch a peek shows; event {to} is not in it"
            ));
        };
        if shown.cursor != from {
            return Ok(DrainResponse::Claimed {
                outcome: ClaimAnswer::Lost,
            });
        }
        let (queue, target, _) = self.queue().await?;
        // The monitor's delivery row is checked by the claim itself; every
        // other floor competes.
        let competing: Vec<&str> = self
            .reader
            .floors()
            .iter()
            .copied()
            .filter(|floor| *floor != ah_notification_routing::MONITOR_DELIVERED_READER)
            .collect();
        let outcome = queue
            .claim_unless_delivered_elsewhere(
                &target.org_id,
                &target.session_id,
                self.reader.name(),
                ah_notification_routing::BatchClaim {
                    expected: from,
                    start: shown.start,
                    to,
                    backstop: false,
                },
                &competing,
                chrono::Utc::now(),
            )
            .await
            .map_err(|error| format!("the claim failed: {error}"))?;
        let outcome = match outcome {
            ah_notification_routing::ClaimOutcome::Claimed => {
                if let Ok(mut last) = self.last_claim.lock() {
                    *last = Some((from, to));
                }
                ClaimAnswer::Claimed
            }
            ah_notification_routing::ClaimOutcome::Lost => ClaimAnswer::Lost,
            ah_notification_routing::ClaimOutcome::MonitorAttached => ClaimAnswer::MonitorAttached,
        };
        tracing::debug!(
            component = "ah-cli",
            operation = "notification_drain",
            session_id = %target.session_id,
            reader = self.reader.name(),
            from,
            to,
            ?outcome,
            "answered a claim"
        );
        Ok(DrainResponse::Claimed { outcome })
    }

    /// Give back the last claim this endpoint granted: move the position from
    /// `from` (where that claim left it) back to `to` (where it found it).
    async fn release(&self, from: u64, to: u64) -> Result<DrainResponse, String> {
        let granted = self.last_claim.lock().ok().and_then(|mut last| {
            if *last == Some((to, from)) {
                last.take()
            } else {
                None
            }
        });
        if granted.is_none() {
            return Err(format!(
                "a release may only undo the last claim this endpoint granted, once; \
                 {from} -> {to} is not it"
            ));
        }
        let (queue, target, _) = self.queue().await?;
        let released = queue
            .advance_reader_cursor(
                &target.org_id,
                &target.session_id,
                self.reader.name(),
                from,
                to,
            )
            .await
            .map_err(|error| format!("the release failed: {error}"))?;
        tracing::info!(
            component = "ah-cli",
            operation = "notification_drain",
            session_id = %target.session_id,
            reader = self.reader.name(),
            released,
            "gave back a claim its holder could not deliver"
        );
        Ok(DrainResponse::Released { released })
    }
}

/// The drain endpoint's behaviour on the shared capability-endpoint server
/// ([`crate::line_endpoint`]), which owns the private directory, the size and
/// time bounds, the serialized answers and the one-request-per-connection
/// rule.
impl crate::line_endpoint::LineAnswerer for NotificationDrainScope {
    type Response = DrainResponse;

    fn answer<'a>(
        &'a self,
        line: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Self::Response> + Send + 'a>> {
        Box::pin(NotificationDrainScope::answer(self, line))
    }
}

/// A bound, serving drain endpoint. Dropping it stops serving and removes the
/// socket together with its private directory.
#[cfg(unix)]
#[must_use = "dropping the endpoint closes the drain channel it was bound for"]
pub struct NotificationDrainEndpoint {
    inner: crate::line_endpoint::LineEndpoint,
    session_id: String,
    reader: DrainReader,
}

#[cfg(unix)]
impl NotificationDrainEndpoint {
    /// Bind an endpoint for `scope` and start serving it.
    ///
    /// # Errors
    ///
    /// Returns an error when the private directory cannot be allocated or the
    /// socket cannot be bound. A caller treats that as "no endpoint", not as a
    /// failed launch: the hook falls back to the database.
    pub fn bind(scope: NotificationDrainScope) -> Result<Self> {
        let session_id = scope.session_id.clone();
        let org_id = scope.org_id.clone();
        let database = scope.database.clone();
        let reader = scope.reader;
        let inner = crate::line_endpoint::LineEndpoint::bind(
            crate::line_endpoint::LineEndpointNames {
                operation: "notification_drain",
                directory_prefix: "drn-",
                socket_file: "drain.sock",
            },
            crate::line_endpoint::LineLimits {
                max_request_bytes: MAX_REQUEST_BYTES,
                read_deadline: REQUEST_READ_DEADLINE,
                max_connections: crate::line_endpoint::MAX_CONCURRENT_CONNECTIONS,
            },
            scope,
        )?;
        tracing::debug!(
            component = "ah-cli",
            operation = "notification_drain",
            socket = %inner.socket_path().display(),
            session_id = %session_id,
            org_id = %org_id,
            database = %database.display(),
            reader = reader.name(),
            "bound the session-scoped notification drain endpoint"
        );
        Ok(Self {
            inner,
            session_id,
            reader,
        })
    }

    /// The path a holder connects to.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.inner.socket_path()
    }

    /// The private directory the sandbox has to carry for the socket to be
    /// reachable inside it.
    #[must_use]
    pub fn socket_dir(&self) -> &Path {
        self.inner.socket_dir()
    }

    /// The reader the endpoint drains for.
    #[must_use]
    pub fn reader(&self) -> DrainReader {
        self.reader
    }

    /// The variables that hand this endpoint to a nested Agent Harbor launch
    /// (its reader's [`DrainReader::socket_env`] and
    /// [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]).
    #[must_use]
    pub fn handoff_environment(&self) -> [(&'static str, String); 2] {
        [
            (
                self.reader.socket_env(),
                self.socket_path().to_string_lossy().into_owned(),
            ),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, self.session_id.clone()),
        ]
    }
}

/// The socket of a drain endpoint an **enclosing launcher** bound outside the
/// sandbox this process runs in (`ah sandbox`; module docs, "Hosted by the
/// launcher that builds the sandbox"). Set together with
/// [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]; `ah agent start` reuses the endpoint
/// for a session of that id instead of binding one it could not serve, and
/// scrubs both names from the agent.
pub const ENV_NOTIFICATION_DRAIN_SOCKET: &str = "AH_NOTIFICATION_DRAIN_SOCKET";

/// The socket of a `proxy-inject` drain endpoint an enclosing launcher bound
/// outside the sandbox (M5): the transparent-capture proxy of a nested
/// `ah agent start` claims its response notes' events through it. Scoped by
/// [`ENV_NOTIFICATION_DRAIN_SESSION_ID`] like the hook's, and scrubbed from the
/// agent the same way.
pub const ENV_NOTIFICATION_PROXY_DRAIN_SOCKET: &str = "AH_NOTIFICATION_PROXY_DRAIN_SOCKET";

/// The socket of a monitor endpoint bound outside the sandbox (M5): the
/// session's own `ah agent notifications`, which runs in the sandbox with its agent
/// and is denied the database write, records its presence and its deliveries
/// through it. Scoped by [`ENV_NOTIFICATION_DRAIN_SESSION_ID`] like the others.
/// `ah sandbox` hands it down to a nested `ah agent start`, which scrubs it
/// and sets its own on the agent (the monitor reads it from the agent's
/// environment); `ah agent start`'s Linux local-sandbox arm sets the one it
/// binds.
pub const ENV_NOTIFICATION_MONITOR_SOCKET: &str = "AH_NOTIFICATION_MONITOR_SOCKET";

/// The socket of a `tui-inject` drain endpoint an enclosing launcher bound
/// outside the sandbox (M6), and the session every hand-off is scoped to.
/// Defined beside the wire protocol, because the recorder that reads the
/// first (`ah-tui`) does not depend on this crate.
pub use ah_notification_routing::drain_endpoint::{
    ENV_NOTIFICATION_DRAIN_SESSION_ID, ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
};

/// The environment form of `ah sandbox --session-id`: the session a sandbox's
/// workload is declared to run as. A name nothing exports ambiently, so its
/// presence is always a declaration — a sandbox job's request sets it, and
/// `ah sandbox --via-daemon --session-id` maps the flag into it. `ah sandbox`
/// removes it from the workload and exports the session as `AH_SESSION_ID`
/// instead.
pub const ENV_SANDBOX_SESSION_ID: &str = "AH_SANDBOX_SESSION_ID";

/// The drain endpoint an enclosing launcher handed this process for
/// `session_id`, if any: its socket, when [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]
/// names exactly `session_id` and the socket path is absolute. Reading
/// through `variable` keeps it testable without mutating the environment.
///
/// The pair is a hint, not an authority: the endpoint's scope is fixed on the
/// trusted side, so a forged pair can at most point a hook at an endpoint
/// that drains the session it was bound for.
pub fn inherited_endpoint(
    session_id: &str,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    inherited_endpoint_for(DrainReader::Hook, session_id, variable)
}

/// [`inherited_endpoint`] for any [`DrainReader`]'s hand-off variable.
pub fn inherited_endpoint_for(
    reader: DrainReader,
    session_id: &str,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let non_empty = |name: &str| {
        variable(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let scoped_to = non_empty(ENV_NOTIFICATION_DRAIN_SESSION_ID)?;
    let socket = PathBuf::from(non_empty(reader.socket_env())?);
    (scoped_to == session_id && socket.is_absolute()).then_some(socket)
}

/// The daemon's session-queue route for `reader` of this process's session
/// (`ah_notification_routing::session_reader`): the session listener
/// (`AH_DAEMON_SESSION_URL`) and the session's capability token
/// (`AH_SESSION_TOKEN`). `None` outside a session, or when the session has no
/// listener to reach (logged): a reader in an agent's sandbox then has no
/// route but its launch's endpoint, and never opens the daemon database
/// (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
/// item 9).
pub fn daemon_queue_route(
    reader: session_reader::DaemonQueueReader,
) -> Option<session_reader::DaemonQueueRoute> {
    match crate::history_cmd::client::session_credentials_from_env() {
        Ok(Some((base, token))) => Some(session_reader::DaemonQueueRoute::new(
            base,
            token.as_str(),
            reader,
        )),
        Ok(None) => None,
        Err(error) => {
            tracing::debug!(
                component = "ah-cli",
                operation = "notification_drain",
                reader = reader.segment(),
                "the daemon's session-queue route is not available here: {error:#}"
            );
            None
        }
    }
}

/// The scope `ah sandbox` binds a drain endpoint for, if any (module docs,
/// "Hosted by the launcher that builds the sandbox").
///
/// The session is the one the sandboxed workload is **declared** to run as —
/// `ah sandbox --session-id` ([`ENV_SANDBOX_SESSION_ID`] for a sandbox job's
/// request) — and never an ambient `AH_SESSION_ID`. An agent session's
/// bootstrap exports `AH_SESSION_ID` into everything it runs, so an ambient
/// value names the *enclosing* agent: hosting an endpoint for it would hand
/// any sandboxed workload a capability to drain that agent's queue. Without a
/// declared session there is no endpoint. Where the organization and the
/// database come from depends on who could have written the launcher's
/// environment:
///
///   * **An interactive launch**: the caller's own environment, the same
///     authority it holds outside the sandbox anyway — `org_flag`, else
///     `default_org` (`AH_TENANT_ID` or the default tenant); `database_flag`,
///     else `default_database` (the daemon database).
///   * **A daemon sandbox job** (the job id variable is set, which the server
///     inserts after the request's own variables): the environment is the
///     REST caller's, so neither is ever read from it. Both come only from the
///     flags the server writes into the launcher's argv from the
///     authenticated job — the tenant and the daemon's own database — and
///     without them there is no endpoint. The session the request names is
///     then resolved within the authenticated tenant only.
pub fn sandbox_drain_scope(
    variable: impl Fn(&str) -> Option<String>,
    session_flag: Option<&str>,
    org_flag: Option<&str>,
    database_flag: Option<&Path>,
    default_org: impl FnOnce() -> String,
    default_database: impl FnOnce() -> Option<PathBuf>,
) -> Option<NotificationDrainScope> {
    let non_empty = |value: Option<String>| {
        value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
    };
    let session_id = non_empty(session_flag.map(str::to_string))?;
    let org_flag = non_empty(org_flag.map(str::to_string));
    let database_flag = database_flag.filter(|path| path.is_absolute()).map(Path::to_path_buf);
    let job = non_empty(variable(ah_rest_server::sandbox_jobs::JOB_ID_ENV)).is_some();
    let (org_id, database) = if job {
        (org_flag?, database_flag?)
    } else {
        (
            org_flag.unwrap_or_else(default_org),
            database_flag.or_else(default_database)?,
        )
    };
    Some(NotificationDrainScope::new(
        session_id,
        org_id,
        database,
        DrainReader::Hook,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request names a protocol version and nothing else — and every key
    /// that could choose a queue is refused rather than ignored.
    ///
    /// Fails if the wire shape grows a field a holder of the endpoint could
    /// use to pick its own session, organization, database, reader or batch
    /// size, which is the one thing a session-scoped capability must not allow.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn the_wire_request_admits_no_field_that_chooses_a_queue() {
        let admitted: DrainRequest =
            serde_json::from_str(r#"{"protocol":1}"#).expect("the documented shape must parse");
        assert_eq!(admitted, DrainRequest::current());
        for forbidden in [
            r#"{"protocol":1,"session_id":"ses_other"}"#,
            r#"{"protocol":1,"session":"ses_other"}"#,
            r#"{"protocol":1,"org_id":"other"}"#,
            r#"{"protocol":1,"database":"/tmp/other.sqlite"}"#,
            r#"{"protocol":1,"reader":"monitor"}"#,
            r#"{"protocol":1,"max_events":1000}"#,
            r#"{"protocol":1,"op":"record_delivery","through":1,"session_id":"ses_other"}"#,
            r#"{"protocol":1,"op":"heartbeat","through":1,"reader":"proxy-inject"}"#,
            r#"{"protocol":1,"op":"withdraw","org_id":"other"}"#,
        ] {
            assert!(
                serde_json::from_str::<DrainRequest>(forbidden).is_err(),
                "a request must not be able to choose the queue it drains: {forbidden} parsed"
            );
        }
    }

    /// `database_accepts_writes` leaves no trace, in either journal mode: the
    /// database file is byte-for-byte what it was (its `user_version` and
    /// change counter included), no rollback journal is left behind, a WAL
    /// database's mode is kept, and the write lock is free the moment the
    /// probe returns — a writer with no busy timeout takes it at once.
    ///
    /// Fails if the probe commits its no-op write (the header's change
    /// counter moves, so the file differs), switches the journal mode, or
    /// returns while still holding SQLite's write lock (the daemon's next
    /// write would wait on `ah agent start`).
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_write_probe_changes_nothing_and_holds_no_lock() {
        use sqlx::Connection as _;
        for journal in ["DELETE", "WAL"] {
            let scratch = tempfile::tempdir().expect("tempdir");
            let database = scratch.path().join("daemon.sqlite");
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&database)
                .create_if_missing(true);
            let mut setup =
                sqlx::SqliteConnection::connect_with(&options).await.expect("create a database");
            for statement in [
                format!("PRAGMA journal_mode = {journal}"),
                "CREATE TABLE t (x INTEGER)".to_string(),
                "INSERT INTO t VALUES (1)".to_string(),
                "PRAGMA user_version = 7".to_string(),
            ] {
                sqlx::query(&statement).execute(&mut setup).await.expect("set up");
            }
            if journal == "WAL" {
                // Fold the WAL into the main file so its bytes are final.
                sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                    .execute(&mut setup)
                    .await
                    .expect("checkpoint");
            }
            setup.close().await.expect("close");
            let before = std::fs::read(&database).expect("read the database");

            assert!(
                database_accepts_writes(&database).await,
                "{journal}: writable"
            );

            let mut writer = sqlx::SqliteConnection::connect_with(
                &sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&database)
                    .busy_timeout(std::time::Duration::ZERO),
            )
            .await
            .expect("open a writer");
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut writer)
                .await
                .unwrap_or_else(|error| panic!("{journal}: the probe left the lock held: {error}"));
            sqlx::query("ROLLBACK").execute(&mut writer).await.expect("rollback");
            let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut writer)
                .await
                .expect("journal mode");
            assert_eq!(
                mode.to_ascii_uppercase(),
                journal,
                "the journal mode is kept"
            );
            let version: i64 = sqlx::query_scalar("PRAGMA user_version")
                .fetch_one(&mut writer)
                .await
                .expect("user_version");
            assert_eq!(version, 7, "{journal}: user_version unchanged");
            writer.close().await.expect("close");
            // Compared as a whole, not printed: a page dump is no diagnostic.
            assert!(
                std::fs::read(&database).expect("read the database") == before,
                "{journal}: the probe changed the database file"
            );
            assert!(
                !scratch.path().join("daemon.sqlite-journal").exists(),
                "{journal}: no rollback journal is left behind"
            );
        }
    }

    /// `database_accepts_writes` answers "no" for a database this process may
    /// only read — as a nested launch inside a static sandbox that declared no
    /// session sees the daemon database — and "yes" for one it may write, or
    /// one that does not exist yet.
    ///
    /// Fails if the probe answers "yes" for a read-only database: `ah agent
    /// start` would then hand a note to a session whose monitor can record
    /// nothing, and the note would deliver every event that monitor streams.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_write_probe_tells_a_read_only_database_from_a_writable_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().expect("tempdir");
        let database = scratch.path().join("daemon.sqlite");
        assert!(
            database_accepts_writes(&database).await,
            "a missing database denies nothing yet"
        );
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&database)
                    .create_if_missing(true),
            )
            .await
            .expect("create a database");
        sqlx::query("CREATE TABLE t (x INTEGER)").execute(&pool).await.expect("a table");
        pool.close().await;
        assert!(database_accepts_writes(&database).await, "writable");
        std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o444))
            .expect("make the database read-only");
        if std::fs::OpenOptions::new().write(true).open(&database).is_ok() {
            // A process that ignores file modes (root) cannot see the denial
            // this test is about; there is nothing to assert.
            return;
        }
        assert!(
            !database_accepts_writes(&database).await,
            "a database this process may only read is not writable"
        );
    }

    fn lookup<'a>(variables: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }
    }

    /// `ah sandbox`'s scope: the workload's session, and an organization and
    /// database from the caller's own environment interactively — but for a
    /// daemon sandbox job, whose environment is the REST caller's request,
    /// only from the flags the server writes into the launcher's argv.
    ///
    /// Fails if a sandbox job's request variables (`AH_TENANT_ID`,
    /// `AH_DAEMON_DB_PATH`, read here through the defaults) can choose the
    /// organization or the database an endpoint drains, which would let a REST
    /// caller drain another tenant's session or point the endpoint at an
    /// arbitrary file; or if an ambient `AH_SESSION_ID` — the enclosing
    /// agent's — becomes the drained session without a declaration.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn a_sandbox_job_never_takes_its_drain_scope_from_the_request_environment() {
        let job = ah_rest_server::sandbox_jobs::JOB_ID_ENV;
        let request_org = || "org-from-request".to_string();
        // Absolute on every platform (`ah_test_paths::platform_absolute`):
        // the scope takes only an absolute database.
        let request_database = ah_test_paths::platform_absolute("/request/chosen.sqlite");
        let server_database = ah_test_paths::platform_absolute("/srv/ah/daemon.sqlite");
        let request_db = || Some(PathBuf::from(&request_database));

        // Interactive, with a declared session: the caller's own environment
        // is its own authority for the organization and the database.
        let interactive = sandbox_drain_scope(
            lookup(&[]),
            Some("ses-1"),
            None,
            None,
            request_org,
            request_db,
        )
        .expect("an interactive launch with a declared session binds an endpoint");
        assert_eq!(interactive.session_id, "ses-1");
        assert_eq!(interactive.org_id, "org-from-request");
        assert_eq!(interactive.database, PathBuf::from(&request_database));

        // An ambient `AH_SESSION_ID` (the enclosing agent's) is never a
        // declaration, interactively or in a job.
        for variables in [
            &[("AH_SESSION_ID", "ses-enclosing")][..],
            &[("AH_SESSION_ID", "ses-enclosing"), (job, "sbj_1")][..],
        ] {
            assert!(
                sandbox_drain_scope(
                    lookup(variables),
                    None,
                    Some("tenant-authenticated"),
                    Some(Path::new(&server_database)),
                    request_org,
                    request_db,
                )
                .is_none(),
                "an ambient AH_SESSION_ID must not be handed into a sandbox as a drain \
                 capability: {variables:?}"
            );
        }

        // A job without the server's flags: no endpoint, never the env.
        assert!(
            sandbox_drain_scope(
                lookup(&[(job, "sbj_1")]),
                Some("ses-1"),
                None,
                None,
                request_org,
                request_db,
            )
            .is_none(),
            "a sandbox job must not fall back to its request environment for the scope"
        );

        // A job with the server's flags: exactly those.
        let scoped = sandbox_drain_scope(
            lookup(&[(job, "sbj_1")]),
            Some("ses-1"),
            Some("tenant-authenticated"),
            Some(Path::new(&server_database)),
            request_org,
            request_db,
        )
        .expect("a job with the server's scope binds an endpoint");
        assert_eq!(scoped.org_id, "tenant-authenticated");
        assert_eq!(scoped.database, PathBuf::from(&server_database));
        assert!(
            sandbox_drain_scope(
                lookup(&[(job, "sbj_1")]),
                Some("ses-1"),
                Some("tenant-authenticated"),
                Some(Path::new("relative.sqlite")),
                request_org,
                request_db,
            )
            .is_none(),
            "a relative database is not a scope"
        );
        // A rooted path without a drive is relative on Windows.
        #[cfg(windows)]
        assert!(
            sandbox_drain_scope(
                lookup(&[(job, "sbj_1")]),
                Some("ses-1"),
                Some("tenant-authenticated"),
                Some(Path::new("/srv/ah/daemon.sqlite")),
                request_org,
                request_db,
            )
            .is_none(),
            "a drive-relative database is not a scope"
        );
    }

    /// A nested launch reuses a handed-down endpoint only for exactly the
    /// session it is scoped to, and only at an absolute path.
    ///
    /// Fails if `ah agent start` would bind its hook to an endpoint scoped to
    /// a different session — which would deliver that session's events into
    /// this agent.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn an_inherited_endpoint_is_reused_only_for_its_own_session() {
        let socket = ah_test_paths::platform_absolute("/run/user/1/ah/drn-x/drain.sock");
        let handed = [
            (ENV_NOTIFICATION_DRAIN_SOCKET, socket.as_str()),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
        ];
        assert_eq!(
            inherited_endpoint("ses-1", lookup(&handed)),
            Some(PathBuf::from(&socket))
        );
        assert_eq!(inherited_endpoint("ses-2", lookup(&handed)), None);
        assert_eq!(
            inherited_endpoint(
                "ses-1",
                lookup(&[
                    (ENV_NOTIFICATION_DRAIN_SOCKET, "drain.sock"),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
                ])
            ),
            None,
            "a relative socket path is not reused"
        );
        // A rooted path without a drive is relative on Windows.
        #[cfg(windows)]
        assert_eq!(
            inherited_endpoint(
                "ses-1",
                lookup(&[
                    (
                        ENV_NOTIFICATION_DRAIN_SOCKET,
                        "/run/user/1/ah/drn-x/drain.sock"
                    ),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
                ])
            ),
            None,
            "a drive-relative socket path is not reused"
        );
        let unscoped = ah_test_paths::platform_absolute("/run/x/drain.sock");
        assert_eq!(
            inherited_endpoint(
                "ses-1",
                lookup(&[(ENV_NOTIFICATION_DRAIN_SOCKET, unscoped.as_str())])
            ),
            None,
            "an endpoint that names no session is not reused"
        );
    }

    /// Each reader's endpoint is handed down under its own variable: the
    /// proxy note's (M5) is never mistaken for the hook's, or the reverse.
    ///
    /// Fails if the two readers share a hand-off variable, which would point a
    /// nested hook at the note's reader or the note at the hook's.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn each_reader_is_handed_its_own_endpoint() {
        let proxy = ah_test_paths::platform_absolute("/run/x/proxy.sock");
        let handed = [
            (ENV_NOTIFICATION_PROXY_DRAIN_SOCKET, proxy.as_str()),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
        ];
        assert_eq!(
            inherited_endpoint_for(DrainReader::ProxyInject, "ses-1", lookup(&handed)),
            Some(PathBuf::from(&proxy))
        );
        assert_eq!(
            inherited_endpoint("ses-1", lookup(&handed)),
            None,
            "the note's endpoint is not the hook's"
        );
        assert_eq!(DrainReader::Hook.name(), HOOK_READER);
        assert_eq!(DrainReader::ProxyInject.name(), PROXY_INJECT_READER);
        assert_eq!(DrainReader::Monitor.name(), MONITOR_READER);
        assert_eq!(DrainReader::TuiInject.name(), TUI_INJECT_READER);
        let variables: std::collections::BTreeSet<_> = [
            DrainReader::Hook,
            DrainReader::ProxyInject,
            DrainReader::Monitor,
            DrainReader::TuiInject,
        ]
        .map(DrainReader::socket_env)
        .into_iter()
        .collect();
        assert_eq!(
            variables.len(),
            4,
            "each reader has its own hand-off variable"
        );
        let monitor_socket = ah_test_paths::platform_absolute("/run/x/monitor.sock");
        let monitor = [
            (ENV_NOTIFICATION_MONITOR_SOCKET, monitor_socket.as_str()),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
        ];
        assert_eq!(
            inherited_endpoint_for(DrainReader::Monitor, "ses-1", lookup(&monitor)),
            Some(PathBuf::from(&monitor_socket))
        );
        assert_eq!(
            inherited_endpoint_for(DrainReader::ProxyInject, "ses-1", lookup(&monitor)),
            None,
            "the monitor's endpoint is not the note's"
        );
        let tui_socket = ah_test_paths::platform_absolute("/run/x/tui.sock");
        let tui = [
            (ENV_NOTIFICATION_TUI_DRAIN_SOCKET, tui_socket.as_str()),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
        ];
        assert_eq!(
            inherited_endpoint_for(DrainReader::TuiInject, "ses-1", lookup(&tui)),
            Some(PathBuf::from(&tui_socket))
        );
        assert_eq!(
            inherited_endpoint_for(DrainReader::ProxyInject, "ses-1", lookup(&tui)),
            None,
            "TUI injection's endpoint is not the note's"
        );
        assert_eq!(
            inherited_endpoint_for(DrainReader::TuiInject, "ses-2", lookup(&tui)),
            None,
            "an endpoint scoped to another session is never used"
        );
    }

    /// A real, migrated daemon database with one recorded session.
    async fn database_with_session(org: &str, session: &str) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("scratch directory");
        let database = directory.path().join("daemon.sqlite");
        let url = format!("sqlite:{}", database.display());
        drop(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("migrate the local database"),
        );
        let store = ah_notification_routing::NotificationStore::open_at_url(&url)
            .await
            .expect("migrate notifications");
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(session)
            .bind("running")
            .bind("2026-11-08T00:00:00Z")
            .bind(org)
            .execute(store.pool())
            .await
            .expect("record the session");
        (directory, database)
    }

    /// The drain endpoint and the hook, which share `open_session_queue`, hand
    /// the readers' drains, claims and cursor moves to the daemon that owns the
    /// database, and so does the monitor presence the endpoint records
    /// (`specs/Agent-Notification-Channel.md` § "The daemon is the single
    /// writer").
    ///
    /// Fails if either call site stops attaching the daemon forwarder: the
    /// endpoint would then hold the daemon database's write lock itself on every
    /// drain and heartbeat, which is what the single-writer rule removes.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_drain_endpoints_queue_and_presence_hand_their_writes_to_the_daemon() {
        let (_directory, database) = database_with_session("org-wiring", "ses-wiring").await;

        match open_session_queue(&database, "org-wiring", "ses-wiring").await.expect("opens") {
            SessionQueue::Found { queue, .. } => assert!(queue.has_forwarder()),
            _ => panic!("the recorded session was not found"),
        }

        let scope =
            NotificationDrainScope::new("ses-wiring", "org-wiring", database, DrainReader::Monitor);
        let (_queue, _target, pool) = scope.queue().await.expect("the queue opens");
        assert!(scope.presence(pool).has_forwarder());
    }
}

/// A launcher's drain endpoint on a hub whose queue is in PostgreSQL serves
/// from the daemon, never the daemon database
/// (`specs/Agent-Notification-Channel.md` § "Readers use the PostgreSQL queue
/// too", § "The forwarded read"; FHA-M4).
///
/// The daemon side is the real hub writer on a real PostgreSQL (`DATABASE_URL`,
/// the cluster `scripts/with-ephemeral-postgres.sh` starts; the test refuses to
/// pass without it), and the endpoint is the real scope. The one stand-in is
/// the transport, `InProcess`, for the reason its module gives. The
/// `sessions` table is `ah-local-db`'s; the test creates the columns the
/// session resolver reads.
#[cfg(test)]
mod postgres_hub_endpoint_tests {
    use super::*;
    use crate::daemon::queue_writer::DaemonQueueWriter;
    use crate::daemon::queue_writer::test_support::{CountingReads, InProcess};
    use ah_notification_routing::{
        AdmissionAllowlist, AdmissionClass, EventSeverity, NewEvent, NotificationStore,
    };
    use std::time::Duration;
    const ORG: &str = crate::daemon::queue_writer::test_support::DEFAULT_ORG;
    const SESSION: &str = "ses_endpoint";

    /// A hub with `SESSION` running and three events in its queue: the hub
    /// writer, the appending queue, and a state directory holding the hub's
    /// marker beside the daemon database path.
    async fn hub() -> (
        Arc<DaemonQueueWriter>,
        AgentEventQueue,
        tempfile::TempDir,
        std::path::PathBuf,
    ) {
        let hub = crate::daemon::queue_writer::test_support::postgres_hub_with_session(
            SESSION, "running",
        )
        .await;
        let store = NotificationStore::open_postgres_hub(&hub).await.expect("hub store");
        let feed = ah_local_db::Database::open_single_owner_postgres(
            &hub,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the hub's database");
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&daemon_db, "hub-test")
            .expect("the hub's marker");
        let writer = DaemonQueueWriter::for_hub(&daemon_db, store.queue_pool(), feed);
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(
            ah_notification_routing::session_finished_kind(),
            AdmissionClass::SpawnedSessionProgress,
        );
        let queue = AgentEventQueue::new(store.queue_pool(), allowlist);
        for n in 0..3 {
            append(&queue, &format!("e{n}")).await;
        }
        (writer, queue, dir, daemon_db)
    }

    async fn append(queue: &AgentEventQueue, summary: &str) -> u64 {
        queue
            .append(
                ORG,
                SESSION,
                NewEvent::substrate(
                    ah_notification_routing::session_finished_kind(),
                    EventSeverity::Info,
                    "executor:test",
                    summary.to_string(),
                ),
            )
            .await
            .expect("append")
            .id
    }

    /// The session's own monitor's endpoint, bound by a launcher on the hub.
    fn monitor_endpoint(
        daemon_db: &std::path::Path,
        forwarder: Arc<dyn ah_notification_routing::QueueWriteForwarder>,
    ) -> NotificationDrainScope {
        NotificationDrainScope::new(SESSION, ORG, daemon_db, DrainReader::Monitor)
            .with_daemon_forwarder(forwarder)
    }

    /// The endpoint resolves its session through the daemon without reading
    /// the session's events (ra-cli-start's review of the readers, item 2):
    /// every forwarded read it makes for a heartbeat carries none.
    #[tokio::test]
    async fn a_launcher_endpoint_resolves_its_session_without_reading_events() {
        let (writer, _queue, _dir, daemon_db) = hub().await;
        let counting = Arc::new(CountingReads::of(InProcess::of(writer, &daemon_db)));
        let endpoint = monitor_endpoint(&daemon_db, Arc::clone(&counting) as _);
        let answer = endpoint.answer(r#"{"protocol":1,"op":"heartbeat","through":3}"#).await;
        assert_eq!(answer, DrainResponse::Acknowledged);
        let reads = counting.events_per_read();
        assert!(
            !reads.is_empty() && reads.iter().all(|events| *events == 0),
            "the session holds three events; the reads carried {reads:?}"
        );
    }

    /// A sandboxed monitor's wait at its launcher's endpoint on the hub is
    /// held at the daemon (ra-cli-start's review of the readers, item 3): an
    /// idle session holds it to its bound, answered unchanged, with no event
    /// read, and a write ends it at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_monitor_wait_at_a_launcher_endpoint_on_a_postgres_hub_is_held() {
        let (writer, queue, _dir, daemon_db) = hub().await;
        let counting = Arc::new(CountingReads::of(InProcess::of(writer, &daemon_db)));
        let endpoint = monitor_endpoint(&daemon_db, Arc::clone(&counting) as _);
        let wait = |version: u64, max: Duration| {
            serde_json::to_string(&DrainRequest::wait(3, version, max)).expect("encode")
        };

        // The version the monitor starts from is older than the daemon's.
        let version = match endpoint.answer(&wait(0, Duration::from_secs(8))).await {
            DrainResponse::Waited {
                changed: true,
                version,
            } => version,
            other => panic!("a wait from an old version is answered changed: {other:?}"),
        };

        // Idle: held to its bound, unchanged.
        let started = std::time::Instant::now();
        let idle = endpoint.answer(&wait(version, Duration::from_secs(3))).await;
        assert_eq!(
            idle,
            DrainResponse::Waited {
                changed: false,
                version
            },
            "an idle wait is held and answered unchanged"
        );
        assert!(
            started.elapsed() >= Duration::from_secs(3),
            "held {:?}",
            started.elapsed()
        );
        assert_eq!(endpoint.queue_reads(), 0, "the monitor read nothing");

        // A write ends a held wait at once.
        let woken = std::time::Instant::now();
        let writing = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            append(&queue, "wake").await
        });
        let answer = endpoint.answer(&wait(version, Duration::from_secs(8))).await;
        writing.await.expect("join");
        assert!(
            matches!(answer, DrainResponse::Waited { changed: true, .. }),
            "{answer:?}"
        );
        assert!(
            woken.elapsed() < Duration::from_secs(3),
            "woken after {:?}",
            woken.elapsed()
        );
        let reads = counting.events_per_read();
        assert!(reads.iter().all(|events| *events == 0), "{reads:?}");
    }

    /// A wait at the endpoint when its process already holds its share of
    /// held reads (`READ_MAX_WAITS_PER_PEER`) is answered unchanged, not as a
    /// change, and no faster than the monitor's poll interval
    /// (ra-cli-start's review of the readers, 3a): before, it came back
    /// "changed" at once, and its monitor read and waited again in a loop
    /// bound only by the round trip.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wait_past_the_peers_share_is_not_a_change_and_not_a_loop() {
        let (writer, _queue, _dir, daemon_db) = hub().await;
        // The launcher's other waits: its share, held on this session.
        let peer = || InProcess::of(Arc::clone(&writer), &daemon_db);
        let version = ah_notification_routing::forward_read(
            &peer(),
            ORG,
            SESSION,
            ah_notification_routing::EventId::MAX,
            None,
            Duration::ZERO,
        )
        .await
        .expect("read")
        .expect("served")
        .version;
        let held: Vec<_> = (0..ah_notification_routing::READ_MAX_WAITS_PER_PEER)
            .map(|_| {
                let forwarder = peer();
                tokio::spawn(async move {
                    ah_notification_routing::forward_read(
                        &forwarder,
                        ORG,
                        SESSION,
                        ah_notification_routing::EventId::MAX,
                        Some(version),
                        Duration::from_secs(5),
                    )
                    .await
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(300)).await;

        // The monitor's waits at the endpoint, from the same process, for 1 s.
        let counting = Arc::new(CountingReads::of(peer()));
        let endpoint = monitor_endpoint(&daemon_db, Arc::clone(&counting) as _);
        let request =
            serde_json::to_string(&DrainRequest::wait(3, version, Duration::from_secs(8)))
                .expect("encode");
        let started = std::time::Instant::now();
        let mut answers = 0usize;
        while started.elapsed() < Duration::from_secs(1) {
            let answer = endpoint.answer(&request).await;
            assert_eq!(
                answer,
                DrainResponse::Waited {
                    changed: false,
                    version
                },
                "a wait the daemon could not hold is not a change"
            );
            answers += 1;
        }
        let reads = counting.events_per_read();
        assert!(
            answers <= 5,
            "{answers} waits answered in 1 s: the monitor polls, it does not loop"
        );
        assert!(reads.iter().all(|events| *events == 0), "{reads:?}");
        for task in held {
            task.abort();
        }
    }

    #[tokio::test]
    async fn a_launcher_endpoint_on_a_postgres_hub_serves_from_the_daemon() {
        let (writer, _queue, dir, daemon_db) = hub().await;

        // An injection reader peeks through the daemon. First: a peek
        // consumes nothing, and `tui-inject` skips what the hook delivered
        // into the same agent (`TUI_INJECT_FLOORS`), so after the hook's drain
        // it would rightly see nothing.
        let inject = NotificationDrainScope::new(SESSION, ORG, &daemon_db, DrainReader::TuiInject)
            .with_daemon_forwarder(Arc::new(InProcess::of(Arc::clone(&writer), &daemon_db)));
        match inject.answer(r#"{"protocol":1,"op":"peek"}"#).await {
            DrainResponse::Peeked { notices, .. } => {
                assert_eq!(
                    notices.iter().map(|n| n.id).collect::<Vec<_>>(),
                    vec![1, 2, 3]
                );
            }
            other => panic!("the injection reader's peek is served from the daemon: {other:?}"),
        }

        // The hook drains through the daemon.
        let hook = NotificationDrainScope::new(SESSION, ORG, &daemon_db, DrainReader::Hook)
            .with_daemon_forwarder(Arc::new(InProcess::of(Arc::clone(&writer), &daemon_db)));
        match hook.answer(r#"{"protocol":1}"#).await {
            DrainResponse::Drained { notices, .. } => {
                assert_eq!(
                    notices.iter().map(|n| n.id).collect::<Vec<_>>(),
                    vec![1, 2, 3]
                );
            }
            other => panic!("the hook's drain is served from the daemon: {other:?}"),
        }
        match hook.answer(r#"{"protocol":1}"#).await {
            DrainResponse::Drained { notices, .. } => assert!(notices.is_empty(), "never twice"),
            other => panic!("{other:?}"),
        }

        assert!(
            !daemon_db.exists(),
            "the endpoint created {}",
            daemon_db.display()
        );
        let files: Vec<_> = std::fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(files, vec![std::ffi::OsString::from("queue-location")]);
    }

    /// A recorder's TUI injection on the hub (the claimer the recorder builds,
    /// its database route plus the daemon forwarder) peeks and claims the
    /// session's events through the daemon, and never opens or creates
    /// `daemon.sqlite`, which holds no queue there.
    #[tokio::test]
    async fn a_tui_injection_on_a_postgres_hub_claims_through_the_daemon() {
        use ah_notification_routing::{
            InjectionClaim, InjectionClaimer, InjectionReader, InjectionRoute,
        };
        let (writer, _queue, _dir, daemon_db) = hub().await;
        let claimer = InjectionClaimer::new(
            InjectionReader {
                reader: ah_domain_types::tui_inject::TUI_INJECT_READER,
                floors: &ah_domain_types::notification_readers::TUI_INJECT_FLOORS,
                batch: 10,
                backstop: false,
            },
            InjectionRoute::Database {
                database: daemon_db.clone(),
                org_id: ORG.to_string(),
                session_id: SESSION.to_string(),
            },
        )
        .with_forwarder(Arc::new(InProcess::of(writer, &daemon_db)));
        let batch = claimer
            .peek()
            .await
            .expect("the peek is answered")
            .expect("the session's three events wait");
        assert_eq!(
            batch.notices.iter().map(|notice| notice.summary.as_str()).collect::<Vec<_>>(),
            ["e0", "e1", "e2"]
        );
        assert_eq!(claimer.claim(&batch).await, InjectionClaim::Claimed);
        assert_eq!(
            claimer.peek().await.expect("the second peek is answered"),
            None,
            "the claim moved the reader past the batch, in the hub's queue"
        );
        assert!(
            !daemon_db.exists(),
            "the injection created daemon.sqlite on a PostgreSQL hub"
        );
    }
}
