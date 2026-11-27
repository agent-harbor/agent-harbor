// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Group commit of recording high-water marks (Hub Hot-Path Performance,
//! HHP-M5, audit rows I3 and X3; `specs/REST-Service/API.md` § Hot-path
//! performance architecture).
//!
//! Every recording append acknowledges its frames only after the session's
//! high-water mark (`recordings_index.acknowledged_seq`) is durable: the
//! client drops what was acknowledged, and a retransmission is filtered by
//! the mark. Under `synchronous=FULL` (HHP-M0) a commit costs a WAL `fsync`,
//! so one commit per append serializes every session's appends behind
//! SQLite's single writer and the disk's flush latency.
//!
//! The [`HwmCommitter`] keeps the guarantee and shares the flush: appends
//! hand their bump to one task, which writes all the bumps that queued while
//! its previous commit ran in one transaction, commits once, and answers
//! every waiter. Nothing waits for a timer: an idle committer commits a lone
//! bump at once, and the busier the hub, the larger the group. A waiter is
//! answered only after the commit that holds its bump, so an acknowledged
//! mark is never lost by a crash.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sqlx::AnyPool;
use tokio::sync::{mpsc, oneshot};

use crate::dialect::portable;

// The events below go to [`crate::PERF_TARGET`]: the subscriber's metrics
// layer (`ah_logging::hub_perf`, HHP-M1) records them as histograms, so this
// crate depends on no metrics crate.

/// `event` of a committed transaction's line: `pool`, `elapsed_secs`, `ok`;
/// recorded as `ah_hub_db_commit_duration_seconds{pool}`.
pub(crate) const DB_COMMIT_EVENT: &str = "db_commit";
/// `event` of a WAL checkpoint's line: `pool`, `mode`, `elapsed_secs`, `ok`;
/// recorded as `ah_hub_db_checkpoint_duration_seconds{pool,mode}`.
pub(crate) const DB_CHECKPOINT_EVENT: &str = "db_checkpoint";
/// The pool label of the writer pool (the one the committer and the
/// checkpointer use), as `ah_hub_metrics` names it.
pub(crate) const MAIN_POOL: &str = "main";

/// The most bumps one transaction takes; more wait for the next commit.
const MAX_GROUP: usize = 512;

/// The statement of one bump: create the session's row if it has none, and
/// raise its mark, never lower it, so the order in which a group's bumps (or
/// concurrent groups) apply does not matter. Creating the row here, in the
/// group's transaction, means a session's first append pays no write of its
/// own: before, it inserted its row in a transaction of its own, and the
/// first appends of sessions starting together queued behind one another's
/// fsyncs (HHP-M5: up to 440 ms). `ON CONFLICT ... DO UPDATE ... WHERE` is
/// SQLite (3.24+) and PostgreSQL syntax alike.
const BUMP_SQL: &str = r#"
    INSERT INTO recordings_index
        (session_id, events_ahr_path, acknowledged_seq, finalized,
         final_event_seq, finalized_at)
    VALUES (?, ?, ?, 0, NULL, NULL)
    ON CONFLICT(session_id) DO UPDATE
    SET acknowledged_seq = excluded.acknowledged_seq
    WHERE recordings_index.acknowledged_seq < excluded.acknowledged_seq
"#;

struct Bump {
    session_id: String,
    /// The session's `events.ahr`, recorded if the bump creates its row.
    events_ahr_path: String,
    seq: i64,
    done: oneshot::Sender<Result<(), String>>,
}

/// The group committer of one database's high-water marks. Its task holds a
/// clone of the pool and ends when the last handle is dropped.
pub(crate) struct HwmCommitter {
    requests: mpsc::UnboundedSender<Bump>,
    /// Bumps handed over and not yet answered: queued, or in the transaction
    /// committing now ([`Self::pending`]).
    pending: Arc<AtomicU64>,
    commits: Arc<AtomicU64>,
    times: Arc<CommitTimes>,
}

/// Where the committer's transactions spent their time, in nanoseconds
/// summed over every commit: acquiring a pooled connection, running the
/// statements (the first takes SQLite's write lock, and waits there while
/// another writer holds it), and committing (the WAL fsync under FULL).
#[derive(Debug, Default)]
pub(crate) struct CommitTimes {
    /// The bumps committed (each a waiting append's high-water mark).
    bumps: AtomicU64,
    acquire: AtomicU64,
    statements: AtomicU64,
    commit: AtomicU64,
}

/// [`CommitTimes`] read back: the totals over `commits` transactions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitBreakdown {
    pub commits: u64,
    /// The bumps those commits carried: `bumps / commits` is the mean group.
    pub bumps: u64,
    pub acquire: std::time::Duration,
    pub statements: std::time::Duration,
    pub commit: std::time::Duration,
}

fn add_nanos(counter: &AtomicU64, since: std::time::Instant) {
    let nanos = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
    counter.fetch_add(nanos, Ordering::Relaxed);
}

impl std::fmt::Debug for HwmCommitter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HwmCommitter")
            .field("commits", &self.commits())
            .finish_non_exhaustive()
    }
}

