// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! "Session S's queue changed", told to whoever in this process waits for it
//! (`specs/Auto-Daemonization.md` § "Work that runs once per host", R9;
//! RA-M7a of the Single-Instance Work plan).
//!
//! A reader of a session's queue (`ah agent notifications`, the recorder's
//! injection) used to look at it on a timer. The daemon writes the queue
//! rows ([`crate::AgentEventQueue`]'s append, supersede and retract), so it
//! can say when one was written instead: each of the three calls
//! [`signal`] after its transaction commits, and a reader's held request
//! ([`crate::drain_endpoint::DrainOp::Wait`]) waits on [`QueueSignals`].
//!
//! **Versions, not times.** Every signal stamps its session with the next
//! value of one process-wide counter, and a waiter says which version it has
//! seen. A wait for a version older than the session's current one returns
//! at once, so a change committed between a reader's last read and its next
//! wait is never missed. Because the counter is process-wide, a session's
//! entry can be dropped and made again without its version ever going back:
//! a new entry starts at the counter's current value, which at worst wakes a
//! waiter once for nothing.
//!
//! **Across a restart.** A reader keeps the version it last saw when the
//! daemon restarts, so a new daemon's versions must not repeat the old one's.
//! Waits compare versions by order, so the counter starts at the microseconds
//! since the epoch when the process made its signals ([`QueueSignals::new`]):
//! a later start begins above every version an earlier one handed out, unless
//! it handed out more than a million a second. For a clock that stepped back,
//! a version above the counter can only come from an earlier process, so a
//! wait from one is answered "changed" at once and the reader reads.
//!
//! **Bounded.** An entry exists only while something waits on its session:
//! a signal to a session nobody waits on leaves no entry, the last waiter
//! leaving removes it ([`QueueSignals::prune`], at every signal and every
//! wait), and [`QueueSignals::session_ended`] removes it outright.
//!
//! **Writes this process does not make.** While the daemon is up every queue
//! write goes through it (RA-M1b), except one it declines with "write it
//! yourself" (`RefusalKind::falls_back_to_direct_write`), which the writer
//! makes straight to the file. The daemon sees those with
//! [`ForeignQueueWrites::watch`]: once a second it reads
//! `PRAGMA data_version` on a connection of its own, whose statements are
//! not logged, and when another connection committed, it names the sessions
//! that gained a queue row and they are signalled; when it cannot tell,
//! every waiter is. It watches the queue's own database, so it works whatever
//! the daemon's main database is. In the single-owner PostgreSQL mode the queue
//! is in the hub's PostgreSQL ([`crate::queue_pool`]), where the writers it
//! finds are the other processes on that database, and it reads the table's
//! `seq` identity each second instead. The readers keep a long backstop read for
//! anything else.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::watch;

/// A session's queue, as the signal names it: its organization and id.
type SessionKey = (String, String);

/// The per-session change signals of one process.
#[derive(Debug)]
pub struct QueueSignals {
    /// The last version handed out, process-wide.
    counter: AtomicU64,
    /// The sessions something waits on, each with its current version.
    sessions: Mutex<HashMap<SessionKey, watch::Sender<u64>>>,
}

/// What a [`QueueSignals::wait`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitOutcome {
    /// The session's version is newer than the one the waiter had seen.
    pub changed: bool,
    /// The version to wait from next.
    pub version: u64,
}

