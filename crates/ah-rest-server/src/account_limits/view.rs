// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-memory view of the account limits (Hub Hot-Path Performance R4;
//! `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! `GET /api/v1/account-limits` is polled by every foreground wrapper, every
//! 30 s. Read from the store, each request loaded the credential registry,
//! read six tables, and read the history of each account's two runway
//! windows (the burn samples): a cost that grows with the accounts and the
//! fleet's observations, paid per poll. This view keeps the stored part of
//! each organization's accounts ([`StoredAccounts`]) in memory, so a read
//! issues no statement: it takes the view and applies only the steps that
//! depend on the clock ([`StoredAccounts::at`]).
//!
//! The view is kept current by the writes:
//!
//! - **A change notice from this process** (every write through
//!   [`ah_local_db::AccountLimitStore::for_database`]: the observations
//!   batch, the sync, the refreshes, the bindings) names the organization
//!   and the account. The next read of that organization waits for one
//!   rebuild, so it sees the write. The rebuild reads the small
//!   organization-wide tables again, but the history only of the accounts
//!   named ([`read_stored_accounts`]'s `reuse`). Reads that arrive during it
//!   share it.
//! - **The watcher's notice** (another process's commit, seen through the
//!   database's fingerprint; PostgreSQL, where other processes of a hub
//!   write the tables) is only a safety net. It rebuilds an organization in
//!   the background, at most once per [`EXTERNAL_REBUILD_INTERVAL`], and
//!   reads do not wait for it. A lagged notice channel is handled the same
//!   way, though reads do wait for that one, since notices of this process's
//!   writes may be among those it lost.
//! - **The freshness probe** (SQLite, which has no watcher): while a daemon
//!   runs it should be the file's only writer (RA-M1b S4b), but a writer
//!   that does not announce itself must still be seen within a bound
//!   (production hotfix 191b9fa4d5's guarantee, kept when the view replaced
//!   its read cache; agent-upgrades, 2026-11-30). At most every
//!   [`SQLITE_FRESHNESS_INTERVAL`], a read starts one probe (single-flight)
//!   in the background, on the view's own read-only connection (no pool
//!   connection, no statement logged). It reads a fingerprint of the
//!   account-limit tables only ([`FINGERPRINT_SQL`]), not `PRAGMA
//!   data_version`, which moves with every commit to the file, the hub's own
//!   session and event writes too: on production 0.6.18 that started a full
//!   rebuild every interval (HF-al-view). Every rebuild reads the fingerprint
//!   before it reads the tables; a probe that finds it moved since, with no
//!   notice of this process's writes to explain it (notices are taken
//!   first, and again after a short wait, since a write's notice follows its
//!   commit), marks every organization as for a watcher's notice: another
//!   connection's write is seen within about twice the interval.
//! - **A background rebuild** (the safety net's) holds no lock a read waits
//!   for: it reads every account's history on its own, and installs its
//!   reading only when no newer one was installed meanwhile (the view's
//!   generation); when one was, the newer view keeps its rows and takes the
//!   background reading's history for each account whose runway windows did
//!   not change in between ([`StoredAccounts::with_history_of`]). A read that
//!   must see this process's write waits only for the rebuild of the
//!   accounts written (HF-al-view: it used to queue behind a full rebuild
//!   holding the same lock, a convoy of about 5 s per turn).
//! - **The rendered list** of `GET /api/v1/account-limits` is computed off
//!   the async workers and shared by the reads of the same query within one
//!   second of one view ([`AccountLimitsView::rendered_list`]).
//! - **The credential registry** (`accounts.toml`, not in the database) is
//!   checked with one `stat` per read: a changed file is read again before
//!   the read answers. The parts of an account the registry's file does not
//!   hold (a sealed payload's provider, a legacy key file) are re-read at
//!   most every [`REGISTRY_MAX_AGE`].
//!
//! A rebuild that fails keeps the previous view, logged, and is tried again
//! by a later read; the first read of an organization with no view yet
//! returns the error, as a read from the store did.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::error::ServerResult;
use ah_rest_api_contract::{AccountLimitsList, AccountLimitsQuery};

use crate::handlers::account_limits::{AccountRows, StoredAccounts};
use crate::state::AppState;

/// The most often a change seen only through the database's fingerprint
/// (another process's write, or on SQLite any commit at all) rebuilds an
/// organization's view. The hub writes these tables itself, so its own
/// notices keep the view current; this bounds what the fingerprint, which on
/// SQLite moves with every commit to the database, can cost to a known rate
/// that does not grow with the hub's write traffic (hub-perf-lead's decision,
/// 2026-11-26). A write by another process shows within this interval.
pub const EXTERNAL_REBUILD_INTERVAL: Duration = Duration::from_secs(10);

