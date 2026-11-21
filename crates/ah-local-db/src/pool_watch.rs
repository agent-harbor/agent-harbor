// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The database pool's saturation watch: an error in the log when the pool
//! has had no free connection for longer than a request may wait for one.
//!
//! On SQLite one transaction at a time holds the writer. A holder that, with
//! the writer taken, waits for something only another pooled connection can
//! give (a second connection, or a lock whose holder waits for the writer)
//! empties the pool: every other writer waits for the writer holding its
//! connection, and every request then waits for a connection until its
//! acquire timeout. The fleet hub answered nothing authenticated that way
//! until it was restarted (2026-11-20, about 45 minutes after each start);
//! the holder was never identified from the stack dumps.
//!
//! The watch cannot release a connection: a checked-out connection belongs
//! to the future that holds it, and only that future can commit or roll its
//! transaction back. What it does is say so, with the pool's numbers and how
//! long it has been saturated, once when the saturation passes the threshold,
//! again every threshold while it lasts, and once when it ends, so an
//! operator restarting the server knows why and a recurrence is in the log.
//! With the pool's [`CheckoutLedger`] each report also names the
//! longest-held connections and the stacks that took them: the holder.

use std::backtrace::Backtrace;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sqlx::AnyPool;
use tracing::{error, warn};

/// How long the pool may have no free connection before the watch reports
/// it: the shared pool's acquire timeout, after which waiting requests
/// already fail.
pub const DEFAULT_SATURATION_THRESHOLD: Duration = Duration::from_secs(30);

/// How many of the longest-held checkouts a saturation report names.
pub const REPORTED_CHECKOUTS: usize = 4;

/// Two observations of one connection's creation time closer than this are
/// the same connection: sqlx gives a hook only the connection's age, and the
/// creation time derived from it moves by the time between two readings of
/// the clock.
const SAME_CONNECTION: Duration = Duration::from_millis(1);

/// How far the creation time recorded in `after_connect` may be from the one
/// sqlx then gives the connection. sqlx takes it when the hook's future has
/// finished, and the task can be descheduled in between; the first hook that
/// reports the real age replaces the nearest estimate.
const OPENED_CONNECTION: Duration = Duration::from_secs(1);

/// The most entries the ledger keeps. A pool has far fewer connections; the
/// bound only stops entries that lost their connection without a hook from
/// growing the ledger, oldest estimate dropped first.
const MAX_ENTRIES: usize = 1024;

/// Where and when the pool's checked-out connections were taken, so that a
/// saturation report can name the code holding the pool.
///
/// The pool's hooks feed it ([`Self::opened`] from `after_connect`,
/// [`Self::checked_out`] from `before_acquire`, [`Self::returned`] from
/// `after_release`). sqlx gives the hooks no identity for a connection, only
/// its age, so a connection is identified by its creation time
/// (`now - age`). The site is the stack of the acquiring task, captured
/// unresolved at the checkout (a stack walk, tens of microseconds) and
/// resolved only when it is reported. In a debug build the async functions
/// awaiting the connection appear in it as their `{{closure}}` frames; a
/// release build inlines most of them, and its stack may name only the
/// frames that survive.
///
/// An entry can outlive its connection when sqlx closes a connection without
/// running a hook: the pool closing, or the idle reaper closing a connection
/// that `min_connections` opened and nobody took. The pool's lifetime limit
/// is applied in the hooks rather than by sqlx, so a connection retired at
/// its return still leaves the ledger ([`Self::within_lifetime`]); and a
/// report first drops the entries in excess of the connections actually
/// checked out, oldest estimate first ([`Self::longest_held`]).
#[derive(Debug, Default)]
pub struct CheckoutLedger {
    entries: Mutex<Vec<Checkout>>,
}

#[derive(Debug)]
struct Checkout {
    created: Instant,
    /// Whether `created` is the estimate of `after_connect`
    /// ([`OPENED_CONNECTION`]) rather than derived from sqlx's age.
    estimated: bool,
    since: Instant,
    site: Arc<Backtrace>,
}

