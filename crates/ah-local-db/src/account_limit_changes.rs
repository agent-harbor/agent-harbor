// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Change notification for the account limits tables
//! (`specs/Account-Limits-Dashboard.md` § REST API, "Change detection for
//! SSE"; milestone AL3).
//!
//! The dashboard's SSE stream must see two kinds of writes:
//!
//! * writes this process makes through a notifying
//!   [`crate::AccountLimitStore`] ([`crate::AccountLimitStore::for_database`]),
//!   which reach subscribers at once through an in-process broadcast
//!   ([`AccountLimitChanges::notify`]);
//! * writes another process makes, above all `llm-api-proxy`'s passive
//!   recorder, which writes straight into the daemon database (sink (a)). No
//!   in-process channel can carry those. A **watcher** therefore runs while
//!   anyone subscribes ([`crate::Database::watch_account_limit_changes`]) and
//!   once every [`WATCH_INTERVAL`] compares a fingerprint of the tables:
//!   SQLite's `PRAGMA data_version` on a connection of its own (it changes
//!   when *another* connection commits,
//!   <https://www.sqlite.org/pragma.html#pragma_data_version>; a dedicated
//!   connection makes every other connection, in-process or not, another
//!   one), and on PostgreSQL a digest of the account limits tables' row
//!   versions ([`POSTGRES_FINGERPRINT`]). A fingerprint may also change
//!   when nothing a subscriber serves did (a store's row-locking no-op
//!   `UPDATE` on a replay, a write to another organization); that costs
//!   the subscriber one re-read that finds nothing to send.
//!
//! A notification says only that something changed (and, from the
//! broadcast, where). Subscribers re-read the rows they serve and compare
//! them with what they last sent, rather than reading "rows whose
//! `updated_at_ms` is newer than the last scan": a writer stamps
//! `updated_at_ms` before it commits, so a write stamped before one scan and
//! committed after it would never be newer than any later scan, and would be
//! missed for good.
//!
//! One watcher runs per [`crate::Database`] however many subscribe, and it
//! stops when the last subscriber is gone.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::{AnyPool, Row};
use tokio::sync::broadcast;

use crate::DatabaseBackend;

/// How often the watcher compares the tables' fingerprint (spec: "once a
/// second while a subscriber is connected").
pub const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Notifications a slow subscriber may fall behind by before it sees
/// [`broadcast::error::RecvError::Lagged`]. Every notification asks for the
/// same re-read, so a lagged subscriber loses nothing by skipping them.
const CHANNEL_CAPACITY: usize = 256;

/// Who noticed a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOrigin {
    /// A write this process made through a notifying store.
    InProcess,
    /// The watcher saw the tables change (a write by another connection or
    /// process).
    Watcher,
}

/// One change notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLimitChange {
    /// Who noticed it.
    pub origin: ChangeOrigin,
    /// The organization written, when known (in-process writes).
    pub org_id: Option<String>,
    /// The account written, when known (in-process writes).
    pub account_id: Option<String>,
}

/// The change notifications of one database. Owned by [`crate::Database`],
/// shared by its clones.
#[derive(Debug)]
pub struct AccountLimitChanges {
    sender: broadcast::Sender<AccountLimitChange>,
    /// Whether a watcher task runs. Checked and set under this lock together
    /// with the subscriber count, so a watcher never stops while a new
    /// subscriber counts on it.
    watcher_running: Mutex<bool>,
}

impl Default for AccountLimitChanges {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountLimitChanges {
    /// A channel with no subscriber and no watcher.
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            sender,
            watcher_running: Mutex::new(false),
        }
    }

    /// Announce a write this process made. Without subscribers this does
    /// nothing.
    pub fn notify(&self, org_id: &str, account_id: &str) {
        // `send` fails only when nobody subscribes, which is not an error.
        let _ = self.sender.send(AccountLimitChange {
            origin: ChangeOrigin::InProcess,
            org_id: Some(org_id.to_string()),
            account_id: Some(account_id.to_string()),
        });
    }

    /// Subscribe to the in-process notifications only, without starting a
    /// watcher. [`crate::Database::watch_account_limit_changes`] is what a
    /// subscriber that must also see other processes' writes calls.
    pub fn subscribe(&self) -> broadcast::Receiver<AccountLimitChange> {
        self.sender.subscribe()
    }

    /// Subscribe, and start the watcher over `pool` unless one runs.
    pub(crate) fn watch(
        self: &Arc<Self>,
        pool: &AnyPool,
        backend: DatabaseBackend,
    ) -> broadcast::Receiver<AccountLimitChange> {
        let mut running = self.lock_running();
        let receiver = self.sender.subscribe();
        if !*running {
            *running = true;
            let changes = Arc::clone(self);
            let pool = pool.clone();
            tokio::spawn(async move { changes.run_watcher(pool, backend).await });
        }
        receiver
    }

    /// Whether a watcher task runs now. A watcher notices that its last
    /// subscriber is gone on its next tick, so this stays true for up to
    /// [`WATCH_INTERVAL`] after that. For diagnostics and tests.
    pub fn is_watching(&self) -> bool {
        *self.lock_running()
    }

    fn lock_running(&self) -> std::sync::MutexGuard<'_, bool> {
        // A poisoned lock only means a panic elsewhere while it was held; the
        // flag itself is always consistent.
        self.watcher_running.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the watcher should stop: nobody subscribes. Decided under the
    /// lock [`Self::watch`] subscribes under, and the flag is cleared in the
    /// same critical section, so a subscriber either is counted here or
    /// starts a new watcher.
    fn stop_if_unwatched(&self) -> bool {
        let mut running = self.lock_running();
        if self.sender.receiver_count() == 0 {
            *running = false;
            true
        } else {
            false
        }
    }

    async fn run_watcher(self: Arc<Self>, pool: AnyPool, backend: DatabaseBackend) {
        let mut probe = FingerprintProbe::new(pool, backend);
        let mut last = probe.read().await;
        let mut ticker = tokio::time::interval(WATCH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick completes at once; the baseline was just read.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if self.stop_if_unwatched() {
                return;
            }
            let current = probe.read().await;
            // An unreadable fingerprint (a transient error, already logged)
            // neither announces a change nor replaces the baseline.
            if let Some(current) = current {
                if last.as_ref().is_some_and(|last| *last != current) {
                    let _ = self.sender.send(AccountLimitChange {
                        origin: ChangeOrigin::Watcher,
                        org_id: None,
                        account_id: None,
                    });
                }
                last = Some(current);
            }
        }
    }
}