impl HwmCommitter {
    /// Start the committer on the current Tokio runtime.
    pub(crate) fn spawn(pool: AnyPool) -> Self {
        let (requests, receiver) = mpsc::unbounded_channel();
        let commits = Arc::new(AtomicU64::new(0));
        let times = Arc::new(CommitTimes::default());
        let pending = Arc::new(AtomicU64::new(0));
        tokio::spawn(run(
            pool,
            receiver,
            Arc::clone(&commits),
            Arc::clone(&times),
            Arc::clone(&pending),
        ));
        Self {
            requests,
            pending,
            commits,
            times,
        }
    }

    /// Raise `session_id`'s mark to `seq` and return once that is durable.
    /// `None` when the committer's task is gone (its runtime ended): the
    /// caller bumps directly instead.
    pub(crate) async fn bump(
        &self,
        session_id: &str,
        events_ahr_path: &str,
        seq: i64,
    ) -> Option<crate::Result<()>> {
        let (done, answer) = oneshot::channel();
        self.pending.fetch_add(1, Ordering::SeqCst);
        let sent = self.requests.send(Bump {
            session_id: session_id.to_string(),
            events_ahr_path: events_ahr_path.to_string(),
            seq,
            done,
        });
        if sent.is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let answer = answer.await.ok()?;
        Some(answer.map_err(crate::Error::generic))
    }

    /// Bumps handed to the committer and not yet answered.
    pub(crate) fn pending(&self) -> u64 {
        self.pending.load(Ordering::SeqCst)
    }

    /// The transactions this committer has committed (the group-commit
    /// check of HHP-M5: many appends, few commits).
    pub(crate) fn commits(&self) -> u64 {
        self.commits.load(Ordering::Relaxed)
    }

    /// Where the transactions so far spent their time.
    pub(crate) fn breakdown(&self) -> CommitBreakdown {
        let read =
            |counter: &AtomicU64| std::time::Duration::from_nanos(counter.load(Ordering::Relaxed));
        CommitBreakdown {
            commits: self.commits(),
            bumps: self.times.bumps.load(Ordering::Relaxed),
            acquire: read(&self.times.acquire),
            statements: read(&self.times.statements),
            commit: read(&self.times.commit),
        }
    }
}

async fn run(
    pool: AnyPool,
    mut receiver: mpsc::UnboundedReceiver<Bump>,
    commits: Arc<AtomicU64>,
    times: Arc<CommitTimes>,
    pending: Arc<AtomicU64>,
) {
    while let Some(first) = receiver.recv().await {
        // Everything that queued while the previous commit ran joins this one.
        let mut group = vec![first];
        while group.len() < MAX_GROUP {
            match receiver.try_recv() {
                Ok(bump) => group.push(bump),
                Err(_) => break,
            }
        }
        let mut highest: HashMap<&str, (&str, i64)> = HashMap::new();
        for bump in &group {
            let entry = highest
                .entry(bump.session_id.as_str())
                .or_insert((bump.events_ahr_path.as_str(), bump.seq));
            entry.1 = entry.1.max(bump.seq);
        }
        let started = std::time::Instant::now();
        let result = commit(&pool, &highest, &times).await.map_err(|error| error.to_string());
        commits.fetch_add(1, Ordering::Relaxed);
        times.bumps.fetch_add(group.len() as u64, Ordering::Relaxed);
        tracing::trace!(
            target: crate::PERF_TARGET,
            event = DB_COMMIT_EVENT,
            pool = MAIN_POOL,
            elapsed_secs = started.elapsed().as_secs_f64(),
            ok = result.is_ok(),
            bumps = group.len(),
            sessions = highest.len(),
            "recordings_index high-water marks committed as one group"
        );
        // What this group took in: all of it answered below.
        let requested = group.len() as u64;
        for bump in group {
            // A waiter that gave up (its request was cancelled) is fine.
            let _ = bump.done.send(result.clone());
        }
        pending.fetch_sub(requested, Ordering::SeqCst);
    }
}