impl Default for QueueSignals {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueSignals {
    /// Signals whose counter starts at the microseconds since the epoch now
    /// (module docs, "Across a restart").
    #[must_use]
    pub fn new() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_micros()).unwrap_or(u64::MAX / 2)
            });
        Self::starting_at(now)
    }

    /// Signals whose counter starts at `version` (tests: a process whose
    /// clock stepped back, or one that counts from 0).
    #[must_use]
    pub fn starting_at(version: u64) -> Self {
        Self {
            counter: AtomicU64::new(version),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// The signals of this process: the one [`signal`] stamps.
    pub fn global() -> &'static QueueSignals {
        static GLOBAL: OnceLock<QueueSignals> = OnceLock::new();
        GLOBAL.get_or_init(QueueSignals::new)
    }

    /// The session's queue changed: wake whoever waits on it. Called after
    /// the write's transaction committed, never before.
    pub fn signal(&self, org_id: &str, session_id: &str) {
        let version = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        let key = (org_id.to_string(), session_id.to_string());
        if let Some(sender) = sessions.get(&key) {
            if sender.receiver_count() == 0 {
                sessions.remove(&key);
            } else {
                sender.send_replace(version);
            }
        }
    }

    /// Wake every waiter: a change happened whose sessions are not known.
    pub fn signal_all(&self) {
        let version = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        sessions.retain(|_, sender| sender.receiver_count() > 0);
        for sender in sessions.values() {
            sender.send_replace(version);
        }
    }

    /// The session ended: nothing more will be written to its queue, so its
    /// entry goes. A waiter holding it is woken (its sender is gone) and
    /// answered "changed", so it reads the session's end at once. The end is
    /// also a change in itself: the counter moves, so a waiter that was
    /// between waits when it happened finds a newer version at its next one
    /// rather than waiting out its bound.
    pub fn session_ended(&self, org_id: &str, session_id: &str) {
        self.counter.fetch_add(1, Ordering::SeqCst);
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        sessions.remove(&(org_id.to_string(), session_id.to_string()));
    }

    /// The process-wide version now. A reader that takes it before it reads
    /// and then waits [`Self::wait`] from it misses no change committed in
    /// between: a session's entry made after the change starts at the newer
    /// counter, so the wait returns at once.
    pub fn current_version(&self) -> u64 {
        self.counter.load(Ordering::SeqCst)
    }

    /// Wait until the session's version is newer than `after`, or `max`
    /// passes. Returns at once when it already is, and when `after` is newer
    /// than any version this process handed out: it came from an earlier
    /// process (module docs, "Across a restart"), and the waiter must read.
    pub async fn wait(
        &self,
        org_id: &str,
        session_id: &str,
        after: u64,
        max: Duration,
    ) -> WaitOutcome {
        let now = self.counter.load(Ordering::SeqCst);
        if after > now {
            return WaitOutcome {
                changed: true,
                version: now,
            };
        }
        let mut receiver = self.subscribe(org_id, session_id);
        let current = *receiver.borrow_and_update();
        if current > after {
            return WaitOutcome {
                changed: true,
                version: current,
            };
        }
        let deadline = tokio::time::Instant::now() + max;
        let outcome = loop {
            match tokio::time::timeout_at(deadline, receiver.changed()).await {
                // A signal. Only a version past what the waiter had seen ends
                // the wait; anything older keeps it waiting.
                Ok(Ok(())) => {
                    let version = *receiver.borrow_and_update();
                    if version > after {
                        break WaitOutcome {
                            changed: true,
                            version,
                        };
                    }
                }
                // The entry went (the session ended): read the queue now.
                Ok(Err(_)) => {
                    break WaitOutcome {
                        changed: true,
                        version: self.counter.load(Ordering::SeqCst).max(after),
                    };
                }
                Err(_) => {
                    break WaitOutcome {
                        changed: false,
                        version: after,
                    };
                }
            }
        };
        drop(receiver);
        self.prune(org_id, session_id);
        outcome
    }

    /// A receiver for the session, making its entry (at the counter's
    /// current value) when there is none.
    fn subscribe(&self, org_id: &str, session_id: &str) -> watch::Receiver<u64> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        let key = (org_id.to_string(), session_id.to_string());
        if let Some(sender) = sessions.get(&key) {
            return sender.subscribe();
        }
        let (sender, receiver) = watch::channel(self.counter.load(Ordering::SeqCst));
        sessions.insert(key, sender);
        receiver
    }

    /// Remove the session's entry if nothing waits on it any more.
    fn prune(&self, org_id: &str, session_id: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        let key = (org_id.to_string(), session_id.to_string());
        if sessions.get(&key).is_some_and(|sender| sender.receiver_count() == 0) {
            sessions.remove(&key);
        }
    }

    /// How many sessions have an entry (tests: the map stays bounded).
    pub fn entries(&self) -> usize {
        self.sessions.lock().unwrap_or_else(|poison| poison.into_inner()).len()
    }
}

