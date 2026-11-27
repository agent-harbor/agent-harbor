// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The stored account limits of an organization, read for
//! `GET /api/v1/account-limits`, its by-id route and the account picker,
//! cached for [`ACCOUNT_LIMITS_READ_TTL`] with single-flight.
//!
//! Production's hub answers that list about 600 times a minute (every
//! foreground wrapper polls it), and each answer read the credential
//! registry and six tables and, per account, its burn-sample history,
//! holding a pool connection throughout. Under load those reads exhausted
//! the pool every hour: hundreds of 500s a minute, the session lists timing
//! out behind them.
//!
//! Here an organization's rows are read once per [`ACCOUNT_LIMITS_READ_TTL`]
//! at most. Concurrent misses for one organization wait on the one read in
//! flight instead of each taking a connection: that is what stops a storm.
//! The answer's per-request steps (the clock-dependent view, the in-flight
//! refreshes, the sync status, the query's filters) are not cached.
//!
//! The credential registry (`accounts.toml`, which decides the listed
//! accounts and is not in the database) is checked with one `stat` per
//! request: a changed file is read again before the request is answered.
//!
//! An organization's entry is dropped when this process announces a write
//! of its account limits (every write through
//! [`ah_local_db::AccountLimitStore::for_database`]: observation batches,
//! sync, refreshes, bindings), so the next read sees the write. A write
//! made by another process, or one this process does not announce, is seen
//! within the TTL. Only the in-process notices are subscribed: the
//! database's watcher (on SQLite, a notice on every commit to the file) is
//! not, or it would drop the entries every second. A read that fails is not
//! cached. At most [`ACCOUNT_LIMITS_READ_CACHE_ORGS`] organizations are
//! kept, the one read longest ago dropped first.
//!
//! `AH_ACCOUNT_LIMITS_READ_CACHE=off` (read at the first read) turns the
//! cache off: every request reads the store, as before.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_local_db::{AccountLimitChange, ChangeOrigin};
use tokio::sync::broadcast::{self, error::TryRecvError};

use crate::error::ServerResult;
use crate::handlers::account_limits::AccountRows;
use crate::state::AppState;

/// How long an organization's stored account limits are answered from
/// memory without a write of this process to drop them.
pub const ACCOUNT_LIMITS_READ_TTL: Duration = Duration::from_secs(5);

/// How many organizations' rows are kept.
pub const ACCOUNT_LIMITS_READ_CACHE_ORGS: usize = 64;

/// The environment variable that turns the cache off (`off`).
pub const ACCOUNT_LIMITS_READ_CACHE_ENV: &str = "AH_ACCOUNT_LIMITS_READ_CACHE";

type Accounts = Arc<BTreeMap<String, AccountRows>>;

/// One database's cache, shared by every handle of it.
#[derive(Default)]
pub struct AccountLimitsReadCache {
    inner: Mutex<Inner>,
    /// Reads of the store this cache made (or let through when off).
    store_reads: AtomicU64,
}

#[derive(Default)]
struct Inner {
    /// The in-process change notices of the database handles written
    /// through (the request handle and the background workers' handle).
    notices: Vec<broadcast::Receiver<AccountLimitChange>>,
    orgs: HashMap<String, Arc<OrgEntry>>,
}

#[derive(Default)]
struct OrgEntry {
    /// The single flight: held while the organization's rows are read.
    read: tokio::sync::Mutex<Option<Cached>>,
    /// Moved by each announced write of the organization.
    generation: AtomicU64,
    last_used: Mutex<Option<Instant>>,
}

struct Cached {
    at: Instant,
    generation: u64,
    /// The credential registry's file as it was when these rows were read:
    /// the list's accounts are the registry's, and the registry is not in
    /// the database, so no notice tells of its changes.
    registry: Option<RegistryStamp>,
    accounts: Accounts,
}

/// A file's modification time and size.
type RegistryStamp = (Option<std::time::SystemTime>, u64);

/// The credential registry's file now (one `stat`, off the async workers);
/// `None` without a registry or without its file.
async fn registry_stamp(state: &AppState) -> Option<RegistryStamp> {
    let path = state.config.credential_registry.as_ref()?.accounts_file().ok()?;
    let metadata = tokio::fs::metadata(path).await.ok()?;
    Some((metadata.modified().ok(), metadata.len()))
}

/// Whether the cache answers (not turned off by the environment or a test).
static ENABLED: OnceLock<AtomicBool> = OnceLock::new();

fn enabled() -> &'static AtomicBool {
    ENABLED.get_or_init(|| {
        let off = std::env::var(ACCOUNT_LIMITS_READ_CACHE_ENV)
            .is_ok_and(|value| value.trim().eq_ignore_ascii_case("off"));
        AtomicBool::new(!off)
    })
}