/// On SQLite, how often the freshness probe runs, and the most often a change
/// it saw rebuilds an organization (module docs): another process's write is
/// seen within about twice this.
pub const SQLITE_FRESHNESS_INTERVAL: Duration = Duration::from_secs(5);

/// The oldest the parts of the registry's accounts that `accounts.toml` does
/// not hold (a sealed payload's provider, the presence of a legacy key file)
/// may be before they are read again.
pub const REGISTRY_MAX_AGE: Duration = Duration::from_secs(30);

/// The fingerprint of the account-limit tables a view is built from: per
/// table its row count and the sum of its rows' write times (every insert
/// and update of these tables sets `updated_at_ms`), and the newest history
/// row's `rowid` (the history is only appended to by the writes the view
/// reads). Small tables, read whole; the history's `max(rowid)` is one step
/// down its b-tree. Moved by any write to these tables, by any connection,
/// and by nothing else, with these exceptions (production 0.6.18 HF-al-view,
/// accepted by hub-perf-lead): an UPDATE that writes the same
/// `updated_at_ms` a row already had (the same millisecond), an UPDATE of
/// history rows alone (the `local_seq` shift), and a DELETE of history rows
/// (pruning). The skew re-merge, which rewrites history rows, rewrites the
/// windows too, which moves it.
pub(crate) const FINGERPRINT_SQL: &str = "SELECT \
    (SELECT count(*) FROM account_limit_windows), \
    (SELECT coalesce(sum(updated_at_ms), 0) FROM account_limit_windows), \
    (SELECT count(*) FROM account_credential_facts), \
    (SELECT coalesce(sum(updated_at_ms), 0) FROM account_credential_facts), \
    (SELECT count(*) FROM account_limit_collector_state), \
    (SELECT coalesce(sum(updated_at_ms), 0) FROM account_limit_collector_state), \
    (SELECT count(*) FROM account_limit_device_status), \
    (SELECT coalesce(sum(updated_at_ms), 0) FROM account_limit_device_status), \
    (SELECT count(*) FROM account_limit_device_rosters), \
    (SELECT coalesce(sum(updated_at_ms), 0) FROM account_limit_device_rosters), \
    (SELECT count(*) FROM account_limit_latest_bindings), \
    (SELECT coalesce(sum(updated_at_ms), 0) FROM account_limit_latest_bindings), \
    (SELECT coalesce(max(rowid), 0) FROM account_limit_observations)";

/// A reading of [`FINGERPRINT_SQL`].
type Fingerprint = Vec<i64>;

/// How long a probe that saw the fingerprint move waits for the notices of
/// this process's writes before it calls the change another connection's:
/// a write's notice is sent just after its commit.
const NOTICE_GRACE: Duration = Duration::from_millis(250);

/// The longest a read waits for the view to take this process's writes it
/// saw (production 0.6.18 HF-al-view2): past it, the read serves the view it
/// has, counted as a stale serve (`ah_hub_account_limits_view_stale_serves_total`).
/// A saturated pool or a stream of writes cannot hold a read longer.
pub const VIEW_WAIT_BOUND: Duration = Duration::from_secs(2);

/// The longest a read waits for an organization's first view (there is no
/// earlier one to serve).
pub const FIRST_VIEW_WAIT: Duration = Duration::from_secs(30);

/// The written mark of a change notice that names no account: the
/// organization-wide tables, which every rebuild reads.
const NO_ACCOUNT: &str = "";

/// The view of a database's account limits (module docs). One per database
/// ([`ah_local_db::Database::extension`]).
#[derive(Default)]
pub struct AccountLimitsView {
    inner: Mutex<Inner>,
    /// How many rebuilds read every account's history.
    full_rebuilds: AtomicU64,
    /// How many rebuilds read only the named accounts' history.
    targeted_rebuilds: AtomicU64,
}

impl std::fmt::Debug for AccountLimitsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountLimitsView")
            .field("full_rebuilds", &self.full_rebuilds)
            .field("targeted_rebuilds", &self.targeted_rebuilds)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Inner {
    /// The database's change notices, subscribed on first use (which, on
    /// PostgreSQL, also keeps the database's fingerprint watcher running).
    changes: Option<broadcast::Receiver<ah_local_db::AccountLimitChange>>,
    orgs: HashMap<String, Arc<Org>>,
    registry: Option<Registry>,
    /// The SQLite freshness probe's state (module docs).
    probe: Probe,
}

/// The SQLite freshness probe: its own read-only connection, the fingerprint
/// the views were last built at, when it last started, and whether one runs.
#[derive(Default)]
struct Probe {
    connection: Option<sqlx::AnyPool>,
    /// The fingerprint the last installed rebuild read before its reads.
    seen: Option<Fingerprint>,
    started_at: Option<Instant>,
    running: bool,
}

