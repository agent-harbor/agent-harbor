// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's half of "the daemon is the single writer" for the agent
//! notification channel (`specs/Agent-Notification-Channel.md` § "The daemon is
//! the single writer").
//!
//! A viewer (`ah` launcher, recorder, reviewer) sends a
//! `ah_notification_routing::QueueWriteRequest` over the control socket
//! (`crate::queue_forwarder`); this module performs it on the daemon's own
//! database. The daemon:
//!
//! - checks the request names **its** database, so a viewer publishing into a
//!   supervisor's other file is told to write it itself rather than having the
//!   daemon write a file it does not own;
//! - arms the same producers as a publishing process
//!   ([`crate::session_progress::publisher_allowlist`]) and applies admission
//!   and the reserved-source rule again, because a viewer's claim that an event
//!   is admitted is not evidence;
//! - opens the notification store and the workspace feed lazily, on the first
//!   request, so a daemon nobody publishes through holds no extra descriptors
//!   (`daemon::nofile`).
//!
//! It tolerates a pinned viewer that still writes the file directly: that
//! viewer's writes and this module's are ordinary SQLite writers of one WAL
//! file, serialised by SQLite's lock with the busy handler both pools carry.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_notification_routing::{
    AgentEventQueue, DAEMON_WRITE_BUDGET, NotificationStore, QUEUE_WRITE_PROTOCOL_VERSION,
    QueueWrite, QueueWriteReply, QueueWriteRequest, READ_MAX_WAIT, READ_MAX_WAITS_PER_PEER,
    RefusalKind, execute_queue_read, execute_queue_write,
};
use tokio::sync::OnceCell;
use tracing::{debug, warn};

/// What the daemon opens to perform queue writes.
struct Opened {
    queue: AgentEventQueue,
    /// The workspace feed, for [`QueueWrite::MirrorToFeed`].
    feed: ah_local_db::Database,
}

/// Performs viewers' queue writes on the daemon's database.
pub struct DaemonQueueWriter {
    /// The daemon's database, absolute.
    database: PathBuf,
    opened: OnceCell<Opened>,
    /// A hub whose queue is in PostgreSQL ([`Self::for_hub`]): no refusal it
    /// answers may send the viewer to the file ([`hub_refusal`]).
    hub: bool,
    /// How many forwarded-read waits each peer process holds now
    /// ([`READ_MAX_WAITS_PER_PEER`]), keyed by its pid (`None` where the
    /// kernel could not say, all such peers sharing one budget).
    read_waits: std::sync::Mutex<std::collections::HashMap<Option<i32>, usize>>,
}

/// One held forwarded-read wait of a peer, released when dropped.
struct HeldWait<'a> {
    waits: &'a std::sync::Mutex<std::collections::HashMap<Option<i32>, usize>>,
    peer: Option<i32>,
}

impl Drop for HeldWait<'_> {
    fn drop(&mut self) {
        let mut waits = self.waits.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(count) = waits.get_mut(&self.peer) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                waits.remove(&self.peer);
            }
        }
    }
}