/// [`QueueSignals::signal`] on this process's signals.
pub fn signal(org_id: &str, session_id: &str) {
    QueueSignals::global().signal(org_id, session_id);
}

/// The look of [`ForeignQueueWrites::check`] on SQLite: each session that
/// gained a queue row past the bound rowid, with its highest one. Public so a
/// test can hold its query plan to a rowid range (`tests/agent_session_queue.rs`).
pub const FOREIGN_ROWS_SQL: &str = "SELECT org_id, session_id, MAX(rowid) FROM agent_session_events \
     NOT INDEXED WHERE rowid > ? GROUP BY org_id, session_id";

/// The queue rows another connection added, found by a handle that only
/// grows: SQLite's rowid, or the PostgreSQL table's `seq` identity.
///
/// Every write a reader must be woken for adds a row to
/// `agent_session_events`: an append of a new event, a replacement and a
/// retraction event alike. A coalesced append or a withdrawal changes a row
/// in place, which needs no wake: a reader reads the rows past its position,
/// so an unread row is read with its new content and a read one is not read
/// again. No code deletes queue rows, so the handle only grows.
///
/// **SQLite.** "Rows past the highest rowid seen" are exactly the rows added
/// since (<https://www.sqlite.org/rowidtable.html>): one writer commits at a
/// time, in rowid order. Without `AUTOINCREMENT`, SQLite reuses the highest
/// rowid once its row is deleted, which would hide the row written next:
/// `queue_rows_are_never_deleted` fails when any non-test code deletes from the
/// queue table.
///
/// **PostgreSQL.** `seq` is assigned when a row is inserted, not when its
/// transaction commits, so a row may become visible after a row with a higher
/// `seq` (<https://www.postgresql.org/docs/current/functions-sequence.html>:
/// sequence values are not rolled back and need not appear in commit order).
/// A look therefore reads from the highest `seq` seen [`OVERLAP_LOOKS`] looks
/// ago, and signals only the rows it has not signalled before. A queue
/// transaction lasts at most the daemon's write budget
/// (`queue_forward::DAEMON_WRITE_BUDGET`, 4 s) and a look runs every second, so
/// a row committed late is still inside the overlap; one later still is found
/// by its reader's backstop read. The first look takes the highest `seq` as its
/// baseline, so a row whose transaction is open when the daemon starts (a lower
/// `seq`, committed after that look) is likewise left to the reader's backstop:
/// harmless at a start, when every reader is re-reading anyway.
#[derive(Debug, Default)]
pub struct ForeignQueueWrites {
    /// The highest handle seen; `None` before the first look.
    seen: Option<i64>,
    /// PostgreSQL: the highest `seq` seen at each of the last looks, oldest
    /// first; the next look reads from the front.
    marks: std::collections::VecDeque<i64>,
    /// PostgreSQL: the `seq`s above the front mark already signalled.
    signalled: std::collections::BTreeSet<i64>,
}

/// How many looks back a PostgreSQL look reads from ([`ForeignQueueWrites`]).
pub const OVERLAP_LOOKS: usize = 8;

impl ForeignQueueWrites {
    /// Signal each session that gained a row since the last look, and
    /// return how many. The first look only records where the table stands.
    /// On an error nothing is recorded, so the next look covers the rows
    /// again; the caller wakes every waiter ([`QueueSignals::signal_all`]).
    ///
    /// `pool` is the queue's [`crate::QueuePool`], or the daemon's
    /// [`sqlx::SqlitePool`].
    pub async fn check(
        &mut self,
        pool: &(impl Into<crate::queue_pool::QueuePool> + Clone),
        signals: &QueueSignals,
    ) -> Result<usize, sqlx::Error> {
        match &pool.clone().into() {
            crate::queue_pool::QueuePool::Sqlite(pool) => self.check_sqlite(pool, signals).await,
            crate::queue_pool::QueuePool::Postgres(pool) => {
                self.check_postgres(pool, signals).await
            }
        }
    }