/// The registry's accounts as last read.
struct Registry {
    file: Option<FileIdentity>,
    read_at: Instant,
    accounts: Arc<BTreeMap<String, AccountRows>>,
}

/// What a `stat` of `accounts.toml` says of it: a rewrite changes one of
/// these.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    modified: Option<std::time::SystemTime>,
    len: u64,
    #[cfg(unix)]
    inode: u64,
}

/// One organization's view.
#[derive(Default)]
struct Org {
    state: Mutex<OrgState>,
    /// Notified when a rebuild for the reads ends (installed or failed):
    /// the reads waiting for it check whether it took their marks
    /// (HF-al-view2).
    rebuilt: tokio::sync::Notify,
    /// The lists rendered from the current view, by query and second
    /// ([`AccountLimitsView::rendered_list`]).
    rendered: Mutex<Rendered>,
}

/// The lists rendered from one view within one second, by query.
#[derive(Default)]
struct Rendered {
    stored: Option<Arc<StoredAccounts>>,
    second: i64,
    lists: HashMap<String, Arc<tokio::sync::OnceCell<AccountLimitsList>>>,
}

#[derive(Default)]
struct OrgState {
    stored: Option<Arc<StoredAccounts>>,
    /// The accounts this process wrote since the view was read
    /// ([`NO_ACCOUNT`] for a write to no one account).
    written: HashSet<String>,
    /// Whether every account's history must be read again before a read
    /// answers (a lagged notice channel, a changed registry file).
    full_now: bool,
    /// Whether a change seen only through the fingerprint is pending.
    external: bool,
    /// When the last rebuild that read every account's history started.
    full_at: Option<Instant>,
    /// Whether a background rebuild is running.
    background: bool,
    /// How many views were installed: a background rebuild installs its
    /// reading as is only when none was installed since it started.
    generation: u64,
    /// How many write marks were made (this process's notices, a lagged
    /// channel, a changed registry), and how many of them the installed
    /// view took: a read waits for a view that took every mark it saw
    /// (HF-al-view2).
    marks: u64,
    installed_marks: u64,
    /// A detached rebuild for the reads is running
    /// ([`AccountLimitsView::rebuild_for_reads`]).
    rebuilding: bool,
    /// The marks the last failed rebuild for the reads took, whether the
    /// registry was what failed, and the message: the reads that waited for
    /// those marks are answered with it.
    failed: Option<(u64, bool, String)>,
}

/// Why a rebuild failed.
enum Failed {
    /// The credential registry could not be read.
    Registry(crate::error::ServerError),
    /// The store could not be read.
    Store(crate::error::ServerError),
}

/// Clears `rebuilding` if the detached rebuild for the reads ends without
/// doing so (a panic): the marks it took are lost, so a full rebuild is
/// called for, and the waiting reads are woken (HF-al-view2).
struct RebuildingGuard {
    org: Arc<Org>,
    done: bool,
}

impl Drop for RebuildingGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        {
            let mut org_state = lock(&self.org.state);
            org_state.rebuilding = false;
            org_state.full_now = true;
        }
        self.org.rebuilt.notify_waiters();
    }
}

/// Who rebuilds a view ([`AccountLimitsView::rebuild`]).
#[derive(Clone, Copy)]
enum Rebuild {
    /// The rebuild the reads wait for, detached from them
    /// ([`AccountLimitsView::rebuild_for_reads`], HF-al-view2).
    Read,
    /// The safety net, in the background, without the lock.
    Background,
}

/// What a read finds to do.
enum Due {
    /// Serve the view.
    Serve(Arc<StoredAccounts>),
    /// Rebuild first, then serve.
    Rebuild,
}

impl AccountLimitsView {
    /// The view of `state`'s database.
    pub fn of(state: &AppState) -> Arc<Self> {
        state.db.extension::<Self>()
    }

    /// The stored part of `org_id`'s accounts, from the view (module docs).
    /// How long the read waited for it is `ah_hub_account_limits_view_wait_seconds`.
    pub(crate) async fn stored(
        self: &Arc<Self>,
        state: &AppState,
        org_id: &str,
    ) -> ServerResult<Arc<StoredAccounts>> {
        let started = Instant::now();
        let stored = self.stored_now(state, org_id).await;
        ah_hub_metrics::hub()
            .account_limits_view_wait_seconds
            .with(&[])
            .observe_duration(started.elapsed());
        stored
    }