impl DaemonQueueWriter {
    /// A writer for the daemon whose database is `database`.
    #[must_use]
    pub fn new(database: &Path) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            opened: OnceCell::new(),
            hub: false,
            read_waits: Default::default(),
        })
    }

    /// A writer for a hub whose queue and workspace feed are in its PostgreSQL
    /// database (the single-owner PostgreSQL mode; FHA-M4,
    /// `specs/Durable-Execution-State-and-HA.md` § 10, FHA-AREQ3).
    ///
    /// Viewers on the hub's machine still name the daemon's database path in
    /// their requests, and that path is still how the daemon recognises a
    /// request meant for it. What it writes is `queue` (the notification
    /// store's [`ah_notification_routing::NotificationStore::queue_pool`]) and
    /// `feed` (the hub's own database): the SQLite file at `database` holds
    /// neither in this mode, and a write performed there would be read by
    /// nobody. Nothing is opened lazily; both are the server's.
    ///
    /// For the same reason this writer never answers a refusal that tells the
    /// viewer to write the file itself
    /// ([`RefusalKind::falls_back_to_direct_write`]): each becomes
    /// [`RefusalKind::Failed`], naming the refusal it replaces, so the viewer
    /// reports the lost write instead of making it where nothing reads it
    /// (`specs/Agent-Notification-Channel.md` § "The daemon is the single
    /// writer", "On a hub whose queue is in PostgreSQL").
    #[must_use]
    pub fn for_hub(
        database: &Path,
        queue: ah_notification_routing::QueuePool,
        feed: ah_local_db::Database,
    ) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            opened: OnceCell::new_with(Some(Opened {
                queue: AgentEventQueue::new(queue, crate::session_progress::publisher_allowlist()),
                feed,
            })),
            hub: true,
            read_waits: Default::default(),
        })
    }

    /// A writer for a hub in the single-owner PostgreSQL mode whose queue is
    /// not open (a daemon started without its REST server, which opens the
    /// store): it answers every write [`RefusalKind::Failed`], never
    /// [`RefusalKind::Unavailable`], which would send the viewer to the
    /// per-host file that holds no queue on such a hub
    /// (`specs/Agent-Notification-Channel.md` § "The daemon is the single
    /// writer", "On a hub whose queue is in PostgreSQL").
    #[must_use]
    pub fn for_hub_without_queue(database: &Path) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            opened: OnceCell::new(),
            hub: true,
            read_waits: Default::default(),
        })
    }

    /// The closure the control socket carries: JSON request in, JSON
    /// [`QueueWriteReply`] out. Every failure is a refusal inside the reply, so
    /// the `Err` side (a daemon that cannot answer at all) is never used.
    #[must_use]
    pub fn into_control_writer(self: Arc<Self>) -> ah_server::rpc::server::QueueWriter {
        Arc::new(move |payload: Vec<u8>, peer: Option<i32>| {
            let writer = self.clone();
            Box::pin(async move {
                let reply = writer.perform_within_budget(&payload, peer).await;
                serde_json::to_vec(&reply)
                    .map_err(|error| format!("encode the queue write reply: {error}"))
            })
        })
    }

    /// Perform the write `payload` carries, for the peer process `peer`.
    pub async fn perform(&self, payload: &[u8], peer: Option<i32>) -> QueueWriteReply {
        let request: QueueWriteRequest = match serde_json::from_slice(payload) {
            Ok(request) => request,
            Err(error) => {
                return refused(
                    RefusalKind::Unsupported,
                    format!("this daemon cannot decode the queue write: {error}"),
                );
            }
        };
        if request.version != QUEUE_WRITE_PROTOCOL_VERSION {
            return refused(
                RefusalKind::UnsupportedVersion,
                format!(
                    "this daemon speaks queue-write protocol {QUEUE_WRITE_PROTOCOL_VERSION}, \
                     the request is version {}",
                    request.version
                ),
            );
        }
        if !same_file(&request.database, &self.database) {
            return refused(
                RefusalKind::WrongDatabase,
                format!(
                    "this daemon owns {}, not {}",
                    self.database.display(),
                    request.database.display()
                ),
            );
        }
        if self.hub && !self.opened.initialized() {
            return refused(
                RefusalKind::Failed,
                "this hub's notification queue is not open, and it keeps the queue in \
                 PostgreSQL, so the write cannot be made in the per-host file instead"
                    .to_string(),
            );
        }
        let opened = match self.opened().await {
            Ok(opened) => opened,
            // A hub never sends the viewer to the per-host file, even should
            // its store fail to open (its queue is open from the start, so
            // this is not expected to happen there).
            Err(message) if self.hub => return refused(RefusalKind::Failed, message),
            Err(message) => return refused(RefusalKind::Unavailable, message),
        };
        match request.write {
            QueueWrite::MirrorToFeed {
                org_id,
                recipient_session,
                event_id,
                kind,
                summary,
                subject,
                observed_at,
            } => {
                let notification = ah_local_db::SessionNotification {
                    org_id: &org_id,
                    recipient_session: &recipient_session,
                    event_id,
                    kind: &kind,
                    summary: &summary,
                    subject: subject.as_deref(),
                    observed_at: &observed_at,
                };
                match ah_local_db::workspace_feed::record_session_notification(
                    opened.feed.pool(),
                    &notification,
                )
                .await
                {
                    Ok(_) => QueueWriteReply::Mirrored,
                    Err(error) => refused(
                        RefusalKind::Failed,
                        format!("could not mirror {kind} into the workspace feed: {error:#}"),
                    ),
                }
            }
            QueueWrite::Read {
                org_id,
                session_id,
                after,
                wait_ms,
                since_version,
            } => {
                // The long-poll only while this peer holds fewer than its
                // share of waits; past that the read is answered at once.
                let held = self.hold_read_wait(peer);
                let wait = if held.is_some() {
                    std::time::Duration::from_millis(wait_ms).min(READ_MAX_WAIT)
                } else {
                    std::time::Duration::ZERO
                };
                // The reads themselves get the write budget, twice over (one
                // before the wait, one after); the wait is on top.
                let bound = wait + DAEMON_WRITE_BUDGET * 2;
                let read = execute_queue_read(
                    &opened.queue,
                    ah_notification_routing::queue_signal::QueueSignals::global(),
                    &org_id,
                    &session_id,
                    after,
                    since_version,
                    wait,
                );
                match tokio::time::timeout(bound, read).await {
                    Ok(reply) => reply,
                    Err(_elapsed) => refused(
                        RefusalKind::Failed,
                        format!(
                            "the daemon could not read the queue within {}s: its database is \
                             slow",
                            bound.as_secs()
                        ),
                    ),
                }
            }
            write => execute_queue_write(&opened.queue, write).await,
        }
    }

    /// A held forwarded-read wait for `peer`, or `None` when it already holds
    /// [`READ_MAX_WAITS_PER_PEER`].
    fn hold_read_wait(&self, peer: Option<i32>) -> Option<HeldWait<'_>> {
        let mut waits = self.read_waits.lock().unwrap_or_else(|poison| poison.into_inner());
        let count = waits.entry(peer).or_insert(0);
        if *count >= READ_MAX_WAITS_PER_PEER {
            return None;
        }
        *count += 1;
        Some(HeldWait {
            waits: &self.read_waits,
            peer,
        })
    }

    /// [`Self::perform`] bounded by [`DAEMON_WRITE_BUDGET`]. Dropping the
    /// future rolls back the write's transaction, so a write that outlasts the
    /// budget leaves no cursor or row behind, and the viewer, which waits
    /// longer, is told why instead of timing out on a write that may land.
    ///
    /// A forwarded read ([`QueueWrite::Read`]) is not bound by it: its
    /// long-poll waits longer than any write may take, and it writes nothing
    /// to roll back. [`Self::perform`] bounds it by its wait instead.
    async fn perform_within_budget(&self, payload: &[u8], peer: Option<i32>) -> QueueWriteReply {
        let is_read = serde_json::from_slice::<QueueWriteRequest>(payload)
            .is_ok_and(|request| matches!(request.write, QueueWrite::Read { .. }));
        let performed = if is_read {
            Ok(self.perform(payload, peer).await)
        } else {
            tokio::time::timeout(DAEMON_WRITE_BUDGET, self.perform(payload, peer)).await
        };
        match performed {
            Ok(reply) if self.hub => hub_refusal(reply),
            Ok(reply) => reply,
            Err(_elapsed) => refused(
                RefusalKind::Failed,
                format!(
                    "the daemon could not perform the write within {}s: its database \
                     (daemon.sqlite) is locked by another writer or is slow; the write was \
                     rolled back",
                    DAEMON_WRITE_BUDGET.as_secs()
                ),
            ),
        }
    }

    /// The daemon's queue and feed, opened on first use. A failed open is not
    /// cached: the next request tries again.
    async fn opened(&self) -> Result<&Opened, String> {
        self.opened
            .get_or_try_init(|| async {
                let url = format!("sqlite:{}", self.database.display());
                let store = NotificationStore::open_at_url(&url)
                    .await
                    .map_err(|error| format!("could not open the notification store: {error:#}"))?;
                // The feed shares the file; a small pool, because the daemon
                // already holds several (`runtime::daemon_database_pool`).
                let feed = ah_local_db::Database::open_sqlite_path(
                    &self.database,
                    &ah_local_db::PoolConfig {
                        max_connections: 2,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|error| format!("could not open the workspace feed: {error:#}"))?;
                debug!(
                    component = "ah-cli",
                    operation = "queue_writer",
                    database = %self.database.display(),
                    "opened the daemon's notification queue for viewers' writes"
                );
                let queue = AgentEventQueue::new(
                    store.pool().clone(),
                    crate::session_progress::publisher_allowlist(),
                );
                Ok(Opened { queue, feed })
            })
            .await
            .inspect_err(|message: &String| {
                warn!(
                    component = "ah-cli",
                    operation = "queue_writer",
                    "{message}"
                );
            })
    }
}