    async fn check_sqlite(
        &mut self,
        pool: &sqlx::SqlitePool,
        signals: &QueueSignals,
    ) -> Result<usize, sqlx::Error> {
        let Some(seen) = self.seen else {
            let newest: i64 =
                sqlx::query_scalar("SELECT COALESCE(MAX(rowid), 0) FROM agent_session_events")
                    .fetch_one(pool)
                    .await?;
            self.seen = Some(newest);
            return Ok(0);
        };
        let added: Vec<(String, String, i64)> =
            sqlx::query_as(FOREIGN_ROWS_SQL).bind(seen).fetch_all(pool).await?;
        for (org_id, session_id, newest) in &added {
            signals.signal(org_id, session_id);
            self.seen = Some(self.seen.unwrap_or(seen).max(*newest));
        }
        Ok(added.len())
    }

    async fn check_postgres(
        &mut self,
        pool: &sqlx::PgPool,
        signals: &QueueSignals,
    ) -> Result<usize, sqlx::Error> {
        let Some(seen) = self.seen else {
            let newest: i64 =
                sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM agent_session_events")
                    .fetch_one(pool)
                    .await?;
            self.seen = Some(newest);
            self.marks.push_back(newest);
            return Ok(0);
        };
        let from = self.marks.front().copied().unwrap_or(seen);
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT org_id, session_id, seq FROM agent_session_events \
             WHERE seq > $1 ORDER BY seq",
        )
        .bind(from)
        .fetch_all(pool)
        .await?;
        let mut woken = std::collections::HashSet::new();
        let mut newest = seen;
        for (org_id, session_id, seq) in rows {
            newest = newest.max(seq);
            if self.signalled.insert(seq) && woken.insert((org_id.clone(), session_id.clone())) {
                signals.signal(&org_id, &session_id);
            }
        }
        self.seen = Some(newest);
        self.marks.push_back(newest);
        while self.marks.len() > OVERLAP_LOOKS {
            self.marks.pop_front();
        }
        // Forget what is now below the window: a look never reads it again.
        if let Some(&front) = self.marks.front() {
            self.signalled = self.signalled.split_off(&(front + 1));
        }
        Ok(woken.len())
    }

    /// Every `interval`, look for other connections' commits to the queue's
    /// database and signal the sessions that gained a queue row. Runs until
    /// dropped (the daemon runs it for its lifetime).
    ///
    /// On SQLite, `PRAGMA data_version` on a connection of its own, outside
    /// the pool, changes when any *other* connection commits
    /// (<https://www.sqlite.org/pragma.html#pragma_data_version>), the pool's
    /// own included, so an unchanged value skips the look. On PostgreSQL every
    /// tick looks, through a pool of one connection whose statements are not
    /// logged ([`quiet_postgres_pool`]); the look is one range read of the
    /// `seq` index. The daemon's own writes are signalled already; looking after
    /// them finds their rows and signals them again, which costs a woken reader
    /// one read that finds nothing new. When the database cannot be read, every
    /// waiter is woken, each tick, until it can.
    pub async fn watch(
        pool: impl Into<crate::queue_pool::QueuePool>,
        signals: &QueueSignals,
        interval: Duration,
    ) {
        let pool = match pool.into() {
            crate::queue_pool::QueuePool::Postgres(pg) => {
                crate::queue_pool::QueuePool::Postgres(quiet_postgres_pool(&pg))
            }
            sqlite => sqlite,
        };
        let mut foreign = Self::default();
        let mut connection: Option<sqlx::SqliteConnection> = None;
        let mut last: Option<i64> = None;
        let mut ticks = tokio::time::interval(interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            if let Some(sqlite) = pool.as_sqlite() {
                let version = match data_version(sqlite, &mut connection).await {
                    Ok(version) => version,
                    Err(error) => {
                        tracing::debug!(
                            component = "ah-notification-routing",
                            operation = "queue_signal",
                            "could not read the queue database's data_version; waking every \
                             waiter: {error}"
                        );
                        connection = None;
                        signals.signal_all();
                        continue;
                    }
                };
                if last == Some(version) {
                    continue;
                }
                last = Some(version);
            }
            if let Err(error) = foreign.check(&pool, signals).await {
                tracing::debug!(
                    component = "ah-notification-routing",
                    operation = "queue_signal",
                    "could not look for queue writes this process did not make; waking every \
                     waiter: {error}"
                );
                signals.signal_all();
            }
        }
    }
}