    /// The list `GET /api/v1/account-limits` renders for `query` at `now_ms`
    /// from the view ([`crate::handlers::account_limits::list_view`] over
    /// [`StoredAccounts::at`]), rendered off the async workers, once per view,
    /// query and second: the reads of one second share it (production
    /// 0.6.18 HF-al-view; the list is polled hundreds of times a minute).
    pub(crate) async fn rendered_list(
        self: &Arc<Self>,
        state: &AppState,
        org_id: &str,
        query: &AccountLimitsQuery,
        own_device_id: Option<&str>,
        now_ms: i64,
    ) -> ServerResult<AccountLimitsList> {
        let stored = self.stored(state, org_id).await?;
        let org = self.org_of(org_id);
        let second = now_ms.div_euclid(1000);
        let key = serde_json::to_string(query).unwrap_or_default();
        let cell = {
            let mut rendered = lock(&org.rendered);
            let current = rendered.second == second
                && rendered.stored.as_ref().is_some_and(|held| Arc::ptr_eq(held, &stored));
            if !current {
                rendered.stored = Some(Arc::clone(&stored));
                rendered.second = second;
                rendered.lists.clear();
            }
            Arc::clone(rendered.lists.entry(key).or_default())
        };
        let list = cell
            .get_or_try_init(|| {
                let query = query.clone();
                let own_device_id = own_device_id.map(str::to_string);
                crate::handlers::sessions::off_worker(move || {
                    let accounts = stored.at(own_device_id.as_deref(), now_ms);
                    crate::handlers::account_limits::list_view(&accounts, &query, now_ms)
                })
            })
            .await?;
        Ok(list.clone())
    }

    /// `org_id`'s view, made empty when it has none.
    fn org_of(&self, org_id: &str) -> Arc<Org> {
        Arc::clone(lock(&self.inner).orgs.entry(org_id.to_string()).or_default())
    }

    async fn stored_now(
        self: &Arc<Self>,
        state: &AppState,
        org_id: &str,
    ) -> ServerResult<Arc<StoredAccounts>> {
        let (org, registry_changed) = self.take_notices(state, org_id);
        if registry_changed {
            self.invalidate_registry();
        }
        if let Due::Serve(stored) = self.due(state, &org) {
            return Ok(stored);
        }
        // This process's writes (or no view yet): wait for a view that took
        // every mark this read saw, made by a rebuild no read drives
        // (HF-al-view2), at most VIEW_WAIT_BOUND when there is a view to
        // serve. A later write does not send this read back to wait.
        let need = lock(&org.state).marks;
        self.rebuild_for_reads(state, org_id, &org);
        let started = Instant::now();
        loop {
            let rebuilt = org.rebuilt.notified();
            tokio::pin!(rebuilt);
            rebuilt.as_mut().enable();
            let bound = {
                let org_state = lock(&org.state);
                if org_state.installed_marks >= need {
                    if let Some(stored) = &org_state.stored {
                        return Ok(Arc::clone(stored));
                    }
                }
                if let Some((took, registry, message)) = &org_state.failed {
                    if *took >= need {
                        // An unreadable registry is the read's answer, as it
                        // was from the store; a store failure serves the
                        // previous view, when there is one.
                        return match (&org_state.stored, registry) {
                            (Some(stored), false) => Ok(Arc::clone(stored)),
                            _ => Err(crate::error::ServerError::ServiceUnavailable(
                                message.clone(),
                            )),
                        };
                    }
                }
                if org_state.stored.is_some() {
                    VIEW_WAIT_BOUND
                } else {
                    FIRST_VIEW_WAIT
                }
            };
            let Some(remaining) = bound.checked_sub(started.elapsed()) else {
                let stored = lock(&org.state).stored.clone();
                return match stored {
                    Some(stored) => {
                        ah_hub_metrics::hub()
                            .account_limits_view_stale_serves_total
                            .with(&[])
                            .inc();
                        tracing::debug!(
                            org_id,
                            "account limits view: served without this process's latest writes \
                             after {bound:?}"
                        );
                        Ok(stored)
                    }
                    None => Err(crate::error::ServerError::ServiceUnavailable(
                        "the account limits are not read yet".to_string(),
                    )),
                };
            };
            // A rebuild that ends after `enable` wakes this wait.
            let _ = tokio::time::timeout(remaining, rebuilt).await;
        }
    }

