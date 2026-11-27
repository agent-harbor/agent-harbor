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
//!
//! The same transaction carries another writer's statements
//! ([`GroupWork`]): the recording-summary fold writer hands its batches here
//! instead of committing them itself. A fold batch then costs no fsync of its
//! own and never holds SQLite's write lock between two group commits. Before,
//! in a daemon's upload shape, it made ~1.8 fsyncs per append (a fold commit
//! beside nearly every group commit), and the group commits waited ~3.9 ms
//! each for the fold writer's lock (HHP-M5, xps-nixos). A batch runs after
//! the group's bumps, its outcome told once the transaction committed or
//! failed; a work item queued alone is committed alone, at once.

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

/// The most work items ([`GroupWork`]) one transaction takes.
const MAX_WORK: usize = 16;

/// Statements of another writer, run inside a group commit's transaction
/// after its bumps ([`crate::Database::run_in_group_commit`]). The item runs
/// them on the transaction's connection and returns what to call with the
/// transaction's outcome: `Ok` once it committed, `Err` (the error's text)
/// if it failed, so nothing it wrote is reported before it is durable. An
/// item contains its own statements' failures (its savepoints), since a
/// failure that aborted the transaction would fail the group's bumps too.
pub type GroupWork = Box<
    dyn for<'c> FnOnce(
            &'c mut sqlx::AnyConnection,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = GroupWorkDone> + Send + 'c>,
        > + Send,
>;

/// What a [`GroupWork`] item is told when its transaction ended.
pub type GroupWorkDone = Box<dyn FnOnce(Result<(), String>) + Send>;

/// Box `work` as a [`GroupWork`]. A closure's signature is inferred from
/// this bound, which names the lifetime its future borrows the connection
/// for (a plain `Box::new` cannot infer it).
pub fn group_work<F>(work: F) -> GroupWork
where
    F: for<'c> FnOnce(
            &'c mut sqlx::AnyConnection,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = GroupWorkDone> + Send + 'c>,
        > + Send
        + 'static,
{
    Box::new(work)
}

/// What the committer is handed.
enum Request {
    Bump(Bump),
    Work(GroupWork),
}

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
    requests: mpsc::UnboundedSender<Request>,
    /// Bumps and work items handed over and not yet answered: queued, or in
    /// the transaction committing now ([`Self::pending`]).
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
    /// The work items run in the transactions, and the time their
    /// statements took ([`GroupWork`]).
    works: AtomicU64,
    work: AtomicU64,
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
    /// The work items they carried ([`GroupWork`]: the fold writer's
    /// batches), and the time those items' statements took.
    pub works: u64,
    pub work: std::time::Duration,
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
        let sent = self.requests.send(Request::Bump(Bump {
            session_id: session_id.to_string(),
            events_ahr_path: events_ahr_path.to_string(),
            seq,
            done,
        }));
        if sent.is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let answer = answer.await.ok()?;
        Some(answer.map_err(crate::Error::generic))
    }

    /// Run `work` in the next group commit's transaction. Gives `work` back
    /// when the committer's task is gone (its runtime ended), so the caller
    /// commits it itself.
    pub(crate) fn run_work(&self, work: GroupWork) -> Result<(), GroupWork> {
        self.pending.fetch_add(1, Ordering::SeqCst);
        self.requests.send(Request::Work(work)).map_err(|error| {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            match error.0 {
                Request::Work(work) => work,
                Request::Bump(_) => unreachable!("a work request was sent"),
            }
        })
    }

    /// Bumps and work items handed to the committer and not yet answered.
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
            works: self.times.works.load(Ordering::Relaxed),
            work: read(&self.times.work),
            acquire: read(&self.times.acquire),
            statements: read(&self.times.statements),
            commit: read(&self.times.commit),
        }
    }
}

