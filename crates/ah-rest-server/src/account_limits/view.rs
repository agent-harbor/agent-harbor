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
//!   in the background: `PRAGMA data_version` on the view's own read-only
//!   connection, which takes no pool connection and logs no statement. When
//!   it moved, every organization is marked as for a watcher's notice, and
//!   rebuilt in the background at most once per
//!   [`SQLITE_FRESHNESS_INTERVAL`]: another process's write is seen within
//!   about twice that interval. `data_version` moves with every commit to
//!   the file, this process's too, so an organization being read costs at
//!   most one background rebuild per interval while the hub writes, and
//!   none while it is quiet. A read never waits for the probe, so a warm
//!   read still issues no statement.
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

/// The SQLite freshness probe: its own read-only connection, the
/// `data_version` it last read, when it last started, and whether one runs.
#[derive(Default)]
struct Probe {
    connection: Option<sqlx::AnyPool>,
    data_version: Option<i64>,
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
    /// Held while the view is rebuilt: one rebuild at a time, and the reads
    /// that wait for one share it.
    build: tokio::sync::Mutex<()>,
    state: Mutex<OrgState>,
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
}

/// Why a rebuild failed.
enum Failed {
    /// The credential registry could not be read.
    Registry(crate::error::ServerError),
    /// The store could not be read.
    Store(crate::error::ServerError),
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
    pub(crate) async fn stored(
        self: &Arc<Self>,
        state: &AppState,
        org_id: &str,
    ) -> ServerResult<Arc<StoredAccounts>> {
        let (org, registry_changed) = self.take_notices(state, org_id);
        if registry_changed {
            self.invalidate_registry();
        }
        loop {
            match self.due(state, &org) {
                Due::Serve(stored) => return Ok(stored),
                Due::Rebuild => {}
            }
            let _build = org.build.lock().await;
            // Another read may have rebuilt it while this one waited.
            if let Due::Serve(stored) = self.due_without_background(&org) {
                return Ok(stored);
            }
            match self.rebuild(state, org_id, &org, false).await {
                Ok(()) => {}
                // An unreadable registry is the read's answer, as it was
                // from the store (a 503 with a fixed message): the accounts
                // it lists are not known.
                Err(Failed::Registry(error)) => return Err(error),
                // The previous view, when there is one, rather than no
                // answer: a later read tries the rebuild again.
                Err(Failed::Store(error)) => {
                    return match lock(&org.state).stored.clone() {
                        Some(stored) => Ok(stored),
                        None => Err(error),
                    };
                }
            }
        }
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
        for change in notices {
            match (change.origin, change.org_id) {
                (ah_local_db::ChangeOrigin::InProcess, Some(org)) => {
                    let account = change.account_id.unwrap_or_default();
                    let entry = inner.orgs.entry(org).or_default();
                    lock(&entry.state).written.insert(account);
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
                lock(&org.state).full_now = true;
            }
        }
        let registry_changed = match &inner.registry {
            Some(registry) => {
                registry.file != file || registry.read_at.elapsed() >= REGISTRY_MAX_AGE
            }
            None => false,
        };
        let org = Arc::clone(inner.orgs.entry(org_id.to_string()).or_default());
        (org, registry_changed)
    }

    /// Forget the registry's accounts: every organization's view is rebuilt
    /// over them read again before its next read answers. The history is
    /// not read again for it: the registry lists accounts, it holds no
    /// observations.
    fn invalidate_registry(&self) {
        let mut inner = lock(&self.inner);
        inner.registry = None;
        for org in inner.orgs.values() {
            lock(&org.state).written.insert(NO_ACCOUNT.to_string());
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
    /// docs). It marks every organization external when `data_version`
    /// moved since the last probe; the next reads rebuild them in the
    /// background.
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
            let version = view.read_data_version(&db).await;
            let mut inner = lock(&view.inner);
            inner.probe.running = false;
            let Some(version) = version else {
                return;
            };
            if inner.probe.data_version.is_some_and(|last| last != version) {
                for org in inner.orgs.values() {
                    lock(&org.state).external = true;
                }
            }
            inner.probe.data_version = Some(version);
        });
    }

    /// `PRAGMA data_version` on the probe's own read-only connection
    /// ([`ah_local_db::Database::side_read_connection`]: keyed like the
    /// database's pools, statement logging off), opened on first use; `None`
    /// when it cannot be read (logged; the next probe tries again).
    ///
    /// Production 0.6.18 HF9: the connection used to be built from the
    /// database URL alone, so on an encrypted `daemon.sqlite` (SDS3) it opened
    /// unkeyed and every probe failed with "file is not a database".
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

    /// [`Self::due`] without starting anything: for a read that holds the
    /// build lock.
    fn due_without_background(&self, org: &Org) -> Due {
        let org_state = lock(&org.state);
        match org_state.stored.clone() {
            Some(stored) if !org_state.full_now && org_state.written.is_empty() => {
                Due::Serve(stored)
            }
            _ => Due::Rebuild,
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
        tokio::spawn(async move {
            {
                let _build = org.build.lock().await;
                if let Err(Failed::Registry(error) | Failed::Store(error)) =
                    view.rebuild(&state, &org_id, &org, true).await
                {
                    tracing::warn!(
                        org_id,
                        "account limits view: a background rebuild failed: {error:#}"
                    );
                }
            }
            lock(&org.state).background = false;
        });
    }

    fn org_id_of(&self, org: &Arc<Org>) -> Option<String> {
        lock(&self.inner)
            .orgs
            .iter()
            .find(|(_, candidate)| Arc::ptr_eq(candidate, org))
            .map(|(org_id, _)| org_id.clone())
    }

    /// Rebuild `org`'s view now; the caller holds its build lock. Reads the
    /// history of the accounts written since the last rebuild only, unless
    /// `full`, a full rebuild is due, or there is no view yet.
    async fn rebuild(
        &self,
        state: &AppState,
        org_id: &str,
        org: &Org,
        full: bool,
    ) -> Result<(), Failed> {
        let (earlier, written, full) = {
            let mut org_state = lock(&org.state);
            let full = full || org_state.full_now || org_state.stored.is_none();
            let written = std::mem::take(&mut org_state.written);
            org_state.full_now = false;
            if full {
                org_state.external = false;
                org_state.full_at = Some(Instant::now());
            }
            (org_state.stored.clone(), written, full)
        };
        let registered = match self.registry(state).await {
            Ok(registered) => registered,
            Err(error) => {
                self.restore(org, written, full);
                return Err(Failed::Registry(error));
            }
        };
        let reuse = match (&earlier, full) {
            (Some(earlier), false) => Some((earlier.as_ref(), &written)),
            _ => None,
        };
        let now = chrono::Utc::now().timestamp_millis();
        let read = crate::handlers::account_limits::read_stored_accounts(
            state.db.pool(),
            registered.as_ref().clone(),
            state.config.credential_registry.is_some(),
            org_id,
            now,
            reuse,
        )
        .await;
        match read {
            Ok(stored) => {
                lock(&org.state).stored = Some(Arc::new(stored));
                let counter = if full {
                    &self.full_rebuilds
                } else {
                    &self.targeted_rebuilds
                };
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                tracing::warn!(org_id, "account limits view: a rebuild failed: {error:#}");
                self.restore(org, written, full);
                Err(Failed::Store(error))
            }
        }
    }

    /// Put back what a failed rebuild took, so a later read tries again.
    fn restore(&self, org: &Org, written: HashSet<String>, full: bool) {
        let mut org_state = lock(&org.state);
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