    /// Start the detached rebuild for the reads of `org`, unless one runs
    /// (HF-al-view2). It takes the write marks made so far, reads through the
    /// read pool (never the main pool, which writes can saturate), installs,
    /// and goes again while marks were made meanwhile; it ends, clearing
    /// `rebuilding` under the same lock as its last check, when there are
    /// none. A read dropped while it waits changes nothing: no read drives it.
    /// A panic is caught by [`RebuildingGuard`], which clears the flag and
    /// calls for a full rebuild.
    fn rebuild_for_reads(self: &Arc<Self>, state: &AppState, org_id: &str, org: &Arc<Org>) {
        {
            let mut org_state = lock(&org.state);
            if org_state.rebuilding {
                return;
            }
            org_state.rebuilding = true;
        }
        let (view, state, org, org_id) = (
            Arc::clone(self),
            state.clone(),
            Arc::clone(org),
            org_id.to_string(),
        );
        tokio::spawn(ah_hub_metrics::in_background(
            ah_hub_metrics::Job::AccountLimitsView,
            async move {
                let mut guard = RebuildingGuard {
                    org: Arc::clone(&org),
                    done: false,
                };
                loop {
                    let result = view.rebuild(&state, &org_id, &org, Rebuild::Read).await;
                    let again = {
                        let mut org_state = lock(&org.state);
                        let again =
                            result.is_ok() && (org_state.full_now || !org_state.written.is_empty());
                        if !again {
                            org_state.rebuilding = false;
                        }
                        again
                    };
                    org.rebuilt.notify_waiters();
                    if !again {
                        break;
                    }
                }
                guard.done = true;
            },
        ));
    }

    /// How many rebuilds read every account's history.
    pub fn full_rebuilds(&self) -> u64 {
        self.full_rebuilds.load(Ordering::Relaxed)
    }

    /// How many rebuilds read only the written accounts' history.
    pub fn targeted_rebuilds(&self) -> u64 {
        self.targeted_rebuilds.load(Ordering::Relaxed)
    }

    /// Apply the change notices received since the last read to the
    /// organizations they name, and return `org_id`'s view with whether the
    /// registry's file changed.
    fn take_notices(&self, state: &AppState, org_id: &str) -> (Arc<Org>, bool) {
        let file = registry_file_identity(state);
        let mut inner = lock(&self.inner);
        if inner.changes.is_none() {
            inner.changes = Some(state.db.watch_account_limit_changes());
        }
        let mut lagged = false;
        let mut notices = Vec::new();
        if let Some(changes) = inner.changes.as_mut() {
            loop {
                match changes.try_recv() {
                    Ok(change) => notices.push(change),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => lagged = true,
                    Err(_) => break,
                }
            }
        }
        Self::apply_notices(&mut inner, notices, lagged);
        let registry_changed = match &inner.registry {
            Some(registry) => {
                registry.file != file || registry.read_at.elapsed() >= REGISTRY_MAX_AGE
            }
            None => false,
        };
        let org = Arc::clone(inner.orgs.entry(org_id.to_string()).or_default());
        (org, registry_changed)
    }

    /// Mark the organizations `notices` name, and every one when the channel
    /// lagged.
    fn apply_notices(
        inner: &mut Inner,
        notices: Vec<ah_local_db::AccountLimitChange>,
        lagged: bool,
    ) {
        for change in notices {
            match (change.origin, change.org_id) {
                (ah_local_db::ChangeOrigin::InProcess, Some(org)) => {
                    let account = change.account_id.unwrap_or_default();
                    let entry = inner.orgs.entry(org).or_default();
                    let mut org_state = lock(&entry.state);
                    org_state.written.insert(account);
                    org_state.marks += 1;
                }
                // Another process's commit, or a notice naming no
                // organization: the safety net.
                _ => {
                    for org in inner.orgs.values() {
                        lock(&org.state).external = true;
                    }
                }
            }
        }
        if lagged {
            for org in inner.orgs.values() {
                let mut org_state = lock(&org.state);
                org_state.full_now = true;
                org_state.marks += 1;
            }
        }
    }

    /// Forget the registry's accounts: every organization's view is rebuilt
    /// over them read again before its next read answers. The history is
    /// not read again for it: the registry lists accounts, it holds no
    /// observations.
    fn invalidate_registry(&self) {
        let mut inner = lock(&self.inner);
        inner.registry = None;
        for org in inner.orgs.values() {
            let mut org_state = lock(&org.state);
            org_state.written.insert(NO_ACCOUNT.to_string());
            org_state.marks += 1;
        }
    }

    /// What a read of `org` does now, starting a background rebuild when only
    /// the safety net calls for one and its interval has passed.
    fn due(self: &Arc<Self>, state: &AppState, org: &Arc<Org>) -> Due {
        let mut org_state = lock(&org.state);
        let Some(stored) = org_state.stored.clone() else {
            return Due::Rebuild;
        };
        if org_state.full_now || !org_state.written.is_empty() {
            return Due::Rebuild;
        }
        let sqlite = state.db.backend() == ah_local_db::DatabaseBackend::Sqlite;
        let external_interval = if sqlite {
            SQLITE_FRESHNESS_INTERVAL
        } else {
            EXTERNAL_REBUILD_INTERVAL
        };
        let interval_passed =
            org_state.full_at.is_none_or(|full_at| full_at.elapsed() >= external_interval);
        if org_state.external && interval_passed && !org_state.background {
            org_state.background = true;
            drop(org_state);
            self.rebuild_in_background(state, org);
        } else {
            drop(org_state);
        }
        if sqlite {
            self.probe_freshness(state);
        }
        Due::Serve(stored)
    }