/// Reads the fingerprint of the account limits tables.
struct FingerprintProbe {
    pool: AnyPool,
    backend: DatabaseBackend,
    /// SQLite: the watcher's own connection, detached from the pool so that
    /// `PRAGMA data_version` sees the pool's commits as another connection's.
    connection: Option<sqlx::AnyConnection>,
}

impl FingerprintProbe {
    fn new(pool: AnyPool, backend: DatabaseBackend) -> Self {
        Self {
            pool,
            backend,
            connection: None,
        }
    }

    async fn read(&mut self) -> Option<Fingerprint> {
        let result = match self.backend {
            DatabaseBackend::Sqlite => self.read_sqlite().await,
            DatabaseBackend::Postgres => self.read_postgres().await,
        };
        match result {
            Ok(fingerprint) => Some(fingerprint),
            Err(error) => {
                tracing::debug!(%error, "account limits watcher: could not read the fingerprint");
                // Reconnect on the next read in case the connection broke.
                self.connection = None;
                None
            }
        }
    }

    async fn read_sqlite(&mut self) -> Result<Fingerprint, sqlx::Error> {
        if self.connection.is_none() {
            self.connection = Some(self.pool.acquire().await?.detach());
        }
        let connection = self.connection.as_mut().ok_or(sqlx::Error::PoolClosed)?;
        let version: i64 = sqlx::query("PRAGMA data_version")
            .fetch_one(&mut *connection)
            .await?
            .try_get(0)?;
        Ok(Fingerprint::DataVersion(version))
    }

    async fn read_postgres(&mut self) -> Result<Fingerprint, sqlx::Error> {
        let digest: String =
            sqlx::query(POSTGRES_FINGERPRINT).fetch_one(&self.pool).await?.try_get(0)?;
        Ok(Fingerprint::RowVersions(digest))
    }
}

/// A fingerprint of the account limits tables: two equal readings mean no
/// commit changed the tables in between.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fingerprint {
    /// SQLite: `PRAGMA data_version` of the watcher's own connection.
    DataVersion(i64),
    /// PostgreSQL: the digest [`POSTGRES_FINGERPRINT`] reads.
    RowVersions(String),
}

/// The PostgreSQL fingerprint: an MD5 digest of every row's `xmin` in the
/// windows, credential facts and collector tables, and in the hub's device
/// rosters and statuses (milestone AL39), each in primary-key order.
///
/// `xmin` is the id of the transaction that wrote a row version
/// (<https://www.postgresql.org/docs/current/ddl-system-columns.html>). Every
/// committed `INSERT` or `UPDATE`, even one that writes the values already
/// there, leaves a row version whose `xmin` is its own transaction's, which
/// no version committed before it carries; a `DELETE` removes an entry. So
/// any commit to these tables changes the ordered list, and its digest.
///
/// Row counts with the newest `updated_at_ms` would not do. `updated_at_ms`
/// is the writer's clock, not commit order: an `UPDATE` stamped no later
/// than the current maximum (two writes within one millisecond, a clock that
/// stepped back, another device's clock behind this one) keeps both values
/// unchanged and would never be announced. The tables hold one row per
/// account and window, device or collector (history is in
/// `account_limit_observations`, which is not read), so digesting every
/// `xmin` once a second is cheap.
const POSTGRES_FINGERPRINT: &str = "SELECT md5( \
       COALESCE((SELECT string_agg(xmin::text, ',' \
                   ORDER BY org_id, account_id, window_kind, scope) \
                 FROM account_limit_windows), '') || '|' || \
       COALESCE((SELECT string_agg(xmin::text, ',' \
                   ORDER BY org_id, account_id, device_id) \
                 FROM account_credential_facts), '') || '|' || \
       COALESCE((SELECT string_agg(xmin::text, ',' \
                   ORDER BY org_id, account_id, collector) \
                 FROM account_limit_collector_state), '') || '|' || \
       COALESCE((SELECT string_agg(xmin::text, ',' ORDER BY org_id, device_id) \
                 FROM account_limit_device_rosters), '') || '|' || \
       COALESCE((SELECT string_agg(xmin::text, ',' ORDER BY org_id, device_id) \
                 FROM account_limit_device_status), '')) AS fingerprint";