/// One checked-out connection as a saturation report names it.
#[derive(Debug, Clone)]
pub struct HeldCheckout {
    /// How long the connection has been checked out.
    pub held: Duration,
    /// How old the connection is.
    pub connection_age: Duration,
    /// Whether the connection has not been seen by a hook since it was
    /// opened (its creation time is the estimate of `after_connect`).
    pub newly_opened: bool,
    /// The acquiring task's stack at the checkout.
    pub site: Arc<Backtrace>,
}

impl CheckoutLedger {
    fn entries(&self) -> std::sync::MutexGuard<'_, Vec<Checkout>> {
        // A panic while the lock was held leaves only diagnostics behind.
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The entry of the connection created at `created` (sqlx's age): the
    /// nearest one within [`SAME_CONNECTION`], or else the nearest estimated
    /// one within [`OPENED_CONNECTION`].
    fn position(entries: &[Checkout], created: Instant) -> Option<usize> {
        let gap = |entry: &Checkout| {
            if entry.created > created {
                entry.created - created
            } else {
                created - entry.created
            }
        };
        let nearest = |estimated: bool, window: Duration| {
            entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.estimated == estimated && gap(entry) < window)
                .min_by_key(|(_, entry)| gap(entry))
                .map(|(index, _)| index)
        };
        nearest(false, SAME_CONNECTION).or_else(|| nearest(true, OPENED_CONNECTION))
    }

    /// Record that a connection of `age` (sqlx's `PoolConnectionMetadata`)
    /// was handed out at `now`, from the current task's stack.
    pub fn checked_out(&self, age: Duration, now: Instant) {
        let created = now.checked_sub(age).unwrap_or(now);
        let checkout = Checkout {
            created,
            estimated: false,
            since: now,
            site: Arc::new(Backtrace::force_capture()),
        };
        let mut entries = self.entries();
        match Self::position(&entries, created) {
            Some(index) => entries[index] = checkout,
            None => Self::push(&mut entries, checkout),
        }
    }

    /// Record that a connection was opened at `now` for the current task:
    /// called last in `after_connect`, whose age sqlx gives as zero. A new
    /// connection has no entry yet, so it is always added.
    pub fn opened(&self, now: Instant) {
        let checkout = Checkout {
            created: now,
            estimated: true,
            since: now,
            site: Arc::new(Backtrace::force_capture()),
        };
        Self::push(&mut self.entries(), checkout);
    }

    fn push(entries: &mut Vec<Checkout>, checkout: Checkout) {
        if entries.len() >= MAX_ENTRIES {
            Self::drop_oldest(entries);
        }
        entries.push(checkout);
    }