    /// Start the SQLite freshness probe when it is due and none runs (module
    /// docs). It marks every organization external when the account-limit
    /// tables' fingerprint moved since the last rebuild read it and no
    /// notice of this process's writes explains it; the next reads rebuild
    /// them in the background.
    fn probe_freshness(self: &Arc<Self>, state: &AppState) {
        {
            let mut inner = lock(&self.inner);
            let due = inner
                .probe
                .started_at
                .is_none_or(|started| started.elapsed() >= SQLITE_FRESHNESS_INTERVAL);
            if !due || inner.probe.running {
                return;
            }
            inner.probe.running = true;
            inner.probe.started_at = Some(Instant::now());
        }
        let view = Arc::clone(self);
        let db = Arc::clone(&state.db);
        tokio::spawn(async move {
            let result = view.probe(&db).await;
            lock(&view.inner).probe.running = false;
            ah_hub_metrics::hub().account_limits_view_probes_total.with(&[result]).inc();
        });
    }

    /// One freshness probe (module docs); its result for the metric.
    async fn probe(&self, db: &ah_local_db::Database) -> &'static str {
        let Some(fingerprint) = self.read_fingerprint(db).await else {
            return "failed";
        };
        let moved = |view: &Self| {
            let inner = lock(&view.inner);
            match &inner.probe.seen {
                // Nothing built yet: the first rebuild reads it.
                None => false,
                Some(seen) => *seen != fingerprint,
            }
        };
        if !moved(self) {
            return "unchanged";
        }
        // A write of this process moves it too: its notice names it, and
        // the next read of its organization rebuilds (and reads the
        // fingerprint again). The notice follows the commit: wait for it.
        if self.notices_pending() {
            return "explained";
        }
        tokio::time::sleep(NOTICE_GRACE).await;
        if self.notices_pending() || !moved(self) {
            return "explained";
        }
        let inner = lock(&self.inner);
        for org in inner.orgs.values() {
            lock(&org.state).external = true;
        }
        "external"
    }

    /// Apply the change notices received so far, and say whether any
    /// organization has this process's writes still to rebuild.
    fn notices_pending(&self) -> bool {
        let mut inner = lock(&self.inner);
        let mut notices = Vec::new();
        let mut lagged = false;
        if let Some(changes) = inner.changes.as_mut() {
            loop {
                match changes.try_recv() {
                    Ok(change) => notices.push(change),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => lagged = true,
                    Err(_) => break,
                }
            }
        }
        Self::apply_notices(&mut inner, notices, lagged);
        inner.orgs.values().any(|org| {
            let org_state = lock(&org.state);
            !org_state.written.is_empty() || org_state.full_now
        })
    }

    /// The account-limit tables' fingerprint ([`FINGERPRINT_SQL`]) on the
    /// probe's own read-only connection; `None` on PostgreSQL, in memory, or
    /// when it cannot be read (logged).
    async fn read_fingerprint(&self, db: &ah_local_db::Database) -> Option<Fingerprint> {
        if db.backend() != ah_local_db::DatabaseBackend::Sqlite {
            return None;
        }
        let existing = lock(&self.inner).probe.connection.clone();
        let connection = match existing {
            Some(connection) => connection,
            None => {
                let connection = db.side_read_connection()?;
                lock(&self.inner).probe.connection = Some(connection.clone());
                connection
            }
        };
        match sqlx::query(FINGERPRINT_SQL).fetch_one(&connection).await {
            Ok(row) => {
                use sqlx::Row as _;
                (0..row.len()).map(|index| row.try_get::<i64, _>(index).ok()).collect()
            }
            Err(error) => {
                tracing::warn!(
                    "account limits view: the account-limit tables' fingerprint could not be \
                     read: {error:#}"
                );
                None
            }
        }
    }

    /// `PRAGMA data_version` on the probe's own read-only connection
    /// ([`ah_local_db::Database::side_read_connection`]: keyed like the
    /// database's pools, statement logging off), opened on first use; `None`
    /// when it cannot be read (logged; the next probe tries again).
    ///
    /// Production 0.6.18 HF9: the connection used to be built from the
    /// database URL alone, so on an encrypted `daemon.sqlite` (SDS3) it opened
    /// unkeyed and every probe failed with "file is not a database".
    #[cfg(test)]
    pub(crate) async fn read_data_version(&self, db: &ah_local_db::Database) -> Option<i64> {
        let existing = lock(&self.inner).probe.connection.clone();
        let connection = match existing {
            Some(connection) => connection,
            None => {
                let connection = db.side_read_connection()?;
                lock(&self.inner).probe.connection = Some(connection.clone());
                connection
            }
        };
        match sqlx::query_scalar::<_, i64>("PRAGMA data_version").fetch_one(&connection).await {
            Ok(version) => Some(version),
            Err(error) => {
                tracing::warn!("account limits view: the freshness probe failed: {error:#}");
                None
            }
        }
    }

    /// Rebuild `org`'s view in a task the read does not wait for.
    fn rebuild_in_background(self: &Arc<Self>, state: &AppState, org: &Arc<Org>) {
        let view = Arc::clone(self);
        let state = state.clone();
        let org = Arc::clone(org);
        let Some(org_id) = self.org_id_of(&org) else {
            lock(&org.state).background = false;
            return;
        };
        // HF-holders: its pooled-connection acquires are labelled
        // `workload="account_limits_view"`, not `unattributed`.
        tokio::spawn(ah_hub_metrics::in_background(
            ah_hub_metrics::Job::AccountLimitsView,
            async move {
                {
                    // HF-al-view: a background rebuild holds no lock a read waits
                    // for; it installs by the view's generation.
                    if let Err(Failed::Registry(error) | Failed::Store(error)) =
                        view.rebuild(&state, &org_id, &org, Rebuild::Background).await
                    {
                        tracing::warn!(
                            org_id,
                            "account limits view: a background rebuild failed: {error:#}"
                        );
                    }
                }
                lock(&org.state).background = false;
            },
        ));
    }

    fn org_id_of(&self, org: &Arc<Org>) -> Option<String> {
        lock(&self.inner)
            .orgs
            .iter()
            .find(|(_, candidate)| Arc::ptr_eq(candidate, org))
            .map(|(org_id, _)| org_id.clone())
    }

    /// Rebuild `org`'s view now.
    ///
    /// The reads' rebuild ([`Rebuild::Read`], detached from every read,
    /// one at a time: [`Self::rebuild_for_reads`]) takes the write marks made
    /// so far, reads the history of the accounts written since the last
    /// rebuild only, unless a full rebuild is due or there is no view yet,
    /// installs its reading and records the marks it took. Both kinds read
    /// through the read pool, never the main pool (HF-al-view2). Each
    /// statement is its own autocommit read, so a view can mix tables across a
    /// concurrent write; harmless, since that write's own mark brings the next
    /// rebuild.
    /// A background rebuild ([`Rebuild::Background`]) reads every
    /// account's history, takes none of the read's work (the written marks
    /// stay for the next read), and installs its reading only if no view was
    /// installed since it started; otherwise the newer view takes its history
    /// where the runway windows did not change ([`StoredAccounts::with_history_of`]).
    ///
    /// Either reads the account-limit tables' fingerprint first: once
    /// installed, it is what the freshness probe compares with.
    async fn rebuild(
        &self,
        state: &AppState,
        org_id: &str,
        org: &Org,
        kind: Rebuild,
    ) -> Result<(), Failed> {
        let background = matches!(kind, Rebuild::Background);
        // `took`: the marks this rebuild takes (HF-al-view2), every one made
        // before it, read under the same lock that takes their written marks.
        let (earlier, written, full, generation, took) = {
            let mut org_state = lock(&org.state);
            let generation = org_state.generation;
            let took = org_state.marks;
            if background {
                org_state.external = false;
                org_state.full_at = Some(Instant::now());
                (None, HashSet::new(), true, generation, took)
            } else {
                let full = org_state.full_now || org_state.stored.is_none();
                let written = std::mem::take(&mut org_state.written);
                org_state.full_now = false;
                if full {
                    org_state.external = false;
                    org_state.full_at = Some(Instant::now());
                }
                (org_state.stored.clone(), written, full, generation, took)
            }
        };
        let fingerprint = self.read_fingerprint(&state.db).await;
        let registered = match self.registry(state).await {
            Ok(registered) => registered,
            Err(error) => {
                self.restore(org, written, full, background);
                if !background {
                    lock(&org.state).failed = Some((took, true, error.to_string()));
                }
                return Err(Failed::Registry(error));
            }
        };
        let reuse = match (&earlier, full) {
            (Some(earlier), false) => Some((earlier.as_ref(), &written)),
            _ => None,
        };
        let now = chrono::Utc::now().timestamp_millis();
        // The read pool, never the main pool (HF-al-view2): a main pool the
        // writes saturate must not stall the view.
        let read = crate::handlers::account_limits::read_stored_accounts(
            state.db.read_pool(),
            registered.as_ref().clone(),
            state.config.credential_registry.is_some(),
            org_id,
            now,
            reuse,
        )
        .await;
        let stored = match read {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(org_id, "account limits view: a rebuild failed: {error:#}");
                self.restore(org, written, full, background);
                if !background {
                    lock(&org.state).failed = Some((took, false, error.to_string()));
                }
                return Err(Failed::Store(error));
            }
        };
        let merged = {
            let mut org_state = lock(&org.state);
            let overtaken = background && org_state.generation != generation;
            let installed = match (&org_state.stored, overtaken) {
                (Some(newer), true) => Arc::new(newer.with_history_of(&stored)),
                _ => Arc::new(stored),
            };
            org_state.stored = Some(installed);
            org_state.generation += 1;
            if !background {
                org_state.installed_marks = org_state.installed_marks.max(took);
                org_state.failed = None;
            }
            overtaken
        };
        if let Some(fingerprint) = fingerprint {
            let mut inner = lock(&self.inner);
            // Another organization's write that moved the fingerprint since
            // the last rebuild is not in this one: its view is checked too.
            if inner.probe.seen.as_ref().is_some_and(|seen| *seen != fingerprint) {
                for (other_id, other) in &inner.orgs {
                    if other_id != org_id {
                        lock(&other.state).external = true;
                    }
                }
            }
            inner.probe.seen = Some(fingerprint);
        }
        let (counter, label) = if full {
            (
                &self.full_rebuilds,
                if merged { "full_merged" } else { "full" },
            )
        } else {
            (&self.targeted_rebuilds, "targeted")
        };
        counter.fetch_add(1, Ordering::Relaxed);
        ah_hub_metrics::hub().account_limits_view_rebuilds_total.with(&[label]).inc();
        Ok(())
    }

    /// Put back what a failed rebuild took, so a later read tries again.
    fn restore(&self, org: &Org, written: HashSet<String>, full: bool, background: bool) {
        let mut org_state = lock(&org.state);
        if background {
            // The safety net tries again after its interval.
            org_state.external = true;
            return;
        }
        org_state.written.extend(written);
        if full {
            org_state.full_now = true;
        }
    }

    /// The registry's accounts, read again when forgotten
    /// ([`Self::invalidate_registry`]).
    async fn registry(&self, state: &AppState) -> ServerResult<Arc<BTreeMap<String, AccountRows>>> {
        if let Some(registry) = &lock(&self.inner).registry {
            return Ok(Arc::clone(&registry.accounts));
        }
        let file = registry_file_identity(state);
        let accounts = Arc::new(
            crate::handlers::account_limits::registry_accounts(
                state.config.credential_registry.as_ref(),
            )
            .await?,
        );
        lock(&self.inner).registry = Some(Registry {
            file,
            read_at: Instant::now(),
            accounts: Arc::clone(&accounts),
        });
        Ok(accounts)
    }
}