/// Turn the cache on or off for this process (the revert check of its
/// tests; production uses [`ACCOUNT_LIMITS_READ_CACHE_ENV`]).
pub fn set_enabled(on: bool) {
    enabled().store(on, Ordering::SeqCst);
}

/// The caches, by database (the address of its change channel, which every
/// handle of one database shares).
static CACHES: OnceLock<Mutex<HashMap<usize, Arc<AccountLimitsReadCache>>>> = OnceLock::new();

impl AccountLimitsReadCache {
    /// The cache of `state`'s database.
    pub fn of(state: &AppState) -> Arc<Self> {
        let key = Arc::as_ptr(state.db.account_limit_changes()) as usize;
        let caches = CACHES.get_or_init(Default::default);
        let mut caches = caches.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(caches.entry(key).or_insert_with(|| {
            let cache = Self::default();
            {
                let mut inner = cache.lock();
                inner.notices.push(state.db.account_limit_changes().subscribe());
                if !Arc::ptr_eq(
                    state.db.account_limit_changes(),
                    state.background_db.account_limit_changes(),
                ) {
                    inner.notices.push(state.background_db.account_limit_changes().subscribe());
                }
            }
            Arc::new(cache)
        }))
    }

    /// How many times the store was read through this cache.
    pub fn store_reads(&self) -> u64 {
        self.store_reads.load(Ordering::SeqCst)
    }

    /// `org_id`'s stored account limits: from memory while fresh, else read
    /// once for every caller waiting on it.
    pub(crate) async fn accounts(&self, state: &AppState, org_id: &str) -> ServerResult<Accounts> {
        if !enabled().load(Ordering::SeqCst) {
            self.store_reads.fetch_add(1, Ordering::SeqCst);
            return Ok(Arc::new(Box::pin(read_store(state, org_id)).await?));
        }
        let entry = self.entry(org_id);
        let mut read = entry.read.lock().await;
        let generation = entry.generation.load(Ordering::SeqCst);
        let registry = registry_stamp(state).await;
        if let Some(cached) = read.as_ref() {
            if cached.generation == generation
                && cached.registry == registry
                && cached.at.elapsed() < ACCOUNT_LIMITS_READ_TTL
            {
                return Ok(Arc::clone(&cached.accounts));
            }
        }
        self.store_reads.fetch_add(1, Ordering::SeqCst);
        // A failed read is not kept: the next caller reads again. Boxed: the
        // read's future is large, and a debug build's workers have 2 MiB of
        // stack.
        let accounts: Accounts = Arc::new(Box::pin(read_store(state, org_id)).await?);
        *read = Some(Cached {
            at: Instant::now(),
            // A write announced while this read ran moved the generation:
            // the next caller reads again. So does a registry rewritten
            // while it ran.
            generation,
            registry,
            accounts: Arc::clone(&accounts),
        });
        Ok(accounts)
    }

    /// `org_id`'s entry, after applying the notices received since the last
    /// call.
    fn entry(&self, org_id: &str) -> Arc<OrgEntry> {
        let mut inner = self.lock();
        let Inner { notices, orgs } = &mut *inner;
        for receiver in notices.iter_mut() {
            loop {
                match receiver.try_recv() {
                    Ok(AccountLimitChange {
                        origin: ChangeOrigin::InProcess,
                        org_id: Some(written),
                        ..
                    }) => {
                        if let Some(entry) = orgs.get(&written) {
                            entry.generation.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    // Another process's commit (or one without an
                    // organization): the TTL covers it.
                    Ok(_) => {}
                    // Notices were lost: any organization may be stale.
                    Err(TryRecvError::Lagged(_)) => {
                        for entry in orgs.values() {
                            entry.generation.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
        }
        if !orgs.contains_key(org_id) && orgs.len() >= ACCOUNT_LIMITS_READ_CACHE_ORGS {
            let oldest = orgs
                .iter()
                .min_by_key(|(_, entry)| {
                    *entry.last_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                })
                .map(|(org, _)| org.clone());
            if let Some(oldest) = oldest {
                orgs.remove(&oldest);
            }
        }
        let entry = Arc::clone(orgs.entry(org_id.to_string()).or_default());
        *entry.last_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Instant::now());
        entry
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

async fn read_store(state: &AppState, org_id: &str) -> ServerResult<BTreeMap<String, AccountRows>> {
    crate::handlers::account_limits::read_accounts_uncached(state, org_id).await
}

#[cfg(test)]
#[path = "read_cache_tests.rs"]
mod tests;