    /// Drop the entry most likely to have lost its connection: the oldest
    /// estimate, else the oldest entry.
    fn drop_oldest(entries: &mut Vec<Checkout>) {
        let oldest = |estimated_only: bool| {
            entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| !estimated_only || entry.estimated)
                .min_by_key(|(_, entry)| entry.since)
                .map(|(index, _)| index)
        };
        if let Some(index) = oldest(true).or_else(|| oldest(false)) {
            entries.swap_remove(index);
        }
    }

    /// Record that the connection of `age` came back at `now`.
    pub fn returned(&self, age: Duration, now: Instant) {
        let created = now.checked_sub(age).unwrap_or(now);
        let mut entries = self.entries();
        if let Some(index) = Self::position(&entries, created) {
            entries.swap_remove(index);
        }
    }

    /// Whether a connection of `age` may stay in a pool whose connections
    /// live at most `lifetime` (`None`: no limit).
    pub fn within_lifetime(age: Duration, lifetime: Option<Duration>) -> bool {
        lifetime.is_none_or(|lifetime| age < lifetime)
    }

    /// How many connections the ledger has as checked out.
    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// Whether the ledger has no connection as checked out.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The `limit` longest-held checkouts at `now`, longest first, after
    /// dropping the entries in excess of the `checked_out` connections the
    /// pool reports (estimates first, oldest first: connections the idle
    /// reaper closed without a hook). An excess left among exact entries
    /// (a return the ledger missed) stays and is reported as it is.
    pub fn longest_held(
        &self,
        now: Instant,
        limit: usize,
        checked_out: usize,
    ) -> Vec<HeldCheckout> {
        let mut entries = self.entries();
        while entries.len() > checked_out && entries.iter().any(|entry| entry.estimated) {
            Self::drop_oldest_estimate(&mut entries);
        }
        let mut held: Vec<HeldCheckout> = entries
            .iter()
            .map(|entry| HeldCheckout {
                held: now.saturating_duration_since(entry.since),
                connection_age: now.saturating_duration_since(entry.created),
                newly_opened: entry.estimated,
                site: entry.site.clone(),
            })
            .collect();
        drop(entries);
        held.sort_by(|a, b| b.held.cmp(&a.held));
        held.truncate(limit);
        held
    }

    fn drop_oldest_estimate(entries: &mut Vec<Checkout>) {
        if let Some(index) = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.estimated)
            .min_by_key(|(_, entry)| entry.since)
            .map(|(index, _)| index)
        {
            entries.swap_remove(index);
        }
    }
}

/// `options` with the hooks that keep `ledger` current, and with the pool's
/// connection `lifetime` applied by those hooks instead of by sqlx (see
/// [`CheckoutLedger`]): a connection that reaches it is closed at its
/// return, or when it is next taken from the idle set. The caller records a
/// newly opened connection itself, last in its `after_connect` hook
/// ([`CheckoutLedger::opened`]), since a pool has one such hook.
pub fn with_checkout_hooks(
    options: sqlx::any::AnyPoolOptions,
    ledger: Arc<CheckoutLedger>,
    lifetime: Option<Duration>,
) -> sqlx::any::AnyPoolOptions {
    let returns = ledger.clone();
    options
        .max_lifetime(None)
        .before_acquire(move |_conn, meta| {
            let keep = CheckoutLedger::within_lifetime(meta.age, lifetime);
            if keep {
                ledger.checked_out(meta.age, Instant::now());
            }
            Box::pin(async move { Ok(keep) })
        })
        .after_release(move |_conn, meta| {
            returns.returned(meta.age, Instant::now());
            let keep = CheckoutLedger::within_lifetime(meta.age, lifetime);
            Box::pin(async move { Ok(keep) })
        })
}

/// What the watch reports after an observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaturationReport {
    /// The pool has had no free connection for this long.
    Saturated(Duration),
    /// The pool has a free connection again, after this long without one.
    Recovered(Duration),
}

/// When the pool was last seen with a free connection, and when its
/// saturation was last reported.
#[derive(Debug)]
pub struct SaturationTracker {
    threshold: Duration,
    saturated_since: Option<Instant>,
    reported_at: Option<Instant>,
}

impl SaturationTracker {
    /// A tracker that reports a saturation lasting `threshold` or longer.
    pub fn new(threshold: Duration) -> Self {
        Self {
            threshold,
            saturated_since: None,
            reported_at: None,
        }
    }

    /// Record whether the pool is saturated (every connection checked out,
    /// none idle) at `now`; what to report, if anything.
    pub fn observe(&mut self, now: Instant, saturated: bool) -> Option<SaturationReport> {
        if !saturated {
            let since = self.saturated_since.take()?;
            return self
                .reported_at
                .take()
                .map(|_| SaturationReport::Recovered(now.saturating_duration_since(since)));
        }
        let since = *self.saturated_since.get_or_insert(now);
        let lasted = now.saturating_duration_since(since);
        let due = match self.reported_at {
            None => lasted >= self.threshold,
            Some(at) => now.saturating_duration_since(at) >= self.threshold,
        };
        if due {
            self.reported_at = Some(now);
            Some(SaturationReport::Saturated(lasted))
        } else {
            None
        }
    }
}