fn refused(kind: RefusalKind, message: String) -> QueueWriteReply {
    QueueWriteReply::Refused {
        kind,
        message,
        replaces: None,
    }
}

/// `reply` as a hub whose queue is in PostgreSQL answers it: a version-skew
/// refusal, which would send the viewer to write the per-host file itself,
/// becomes [`RefusalKind::Failed`] (RA-M1b S4a's typed refusal, on which no
/// viewer falls back), whose message names the refusal it replaces. The file
/// holds no queue on such a hub, so a write made there is lost without a
/// trace, which is worse than a failure the viewer reports (FHA-AREQ3,
/// `specs/Durable-Execution-State-and-HA.md` § 10). Every other reply is
/// unchanged; [`RefusalKind::Unavailable`] cannot arise on such a hub, whose
/// queue is open from the start ([`DaemonQueueWriter::for_hub`]).
///
/// The replaced write is dropped, so it is logged at `warn`: a
/// [`RefusalKind::NotAdmitted`] is a newer viewer's event kind this daemon does
/// not admit, which only an upgrade of the hub can deliver.
fn hub_refusal(reply: QueueWriteReply) -> QueueWriteReply {
    match reply {
        QueueWriteReply::Refused { kind, message, .. } if is_version_skew(kind) => {
            warn!(
                component = "ah-cli",
                operation = "queue_writer",
                refusal = ?kind,
                "a viewer's queue write is refused as failed: this hub keeps its queue in \
                 PostgreSQL, so it cannot be written to the per-host file instead; the write \
                 is lost unless the viewer and the hub run one version: {message}"
            );
            // The refusal it replaces stays readable as a type, so a reader
            // that counts version skew apart (an older hub daemon) still can.
            QueueWriteReply::Refused {
                kind: RefusalKind::Failed,
                message: format!(
                    "this hub keeps its notification queue in PostgreSQL, so the write cannot be \
                     made in the per-host file instead ({kind:?}): {message}"
                ),
                replaces: Some(kind),
            }
        }
        other => other,
    }
}

