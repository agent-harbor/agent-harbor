// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the proxy reaches the daemon's notification data (RA-M7b).
//!
//! While a daemon runs it is the only writer of `daemon.sqlite`, and the proxy
//! owns no part of the file. It therefore
//!
//! - reads through [`read_pool`]: one read-only connection per database, shared
//!   by the injection queue and the monitor-presence check, opened when a read
//!   needs it and closed after 5 s idle, so the proxy holds no descriptor
//!   between reads; it never creates or migrates the file;
//! - writes (a claim, a cursor move, a recorded delivery) through the daemon,
//!   [`ProxyQueueForwarder`], and writes the file itself, on a writable pool
//!   opened at that moment, only when the daemon was not reached (none runs, an
//!   older one that cannot decode the request, one for another database), as
//!   every viewer does (`specs/Agent-Notification-Channel.md` § "The daemon is
//!   the single writer").

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ah_notification_routing::queue_forward::{
    ForwardUnavailable, QueueWrite, QueueWriteForwarder, QueueWriteReply, RefusalKind,
    execute_queue_write,
};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, NotificationStore, StoreError, open_read_only_pool,
};
use sqlx::SqlitePool;
use tokio::sync::Mutex;

/// The proxy's read-only pool on `database`, one per file. A failed open is
/// retried by the next caller.
///
/// # Errors
///
/// The file does not exist or cannot be opened read-only.
pub async fn read_pool(database: &Path) -> Result<SqlitePool, sqlx::Error> {
    static POOLS: OnceLock<Mutex<HashMap<PathBuf, SqlitePool>>> = OnceLock::new();
    let pools = POOLS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut pools = pools.lock().await;
    if let Some(pool) = pools.get(database) {
        if !pool.is_closed() {
            return Ok(pool.clone());
        }
    }
    let pool = open_read_only_pool(database).await?;
    pools.insert(database.to_path_buf(), pool.clone());
    Ok(pool)
}

/// The proxy's queue writes: the daemon's, and the file's own only when the
/// daemon was not reached.
#[derive(Debug)]
pub struct ProxyQueueForwarder {
    daemon: Arc<dyn QueueWriteForwarder>,
    database: PathBuf,
    /// The writable queue of the fallback, opened on its first use.
    fallback: tokio::sync::OnceCell<AgentEventQueue>,
}

impl ProxyQueueForwarder {
    /// Forward to `daemon`; write `database` itself when it is not reached.
    #[must_use]
    pub fn new(daemon: Arc<dyn QueueWriteForwarder>, database: &Path) -> Self {
        Self {
            daemon,
            database: database.to_path_buf(),
            fallback: tokio::sync::OnceCell::new(),
        }
    }
}