async fn run(
    pool: AnyPool,
    mut receiver: mpsc::UnboundedReceiver<Request>,
    commits: Arc<AtomicU64>,
    times: Arc<CommitTimes>,
    pending: Arc<AtomicU64>,
) {
    while let Some(first) = receiver.recv().await {
        // Everything that queued while the previous commit ran joins this one.
        let mut group = Vec::new();
        let mut works = Vec::new();
        let take =
            |request: Request, group: &mut Vec<Bump>, works: &mut Vec<GroupWork>| match request {
                Request::Bump(bump) => group.push(bump),
                Request::Work(work) => works.push(work),
            };
        take(first, &mut group, &mut works);
        while group.len() < MAX_GROUP && works.len() < MAX_WORK {
            match receiver.try_recv() {
                Ok(request) => take(request, &mut group, &mut works),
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
        // What this group took in: answered below, all of it.
        let requested = (group.len() + works.len()) as u64;
        let mut finished = Vec::with_capacity(works.len());
        let result = commit(&pool, &highest, works, &mut finished, &times)
            .await
            .map_err(|error| error.to_string());
        commits.fetch_add(1, Ordering::Relaxed);
        times.bumps.fetch_add(group.len() as u64, Ordering::Relaxed);
        times.works.fetch_add(finished.len() as u64, Ordering::Relaxed);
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
        for bump in group {
            // A waiter that gave up (its request was cancelled) is fine.
            let _ = bump.done.send(result.clone());
        }
        // A work item the transaction never reached (a bump's statement
        // failed first) is dropped unrun; its caller sees its answer dropped.
        for done in finished {
            done(result.clone());
        }
        // Work items dropped unrun (see above) are answered too, by their
        // dropped reply: none of this group's requests is pending any more.
        pending.fetch_sub(requested, Ordering::SeqCst);
    }
}

async fn commit(
    pool: &AnyPool,
    highest: &HashMap<&str, (&str, i64)>,
    works: Vec<GroupWork>,
    finished: &mut Vec<GroupWorkDone>,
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
    for work in works {
        finished.push(work(&mut transaction).await);
    }
    add_nanos(&times.work, started);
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

    /// A [`super::GroupWork`] item queued with a bump runs in the bump's
    /// transaction: one commit for both, the item's write durable with it,
    /// and the item told `Ok` only once that commit is done (HHP-M5: the fold
    /// writer's batches share the appends' fsync). A work item queued alone
    /// commits alone, at once.
    #[tokio::test]
    async fn work_queued_with_a_bump_shares_its_commit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open_file_db(dir.path()).await;
        let store = RecordingsIndexStore::new(db.pool());
        store.ensure_row("appending", "events.ahr").await.expect("row");
        store.ensure_row("folded", "events.ahr").await.expect("row");
        let work = |seq: i64, told: tokio::sync::oneshot::Sender<Result<(), String>>| {
            super::group_work(move |conn| {
                Box::pin(async move {
                    sqlx::query(
                        "UPDATE recordings_index SET acknowledged_seq = ? WHERE session_id = 'folded'",
                    )
                    .bind(seq)
                    .execute(&mut *conn)
                    .await
                    .expect("the work's statement");
                    let done: super::GroupWorkDone = Box::new(move |outcome| {
                        let _ = told.send(outcome);
                    });
                    done
                })
            })
        };

        // On this one-thread runtime the committer runs only once this test
        // waits: the work item and the bump are both queued by then.
        let (told, outcome) = tokio::sync::oneshot::channel();
        assert!(db.run_in_group_commit(work(5, told)).is_ok());
        assert_eq!(db.group_commit_pending(), 1, "the work item is pending");
        db.bump_acknowledged_seq_grouped("appending", "events.ahr", 9)
            .await
            .expect("bump");
        assert_eq!(outcome.await.expect("told"), Ok(()));
        assert_eq!(db.hwm_group_commits(), 1, "one transaction for both");
        let totals = db.hwm_commit_breakdown();
        assert_eq!((totals.bumps, totals.works), (1, 1));
        for (session, seq) in [("appending", 9), ("folded", 5)] {
            let row = store.get(session).await.expect("get").expect("row");
            assert_eq!(row.acknowledged_seq, seq, "{session}");
        }

        let (told, outcome) = tokio::sync::oneshot::channel();
        assert!(db.run_in_group_commit(work(6, told)).is_ok());
        assert_eq!(outcome.await.expect("told"), Ok(()));
        assert_eq!(db.hwm_group_commits(), 2, "a lone work item commits alone");
        assert_eq!(
            db.group_commit_pending(),
            0,
            "nothing is pending once answered"
        );
        assert_eq!(
            store.get("folded").await.expect("get").expect("row").acknowledged_seq,
            6
        );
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
        assert_eq!(db.group_commit_pending(), 0, "nothing before the first bump");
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
        assert_eq!(db.group_commit_pending(), 0, "nothing pending once answered");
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