/// The refusals that tell a viewer its request and this daemon disagree about
/// a version or a file (RA-M1b, `specs/Agent-Notification-Channel.md` § "The
/// daemon is the single writer"): the ones [`hub_refusal`] replaces.
fn is_version_skew(kind: RefusalKind) -> bool {
    matches!(
        kind,
        RefusalKind::WrongDatabase
            | RefusalKind::UnsupportedVersion
            | RefusalKind::Unsupported
            | RefusalKind::NotAdmitted
    )
}

/// Whether two paths name the same file: equal after resolving symlinks when
/// both exist, equal as given otherwise.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// An in-process transport to a [`DaemonQueueWriter`], for the tests of its
/// viewers (this module's, the monitor's and the drain endpoint's): what is
/// under test is the writer's reply and what a viewer does with it, which the
/// control socket carries as opaque JSON (`daemon_single_writer.rs` and
/// `ah-server`'s `control_plane_steering_gate.rs` cover the socket and its gate).
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use ah_notification_routing::{ForwardUnavailable, QueueWriteForwarder};

    /// Hands each write to `writer` in this process, as a viewer of
    /// `version` naming `database` would send it, for the peer `peer`.
    pub(crate) struct InProcess {
        pub(crate) writer: Arc<DaemonQueueWriter>,
        pub(crate) version: u32,
        pub(crate) database: PathBuf,
        pub(crate) peer: Option<i32>,
    }

    impl InProcess {
        /// A current-version viewer of the writer's own database.
        pub(crate) fn of(writer: Arc<DaemonQueueWriter>, database: &Path) -> Self {
            Self {
                writer,
                version: QUEUE_WRITE_PROTOCOL_VERSION,
                database: database.to_path_buf(),
                peer: Some(1),
            }
        }
    }

    // `QueueWriteForwarder` requires `Debug`; the writer itself has nothing
    // useful to show, so the forwarder names what it sends.
    impl std::fmt::Debug for InProcess {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("InProcess")
                .field("version", &self.version)
                .field("database", &self.database)
                .finish_non_exhaustive()
        }
    }

    /// The organization of a single-owner server's sessions: the default
    /// tenant's, `org_id`'s column default in `ah-local-db`'s `sessions`.
    pub(crate) const DEFAULT_ORG: &str = "00000000-0000-0000-0000-000000000000";

    /// A fresh database in the throwaway PostgreSQL cluster `DATABASE_URL`
    /// names (`scripts/with-ephemeral-postgres.sh`; refusing to pass without
    /// it), migrated by `ah-local-db` as a hub's is, with `session_id`
    /// recorded in [`DEFAULT_ORG`] with `status`, and its URL.
    pub(crate) async fn postgres_hub_with_session(session_id: &str, status: &str) -> String {
        use sqlx::{ConnectOptions, Connection};
        use std::str::FromStr;
        let url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); \
             refusing a vacuous pass",
        );
        let name = format!("hubtest_{}", uuid::Uuid::new_v4().simple());
        let options = sqlx::postgres::PgConnectOptions::from_str(&url).expect("parse DATABASE_URL");
        let mut admin = options.connect().await.expect("connect");
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&mut admin)
            .await
            .expect("create the test database");
        admin.close().await.expect("close");
        let hub = options.database(&name).to_url_lossy().to_string();
        // The hub's own schema, `sessions` included, as a hub start makes it.
        let database = ah_local_db::Database::open_single_owner_postgres(
            &hub,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the hub's database migrates");
        database.close().await;
        let mut connection = sqlx::postgres::PgConnectOptions::from_str(&hub)
            .expect("parse")
            .connect()
            .await
            .expect("connect");
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id) \
             VALUES ($1, $2, '2026-12-01T00:00:00Z', $3::uuid)",
        )
        .bind(session_id)
        .bind(status)
        .bind(DEFAULT_ORG)
        .execute(&mut connection)
        .await
        .expect("record the session");
        hub
    }

    #[async_trait::async_trait]
    impl QueueWriteForwarder for InProcess {
        async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            let mut request = QueueWriteRequest::new(self.database.clone(), write);
            request.version = self.version;
            let payload = serde_json::to_vec(&request).expect("encode the request");
            Ok(self.writer.perform_within_budget(&payload, self.peer).await)
        }
    }

    /// A forwarder that passes everything to `inner` and remembers how many
    /// events each read's answer carried.
    #[derive(Debug)]
    pub(crate) struct CountingReads<F> {
        pub(crate) inner: F,
        pub(crate) events_per_read: std::sync::Mutex<Vec<usize>>,
    }

    impl<F> CountingReads<F> {
        pub(crate) fn of(inner: F) -> Self {
            Self {
                inner,
                events_per_read: std::sync::Mutex::new(Vec::new()),
            }
        }

        pub(crate) fn events_per_read(&self) -> Vec<usize> {
            self.events_per_read.lock().expect("lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl<F: QueueWriteForwarder> QueueWriteForwarder for CountingReads<F> {
        async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            let reply = self.inner.forward(write).await;
            if let Ok(QueueWriteReply::Read { events, .. }) = &reply {
                self.events_per_read.lock().expect("lock").push(events.len());
            }
            reply
        }
    }
}