#[async_trait::async_trait]
impl QueueWriteForwarder for ProxyQueueForwarder {
    async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
        match self.daemon.forward(write.clone()).await {
            // `falls_back_to_direct_write` is the list of version matters (`NotAdmitted`
            // included: the daemon's allowlist of event kinds does not know this kind, a
            // build disagreement, not a decision about this peer; the gate's refusal is
            // `Failed`). A daemon that declines as version skew (another database, an older
            // protocol, an allowlist that disagrees) did not perform the write: the
            // queue would write directly on its read-only pool and fail, so the
            // fallback is made here, as every other viewer's is. A refusal that is not
            // skew (the gate's, a daemon failure) is the answer and is returned.
            Ok(QueueWriteReply::Refused { kind, message, .. })
                if kind.falls_back_to_direct_write() =>
            {
                tracing::debug!(
                    component = "llm-api-proxy",
                    operation = "daemon_access",
                    ?kind,
                    "the daemon declined this write ({message}); writing the queue directly"
                );
            }
            Ok(reply) => return Ok(reply),
            Err(unavailable) => tracing::debug!(
                component = "llm-api-proxy",
                operation = "daemon_access",
                "the daemon is unavailable for this write ({unavailable}); writing the queue \
                 directly"
            ),
        }
        let queue = self
            .fallback
            .get_or_try_init(|| async {
                let store =
                    NotificationStore::open_at_url(&format!("sqlite:{}", self.database.display()))
                        .await?;
                // A reader appends nothing; an empty allowlist makes that structural.
                Ok::<_, StoreError>(AgentEventQueue::new(
                    store.pool().clone(),
                    AdmissionAllowlist::new(),
                ))
            })
            .await;
        match queue {
            Ok(queue) => Ok(execute_queue_write(queue, write).await),
            // Not "write it yourself": this process has no pool it may write on.
            Err(error) => Ok(QueueWriteReply::Refused {
                kind: RefusalKind::Failed,
                replaces: None,
                message: format!(
                    "the daemon is unavailable and the notification store at {} cannot be \
                     opened for a direct write: {error}",
                    self.database.display()
                ),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    enum Daemon {
        Absent,
        Answering(Arc<AtomicUsize>),
        Refusing(RefusalKind),
    }

    #[async_trait::async_trait]
    impl QueueWriteForwarder for Daemon {
        async fn forward(&self, _write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            match self {
                Self::Absent => Err(ForwardUnavailable("no daemon".into())),
                Self::Answering(calls) => {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(QueueWriteReply::Advanced { moved: true })
                }
                Self::Refusing(kind) => Ok(QueueWriteReply::Refused {
                    kind: *kind,
                    replaces: None,
                    message: format!("scripted {kind:?}"),
                }),
            }
        }
    }

    fn advance() -> QueueWrite {
        QueueWrite::AdvanceCursor {
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            session_id: "session-proxy".to_string(),
            reader: "proxy-inject".to_string(),
            expected: 0,
            to: 0,
        }
    }

    /// RA-M7b: while a daemon answers, the proxy opens no writable pool; a
    /// daemon that is not reached makes it write the file itself.
    #[tokio::test]
    async fn a_proxy_writes_the_file_only_when_no_daemon_is_reached() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        // The daemon's file exists and is migrated.
        NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("a migrated store");

        let calls = Arc::new(AtomicUsize::new(0));
        let answered = ProxyQueueForwarder::new(Arc::new(Daemon::Answering(calls.clone())), &path);
        let reply = answered.forward(advance()).await.expect("answered");
        assert_eq!(reply, QueueWriteReply::Advanced { moved: true });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            answered.fallback.get().is_none(),
            "no writable pool was opened while a daemon answered"
        );

        let alone = ProxyQueueForwarder::new(Arc::new(Daemon::Absent), &path);
        let reply = alone.forward(advance()).await.expect("a reply");
        assert!(
            matches!(reply, QueueWriteReply::Advanced { .. }),
            "the proxy wrote the cursor itself: {reply:?}"
        );
        assert!(
            alone.fallback.get().is_some(),
            "the fallback pool was opened"
        );
    }

    /// RA-M7b (S4a's rule): the proxy writes the file itself only when the daemon did
    /// not perform the write for a reason that means "write it yourself": none reached,
    /// or a decline as version skew. A daemon that answers and refuses (the gate's
    /// typed failure, a failed write) is the answer: no writable pool is opened.
    #[tokio::test]
    async fn a_refusal_from_a_daemon_that_answers_opens_no_writable_pool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("a migrated store");
        for kind in [
            RefusalKind::Failed,
            RefusalKind::ReservedSource,
            RefusalKind::UnknownEvent,
        ] {
            let forwarder = ProxyQueueForwarder::new(Arc::new(Daemon::Refusing(kind)), &path);
            let reply = forwarder.forward(advance()).await.expect("a reply");
            assert!(
                matches!(reply, QueueWriteReply::Refused { kind: got, .. } if got == kind),
                "{kind:?}: {reply:?}"
            );
            assert!(
                forwarder.fallback.get().is_none(),
                "{kind:?} opened a writable pool"
            );
        }
        for kind in [
            RefusalKind::WrongDatabase,
            RefusalKind::UnsupportedVersion,
            RefusalKind::Unsupported,
            RefusalKind::NotAdmitted,
            RefusalKind::Unavailable,
        ] {
            let forwarder = ProxyQueueForwarder::new(Arc::new(Daemon::Refusing(kind)), &path);
            let reply = forwarder.forward(advance()).await.expect("a reply");
            assert!(
                matches!(reply, QueueWriteReply::Advanced { .. }),
                "{kind:?} (skew) falls back to a direct write: {reply:?}"
            );
            assert!(forwarder.fallback.get().is_some(), "{kind:?}");
        }
    }

    /// The proxy's read pool reads, never writes, and never creates the file.
    #[tokio::test]
    async fn the_read_pool_reads_and_refuses_a_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        assert!(
            read_pool(&path).await.is_err(),
            "a missing file is an error, not created"
        );
        assert!(!path.exists());
        NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("a migrated store");
        let pool = read_pool(&path).await.expect("read-only pool");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_session_events")
            .fetch_one(&pool)
            .await
            .expect("a read");
        assert_eq!(count, 0);
        assert!(
            sqlx::query("DELETE FROM agent_session_events").execute(&pool).await.is_err(),
            "the read pool refused a write"
        );
    }

    /// RA-M7b: after a read the proxy lets go of the file: no descriptor on it
    /// is left once the pool's 5 s idle timeout has passed.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_read_pool_holds_no_descriptor_when_idle() {
        fn descriptors_on(file: &Path) -> usize {
            let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
                return 0;
            };
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| std::fs::read_link(entry.path()).ok())
                .filter(|target| target.starts_with(file.parent().unwrap_or(file)))
                .filter(|target| {
                    target
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("daemon.sqlite"))
                })
                .count()
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let store = NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("a migrated store");
        // The daemon's own pool is not the claim; close it, so the file is held only by the proxy's.
        store.pool().close().await;
        let pool = read_pool(&path).await.expect("read-only pool");
        let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_session_events")
            .fetch_one(&pool)
            .await
            .expect("a read");
        assert!(
            descriptors_on(&path) > 0,
            "the read held the file while it ran"
        );
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while descriptors_on(&path) > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the read pool still holds the file 20 s after its last read"
            );
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
}