/// Watch `pool` (named `name` in the log) for saturation, sampling it four
/// times per `threshold`, until the task is aborted or the pool closed. With
/// the pool's `checkouts` ledger, each saturation report also logs the
/// [`REPORTED_CHECKOUTS`] longest-held connections and where they were taken.
pub fn spawn_saturation_watch(
    pool: AnyPool,
    name: &'static str,
    threshold: Duration,
    checkouts: Option<Arc<CheckoutLedger>>,
) -> tokio::task::JoinHandle<()> {
    let every = (threshold / 4).max(Duration::from_millis(250));
    tokio::spawn(async move {
        let mut tracker = SaturationTracker::new(threshold);
        let max = pool.options().get_max_connections();
        while !pool.is_closed() {
            tokio::time::sleep(every).await;
            let size = pool.size();
            let idle = pool.num_idle();
            let saturated = size >= max && idle == 0;
            let now = Instant::now();
            let report = tracker.observe(now, saturated);
            if let (Some(SaturationReport::Saturated(_)), Some(ledger)) = (report, &checkouts) {
                let checked_out = usize::try_from(size).unwrap_or(usize::MAX).saturating_sub(idle);
                let held = ledger.longest_held(now, REPORTED_CHECKOUTS, checked_out);
                let entries = ledger.len();
                // Resolving a stack reads the binary's symbols: off the
                // async workers.
                let sites = tokio::task::spawn_blocking(move || {
                    held.into_iter().map(|held| (held.site.to_string(), held)).collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                for (rank, (site, held)) in sites.iter().enumerate() {
                    error!(
                        pool = name,
                        rank,
                        held_s = held.held.as_secs(),
                        connection_age_s = held.connection_age.as_secs(),
                        newly_opened = held.newly_opened,
                        checked_out,
                        ledger_entries = entries,
                        "a connection of the saturated pool has been checked out for {}s, \
                         taken at:\n{}",
                        held.held.as_secs(),
                        site
                    );
                }
            }
            match report {
                Some(SaturationReport::Saturated(lasted)) => error!(
                    pool = name,
                    connections = size,
                    idle,
                    saturated_for_s = lasted.as_secs(),
                    "the database pool has had no free connection at any sample for {}s: if \
                     this lasts, a transaction is likely held while it waits for something only \
                     another connection can give (a second connection, or a lock whose holder \
                     waits for the database writer)",
                    lasted.as_secs()
                ),
                Some(SaturationReport::Recovered(lasted)) => warn!(
                    pool = name,
                    saturated_for_s = lasted.as_secs(),
                    "the database pool has a free connection again"
                ),
                None => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saturation is reported once it lasts the threshold, again every
    /// threshold while it lasts, and its end once; a shorter one, or a pool
    /// with a free connection, is not reported.
    #[test]
    fn a_saturation_is_reported_past_the_threshold_and_its_end_once() {
        let threshold = Duration::from_secs(30);
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut tracker = SaturationTracker::new(threshold);

        assert_eq!(tracker.observe(at(0), false), None);
        assert_eq!(tracker.observe(at(1), true), None);
        assert_eq!(tracker.observe(at(20), true), None);
        assert_eq!(
            tracker.observe(at(25), false),
            None,
            "shorter than the threshold"
        );

        assert_eq!(tracker.observe(at(40), true), None);
        assert_eq!(
            tracker.observe(at(70), true),
            Some(SaturationReport::Saturated(Duration::from_secs(30)))
        );
        assert_eq!(tracker.observe(at(90), true), None);
        assert_eq!(
            tracker.observe(at(100), true),
            Some(SaturationReport::Saturated(Duration::from_secs(60)))
        );
        assert_eq!(
            tracker.observe(at(105), false),
            Some(SaturationReport::Recovered(Duration::from_secs(65)))
        );
        assert_eq!(tracker.observe(at(106), false), None);
    }

    /// A pool opened with the ledger's hooks, and the ledger: one
    /// connection at most, so a held transaction saturates it.
    async fn ledger_pool(lifetime: Option<Duration>) -> (AnyPool, Arc<CheckoutLedger>) {
        sqlx::any::install_default_drivers();
        let ledger = Arc::new(CheckoutLedger::default());
        let opened = ledger.clone();
        let pool = with_checkout_hooks(
            sqlx::any::AnyPoolOptions::new().min_connections(0).max_connections(1),
            ledger.clone(),
            lifetime,
        )
        .after_connect(move |_conn, _meta| {
            let opened = opened.clone();
            Box::pin(async move {
                opened.opened(Instant::now());
                Ok(())
            })
        })
        .connect_lazy("sqlite::memory:")
        .expect("pool");
        (pool, ledger)
    }

    async fn until_empty(ledger: &CheckoutLedger) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ledger.is_empty() {
            assert!(
                Instant::now() < deadline,
                "the return never reached the ledger: {ledger:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A transaction this function holds is in the ledger, named by a stack
    /// that passes through this function, on a newly opened connection and
    /// again on the same connection taken from the idle set; each return
    /// takes it out.
    #[tokio::test]
    async fn the_ledger_names_where_a_held_connection_was_taken() {
        let (pool, ledger) = ledger_pool(None).await;
        for round in ["opened", "idle"] {
            let tx = pool.begin().await.expect("transaction");
            let held = ledger.longest_held(Instant::now(), REPORTED_CHECKOUTS, usize::MAX);
            assert_eq!(held.len(), 1, "{round}: one connection checked out");
            let site = held[0].site.to_string();
            assert!(
                site.contains("the_ledger_names_where_a_held_connection_was_taken"),
                "{round}: the site names the holder:\n{site}"
            );
            drop(tx);
            until_empty(&ledger).await;
        }
        assert_eq!(pool.size(), 1, "the idle round reused the connection");
    }

    /// A connection past its lifetime is closed at its return and leaves the
    /// ledger; the next checkout opens a new one.
    #[tokio::test]
    async fn a_connection_past_its_lifetime_is_closed_at_its_return() {
        let (pool, ledger) = ledger_pool(Some(Duration::from_millis(50))).await;
        let tx = pool.begin().await.expect("transaction");
        tokio::time::sleep(Duration::from_millis(80)).await;
        drop(tx);
        until_empty(&ledger).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while pool.size() != 0 {
            assert!(Instant::now() < deadline, "the old connection stayed open");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _tx = pool.begin().await.expect("a new connection");
        assert_eq!(ledger.len(), 1);
    }

    /// The longest-held checkouts come first, and a return matches its own
    /// connection only.
    #[test]
    fn the_longest_held_come_first_and_a_return_matches_its_connection() {
        let ledger = CheckoutLedger::default();
        let start = Instant::now();
        let age = Duration::from_millis;
        // Connections created 10 s and 5 s before `start + 10 s`.
        ledger.checked_out(age(0), start);
        ledger.checked_out(age(0), start + Duration::from_secs(5));
        let now = start + Duration::from_secs(10);
        let held = ledger.longest_held(now, REPORTED_CHECKOUTS, usize::MAX);
        assert_eq!(
            held.iter().map(|h| h.held.as_secs()).collect::<Vec<_>>(),
            vec![10, 5]
        );
        ledger.returned(age(5_000), now);
        let held = ledger.longest_held(now, REPORTED_CHECKOUTS, usize::MAX);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].connection_age, Duration::from_secs(10));
    }

    /// The creation time `after_connect` estimates is matched by the nearest
    /// real one within a second, which replaces it; a real one matches only
    /// its own connection.
    #[test]
    fn an_opened_connections_estimate_is_replaced_by_its_real_creation_time() {
        let ledger = CheckoutLedger::default();
        let start = Instant::now();
        ledger.opened(start);
        ledger.opened(start + Duration::from_secs(3));
        // sqlx created the first one 20 ms after the hook's reading.
        let created = start + Duration::from_millis(20);
        let now = start + Duration::from_secs(5);
        ledger.checked_out(now - created, now);
        assert_eq!(ledger.len(), 2, "the estimate was replaced, not added to");
        ledger.returned(now - created, now);
        assert_eq!(ledger.len(), 1);
        let left = ledger.longest_held(now, REPORTED_CHECKOUTS, usize::MAX);
        assert_eq!(
            left[0].connection_age,
            Duration::from_secs(2),
            "the other connection"
        );
        // A connection created 1.5 s after the remaining estimate is another.
        ledger.returned(now - (start + Duration::from_millis(4_500)), now);
        assert_eq!(ledger.len(), 1);
    }

    /// Two connections opened in the same instant (a burst growing the pool)
    /// are two entries, each matched by its own return.
    #[test]
    fn connections_opened_together_are_kept_apart() {
        let ledger = CheckoutLedger::default();
        let start = Instant::now();
        ledger.opened(start);
        ledger.opened(start);
        assert_eq!(
            ledger.len(),
            2,
            "a new connection never replaces another's entry"
        );
        let now = start + Duration::from_secs(2);
        // sqlx created them 1 ms and 2 ms after the hooks' readings.
        ledger.returned(now - (start + Duration::from_millis(1)), now);
        assert_eq!(ledger.len(), 1);
        ledger.returned(now - (start + Duration::from_millis(2)), now);
        assert!(ledger.is_empty());
    }

    /// A report drops the entries in excess of the connections the pool has
    /// checked out, estimates first, oldest first, so a connection the idle
    /// reaper closed unseen does not take the holder's place; an excess
    /// among exact entries stays.
    #[test]
    fn a_report_drops_estimates_the_pool_no_longer_has() {
        let ledger = CheckoutLedger::default();
        let start = Instant::now();
        // Opened by `min_connections` and reaped without a hook.
        ledger.opened(start);
        // The holder, taken 5 s later from the idle set.
        ledger.checked_out(Duration::from_secs(2), start + Duration::from_secs(5));
        let now = start + Duration::from_secs(100);
        let held = ledger.longest_held(now, REPORTED_CHECKOUTS, 1);
        assert_eq!(held.len(), 1);
        assert!(
            !held[0].newly_opened,
            "the holder is reported, not the stale estimate"
        );
        assert_eq!(held[0].held, Duration::from_secs(95));
        assert_eq!(ledger.len(), 1, "the stale estimate is gone for good");
        assert_eq!(ledger.longest_held(now, REPORTED_CHECKOUTS, 0).len(), 1);
    }

    /// The runtime pool of a SQLite file database keeps the ledger: a
    /// transaction this function holds is named by its stack.
    #[tokio::test]
    async fn a_file_databases_pool_names_its_holders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}", dir.path().join("daemon.sqlite").display());
        let db = crate::Database::open(&url, &crate::PoolConfig::default()).await.expect("open");
        let ledger = db.checkouts().expect("the runtime pool keeps a ledger");
        let tx = db.pool().begin().await.expect("transaction");
        let held = ledger.longest_held(Instant::now(), usize::MAX, usize::MAX);
        assert!(
            held.iter().any(|held| held
                .site
                .to_string()
                .contains("a_file_databases_pool_names_its_holders")),
            "the holder is named: {held:#?}"
        );
        drop(tx);
    }

    /// The watch sees a pool whose one connection a transaction holds as
    /// saturated, and one whose connection is back as free.
    #[tokio::test]
    async fn the_watch_sees_a_held_pool_as_saturated() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        let max = pool.options().get_max_connections();
        let tx = pool.begin().await.expect("transaction");
        assert!(
            pool.size() >= max && pool.num_idle() == 0,
            "held: saturated"
        );
        drop(tx);
        let deadline = Instant::now() + Duration::from_secs(10);
        while pool.num_idle() == 0 {
            assert!(Instant::now() < deadline, "the connection never came back");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