/// A hub whose queue is in PostgreSQL never sends a viewer back to the per-host
/// file (`specs/Agent-Notification-Channel.md` § "The daemon is the single
/// writer", "On a hub whose queue is in PostgreSQL"; FHA-M4).
///
/// The daemon side is the real [`DaemonQueueWriter`], on a real PostgreSQL
/// (`DATABASE_URL`, the throwaway cluster `scripts/with-ephemeral-postgres.sh`
/// starts; the PostgreSQL case refuses to pass without it). The viewer side is
/// the real [`AgentEventQueue`] over a lazy store on the daemon's database path,
/// which creates the file only if the viewer falls back to writing it. The one
/// stand-in is the transport: [`InProcess`] hands the request to the writer in
/// this process instead of over the control socket, because what is under test
/// is the reply and what the viewer does with it, and the socket carries both
/// as opaque JSON (`daemon_single_writer.rs` covers the socket itself).
#[cfg(test)]
mod tests {
    use super::*;
    use ah_notification_routing::{EventSeverity, NewEvent, QueueError};

    use super::test_support::InProcess;

    fn finished() -> NewEvent {
        NewEvent::substrate(
            ah_notification_routing::session_finished_kind(),
            EventSeverity::Info,
            "executor:test",
            "finished",
        )
    }

