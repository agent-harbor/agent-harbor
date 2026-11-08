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
}

impl DaemonQueueWriter {
    /// A writer for the daemon whose database is `database`.
    #[must_use]
    pub fn new(database: &Path) -> Arc<Self> {
        Arc::new(Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            opened: OnceCell::new(),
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
        let opened = match self.opened().await {
            Ok(opened) => opened,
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

/// Whether two paths name the same file: equal after resolving symlinks when
/// both exist, equal as given otherwise.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}