async fn commit(
    pool: &AnyPool,
    highest: &HashMap<&str, (&str, i64)>,
    times: &CommitTimes,
) -> crate::Result<()> {
    let sql = portable(pool, BUMP_SQL).await?;
    let started = std::time::Instant::now();
    let mut transaction = pool.begin().await?;
    add_nanos(&times.acquire, started);
    let started = std::time::Instant::now();
    for (session_id, (events_ahr_path, seq)) in highest {
        sqlx::query(&sql)
            .bind(*session_id)
            .bind(*events_ahr_path)
            .bind(*seq)
            .execute(&mut *transaction)
            .await?;
    }
    add_nanos(&times.statements, started);
    let started = std::time::Instant::now();
    transaction.commit().await?;
    add_nanos(&times.commit, started);
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::test_log::TestLog;
    use crate::{Database, RecordingsIndexStore};

    async fn open_file_db(dir: &std::path::Path) -> Database {
        let url = format!("sqlite:{}", dir.join("state.db").display());
        Database::open(
            &url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 8,
                ..Default::default()
            },
        )
        .await
        .expect("open file-backed SQLite database")
    }

    /// The group-commit half of `append_commits_are_grouped` (HHP-M5): 100
    /// concurrent high-water-mark bumps over 10 sessions, on a file database
    /// under `synchronous=FULL`, take a handful of commits rather than 100,
    /// every waiter is answered after its bump is committed, and each row
    /// ends at its highest bump, also after the database is reopened.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn bumps_arriving_together_share_a_commit() {
        let mut log = TestLog::new("hwm-group-commit");
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open_file_db(dir.path()).await;
        let store = RecordingsIndexStore::new(db.pool());
        for session in 0..10 {
            store.ensure_row(&format!("s{session}"), "events.ahr").await.expect("row");
        }

        let started = std::time::Instant::now();
        let bumps: Vec<_> = (0..100)
            .map(|index| {
                let db = db.clone();
                tokio::spawn(async move {
                    let session = format!("s{}", index % 10);
                    db.bump_acknowledged_seq_grouped(&session, "events.ahr", index + 1).await
                })
            })
            .collect();
        for bump in bumps {
            bump.await.expect("join").expect("bump");
        }
        let elapsed = started.elapsed();
        let commits = db.hwm_group_commits();
        log.record(format!("100 bumps in {elapsed:?}, {commits} commits"));
        assert!(
            (1..=5).contains(&commits),
            "100 bumps took {commits} commits; log {}",
            log.path().display()
        );

        db.pool().close().await;
        drop(db);
        let reopened = open_file_db(dir.path()).await;
        let store = RecordingsIndexStore::new(reopened.pool());
        for session in 0..10_i64 {
            let row = store.get(&format!("s{session}")).await.expect("get").expect("row");
            // The bumps of session k are k+1, k+11, ..., k+91.
            assert_eq!(row.acknowledged_seq, session + 91, "s{session}");
        }
    }

    /// HHP-M6: `group_commit_pending` counts the bumps the committer holds,
    /// queued or committing (one while a bump waits for a connection, with
    /// every pool connection held), and none once they are answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_pending_bumps_are_counted_until_answered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open_file_db(dir.path()).await;
        let store = RecordingsIndexStore::new(db.pool());
        store.ensure_row("held", "events.ahr").await.expect("row");
        assert_eq!(
            db.group_commit_pending(),
            0,
            "nothing before the first bump"
        );
        let max = db.pool().options().get_max_connections();
        let mut held = Vec::new();
        for _ in 0..max {
            held.push(db.pool().acquire().await.expect("connection"));
        }
        let bump = tokio::spawn({
            let db = db.clone();
            async move { db.bump_acknowledged_seq_grouped("held", "events.ahr", 4).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while db.group_commit_pending() != 1 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the bump is pending while it waits for a connection");
        drop(held);
        bump.await.expect("join").expect("bump");
        assert_eq!(
            db.group_commit_pending(),
            0,
            "nothing pending once answered"
        );
        assert_eq!(
            store.get("held").await.expect("get").expect("row").acknowledged_seq,
            4
        );
    }

    /// A lone bump is committed at once, not held for a group.
    #[tokio::test]
    async fn a_lone_bump_commits_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open_file_db(dir.path()).await;
        let store = RecordingsIndexStore::new(db.pool());
        store.ensure_row("solo", "events.ahr").await.expect("row");
        db.bump_acknowledged_seq_grouped("solo", "events.ahr", 7).await.expect("bump");
        assert_eq!(db.hwm_group_commits(), 1);
        assert_eq!(
            store.get("solo").await.expect("get").expect("row").acknowledged_seq,
            7
        );
        // Never lowered.
        db.bump_acknowledged_seq_grouped("solo", "events.ahr", 3).await.expect("bump");
        assert_eq!(
            store.get("solo").await.expect("get").expect("row").acknowledged_seq,
            7
        );
    }

    /// A session's first bump creates its row (path, mark, not finalized), so
    /// its first append needs no write of its own; a later bump of the same
    /// session only raises the mark and keeps the path it was created with.
    #[tokio::test]
    async fn a_bump_creates_the_missing_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open_file_db(dir.path()).await;
        let store = RecordingsIndexStore::new(db.pool());
        assert!(store.get("fresh").await.expect("get").is_none());
        db.bump_acknowledged_seq_grouped("fresh", "recordings/fresh/events.ahr", 4)
            .await
            .expect("bump");
        let row = store.get("fresh").await.expect("get").expect("the bump created the row");
        assert_eq!(row.acknowledged_seq, 4);
        assert_eq!(row.events_ahr_path, "recordings/fresh/events.ahr");
        assert!(!row.finalized);
        db.bump_acknowledged_seq_grouped("fresh", "elsewhere", 9).await.expect("bump");
        let row = store.get("fresh").await.expect("get").expect("row");
        assert_eq!(row.acknowledged_seq, 9);
        assert_eq!(row.events_ahr_path, "recordings/fresh/events.ahr");
    }
}