    /// A viewer over a lazy store at `database`, forwarding through `forwarder`.
    fn viewer(database: &Path, forwarder: InProcess) -> AgentEventQueue {
        let store = NotificationStore::lazy_at_url(&format!("sqlite:{}", database.display()))
            .expect("a lazy viewer store opens nothing");
        AgentEventQueue::new(
            store.pool().clone(),
            crate::session_progress::publisher_allowlist(),
        )
        .with_forwarder(Arc::new(forwarder))
    }

    #[tokio::test]
    async fn a_postgres_hub_answers_skew_with_failed_and_the_viewer_writes_no_file() {
        let url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); \
             refusing a vacuous pass",
        );
        let name = format!("qw_{}", uuid::Uuid::new_v4().simple());
        {
            use sqlx::{ConnectOptions, Connection};
            let mut admin = <sqlx::postgres::PgConnectOptions as std::str::FromStr>::from_str(&url)
                .expect("parse DATABASE_URL")
                .connect()
                .await
                .expect("connect");
            sqlx::query(&format!("CREATE DATABASE {name}"))
                .execute(&mut admin)
                .await
                .expect("create the test database");
            admin.close().await.expect("close");
        }
        let hub_url = {
            use sqlx::ConnectOptions;
            <sqlx::postgres::PgConnectOptions as std::str::FromStr>::from_str(&url)
                .expect("parse DATABASE_URL")
                .database(&name)
                .to_url_lossy()
                .to_string()
        };
        let store = NotificationStore::open_postgres_hub(&hub_url).await.expect("hub store");
        let feed = ah_local_db::Database::open_single_owner_postgres(
            &hub_url,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the hub's database");
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        let writer = DaemonQueueWriter::for_hub(&daemon_db, store.queue_pool(), feed);

        // A viewer of another protocol version, and one naming another file:
        // on a SQLite daemon both are told to write the file themselves.
        let skews = [
            (
                QUEUE_WRITE_PROTOCOL_VERSION + 1,
                daemon_db.clone(),
                "UnsupportedVersion",
            ),
            (
                QUEUE_WRITE_PROTOCOL_VERSION,
                dir.path().join("other.sqlite"),
                "WrongDatabase",
            ),
        ];
        for (version, named, refusal) in skews {
            let queue = viewer(
                &named,
                InProcess {
                    writer: Arc::clone(&writer),
                    version,
                    database: named.clone(),
                    peer: Some(1),
                },
            );
            match queue.append("default", "ses_hub", finished()).await {
                Err(QueueError::Daemon {
                    kind: RefusalKind::Failed,
                    message,
                }) => assert!(
                    message.contains(refusal) && message.contains("PostgreSQL"),
                    "the failure names the refusal it replaces: {message}"
                ),
                other => panic!("{refusal}: a hub's skew refusal must fail the write: {other:?}"),
            }
            assert!(
                !named.exists(),
                "{refusal}: the viewer created {}",
                named.display()
            );
        }
        assert!(
            std::fs::read_dir(dir.path())
                .expect("list the state directory")
                .next()
                .is_none(),
            "nothing was written to the state directory"
        );
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_session_events")
            .fetch_one(match &store.queue_pool() {
                ah_notification_routing::QueuePool::Postgres(pg) => pg,
                ah_notification_routing::QueuePool::Sqlite(_) => panic!("the hub's queue"),
            })
            .await
            .expect("count");
        assert_eq!(rows, 0, "a refused write is not performed either");

        // A writer for the hub is open from the instant it exists: the first
        // write it is handed, at the current version for the daemon's own
        // database, is performed on PostgreSQL, never answered `unavailable`.
        let first = DaemonQueueWriter::for_hub(
            &daemon_db,
            store.queue_pool(),
            ah_local_db::Database::open_single_owner_postgres(
                &hub_url,
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("the hub's database"),
        );
        let queue = viewer(
            &daemon_db,
            InProcess {
                writer: first,
                version: QUEUE_WRITE_PROTOCOL_VERSION,
                database: daemon_db.clone(),
                peer: Some(1),
            },
        );
        let stored = queue.append("default", "ses_hub", finished()).await.expect("performed");
        assert_eq!(stored.id, 1);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_session_events")
            .fetch_one(match &store.queue_pool() {
                ah_notification_routing::QueuePool::Postgres(pg) => pg,
                ah_notification_routing::QueuePool::Sqlite(_) => panic!("the hub's queue"),
            })
            .await
            .expect("count");
        assert_eq!(rows, 1, "the write is in PostgreSQL");
        assert!(!daemon_db.exists(), "and not in the per-host file");
    }

    /// A hub daemon whose queue is not open answers `failed`, never
    /// `unavailable`, so the viewer does not write the per-host file.
    #[tokio::test]
    async fn a_hub_whose_queue_is_not_open_answers_failed_and_the_viewer_writes_no_file() {
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        let queue = viewer(
            &daemon_db,
            InProcess {
                writer: DaemonQueueWriter::for_hub_without_queue(&daemon_db),
                version: QUEUE_WRITE_PROTOCOL_VERSION,
                database: daemon_db.clone(),
                peer: Some(1),
            },
        );
        match queue.append("default", "ses_hub", finished()).await {
            Err(QueueError::Daemon {
                kind: RefusalKind::Failed,
                message,
            }) => assert!(message.contains("not open"), "{message}"),
            other => panic!("a hub without its queue must fail the write: {other:?}"),
        }
        assert!(
            !daemon_db.exists(),
            "the viewer created {}",
            daemon_db.display()
        );
    }

    /// A daemon on SQLite keeps "write it yourself" for version skew.
    #[tokio::test]
    async fn a_sqlite_daemon_still_lets_a_skewed_viewer_write_the_file() {
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        let other = dir.path().join("other.sqlite");
        let writer = DaemonQueueWriter::new(&daemon_db);
        let queue = viewer(
            &other,
            InProcess {
                writer,
                version: QUEUE_WRITE_PROTOCOL_VERSION,
                database: other.clone(),
                peer: Some(1),
            },
        );
        let stored = queue.append("default", "ses_daemon", finished()).await.expect("append");
        assert_eq!(stored.id, 1);
        assert!(other.exists(), "the viewer wrote its own file, as before");
    }

    /// A peer process holds at most `READ_MAX_WAITS_PER_PEER` forwarded-read
    /// waits (`specs/Agent-Notification-Channel.md` § "The forwarded read"):
    /// a further read of the same peer is answered at once, and another peer's
    /// is still held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_peer_holds_at_most_its_share_of_read_waits() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        // The daemon's own schema, as a daemon start makes it.
        let database = ah_local_db::Database::open_sqlite_path(
            &daemon_db,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the daemon database migrates");
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id) \
             VALUES ('ses_quiet', 'running', '2026-12-01T00:00:00Z', ?)",
        )
        .bind(test_support::DEFAULT_ORG)
        .execute(database.pool())
        .await
        .expect("record the session");
        database.close().await;
        let writer = DaemonQueueWriter::new(&daemon_db);
        let wait = Duration::from_secs(3);
        let read = |peer: i32| {
            let forwarder = InProcess {
                peer: Some(peer),
                ..InProcess::of(Arc::clone(&writer), &daemon_db)
            };
            async move {
                let started = Instant::now();
                let answer = ah_notification_routing::forward_read(
                    &forwarder,
                    test_support::DEFAULT_ORG,
                    "ses_quiet",
                    0,
                    None,
                    wait,
                )
                .await
                .expect("read")
                .expect("served");
                (answer, started.elapsed())
            }
        };
        let held: Vec<_> = (0..ah_notification_routing::READ_MAX_WAITS_PER_PEER)
            .map(|_| tokio::spawn(read(7)))
            .collect();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (answer, took) = read(7).await;
        assert!(answer.events.is_empty());
        assert!(
            took < Duration::from_secs(1),
            "a fifth wait of one peer is not held: {took:?}"
        );
        let other = tokio::spawn(read(8));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!other.is_finished(), "another peer's wait is held");
        for task in held {
            let (_, took) = task.await.expect("join");
            assert!(
                took >= Duration::from_millis(2500),
                "the first four were held: {took:?}"
            );
        }
        other.await.expect("join");
    }

    #[test]
    fn only_the_version_skew_refusals_are_replaced() {
        for kind in [
            RefusalKind::WrongDatabase,
            RefusalKind::UnsupportedVersion,
            RefusalKind::Unsupported,
            RefusalKind::NotAdmitted,
        ] {
            let reply = hub_refusal(refused(kind, "why".to_string()));
            assert!(
                matches!(&reply, QueueWriteReply::Refused { kind: RefusalKind::Failed, message, .. } if message.ends_with("why")),
                "{kind:?}: {reply:?}"
            );
            // The replaced refusal stays readable (hub-ha, 2026-12-10).
            assert!(
                matches!(&reply, QueueWriteReply::Refused { replaces: Some(replaced), .. } if *replaced == kind),
                "{kind:?} is named as replaced: {reply:?}"
            );
        }
        for kind in [
            RefusalKind::Unavailable,
            RefusalKind::ReservedSource,
            RefusalKind::CannotSupersede,
            RefusalKind::UnknownEvent,
            RefusalKind::Failed,
        ] {
            assert_eq!(
                hub_refusal(refused(kind, "why".to_string())),
                refused(kind, "why".to_string()),
                "{kind:?} is not version skew and is answered as it is"
            );
        }
        assert!(matches!(
            hub_refusal(QueueWriteReply::Recorded),
            QueueWriteReply::Recorded
        ));
    }

    /// An older hub daemon refuses a newer viewer's op (`Unsupported`) or
    /// protocol (`UnsupportedVersion`): on the wire the viewer reads `failed`
    /// with the replaced kind, so the proxy counts it as version skew, not as a
    /// failure. A reply without the field (an older daemon's) still decodes.
    #[test]
    fn a_hub_refusal_names_the_skew_it_replaces_on_the_wire() {
        for (kind, name) in [
            (RefusalKind::Unsupported, "unsupported"),
            (RefusalKind::UnsupportedVersion, "unsupported_version"),
        ] {
            let json = serde_json::to_value(hub_refusal(refused(kind, "why".to_string())))
                .expect("serialise");
            assert_eq!(json["outcome"], "refused", "{json}");
            assert_eq!(
                json["kind"], "failed",
                "the viewer never falls back: {json}"
            );
            assert_eq!(json["replaces"], name, "{json}");
            let decoded: QueueWriteReply = serde_json::from_value(json).expect("decode");
            assert!(
                matches!(decoded, QueueWriteReply::Refused { kind: RefusalKind::Failed, replaces: Some(replaced), .. } if replaced == kind)
            );
        }
        // Every other reply omits the field.
        let plain = serde_json::to_value(refused(RefusalKind::Failed, "why".to_string()))
            .expect("serialise");
        assert!(plain.get("replaces").is_none(), "{plain}");
        // An older daemon's reply, without the field, decodes as before.
        let old: QueueWriteReply = serde_json::from_str(
            r#"{"outcome":"refused","kind":"unsupported","message":"cannot decode"}"#,
        )
        .expect("an older daemon's reply decodes");
        assert_eq!(
            old,
            refused(RefusalKind::Unsupported, "cannot decode".to_string())
        );
    }
}