/// The identity of the registry's `accounts.toml` now, `None` without a
/// registry or a file.
fn registry_file_identity(state: &AppState) -> Option<FileIdentity> {
    let config = state.config.credential_registry.as_ref()?;
    let path = config.accounts_file().ok()?;
    let metadata = std::fs::metadata(path).ok()?;
    Some(FileIdentity {
        modified: metadata.modified().ok(),
        len: metadata.len(),
        #[cfg(unix)]
        inode: std::os::unix::fs::MetadataExt::ino(&metadata),
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Production 0.6.18 HF9: the freshness probe over an encrypted database.
#[cfg(test)]
mod hf9_tests {
    use super::AccountLimitsView;

    /// Over an encrypted file database (SDS3) the probe reads
    /// `data_version` on its keyed side connection, and sees another
    /// connection's commit move it. Built from the URL alone (the revert
    /// check: `side_read_connection` without its `PRAGMA key`) it read
    /// nothing, "file is not a database", so no rebuild was ever confirmed.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    async fn the_freshness_probe_reads_an_encrypted_database() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let path = tmp.path().join("daemon.sqlite");
        let db = ah_local_db::Database::open_sqlite_path_keyed(
            &path,
            &Default::default(),
            ah_local_db::SymmetricKey::from_bytes([0x39; 32]),
        )
        .await
        .expect("an encrypted file database");
        assert!(
            !ah_local_db::sqlite_file_is_plaintext(&path).expect("the header"),
            "the fixture is encrypted"
        );
        let view = AccountLimitsView::default();
        let before = view
            .read_data_version(&db)
            .await
            .expect("the probe reads data_version over the encrypted database");
        sqlx::query("CREATE TABLE hf9_fixture (id INTEGER PRIMARY KEY)")
            .execute(db.pool())
            .await
            .expect("another connection's commit");
        let after = view.read_data_version(&db).await.expect("the probe reads again");
        assert_ne!(before, after, "the probe sees the commit");
    }
}