/// How often the daemon looks for queue writes it did not make.
pub const FOREIGN_WRITE_LOOK_INTERVAL: Duration = Duration::from_secs(1);

/// A pool of one connection to `pool`'s database whose statements are not
/// logged, for the PostgreSQL watch: a look once a second would otherwise log
/// a statement once a second for the daemon's lifetime.
/// <https://docs.rs/sqlx/0.8/sqlx/trait.ConnectOptions.html#method.disable_statement_logging>
fn quiet_postgres_pool(pool: &sqlx::PgPool) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .min_connections(0)
        .max_connections(1)
        .idle_timeout(Some(Duration::from_secs(60)))
        .acquire_timeout(Duration::from_secs(10))
        .connect_lazy_with(sqlx::ConnectOptions::disable_statement_logging(
            (*pool.connect_options()).clone(),
        ))
}

/// `PRAGMA data_version` on the watch's own connection, outside the pool
/// so the pool's commits count as another connection's.
///
/// The connection is opened with the pool's options (the same file, key and
/// pragmas) but with statement logging disabled: a poll once a second would
/// otherwise log a statement once a second for the daemon's lifetime, and
/// keep a test that waits for a quiet statement log from ever seeing one.
/// <https://docs.rs/sqlx/0.8/sqlx/trait.ConnectOptions.html#method.disable_statement_logging>
async fn data_version(
    pool: &sqlx::SqlitePool,
    connection: &mut Option<sqlx::SqliteConnection>,
) -> Result<i64, sqlx::Error> {
    if connection.is_none() {
        let options = crate::store::quiet_sqlite_options(pool);
        *connection = Some(sqlx::ConnectOptions::connect(&options).await?);
    }
    let connection = connection.as_mut().ok_or(sqlx::Error::PoolClosed)?;
    sqlx::query_scalar("PRAGMA data_version").fetch_one(connection).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    /// A change committed between a reader's read and its next wait is not
    /// lost: the wait, from the version the reader had, returns at once,
    /// whether or not anything else kept the session's entry meanwhile.
    #[tokio::test(start_paused = true)]
    async fn a_change_between_the_read_and_the_wait_is_not_missed() {
        let signals = std::sync::Arc::new(QueueSignals::starting_at(0));
        for kept_by_another_waiter in [false, true] {
            let session = format!("s-{kept_by_another_waiter}");
            // Another reader of the session, waiting throughout, keeps its
            // entry in the map; without it the entry goes between waits.
            let other = kept_by_another_waiter.then(|| signals.subscribe("o", &session));
            // The reader waits and is woken by a first write.
            let waiter = tokio::spawn({
                let signals = std::sync::Arc::clone(&signals);
                let session = session.clone();
                async move { signals.wait("o", &session, 0, LONG).await }
            });
            tokio::task::yield_now().await;
            signals.signal("o", &session);
            let woken = waiter.await.expect("join");
            assert!(woken.changed, "{woken:?}");
            // The reader reads the queue; a second write commits meanwhile.
            signals.signal("o", &session);
            // Its next wait, from the version it was woken at, is answered
            // at once.
            let started = tokio::time::Instant::now();
            let next = signals.wait("o", &session, woken.version, LONG).await;
            assert!(next.changed && next.version > woken.version, "{next:?}");
            assert_eq!(started.elapsed(), Duration::ZERO, "answered at once");
            if let Some(other) = other {
                drop(other);
                signals.prune("o", &session);
            }
        }
    }

    /// A wait with nothing written ends at its bound, unchanged; a signal
    /// during the wait ends it at once; versions only grow.
    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_on_a_signal_or_its_bound() {
        let signals = std::sync::Arc::new(QueueSignals::starting_at(0));
        let started = tokio::time::Instant::now();
        let idle = signals.wait("o", "s", 0, Duration::from_secs(8)).await;
        assert_eq!(
            idle,
            WaitOutcome {
                changed: false,
                version: 0
            }
        );
        assert_eq!(started.elapsed(), Duration::from_secs(8));

        let waiter = tokio::spawn({
            let signals = std::sync::Arc::clone(&signals);
            async move { signals.wait("o", "s", 0, LONG).await }
        });
        tokio::task::yield_now().await;
        let before = tokio::time::Instant::now();
        signals.signal("o", "s");
        let woken = waiter.await.expect("join");
        assert!(woken.changed && woken.version > 0, "{woken:?}");
        assert_eq!(before.elapsed(), Duration::ZERO);

        // Another session's change does not wake this one.
        let other = tokio::spawn({
            let signals = std::sync::Arc::clone(&signals);
            let after = woken.version;
            async move { signals.wait("o", "s", after, Duration::from_secs(5)).await }
        });
        tokio::task::yield_now().await;
        signals.signal("o", "another");
        signals.signal("other-org", "s");
        let unmoved = other.await.expect("join");
        assert!(!unmoved.changed, "{unmoved:?}");
    }

    /// A session that ends while its reader is between waits is not lost:
    /// the reader's next wait, from the version it had, returns at once.
    #[tokio::test(start_paused = true)]
    async fn an_end_between_waits_is_not_missed() {
        let signals = std::sync::Arc::new(QueueSignals::starting_at(0));
        let waiter = tokio::spawn({
            let signals = std::sync::Arc::clone(&signals);
            async move { signals.wait("o", "s", 0, LONG).await }
        });
        tokio::task::yield_now().await;
        signals.signal("o", "s");
        let seen = waiter.await.expect("join").version;
        // The reader reads; meanwhile the session ends.
        signals.session_ended("o", "s");
        let started = tokio::time::Instant::now();
        let next = signals.wait("o", "s", seen, LONG).await;
        assert!(next.changed, "{next:?}");
        assert_eq!(started.elapsed(), Duration::ZERO, "answered at once");
    }

    /// The map holds only sessions something waits on: none after many
    /// signals with no waiter, none after the waiters are answered, and an
    /// ended session's entry is removed while it is waited on, waking it.
    #[tokio::test(start_paused = true)]
    async fn the_map_stays_bounded() {
        let signals = std::sync::Arc::new(QueueSignals::starting_at(0));
        for n in 0..1000 {
            signals.signal("o", &format!("s{n}"));
        }
        assert_eq!(
            signals.entries(),
            0,
            "signals with no waiter leave no entry"
        );

        let waiters: Vec<_> = (0..50)
            .map(|n| {
                let signals = std::sync::Arc::clone(&signals);
                let after = signals.current_version();
                tokio::spawn(async move { signals.wait("o", &format!("s{n}"), after, LONG).await })
            })
            .collect();
        tokio::task::yield_now().await;
        assert_eq!(signals.entries(), 50, "one entry per waited session");
        for n in 0..50 {
            signals.session_ended("o", &format!("s{n}"));
        }
        for waiter in waiters {
            assert!(
                waiter.await.expect("join").changed,
                "an ended session wakes its waiter"
            );
        }
        assert_eq!(signals.entries(), 0, "ended sessions leave no entry");

        // A wait answered by its bound removes its entry too.
        signals
            .wait(
                "o",
                "s",
                signals.current_version(),
                Duration::from_millis(10),
            )
            .await;
        assert_eq!(signals.entries(), 0);
    }
}
