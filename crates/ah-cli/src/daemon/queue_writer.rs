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
    QueueWrite, QueueWriteReply, QueueWriteRequest, RefusalKind, execute_queue_write,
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
}

impl DaemonQueueWriter {
    /// A writer for the daemon whose database is `database`.
    #[must_use]
    pub fn new(database: &Path) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            opened: OnceCell::new(),
            hub: false,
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
        })
    }

    /// The closure the control socket carries: JSON request in, JSON
    /// [`QueueWriteReply`] out. Every failure is a refusal inside the reply, so
    /// the `Err` side (a daemon that cannot answer at all) is never used.
    #[must_use]
    pub fn into_control_writer(self: Arc<Self>) -> ah_server::rpc::server::QueueWriter {
        Arc::new(move |payload: Vec<u8>| {
            let writer = self.clone();
            Box::pin(async move {
                let reply = writer.perform_within_budget(&payload).await;
                serde_json::to_vec(&reply)
                    .map_err(|error| format!("encode the queue write reply: {error}"))
            })
        })
    }

    /// Perform the write `payload` carries.
    pub async fn perform(&self, payload: &[u8]) -> QueueWriteReply {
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
            write => execute_queue_write(&opened.queue, write).await,
        }
    }

    /// [`Self::perform`] bounded by [`DAEMON_WRITE_BUDGET`]. Dropping the
    /// future rolls back the write's transaction, so a write that outlasts the
    /// budget leaves no cursor or row behind, and the viewer, which waits
    /// longer, is told why instead of timing out on a write that may land.
    async fn perform_within_budget(&self, payload: &[u8]) -> QueueWriteReply {
        match tokio::time::timeout(DAEMON_WRITE_BUDGET, self.perform(payload)).await {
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
    QueueWriteReply::Refused { kind, message }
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
        QueueWriteReply::Refused { kind, message } if is_version_skew(kind) => {
            warn!(
                component = "ah-cli",
                operation = "queue_writer",
                refusal = ?kind,
                "a viewer's queue write is refused as failed: this hub keeps its queue in \
                 PostgreSQL, so it cannot be written to the per-host file instead; the write \
                 is lost unless the viewer and the hub run one version: {message}"
            );
            refused(
                RefusalKind::Failed,
                format!(
                    "this hub keeps its notification queue in PostgreSQL, so the write cannot be \
                     made in the per-host file instead ({kind:?}): {message}"
                ),
            )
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
    use ah_notification_routing::{
        EventSeverity, ForwardUnavailable, NewEvent, QueueError, QueueWriteForwarder,
    };

    /// Hands each write to `writer` in this process, as a viewer of another
    /// build or another database would send it.
    struct InProcess {
        writer: Arc<DaemonQueueWriter>,
        version: u32,
        database: PathBuf,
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

    #[async_trait::async_trait]
    impl QueueWriteForwarder for InProcess {
        async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            let mut request = QueueWriteRequest::new(self.database.clone(), write);
            request.version = self.version;
            let payload = serde_json::to_vec(&request).expect("encode the request");
            Ok(self.writer.perform_within_budget(&payload).await)
        }
    }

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
            },
        );
        let stored = queue.append("default", "ses_daemon", finished()).await.expect("append");
        assert_eq!(stored.id, 1);
        assert!(other.exists(), "the viewer wrote its own file, as before");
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
                matches!(&reply, QueueWriteReply::Refused { kind: RefusalKind::Failed, message } if message.ends_with("why")),
                "{kind:?}: {reply:?}"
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
}
