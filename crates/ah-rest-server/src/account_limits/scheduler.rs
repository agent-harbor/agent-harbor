// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits refresh scheduler (`specs/Account-Limits-Dashboard.md`
//! § Refresh scheduler; milestone AL10 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! [`AccountLimitsScheduler`] refreshes every account of the device's
//! registry through its registered collectors, cheapest first. It runs **only
//! in a device daemon**: the daemon runtime (`ah-cli`'s `daemon/runtime.rs`)
//! builds it, injects the collectors and spawns it with
//! [`spawn_account_limits_scheduler`] beside the background credential-sync
//! driver, and stops it on exit. Nothing in this crate's server
//! (`crate::server`) spawns it, so `ah server start` and every other server
//! never poll the accounts a second time.
//!
//! **Each tick** ([`AccountLimitsScheduler::tick`]):
//!
//! 1. re-reads `[credentials.account-limits]` ([`SettingsSource`]); with
//!    `refresh-enabled` off (the default) it makes no call;
//! 2. lists the accounts ([`AccountSource`]), each with the [`AccountRef`]
//!    `ah_credentials::account_limits::account_ref_for` built (never a refresh
//!    token) and a fingerprint of its credential files;
//! 3. for each account, walks the collectors this device may run in rank
//!    order. The cheapest usable one owns the account; a more expensive one
//!    runs only when the cheaper one cannot (its credential expired awaiting
//!    the agent's refresh, it does not support the account, it is stopped or
//!    backing off);
//! 4. skips a call when a fresh rank-1 observation of every window the
//!    collector would produce exists (rule 5), and otherwise calls it, subject
//!    to the per-host cap: one in-flight collection and at most
//!    [`HOST_CALLS_PER_MINUTE`] calls per limit-provider host and device (a
//!    collection of several requests counts each one,
//!    `AccountLimitCollector::calls_per_collection`);
//! 5. records the windows in the store and the next due time from the merged
//!    latest windows (rules 1-4 and 6, `ah_account_limits::next_collection`),
//!    persisting `next_due_at_ms - last_attempt_at_ms` as the account's
//!    interval for the freshness budget.
//!
//! **Throttling.** `Retry-After` sets `backoff_until`; without one, a 429 or
//! a transport failure backs off exponentially (5 minutes doubling, capped at
//! 6 hours, `consecutive_failures` kept in the store). A drifted response
//! backs off 6 hours with `last_outcome = drift`.
//!
//! **Signed out or invalid.** `SignedOut`/`Invalid` records
//! `signed_in = signed_out/invalid` in this device's credential facts and
//! stops that collector for that account until its credential changes: the
//! fingerprint of `accounts.toml` and the account's files under `keys/`
//! differs from the one seen when it stopped (a vault sync materializes into
//! those files too), or, for an account the registry gives an Agent Harbor
//! browser profile, that profile's `metadata.json` changed (signing the
//! profile in again rewrites it, AL13). After a daemon restart the stop survives as long as no
//! credential file was modified after the attempt that stopped it. The
//! scheduler never polls the provider to find out, never holds a
//! `RefreshOrchestrator` and never reaches a login driver.
//!
//! **Manual refresh** (milestone AL11: [`AccountLimitsScheduler::prepare_refresh`]
//! then [`AccountLimitsScheduler::run_refresh`], driven by
//! `super::manual::ManualRefresh` for the REST routes) runs the same path for
//! one account at once, whether or not `refresh-enabled` is on and whatever
//! its due time. It skips rule 5 (the operator asked for the provider's own
//! reading) but still respects `backoff_until`, the stop and the per-host
//! cap, and says why it refused.
//!
//! **Fallback exercise** (milestone AL23; spec § Collector health,
//! "Fallback exercise"). A fallback that runs only when the primary path
//! fails is tested only on the day it is needed. So after a *scheduled*
//! refresh whose primary collector (the cheapest one that ran for the
//! account) succeeded, one Bernoulli draw from an injected
//! [`ExerciseDraw`] at `fallback-exercise.ratio` decides whether one
//! lower-ranked active collector (`agent_screen`, `browser_page`) also runs
//! for the account. The candidates are those this device may run that
//! support the account and are neither stopped nor backing off; the least
//! recently exercised one runs, through the same path as any run (the
//! per-host cap, the collector's own pacing and, inside the browser
//! collector, the profile lock and the shared throttle state). An exercise
//! the pacing holds back waits, and is dropped when it would run more than
//! an hour after its draw; at most `max-per-day` exercise runs start per
//! device in a rolling day. The fallback's reading is compared with the
//! primary's (`ah_account_limits::exercise::compare`) and **discarded**: it
//! is written to neither the latest windows nor the history, so an exercise
//! never changes what selection and the dashboard read. The fallback's
//! collector state is updated as for any run, plus its exercise columns; a
//! drift is backed off and reported like any other. A manual refresh never
//! exercises.
//!
//! Time is an injected [`SchedulerClock`] and the jitter an injected
//! [`JitterSource`], so every rule is tested with a fake clock.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits,
    CollectorOutcome, CollectorRank, CredentialFacts, Freshness, IntervalBounds, LimitSource,
    ObservationId, SignedInState, WindowValues, classify_freshness,
    exercise::{ExerciseOutcome, compare},
    exponential_backoff_ms, is_five_hour_limit_marker, next_collection,
    schedule::{DRIFT_BACKOFF_MS, HOST_CALLS_PER_MINUTE, MINUTE_MS},
};
use ah_config_types::account_limits::{AccountLimitsCollectorKind, AccountLimitsSettings};
use ah_local_db::{AccountLimitStore, CollectorStateRow, Database};
use async_trait::async_trait;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use super::breakage::{BreakageOutbox, FailedCollection, SchedulerBreakage};
pub use super::settings::SettingsSource;

/// How often the daemon's scheduler task looks for due work. Each account's
/// own due time decides when it is called; this only bounds the lateness.
pub const DEFAULT_TICK_PERIOD: Duration = Duration::from_secs(30);

/// How many accounts one tick works on at once. Calls to one host are still
/// serialized by the per-host cap.
const ACCOUNT_CONCURRENCY: usize = 8;

/// The deepest directory level under `keys/<account>/` whose files are
/// fingerprinted (`keys/{account}/executors/{executor}/{agent}.json`).
const MAX_CREDENTIAL_DEPTH: usize = 4;
/// The most files of one account that are fingerprinted.
const MAX_CREDENTIAL_FILES: usize = 512;

// ---------------------------------------------------------------------------
// Injected dependencies
// ---------------------------------------------------------------------------

/// The scheduler's clock, Unix milliseconds.
pub trait SchedulerClock: Send + Sync {
    /// Now.
    fn now_ms(&self) -> i64;

    /// Wait until this clock reads `at_ms` (milestone AL44: a manual
    /// refresh waiting for a slot of the per-host cap). The default sleeps
    /// on the runtime's timer; a clock that is not the wall clock moves
    /// itself instead ([`ManualClock`]).
    fn wait_until(
        &self,
        at_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        let delay_ms = u64::try_from(at_ms.saturating_sub(self.now_ms())).unwrap_or(0);
        Box::pin(tokio::time::sleep(Duration::from_millis(delay_ms)))
    }
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl SchedulerClock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// A clock that moves only when told to, for tests.
#[derive(Debug, Default)]
pub struct ManualClock(AtomicI64);

impl ManualClock {
    /// A clock reading `now_ms`.
    pub fn new(now_ms: i64) -> Self {
        Self(AtomicI64::new(now_ms))
    }

    /// Move the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        let by = i64::try_from(by.as_millis()).unwrap_or(i64::MAX);
        self.0.fetch_add(by, Ordering::SeqCst);
    }

    /// Set the clock to `now_ms`.
    pub fn set(&self, now_ms: i64) {
        self.0.store(now_ms, Ordering::SeqCst);
    }
}

impl SchedulerClock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    /// Moves the clock to `at_ms` (never back) rather than sleeping, so a
    /// test of a wait does not wait.
    fn wait_until(
        &self,
        at_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.0.fetch_max(at_ms, Ordering::SeqCst);
        Box::pin(tokio::task::yield_now())
    }
}

/// The ±20 % jitter's uniform draw in `[-1, 1]`.
pub trait JitterSource: Send + Sync {
    /// One draw.
    fn draw(&self) -> f64;
}

/// Uniform draws from the thread RNG.
#[derive(Debug, Clone, Copy, Default)]
pub struct RandomJitter;

impl JitterSource for RandomJitter {
    fn draw(&self) -> f64 {
        use rand::Rng as _;
        rand::thread_rng().gen_range(-1.0..=1.0)
    }
}

/// The same draw every time, for tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct FixedJitter(pub f64);

impl JitterSource for FixedJitter {
    fn draw(&self) -> f64 {
        self.0
    }
}

/// The fallback exercise's Bernoulli draw: a uniform value in `[0, 1)`. A
/// refresh is exercised when the draw is below the resolved ratio, so a
/// ratio of 0 never exercises and a ratio of 1 always does.
pub trait ExerciseDraw: Send + Sync {
    /// One draw in `[0, 1)`.
    fn draw(&self) -> f64;
}

/// Uniform draws from the thread RNG (the daemon's source).
#[derive(Debug, Clone, Copy, Default)]
pub struct RandomExerciseDraw;

impl ExerciseDraw for RandomExerciseDraw {
    fn draw(&self) -> f64 {
        use rand::Rng as _;
        rand::thread_rng().r#gen::<f64>()
    }
}

/// Reproducible draws from a seeded generator, for tests.
#[derive(Debug)]
pub struct SeededExerciseDraw(Mutex<rand::rngs::StdRng>);

impl SeededExerciseDraw {
    /// Draws from the generator seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        use rand::SeedableRng as _;
        Self(Mutex::new(rand::rngs::StdRng::seed_from_u64(seed)))
    }
}

impl ExerciseDraw for SeededExerciseDraw {
    fn draw(&self) -> f64 {
        use rand::Rng as _;
        self.0.lock().unwrap_or_else(|poison| poison.into_inner()).r#gen::<f64>()
    }
}

/// How long a drawn exercise may wait for its fallback's pacing: one that
/// would run later is dropped rather than queued.
pub const EXERCISE_MAX_DEFERRAL_MS: i64 = 60 * MINUTE_MS;

/// The rolling period `max-per-day` counts exercise runs over.
const EXERCISE_DAY_MS: i64 = 24 * 60 * MINUTE_MS;

/// One account the scheduler may collect.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledAccount {
    /// What a collector is handed.
    pub account: AccountRef,
    /// A fingerprint of the account's credential files; a change lifts a
    /// signed-out stop.
    pub credential_generation: u64,
    /// The newest modification time among those files, Unix milliseconds.
    pub credential_changed_at_ms: Option<i64>,
    /// Why the account's credential must not be probed now
    /// ([`CREDENTIAL_UNHEALTHY`]: its registry status is not `active`, or
    /// `ah credentials verify` is backing off after failures), or `None`.
    /// Only the setup-token probe (milestone AL25) reads it: the quota-free
    /// collectors learn a credential's state from the provider, which costs
    /// nothing, but a probe would spend quota on a credential already known
    /// to be in trouble.
    pub credential_unusable: Option<&'static str>,
}

/// [`ScheduledAccount::credential_unusable`] and the `detail` of a
/// `credential_unavailable` refusal of a probe: the registry says the
/// credential is not in a usable state (milestone AL25).
pub const CREDENTIAL_UNHEALTHY: &str = "credential_unhealthy";

/// The `detail` of a `no_collector` refusal of a probe for an account in
/// `credentials.account-limits.probe.exclude-accounts` (milestone AL25).
pub const PROBE_EXCLUDED: &str = "probe_excluded";

/// The `detail` of a `backoff` refusal of a probe within the account's
/// `probe.min-interval` (milestone AL25).
pub const PROBE_MIN_INTERVAL: &str = "probe_min_interval";

/// Why `account`'s credential must not be probed at `now`
/// ([`ScheduledAccount::credential_unusable`]): a registry status other
/// than `active`, or a verification backing off after failures.
pub fn credential_unusable_reason(
    account: &ah_credentials::Account,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<&'static str> {
    let verify_backing_off = account.telemetry.consecutive_failures > 0
        && account.telemetry.next_verify_after.is_some_and(|after| after > now);
    (account.status != ah_credentials::AccountStatus::Active || verify_backing_off)
        .then_some(CREDENTIAL_UNHEALTHY)
}

/// The accounts to collect.
#[async_trait]
pub trait AccountSource: Send + Sync {
    /// The accounts, each with its [`AccountRef`]. Accounts no reference can
    /// be built for (an encrypted credential, none stored) are left out.
    async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>>;

    /// Every account id the source knows, including those
    /// [`AccountSource::accounts`] leaves out, so that a manual refresh of
    /// all accounts can say why each of those was not refreshed. The default
    /// is the ids of [`AccountSource::accounts`].
    async fn account_ids(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .accounts()
            .await?
            .into_iter()
            .map(|account| account.account.account_id)
            .collect())
    }

    /// Why `account_id`, an account the source knows, has no
    /// [`ScheduledAccount`]: a fixed code ([`CREDENTIAL_SEALED`] and its
    /// siblings), never the underlying error. `None` when the source does not
    /// know the account (or cannot tell).
    async fn unavailable_reason(&self, _account_id: &str) -> Option<&'static str> {
        None
    }
}

/// [`AccountSource::unavailable_reason`]: the stored credential is encrypted
/// at rest and the daemon holds no passphrase to open it.
pub const CREDENTIAL_SEALED: &str = "credential_encrypted";
/// [`AccountSource::unavailable_reason`]: no credential is stored.
pub const CREDENTIAL_MISSING: &str = "credential_missing";
/// [`AccountSource::unavailable_reason`]: the stored credential could not be
/// read or parsed.
pub const CREDENTIAL_UNREADABLE: &str = "credential_unreadable";
/// [`AccountSource::unavailable_reason`]: the stored credential holds no
/// token a collector could present.
pub const CREDENTIAL_NOT_PRESENTABLE: &str = "credential_not_presentable";

/// The `detail` of a `no_collector` refusal when a collector this device has
/// would support the account but `credentials.account-limits.collectors`
/// leaves its class out ([`RefreshRefusal::CollectorsDisabled`]).
pub const COLLECTORS_DISABLED: &str = "collectors_disabled";

/// The accounts of a credential registry on disk.
#[derive(Debug, Clone)]
pub struct RegistryAccountSource {
    registry: ah_credentials::CredentialsConfig,
    browser_profiles_root: Option<PathBuf>,
}

impl RegistryAccountSource {
    /// The accounts of the registry `registry` names.
    pub fn new(registry: ah_credentials::CredentialsConfig) -> Self {
        Self {
            registry,
            browser_profiles_root: None,
        }
    }

    /// Also fingerprint, for an account the registry gives a browser profile,
    /// that profile's `metadata.json` under `root` (the Agent Harbor browser
    /// profile root), so that signing the profile in again lifts a signed-out
    /// stop (milestone AL13; [`browser_profile_fingerprint`]).
    pub fn with_browser_profiles_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.browser_profiles_root = Some(root.into());
        self
    }
}

#[async_trait]
impl AccountSource for RegistryAccountSource {
    async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>> {
        let registry = ah_credentials::storage::load_registry(&self.registry)
            .await
            // Never the registry's own diagnostic: a TOML error can quote a
            // line of `accounts.toml`, which can hold a secret.
            .map_err(|_| anyhow::anyhow!("the credential account registry could not be loaded"))?;
        let mut accounts = Vec::with_capacity(registry.accounts.len());
        for account in &registry.accounts {
            match ah_credentials::account_limits::account_ref_for(&self.registry, account).await {
                Ok(reference) => {
                    let (mut generation, mut changed_at_ms) =
                        credential_files_fingerprint(&self.registry, &account.name);
                    // A browser-profile account's session lives in its
                    // profile, not in the credential files, so a re-sign-in
                    // there must lift a signed-out stop too (AL13).
                    if let (Some(root), Some(profile)) = (
                        &self.browser_profiles_root,
                        reference.browser_profile.as_deref(),
                    ) {
                        if let Some((profile_generation, profile_changed_at_ms)) =
                            browser_profile_fingerprint(root, profile)
                        {
                            let mut hasher = std::collections::hash_map::DefaultHasher::new();
                            generation.hash(&mut hasher);
                            profile_generation.hash(&mut hasher);
                            generation = hasher.finish();
                            changed_at_ms = changed_at_ms.max(profile_changed_at_ms);
                        }
                    }
                    accounts.push(ScheduledAccount {
                        account: reference,
                        credential_generation: generation,
                        credential_changed_at_ms: changed_at_ms,
                        credential_unusable: credential_unusable_reason(
                            account,
                            chrono::Utc::now(),
                        ),
                    });
                }
                Err(reason) => debug!(
                    account_id = %ah_account_limits::account_id(account.agent, &account.name),
                    %reason,
                    "account limits: account not scheduled"
                ),
            }
        }
        Ok(accounts)
    }

    async fn account_ids(&self) -> anyhow::Result<Vec<String>> {
        let registry = ah_credentials::storage::load_registry(&self.registry)
            .await
            .map_err(|_| anyhow::anyhow!("the credential account registry could not be loaded"))?;
        Ok(registry
            .accounts
            .iter()
            .map(|account| ah_account_limits::account_id(account.agent, &account.name))
            .collect())
    }

    async fn unavailable_reason(&self, account_id: &str) -> Option<&'static str> {
        use ah_credentials::account_limits::AccountRefUnavailable;
        let registry = ah_credentials::storage::load_registry(&self.registry).await.ok()?;
        let account = registry.accounts.iter().find(|account| {
            ah_account_limits::account_id(account.agent, &account.name) == account_id
        })?;
        match ah_credentials::account_limits::account_ref_for(&self.registry, account).await {
            Ok(_) => None,
            Err(AccountRefUnavailable::Sealed) => Some(CREDENTIAL_SEALED),
            Err(AccountRefUnavailable::Missing) => Some(CREDENTIAL_MISSING),
            Err(AccountRefUnavailable::Unreadable) => Some(CREDENTIAL_UNREADABLE),
            Err(AccountRefUnavailable::NoPresentableCredential) => Some(CREDENTIAL_NOT_PRESENTABLE),
        }
    }
}

/// A fingerprint of `accounts.toml` and every regular file under
/// `keys/<account_name>/` (sizes and modification times, never contents),
/// and the newest modification time among them, Unix milliseconds. Lock and
/// temporary files (names starting with `.`) are skipped, symbolic links are
/// not followed, and the walk is bounded.
pub fn credential_files_fingerprint(
    registry: &ah_credentials::CredentialsConfig,
    account_name: &str,
) -> (u64, Option<i64>) {
    let mut paths = Vec::new();
    if let Ok(accounts) = registry.accounts_file() {
        paths.push(accounts);
    }
    if ah_credentials::validation::validate_account_name(account_name).is_ok() {
        if let Ok(keys) = registry.keys_dir() {
            collect_credential_files(&keys.join(account_name), 0, &mut paths);
        }
    }
    paths.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut newest: Option<i64> = None;
    for path in &paths {
        path.hash(&mut hasher);
        match std::fs::metadata(path) {
            Ok(metadata) => {
                metadata.len().hash(&mut hasher);
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .and_then(|since| i64::try_from(since.as_millis()).ok());
                modified.hash(&mut hasher);
                if let Some(modified) = modified {
                    newest = Some(newest.map_or(modified, |newest| newest.max(modified)));
                }
            }
            Err(_) => 0_u8.hash(&mut hasher),
        }
    }
    (hasher.finish(), newest)
}

/// A fingerprint of `<root>/<profile>/metadata.json`, the Agent Harbor browser
/// profile `profile`'s metadata (its size and modification time, never its
/// contents), and that modification time, Unix milliseconds; `None` when the
/// name is not a single path component or the file is not a regular file (a
/// symbolic link is not followed).
///
/// Only `metadata.json`: Agent Harbor rewrites it when it signs the profile in
/// again (its sign-in drivers, such as the email-login driver, and the cookie
/// imports record the signed-in origin there), and a collector's own headless run never writes it. The
/// browser's own files, its cookie database among them, change on every run,
/// so fingerprinting them would lift the very stop a run just recorded; they
/// are neither read nor examined.
pub fn browser_profile_fingerprint(root: &Path, profile: &str) -> Option<(u64, Option<i64>)> {
    let mut components = Path::new(profile).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => {}
        _ => return None,
    }
    let path = root.join(profile).join("metadata.json");
    let metadata = std::fs::symlink_metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_millis()).ok());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    metadata.len().hash(&mut hasher);
    modified.hash(&mut hasher);
    Some((hasher.finish(), modified))
}

fn collect_credential_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_CREDENTIAL_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() > MAX_CREDENTIAL_FILES {
            return;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_credential_files(&entry.path(), depth + 1, out);
        } else if file_type.is_file() {
            out.push(entry.path());
        }
    }
}

/// When a session last used an account (rule 4: an account with no session
/// in 24 hours is idle).
#[async_trait]
pub trait SessionActivity: Send + Sync {
    /// When a session last used `account`, Unix milliseconds: `now_ms` while
    /// one is live; `None` when none is known.
    async fn last_session_at_ms(&self, account: &AccountRef, now_ms: i64) -> Option<i64>;
}

/// Session activity from the daemon database's `sessions` table, by the
/// sessions' `associated_account` (the registry account name).
#[derive(Clone)]
pub struct DatabaseSessionActivity {
    database: Arc<Database>,
    org_id: String,
}

impl DatabaseSessionActivity {
    /// Activity of organization `org_id`'s sessions in `database`.
    pub fn new(database: Arc<Database>, org_id: impl Into<String>) -> Self {
        Self {
            database,
            org_id: org_id.into(),
        }
    }
}

#[async_trait]
impl SessionActivity for DatabaseSessionActivity {
    async fn last_session_at_ms(&self, account: &AccountRef, now_ms: i64) -> Option<i64> {
        use sqlx::Row as _;
        let pool = self.database.pool();
        let sql = ah_local_db::dialect::portable(
            pool,
            "SELECT status, started_at, ended_at FROM sessions \
             WHERE CAST(org_id AS TEXT) = ? AND associated_account = ? \
             ORDER BY started_at DESC LIMIT 100",
        )
        .await
        .ok()?;
        let rows = sqlx::query(&sql)
            .bind(self.org_id.as_str())
            .bind(account.account_name.as_str())
            .fetch_all(pool)
            .await
            .map_err(|error| debug!(%error, "account limits: session activity unreadable"))
            .ok()?;
        let parse = |text: Option<String>| {
            text.and_then(|text| chrono::DateTime::parse_from_rfc3339(&text).ok())
                .map(|at| at.timestamp_millis())
        };
        let mut last: Option<i64> = None;
        for row in rows {
            let status: String = row.try_get("status").unwrap_or_default();
            let at = if ah_local_db::LIVE_ACCOUNT_SESSION_STATUSES.contains(&status.as_str()) {
                Some(now_ms)
            } else {
                parse(row.try_get("ended_at").ok().flatten())
                    .or_else(|| parse(row.try_get("started_at").ok()))
            };
            if let Some(at) = at {
                last = Some(last.map_or(at, |last| last.max(at)));
            }
        }
        last
    }
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

/// What one tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    /// `refresh-enabled` was on.
    pub enabled: bool,
    /// The settings could not be read; nothing was done.
    pub settings_error: Option<String>,
    /// Accounts considered.
    pub accounts: usize,
    /// Collector calls made.
    pub calls: usize,
    /// Calls skipped because fresh passive observations covered them (rule 5).
    pub skipped_fresh: usize,
    /// Due calls deferred by the per-host cap.
    pub deferred_by_host_cap: usize,
    /// Due calls a collector's own pacing held back because another run of
    /// it collected the account while they waited for the host.
    pub spaced: usize,
    /// Fallback exercise runs (milestone AL23), not counted in `calls`.
    pub exercises: usize,
    /// Calls the staleness trigger made (milestone AL25), probes included;
    /// not counted in `calls`.
    pub stale_calls: usize,
    /// Of those, setup-token probes.
    pub probes: usize,
}

/// What started a refresh (milestone AL25; spec § "Staleness-triggered
/// refresh and the setup-token probe", "In-flight refreshes").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefreshTrigger {
    /// A due collection of the adaptive schedule (`refresh-enabled`).
    Scheduled,
    /// A stale reading (`auto-refresh`).
    Stale,
    /// An operator's refresh (REST, the CLI, the WebUI button).
    Manual,
}

impl RefreshTrigger {
    /// The wire spelling (`scheduled`, `stale`, `manual`).
    pub fn as_str(self) -> &'static str {
        match self {
            RefreshTrigger::Scheduled => "scheduled",
            RefreshTrigger::Stale => "stale",
            RefreshTrigger::Manual => "manual",
        }
    }
}

/// A refresh this scheduler is running for an account now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightRefresh {
    /// The account.
    pub account_id: String,
    /// When the run began (it may still wait for the host), Unix ms.
    pub started_at_ms: i64,
    /// The collector it runs.
    pub collector: &'static str,
    /// What started it.
    pub trigger: RefreshTrigger,
}

/// One event of the scheduler's refresh activity stream
/// ([`AccountLimitsScheduler::subscribe_activity`]). The hook a later
/// milestone (AL-FALLBACK-TELEMETRY: live refresh in the WebUI, the
/// fallback chain, a breakage report per fallback taken) extends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshActivity {
    /// A run began.
    Started {
        /// This run's id, unique in the process.
        activity_id: u64,
        /// The run.
        refresh: InFlightRefresh,
    },
    /// A run ended.
    Finished {
        /// The id its `Started` carried.
        activity_id: u64,
        /// The run.
        refresh: InFlightRefresh,
        /// How it went: a [`CollectorOutcome`] spelling, or why nothing was
        /// called (`host_cap`, `backoff`, `skipped_fresh`).
        outcome: &'static str,
        /// Windows recorded.
        windows: usize,
        /// Whether the turn may pass to a costlier path.
        fell_back: bool,
        /// When it ended, Unix ms.
        now_ms: i64,
    },
    /// A turn that called at least one path ended, and the account's
    /// [`LastRefresh`] (and, when the turn fell back, its last fallback)
    /// changed (milestone AL26; spec § "The fallback chain of an active
    /// refresh", "The record of a refresh"). Sent after the `Finished` of
    /// the turn's last run.
    Recorded {
        /// The turn's record.
        last_refresh: LastRefresh,
        /// The account's most recent refresh that fell back (this one, when
        /// it did), if any.
        last_fallback: Option<LastRefresh>,
    },
}

/// One path of an account's refresh turn (milestone AL26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshAttempt {
    /// The collector.
    pub collector: &'static str,
    /// The source its readings carry (`provider_api`, `browser_page`,
    /// `agent_output`, or `proxy_header` for the probe).
    pub source: LimitSource,
    /// The outcome: of the call, or, for a path passed over, of its last
    /// run (a [`CollectorOutcome`] spelling).
    pub outcome: &'static str,
    /// The call's error code ([`CollectError::code`], a fixed identifier
    /// such as `status_5xx`), or the stored one of a path passed over.
    pub error_code: Option<String>,
    /// `false` for a path passed over because its last run failed and it is
    /// still backing off or stopped.
    pub called: bool,
}

/// The record of an account's refresh turn (milestone AL26; spec § "The
/// fallback chain of an active refresh", "The record of a refresh"): which
/// paths it tried, in order, and which one served. Identifiers, outcomes
/// and counts only: never a value read from a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastRefresh {
    /// The account.
    pub account_id: String,
    /// What started the turn.
    pub trigger: RefreshTrigger,
    /// When it ended, Unix ms (the scheduler's clock).
    pub finished_at_ms: i64,
    /// The paths passed over, then the paths called, in order.
    pub attempts: Vec<RefreshAttempt>,
    /// The path that served the account (outcome `ok`), if one did.
    pub served_by: Option<&'static str>,
    /// Windows recorded.
    pub windows: usize,
}

impl LastRefresh {
    /// The attempt that served the account, if any.
    pub fn served(&self) -> Option<&RefreshAttempt> {
        self.served_by.and_then(|collector| {
            self.attempts
                .iter()
                .find(|attempt| attempt.called && attempt.collector == collector)
        })
    }

    /// `ok` when a path served, otherwise the outcome of the last path
    /// called.
    pub fn outcome(&self) -> &'static str {
        if self.served_by.is_some() {
            return CollectorOutcome::Ok.as_str();
        }
        self.attempts
            .iter()
            .rev()
            .find(|attempt| attempt.called)
            .map_or("cancelled", |attempt| attempt.outcome)
    }

    /// Whether a path ran after another path of the chain failed, could not
    /// serve the account, or was passed over.
    pub fn fell_back(&self) -> bool {
        self.attempts
            .iter()
            .rposition(|attempt| attempt.called)
            .is_some_and(|last| last > 0)
    }

    /// The first attempt, the primary path's, when the turn fell back: what
    /// the fallback was taken for.
    pub fn fallback_cause(&self) -> Option<&RefreshAttempt> {
        self.fell_back().then(|| self.attempts.first()).flatten()
    }
}

/// Whether `outcome` (with the stored `error_code`) is a **failure** of the
/// path, as opposed to a path that could not serve the account (spec § "The
/// fallback chain of an active refresh", "Breakage reports of a fallback
/// taken"): a drift, a throttle, a refused credential, or a transport
/// failure that is not an expired access token.
pub fn is_path_failure(outcome: &str, error_code: Option<&str>) -> bool {
    match outcome {
        "drift" | "throttled" | "invalid" => true,
        "error" => error_code != Some(CollectError::CredentialExpiredAwaitingAgentRefresh.code()),
        _ => false,
    }
}

/// The record a turn builds as it walks its paths (milestone AL26).
struct TurnLog {
    trigger: RefreshTrigger,
    attempts: Vec<RefreshAttempt>,
    served_by: Option<&'static str>,
    windows: usize,
}

impl TurnLog {
    fn new(trigger: RefreshTrigger) -> Self {
        Self {
            trigger,
            attempts: Vec::new(),
            served_by: None,
            windows: 0,
        }
    }

    /// A path the turn passed over: noted only when its last run failed (or
    /// it is stopped on a refused credential or a sign-out), not when its
    /// own pacing or `auto-refresh-after` merely holds it back after a
    /// success.
    fn passed_over(
        &mut self,
        collector: &dyn AccountLimitCollector,
        state: Option<&CollectorStateRow>,
    ) {
        let Some(row) = state else { return };
        let Some(outcome) = row.last_outcome else {
            return;
        };
        if !(is_path_failure(outcome.as_str(), row.last_error_code.as_deref())
            || outcome == CollectorOutcome::SignedOut)
        {
            return;
        }
        self.attempts.push(RefreshAttempt {
            collector: collector.id().as_str(),
            source: collector.rank().source(),
            outcome: outcome.as_str(),
            error_code: row.last_error_code.clone(),
            called: false,
        });
    }

    /// A path the turn called.
    fn called(
        &mut self,
        collector: &dyn AccountLimitCollector,
        outcome: CollectorOutcome,
        windows: usize,
        error_code: Option<&'static str>,
    ) {
        if outcome == CollectorOutcome::Ok && self.served_by.is_none() {
            self.served_by = Some(collector.id().as_str());
        }
        self.windows += windows;
        self.attempts.push(RefreshAttempt {
            collector: collector.id().as_str(),
            source: collector.rank().source(),
            outcome: outcome.as_str(),
            error_code: error_code.map(str::to_string),
            called: true,
        });
    }

    fn called_any(&self) -> bool {
        self.attempts.iter().any(|attempt| attempt.called)
    }
}

/// Why a manual refresh made no call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshRefusal {
    /// The settings could not be read.
    SettingsInvalid,
    /// The account source does not know the account (not in the registry).
    UnknownAccount,
    /// The account is known but its credential cannot be handed to a
    /// collector; `reason` is a fixed code ([`CREDENTIAL_SEALED`] and its
    /// siblings).
    CredentialUnavailable {
        /// Why.
        reason: &'static str,
    },
    /// No collector this device may run supports the account: it has no
    /// refresh source (a Claude setup token, an API key, a ChatGPT login
    /// without its account id), or the one that could serve it found it
    /// unsupported (a Gemini login with no Code Assist setup, a usage 403).
    NoCollector,
    /// A collector this device has would support the account, but this
    /// device's configuration does not allow its class
    /// (`credentials.account-limits.collectors`). Answered as `no_collector`
    /// with the detail [`COLLECTORS_DISABLED`], so that the account's
    /// credential is not blamed.
    CollectorsDisabled,
    /// The account's access token has expired; the agent refreshes its own
    /// credential the next time it runs, and no collector ever does.
    AwaitingAgentRefresh,
    /// The collector is backing off until `until_ms`.
    Backoff {
        /// When the backoff ends, Unix milliseconds.
        until_ms: i64,
    },
    /// The host already had its calls this minute; retry at `retry_at_ms`.
    HostCap {
        /// When a call is allowed again, Unix milliseconds.
        retry_at_ms: i64,
    },
    /// The account is signed out or its credential refused, and its
    /// credential has not changed since.
    Stopped {
        /// `signed_out` or `invalid`.
        outcome: CollectorOutcome,
    },
    /// Only the setup-token probe could serve the account, and the operator
    /// excluded it from probes (`probe.exclude-accounts`; milestone AL25):
    /// `no_collector` with the detail [`PROBE_EXCLUDED`].
    ProbeExcluded,
    /// The account was probed within its `probe.min-interval`; the next
    /// probe is allowed at `until_ms` (`backoff` with the detail
    /// [`PROBE_MIN_INTERVAL`]).
    ProbeThrottled {
        /// When a probe is allowed again, Unix milliseconds.
        until_ms: i64,
    },
}

/// The result of one manual refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualRefreshOutcome {
    /// A collector was called; this is how it went.
    Called {
        /// The collector.
        collector: &'static str,
        /// Its outcome.
        outcome: CollectorOutcome,
        /// Windows recorded.
        windows: usize,
    },
    /// Nothing was called.
    Refused(RefreshRefusal),
}

impl RefreshRefusal {
    /// The refusal's code on the wire (`409 {reason}` and the
    /// `refresh_finished` outcome of `/api/v1/account-limits/…/refresh`).
    pub fn code(&self) -> &'static str {
        match self {
            RefreshRefusal::SettingsInvalid => "settings_invalid",
            RefreshRefusal::UnknownAccount => "unknown_account",
            RefreshRefusal::CredentialUnavailable { .. } => "credential_unavailable",
            RefreshRefusal::NoCollector => "no_collector",
            RefreshRefusal::CollectorsDisabled => "no_collector",
            RefreshRefusal::AwaitingAgentRefresh => "awaiting_agent_refresh",
            RefreshRefusal::Backoff { .. } => "backoff",
            RefreshRefusal::HostCap { .. } => "host_cap",
            RefreshRefusal::Stopped { outcome } => outcome.as_str(),
            RefreshRefusal::ProbeExcluded => "no_collector",
            RefreshRefusal::ProbeThrottled { .. } => "backoff",
        }
    }

    /// When the refusal ends, Unix milliseconds, when it has a known end.
    pub fn until_ms(&self) -> Option<i64> {
        match self {
            RefreshRefusal::Backoff { until_ms } => Some(*until_ms),
            RefreshRefusal::HostCap { retry_at_ms } => Some(*retry_at_ms),
            RefreshRefusal::ProbeThrottled { until_ms } => Some(*until_ms),
            _ => None,
        }
    }

    /// A fixed detail code, when the refusal has one.
    pub fn detail(&self) -> Option<&'static str> {
        match self {
            RefreshRefusal::CredentialUnavailable { reason } => Some(reason),
            RefreshRefusal::CollectorsDisabled => Some(COLLECTORS_DISABLED),
            RefreshRefusal::ProbeExcluded => Some(PROBE_EXCLUDED),
            RefreshRefusal::ProbeThrottled { .. } => Some(PROBE_MIN_INTERVAL),
            _ => None,
        }
    }
}

/// A manual refresh that [`AccountLimitsScheduler::prepare_refresh`] found
/// possible: [`AccountLimitsScheduler::run_refresh`] makes the call.
#[derive(Debug, Clone)]
pub struct PreparedRefresh {
    account: ScheduledAccount,
    settings: AccountLimitsSettings,
    /// Only these collector ids, when the request named some.
    collectors: Option<Vec<String>>,
}

impl PreparedRefresh {
    /// The account to refresh.
    pub fn account_id(&self) -> &str {
        &self.account.account.account_id
    }
}

// ---------------------------------------------------------------------------
// The scheduler
// ---------------------------------------------------------------------------

/// Everything the scheduler needs, injected by the daemon runtime (or a test).
pub struct SchedulerDeps {
    /// The daemon database.
    pub database: Arc<Database>,
    /// The organization whose store rows are written.
    pub org_id: String,
    /// This device.
    pub device_id: String,
    /// The settings, re-read every tick.
    pub settings: Arc<dyn SettingsSource>,
    /// The accounts.
    pub accounts: Arc<dyn AccountSource>,
    /// Session activity (rule 4).
    pub sessions: Arc<dyn SessionActivity>,
    /// The registered collectors, in any order.
    pub collectors: Vec<Arc<dyn AccountLimitCollector>>,
    /// The clock.
    pub clock: Arc<dyn SchedulerClock>,
    /// The jitter.
    pub jitter: Arc<dyn JitterSource>,
}

/// In-memory bookkeeping that is not worth a column.
#[derive(Default)]
struct Memory {
    /// The credential generation seen when a collector stopped on an
    /// account, by `(account_id, collector)`.
    stopped_at_generation: HashMap<(String, &'static str), u64>,
    /// The start times of the calls of the last minute, by host.
    host_calls: HashMap<String, VecDeque<i64>>,
    /// Consecutive throttles of a collector on an account, by
    /// `(account_id, collector)` (the `http_429` rule of the breakage
    /// reports, milestone AL22). A restart starts the count over.
    throttle_streak: HashMap<(String, &'static str), u32>,
    /// Drawn fallback exercises waiting for their fallback, by account
    /// (milestone AL23). A restart drops them.
    pending_exercises: HashMap<String, PendingExercise>,
    /// The start times of this device's exercise runs of the last day,
    /// oldest first (`max-per-day`), each reserved before its run starts
    /// (the accounts of a tick take their turns concurrently). A restart
    /// starts the count over.
    exercise_runs: VecDeque<i64>,
    /// The fallback exercise settings' problems last logged, so that each is
    /// logged when it appears rather than on every tick.
    exercise_problems: Vec<String>,
    /// The probe settings' problems last logged (milestone AL25).
    probe_problems: Vec<String>,
    /// The start times of this device's probes of the last day, oldest
    /// first (`probe.max-per-day`, milestone AL25): unattended ones are
    /// reserved before they run, manual ones counted once they ran. A
    /// restart starts the count over; `probe.min-interval` per account is
    /// kept in the store and survives it.
    probe_runs: VecDeque<i64>,
    /// The refreshes running now, by run id (milestone AL25).
    in_flight: HashMap<u64, InFlightRefresh>,
    /// Each account's last refresh turn that called a path (milestone
    /// AL26). A restart forgets it.
    last_refresh: HashMap<String, LastRefresh>,
    /// Each account's most recent refresh turn that fell back (milestone
    /// AL26). A restart forgets it.
    last_fallback: HashMap<String, LastRefresh>,
}

/// The primary collector's successful reading a fallback exercise compares
/// with (milestone AL23).
#[derive(Debug, Clone)]
struct PrimaryReading {
    /// The primary collector's id.
    collector: &'static str,
    /// Its rank: only costlier collectors are exercised.
    rank: CollectorRank,
    /// The windows it read, as collected.
    windows: Vec<WindowValues>,
}

/// A drawn exercise that has not run yet.
#[derive(Debug, Clone)]
struct PendingExercise {
    /// When the draw was made.
    drawn_at_ms: i64,
    /// The reading to compare with: the newest successful primary reading.
    primary: PrimaryReading,
}

/// Why [`AccountLimitsScheduler::run_collector`] runs a collector.
#[derive(Debug, Clone, Copy)]
enum RunMode<'a> {
    /// A due collection of a tick: rule 5 applies.
    Scheduled,
    /// An operator's refresh: rule 5 is skipped (the operator asked for the
    /// provider's own reading).
    Manual,
    /// A stale reading's refresh (milestone AL25): rule 5 is skipped (a
    /// stale account has no fresh passive reading to skip on).
    Stale,
    /// A fallback exercise: the reading is compared with the primary's and
    /// discarded, never recorded.
    Exercise(&'a PrimaryReading),
}

impl RunMode<'_> {
    /// What started the run, for the in-flight list; `None` for an exercise,
    /// which records nothing and is not shown as a refresh.
    fn trigger(self) -> Option<RefreshTrigger> {
        match self {
            RunMode::Scheduled => Some(RefreshTrigger::Scheduled),
            RunMode::Manual => Some(RefreshTrigger::Manual),
            RunMode::Stale => Some(RefreshTrigger::Stale),
            RunMode::Exercise(_) => None,
        }
    }

    /// Whether the run belongs to an active refresh (milestone AL26; spec
    /// § "The fallback chain of an active refresh"): a stale turn or an
    /// operator's refresh, on which a path that **failed** (a transport
    /// failure, a throttle, a drift) also passes the turn to the next path.
    /// A scheduled turn keeps AL10's rule (only a path that could not serve
    /// passes it on), and an exercise is no turn of its own.
    fn walks_chain(self) -> bool {
        matches!(self, RunMode::Manual | RunMode::Stale)
    }
}

/// What an account's stale turn did (milestone AL25).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StaleTurn {
    /// Collector calls made.
    calls: usize,
    /// Of those, setup-token probes.
    probes: usize,
}

/// What [`AccountLimitsScheduler::run_collector`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallResult {
    /// The collector was called: its outcome, the windows recorded, whether
    /// the turn may pass to the next path, and the failure's error code
    /// ([`CollectError::code`]) when it failed.
    Called(CollectorOutcome, usize, bool, Option<&'static str>),
    /// Rule 5 skipped it.
    SkippedFresh,
    /// The host cap deferred it.
    Deferred(i64),
    /// The collector's own pacing held it back until the given time: another
    /// run of it for the account (a manual refresh, or a tick) took the host
    /// lock first and has just collected.
    Spaced(i64),
}

/// The refresh scheduler (module docs).
pub struct AccountLimitsScheduler {
    deps: SchedulerDeps,
    memory: Mutex<Memory>,
    /// Breakage reporting into the daemon's outbox (milestone AL22), when
    /// the daemon holds one.
    breakage: Option<Arc<SchedulerBreakage>>,
    host_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Ticks completed, for observers (tests, diagnostics).
    completed_ticks: AtomicU64,
    /// The fallback exercise's draws (milestone AL23).
    exercise_draw: Arc<dyn ExerciseDraw>,
    /// The refresh activity stream (milestone AL25).
    activity: tokio::sync::broadcast::Sender<RefreshActivity>,
    /// The next run id of the activity stream.
    next_activity_id: AtomicU64,
}

/// The capacity of the refresh activity stream: a subscriber that falls
/// this far behind misses events (the in-flight list stays exact).
const ACTIVITY_CAPACITY: usize = 256;

/// Removes a run from the in-flight list and reports its end however the
/// run ends (a cancelled tick included).
struct InFlightGuard<'a> {
    scheduler: &'a AccountLimitsScheduler,
    id: u64,
    finished: Option<(&'static str, usize, bool)>,
}

impl InFlightGuard<'_> {
    fn finish(&mut self, outcome: &'static str, windows: usize, fell_back: bool) {
        self.finished = Some((outcome, windows, fell_back));
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let refresh = {
            let mut memory =
                self.scheduler.memory.lock().unwrap_or_else(|poison| poison.into_inner());
            memory.in_flight.remove(&self.id)
        };
        if let Some(refresh) = refresh {
            let (outcome, windows, fell_back) = self.finished.unwrap_or(("cancelled", 0, false));
            // No subscriber is not an error.
            let _ = self.scheduler.activity.send(RefreshActivity::Finished {
                activity_id: self.id,
                refresh,
                outcome,
                windows,
                fell_back,
                now_ms: self.scheduler.deps.clock.now_ms(),
            });
        }
    }
}

/// How a collector stands for an account at a moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Due now.
    Due,
    /// Healthy and not yet due: it owns the account and nothing runs.
    NotDue,
    /// Backing off until the time given.
    BackingOff(i64),
    /// Stopped (signed out or invalid) until the credential changes.
    Stopped(CollectorOutcome),
    /// Its last call could not serve the account (an expired credential, or
    /// unsupported); a more expensive collector may run instead.
    CannotServe,
}

impl AccountLimitsScheduler {
    /// A scheduler over `deps`.
    pub fn new(deps: SchedulerDeps) -> Self {
        Self {
            deps,
            memory: Mutex::new(Memory::default()),
            breakage: None,
            host_locks: Mutex::new(HashMap::new()),
            completed_ticks: AtomicU64::new(0),
            exercise_draw: Arc::new(RandomExerciseDraw),
            activity: tokio::sync::broadcast::channel(ACTIVITY_CAPACITY).0,
            next_activity_id: AtomicU64::new(1),
        }
    }

    /// Now on this scheduler's clock, Unix ms: the time every refresh event
    /// and in-flight mark carries, an operator's refresh included, so that a
    /// surface comparing them never mixes the injected clock with the wall
    /// clock.
    pub fn now_ms(&self) -> i64 {
        self.deps.clock.now_ms()
    }

    /// Wait until the scheduler's clock reads `at_ms` (a manual refresh
    /// waiting for a slot of the per-host cap; milestone AL44).
    pub async fn wait_until(&self, at_ms: i64) {
        self.deps.clock.wait_until(at_ms).await;
    }

    /// The refreshes running now, oldest first (milestone AL25): what REST
    /// serves as each account's `refreshing`.
    pub fn in_flight(&self) -> Vec<InFlightRefresh> {
        let memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut runs: Vec<(u64, InFlightRefresh)> =
            memory.in_flight.iter().map(|(id, run)| (*id, run.clone())).collect();
        runs.sort_by_key(|(id, run)| (run.started_at_ms, *id));
        runs.into_iter().map(|(_, run)| run).collect()
    }

    /// Subscribe to the refresh activity stream (milestone AL25): a
    /// `Started` and a `Finished` for every refresh run (not a fallback
    /// exercise).
    pub fn subscribe_activity(&self) -> tokio::sync::broadcast::Receiver<RefreshActivity> {
        self.activity.subscribe()
    }

    /// Put a run of `collector` for `account_id` on the in-flight list and
    /// announce it; the guard takes it off and announces its end.
    fn start_run(
        &self,
        account_id: &str,
        collector: &'static str,
        trigger: RefreshTrigger,
    ) -> InFlightGuard<'_> {
        let id = self.next_activity_id.fetch_add(1, Ordering::SeqCst);
        let refresh = InFlightRefresh {
            account_id: account_id.to_string(),
            started_at_ms: self.deps.clock.now_ms(),
            collector,
            trigger,
        };
        self.memory
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .in_flight
            .insert(id, refresh.clone());
        let _ = self.activity.send(RefreshActivity::Started {
            activity_id: id,
            refresh,
        });
        InFlightGuard {
            scheduler: self,
            id,
            finished: None,
        }
    }

    /// Draw the fallback exercise's Bernoulli trials from `draw` instead of
    /// the thread RNG (milestone AL23; tests seed it).
    #[must_use]
    pub fn with_exercise_draw(mut self, draw: Arc<dyn ExerciseDraw>) -> Self {
        self.exercise_draw = draw;
        self
    }

    /// Report this scheduler's reportable failures into `outbox` (milestone
    /// AL22; [`super::breakage`]): every drift, and the HTTP statuses under
    /// the breakage handoff's persistence rules, each only while the consent
    /// gate says reporting is on.
    #[must_use]
    pub fn with_breakage(mut self, outbox: Arc<dyn BreakageOutbox>) -> Self {
        self.breakage = Some(Arc::new(SchedulerBreakage::new(
            outbox,
            Arc::clone(&self.deps.database),
            self.deps.org_id.clone(),
        )));
        self
    }

    /// The breakage reporting, when installed ([`Self::with_breakage`]).
    pub fn breakage(&self) -> Option<&Arc<SchedulerBreakage>> {
        self.breakage.as_ref()
    }

    fn store(&self) -> AccountLimitStore<'_> {
        AccountLimitStore::for_database(&self.deps.database)
    }

    /// The collectors this device may run under `settings`, cheapest first
    /// (by rank, then id, so the order is stable).
    fn allowed_collectors(
        &self,
        settings: &AccountLimitsSettings,
    ) -> Vec<Arc<dyn AccountLimitCollector>> {
        let mut collectors: Vec<Arc<dyn AccountLimitCollector>> = self
            .deps
            .collectors
            .iter()
            // Passive ranks have no class and are never scheduled.
            .filter(|collector| {
                collector_kind(collector.rank()).is_some_and(|kind| settings.allows(kind))
            })
            .cloned()
            .collect();
        collectors.sort_by_key(|collector| (collector.rank(), collector.id()));
        collectors
    }

    /// How many ticks have completed.
    pub fn completed_ticks(&self) -> u64 {
        self.completed_ticks.load(Ordering::SeqCst)
    }

    /// One tick (module docs). Never fails: an unreadable store, registry or
    /// configuration is logged and the tick does nothing.
    pub async fn tick(&self) -> TickReport {
        let report = self.tick_once().await;
        self.completed_ticks.fetch_add(1, Ordering::SeqCst);
        report
    }

    async fn tick_once(&self) -> TickReport {
        let mut report = TickReport::default();
        let settings = match self.deps.settings.load() {
            Ok(settings) => settings,
            Err(error) => {
                warn!(%error, "account limits: refresh settings unreadable; no refresh this tick");
                report.settings_error = Some(error);
                return report;
            }
        };
        report.enabled = settings.refresh_enabled;
        // The adaptive schedule needs `refresh-enabled`; the staleness
        // trigger (milestone AL25) runs without it unless `auto-refresh` is
        // off.
        if !settings.refresh_enabled && !settings.auto_refresh {
            return report;
        }
        self.log_exercise_problems(&settings);
        self.log_probe_problems(&settings);
        let accounts = match self.deps.accounts.accounts().await {
            Ok(accounts) => accounts,
            Err(error) => {
                warn!(error = %format!("{error:#}"), "account limits: no accounts this tick");
                return report;
            }
        };
        report.accounts = accounts.len();
        let collectors = self.allowed_collectors(&settings);
        let probe = self.probe_collector();
        if collectors.is_empty() && probe.is_none() {
            return report;
        }

        // At most `ACCOUNT_CONCURRENCY` accounts' turns at once; the per-host
        // lock serializes the calls to one host. A turn starts as soon as any
        // running turn ends, not when a whole batch has ended: one slow turn
        // (a browser collection paces itself and may take two minutes,
        // AL13) must not hold back the other accounts' cheaper collectors.
        let mut results: Vec<CallResult> = Vec::new();
        let mut exercises = 0;
        {
            use futures::StreamExt as _;
            let mut waiting = accounts.iter();
            let mut running = futures::stream::FuturesUnordered::new();
            loop {
                while running.len() < ACCOUNT_CONCURRENCY {
                    let Some(account) = waiting.next() else { break };
                    running.push(self.account_turn(
                        account,
                        &collectors,
                        probe.as_ref(),
                        &settings,
                    ));
                }
                match running.next().await {
                    Some((turn, exercised, stale)) => {
                        results.extend(turn);
                        exercises += usize::from(exercised);
                        report.stale_calls += stale.calls;
                        report.probes += stale.probes;
                    }
                    None => break,
                }
            }
        }
        report.exercises = exercises;
        for result in results {
            match result {
                CallResult::Called(..) => report.calls += 1,
                CallResult::SkippedFresh => report.skipped_fresh += 1,
                CallResult::Deferred(_) => report.deferred_by_host_cap += 1,
                CallResult::Spaced(_) => report.spaced += 1,
            }
        }
        if report.calls > 0 || report.deferred_by_host_cap > 0 || report.stale_calls > 0 {
            debug!(?report, "account limits: refresh tick");
        }
        report
    }

    /// One account's whole turn in a tick: its ordinary turn when
    /// `refresh-enabled` is on ([`Self::tick_account`]), then its stale turn
    /// when `auto-refresh` is on ([`Self::stale_turn`]; milestone AL25).
    async fn account_turn(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        probe: Option<&Arc<dyn AccountLimitCollector>>,
        settings: &AccountLimitsSettings,
    ) -> (Vec<CallResult>, bool, StaleTurn) {
        let (results, exercised) = if settings.refresh_enabled && !collectors.is_empty() {
            self.tick_account(account, collectors, settings).await
        } else {
            (Vec::new(), false)
        };
        let stale = if settings.auto_refresh {
            self.stale_turn(account, collectors, probe, settings).await
        } else {
            StaleTurn::default()
        };
        (results, exercised, stale)
    }

    /// The setup-token probe among the registered collectors, if any.
    fn probe_collector(&self) -> Option<Arc<dyn AccountLimitCollector>> {
        self.deps
            .collectors
            .iter()
            .find(|collector| collector.rank() == CollectorRank::QuotaProbe)
            .cloned()
    }

    /// The position of a collector rank in an active refresh's chain (spec
    /// § "The fallback chain of an active refresh"): the quota-free usage
    /// API, then the provider's usage page, then the agent's usage screen,
    /// then the setup-token probe, which spends quota and so comes last. The
    /// browser page precedes the agent screen here (the operator's
    /// expanded-collection design), unlike the rank order a scheduled turn
    /// and the fallback exercise walk.
    fn chain_position(rank: CollectorRank) -> u8 {
        match rank {
            CollectorRank::ProviderApi => 0,
            CollectorRank::BrowserPage => 1,
            CollectorRank::AgentScreen => 2,
            CollectorRank::QuotaProbe => 3,
            // Never scheduled; listed last for completeness.
            CollectorRank::Passive | CollectorRank::AgentOutput => 4,
        }
    }

    /// The account's active paths in chain order (spec § "The fallback
    /// chain of an active refresh"; milestone AL25's hook, extended by
    /// AL26): the collectors this device may run that support the account,
    /// then the probe when it supports it.
    fn active_paths(
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        probe: Option<&Arc<dyn AccountLimitCollector>>,
    ) -> Vec<Arc<dyn AccountLimitCollector>> {
        let mut paths: Vec<Arc<dyn AccountLimitCollector>> = collectors
            .iter()
            .chain(probe)
            .filter(|collector| collector.supports(&account.account))
            .cloned()
            .collect();
        // Stable: within one position the incoming (rank, id) order stays.
        paths.sort_by_key(|collector| Self::chain_position(collector.rank()));
        paths
    }

    /// The shortest expected interval among the account's collector states
    /// (spec § Staleness: `next_due_at_ms - last_attempt_at_ms`), the one the
    /// surfaces classify the account's freshness with (`AccountRows::
    /// expected_interval_ms` of the REST handler).
    async fn account_expected_interval_ms(&self, account_id: &str) -> Option<i64> {
        let rows = self.store().collector_states(&self.deps.org_id).await.unwrap_or_default();
        rows.iter()
            .filter(|row| row.account_id == account_id)
            .filter_map(|row| Self::expected_interval_ms(Some(row)))
            .min()
    }

    /// Whether the account's reading triggers a refresh at `now_ms` (spec
    /// § "Staleness-triggered refresh", "The trigger"): no window yet, or a
    /// window that classifies stale or rolled over while the newest window
    /// is at least `after_ms` old. A held window never triggers.
    pub fn stale_reading(
        windows: &[WindowValues],
        now_ms: i64,
        after_ms: i64,
        expected_interval_ms: Option<i64>,
    ) -> bool {
        let Some(newest) = windows.iter().map(|window| window.observed_at_ms).max() else {
            return true;
        };
        now_ms.saturating_sub(newest) >= after_ms
            && windows.iter().any(|window| {
                matches!(
                    classify_freshness(window, now_ms, expected_interval_ms),
                    Freshness::Stale | Freshness::RolledOver
                )
            })
    }

    /// The account's stale turn (milestone AL25; spec § "Staleness-triggered
    /// refresh and the setup-token probe", and § "The fallback chain of an
    /// active refresh", milestone AL26). When its reading is stale, walk its
    /// active paths in chain order: a path runs when its standing allows a
    /// call and its last attempt is at least `auto-refresh-after` old; a path
    /// that served the account, or the per-host cap, ends the turn; one that
    /// could not serve it, or failed, passes the turn on. The probe runs only
    /// within its unattended bounds ([`Self::unattended_probe_allowed`]). A
    /// turn that called a path is recorded ([`Self::record_turn`]).
    async fn stale_turn(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        probe: Option<&Arc<dyn AccountLimitCollector>>,
        settings: &AccountLimitsSettings,
    ) -> StaleTurn {
        let mut turn = StaleTurn::default();
        let paths = Self::active_paths(account, collectors, probe);
        if paths.is_empty() {
            return turn;
        }
        let account_id = account.account.account_id.as_str();
        let now_ms = self.deps.clock.now_ms();
        let after_ms = duration_ms(settings.auto_refresh_after);
        let windows = self.latest_windows(account_id).await;
        let expected = self.account_expected_interval_ms(account_id).await;
        if !Self::stale_reading(&windows, now_ms, after_ms, expected) {
            return turn;
        }
        let mut log = TurnLog::new(RefreshTrigger::Stale);
        for collector in paths {
            let is_probe = collector.rank() == CollectorRank::QuotaProbe;
            let now_ms = self.deps.clock.now_ms();
            let Ok(state) = self.collector_state(account, collector.as_ref()).await else {
                break;
            };
            match self.standing(
                account,
                collector.as_ref(),
                state.as_ref(),
                now_ms,
                settings,
            ) {
                Standing::Stopped(_) | Standing::BackingOff(_) => {
                    log.passed_over(collector.as_ref(), state.as_ref());
                    continue;
                }
                Standing::Due | Standing::NotDue | Standing::CannotServe => {}
            }
            // A path this trigger (or anything else) tried for the account
            // within `auto-refresh-after` is not called again every tick:
            // it just failed or could not serve the account.
            if state
                .as_ref()
                .and_then(|row| row.last_attempt_at_ms)
                .is_some_and(|last| now_ms.saturating_sub(last) < after_ms)
            {
                log.passed_over(collector.as_ref(), state.as_ref());
                continue;
            }
            if is_probe && !self.unattended_probe_allowed(account, &windows, settings, now_ms) {
                break;
            }
            let (result, _) = self
                .run_collector(
                    account,
                    collector.as_ref(),
                    state,
                    settings,
                    now_ms,
                    RunMode::Stale,
                )
                .await;
            if is_probe {
                let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
                if !matches!(result, CallResult::Called(..)) {
                    // The reservation's run did not start.
                    Self::release_probe_run(&mut memory, now_ms);
                }
            }
            match result {
                CallResult::Called(outcome, windows, can_fall_back, error_code) => {
                    turn.calls += 1;
                    turn.probes += usize::from(is_probe);
                    log.called(collector.as_ref(), outcome, windows, error_code);
                    if !can_fall_back {
                        break;
                    }
                }
                CallResult::Deferred(_) | CallResult::SkippedFresh => break,
                CallResult::Spaced(_) => {}
            }
        }
        self.record_turn(&account.account, log);
        turn
    }

    /// Keep `log`, the record of a turn of `account`, as its last refresh
    /// (and, when it fell back, its last fallback), announce it on the
    /// activity stream, and hand a fallback the primary's failure caused to
    /// the breakage reporting (milestone AL26; spec § "The fallback chain of
    /// an active refresh"). A turn that called no path changes nothing.
    fn record_turn(&self, account: &AccountRef, log: TurnLog) {
        if !log.called_any() {
            return;
        }
        let record = LastRefresh {
            account_id: account.account_id.clone(),
            trigger: log.trigger,
            finished_at_ms: self.deps.clock.now_ms(),
            attempts: log.attempts,
            served_by: log.served_by,
            windows: log.windows,
        };
        let fell_back = record.fell_back();
        let last_fallback = {
            let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
            memory.last_refresh.insert(record.account_id.clone(), record.clone());
            if fell_back {
                memory.last_fallback.insert(record.account_id.clone(), record.clone());
            }
            memory.last_fallback.get(&record.account_id).cloned()
        };
        if fell_back {
            // Identifiers only: never the account id (the operator's own
            // name for a login), a value or a message.
            let cause = record.fallback_cause();
            debug!(
                trigger = record.trigger.as_str(),
                primary = cause.map(|cause| cause.collector),
                primary_outcome = cause.map(|cause| cause.outcome),
                served_by = record.served_by,
                "account limits: a refresh fell back"
            );
            if let (Some(breakage), Some(cause)) = (&self.breakage, record.fallback_cause()) {
                if is_path_failure(cause.outcome, cause.error_code.as_deref()) {
                    breakage.observe_fallback_taken(&record);
                }
            }
        }
        // No subscriber is not an error.
        let _ = self.activity.send(RefreshActivity::Recorded {
            last_refresh: record,
            last_fallback,
        });
    }

    /// The last refresh of every account that has one, and its last
    /// fallback (milestone AL26): what REST serves as each account's
    /// `last_refresh` and `last_fallback`. A restart forgets both.
    pub fn refresh_records(&self) -> HashMap<String, (LastRefresh, Option<LastRefresh>)> {
        let memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        memory
            .last_refresh
            .iter()
            .map(|(account_id, last)| {
                (
                    account_id.clone(),
                    (last.clone(), memory.last_fallback.get(account_id).cloned()),
                )
            })
            .collect()
    }

    /// Whether an unattended probe of `account` may run at `now_ms`, and if
    /// so its reservation of one of the day's `probe.max-per-day` runs (spec
    /// § "The setup-token probe", "Its bounds"): `probe.enabled`, the account
    /// not excluded, its credential not known unhealthy, its newest window at
    /// least `probe.stale-after` old (or none), and a run left today. The
    /// per-account `probe.min-interval` is the probe's standing.
    fn unattended_probe_allowed(
        &self,
        account: &ScheduledAccount,
        windows: &[WindowValues],
        settings: &AccountLimitsSettings,
        now_ms: i64,
    ) -> bool {
        let probe = &settings.probe;
        if !probe.enabled
            || probe.excludes(&account.account.account_id)
            || account.credential_unusable.is_some()
        {
            return false;
        }
        let stale_after_ms = duration_ms(probe.stale_after);
        if windows
            .iter()
            .map(|window| window.observed_at_ms)
            .max()
            .is_some_and(|newest| now_ms.saturating_sub(newest) < stale_after_ms)
        {
            return false;
        }
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        Self::reserve_probe_run(&mut memory, probe.max_per_day, now_ms)
    }

    /// Reserve one of the day's probe runs at `now_ms` (the check and the
    /// reservation in one step, as [`Self::reserve_exercise_run`]).
    fn reserve_probe_run(memory: &mut Memory, max_per_day: u32, now_ms: i64) -> bool {
        while memory.probe_runs.front().is_some_and(|at| *at <= now_ms - EXERCISE_DAY_MS) {
            memory.probe_runs.pop_front();
        }
        if memory.probe_runs.len() >= max_per_day as usize {
            return false;
        }
        let at = memory.probe_runs.partition_point(|run| *run <= now_ms);
        memory.probe_runs.insert(at, now_ms);
        true
    }

    /// Give back a probe reservation whose run did not start.
    fn release_probe_run(memory: &mut Memory, now_ms: i64) {
        if let Some(at) = memory.probe_runs.iter().rposition(|run| *run == now_ms) {
            memory.probe_runs.remove(at);
        }
    }

    /// Count a manual probe that ran in the day's total: it is never refused
    /// by `probe.max-per-day`, but it leaves fewer unattended runs.
    fn count_manual_probe_run(&self, now_ms: i64) {
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        let at = memory.probe_runs.partition_point(|run| *run <= now_ms);
        memory.probe_runs.insert(at, now_ms);
    }

    /// The probe's runs counted in the rolling day before `now_ms`.
    pub fn probe_runs_today(&self, now_ms: i64) -> usize {
        let memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        memory.probe_runs.iter().filter(|at| **at > now_ms - EXERCISE_DAY_MS).count()
    }

    /// Log the probe settings' problems when they change.
    fn log_probe_problems(&self, settings: &AccountLimitsSettings) {
        let problems = &settings.probe.problems;
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        if memory.probe_problems == *problems {
            return;
        }
        for problem in problems {
            // Keys and scopes only: the settings never quote a value.
            warn!(%problem, "account limits: setup-token probe configuration");
        }
        memory.probe_problems = problems.clone();
    }

    /// One account's turn in a tick: its collectors
    /// ([`Self::tick_collectors`]), then the fallback exercise
    /// ([`Self::exercise_turn`]). Returns the collectors' results and whether
    /// an exercise ran.
    async fn tick_account(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        settings: &AccountLimitsSettings,
    ) -> (Vec<CallResult>, bool) {
        let (results, primary) = self.tick_collectors(account, collectors, settings).await;
        let exercised = self.exercise_turn(account, collectors, settings, primary).await;
        (results, exercised)
    }

    /// The account's collectors in a tick: the cheapest usable collector
    /// runs if due; a more expensive one only when the cheaper cannot serve.
    /// Returns their results and, when the first collector that ran (the
    /// primary) succeeded with at least one window, its reading.
    async fn tick_collectors(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        settings: &AccountLimitsSettings,
    ) -> (Vec<CallResult>, Option<PrimaryReading>) {
        // The turn is recorded as the account's last refresh (milestone
        // AL26) however it ends.
        let mut log = TurnLog::new(RefreshTrigger::Scheduled);
        let walked = self.walk_scheduled(account, collectors, settings, &mut log).await;
        self.record_turn(&account.account, log);
        walked
    }

    /// [`Self::tick_collectors`]' walk, noting each path in `log`.
    async fn walk_scheduled(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        settings: &AccountLimitsSettings,
        log: &mut TurnLog,
    ) -> (Vec<CallResult>, Option<PrimaryReading>) {
        let mut results = Vec::new();
        let mut primary: Option<PrimaryReading> = None;
        let mut ran = false;
        for collector in collectors {
            if !collector.supports(&account.account) {
                continue;
            }
            let now_ms = self.deps.clock.now_ms();
            let state = match self.collector_state(account, collector.as_ref()).await {
                Ok(state) => state,
                Err(error) => {
                    warn!(%error, "account limits: collector state unreadable");
                    return (results, primary);
                }
            };
            match self.standing(
                account,
                collector.as_ref(),
                state.as_ref(),
                now_ms,
                settings,
            ) {
                Standing::NotDue => return (results, primary),
                Standing::Stopped(_) | Standing::BackingOff(_) => {
                    log.passed_over(collector.as_ref(), state.as_ref());
                    continue;
                }
                Standing::CannotServe => continue,
                Standing::Due => {}
            }
            let (result, reading) = self
                .run_collector(
                    account,
                    collector.as_ref(),
                    state,
                    settings,
                    now_ms,
                    RunMode::Scheduled,
                )
                .await;
            results.push(result);
            if let CallResult::Called(outcome, windows, _, error_code) = result {
                log.called(collector.as_ref(), outcome, windows, error_code);
                // Only the first collector that ran is the primary: a
                // fallback that served after it failed is not one.
                if !ran && outcome == CollectorOutcome::Ok {
                    primary = reading.filter(|windows| !windows.is_empty()).map(|windows| {
                        PrimaryReading {
                            collector: collector.id().as_str(),
                            rank: collector.rank(),
                            windows,
                        }
                    });
                }
                ran = true;
            }
            match result {
                CallResult::Called(_, _, can_fall_back, _) if can_fall_back => continue,
                _ => return (results, primary),
            }
        }
        (results, primary)
    }

    async fn collector_state(
        &self,
        account: &ScheduledAccount,
        collector: &dyn AccountLimitCollector,
    ) -> ah_local_db::Result<Option<CollectorStateRow>> {
        self.store()
            .collector_state(
                &self.deps.org_id,
                &account.account.account_id,
                collector.id().as_str(),
            )
            .await
    }

    /// The least time between two runs of `collector` for one account: its
    /// own pacing, or for the setup-token probe `probe.min-interval`
    /// (milestone AL25), which binds every probe, explicit refreshes
    /// included.
    fn spacing_of(
        collector: &dyn AccountLimitCollector,
        settings: &AccountLimitsSettings,
    ) -> Option<Duration> {
        if collector.rank() == CollectorRank::QuotaProbe {
            Some(settings.probe.min_interval)
        } else {
            collector.min_spacing()
        }
    }

    /// How `collector` stands for `account` at `now_ms` under `settings`.
    fn standing(
        &self,
        account: &ScheduledAccount,
        collector: &dyn AccountLimitCollector,
        state: Option<&CollectorStateRow>,
        now_ms: i64,
        settings: &AccountLimitsSettings,
    ) -> Standing {
        let Some(state) = state else {
            return Standing::Due;
        };
        if let Some(outcome @ (CollectorOutcome::SignedOut | CollectorOutcome::Invalid)) =
            state.last_outcome
        {
            if !self.credential_changed_since_stop(account, collector, state) {
                return Standing::Stopped(outcome);
            }
            // The credential changed: try again at once.
            return Standing::Due;
        }
        if let Some(until) = state.backoff_until_ms.filter(|until| *until > now_ms) {
            return Standing::BackingOff(until);
        }
        // A collector's own pacing (the agent-screen collector's 15 minutes
        // per account, spec § Rank 3, active, "Paced"): no run, scheduled or
        // manual, before it has passed since the last one.
        if let (Some(spacing), Some(last_attempt_ms)) = (
            Self::spacing_of(collector, settings),
            state.last_attempt_at_ms,
        ) {
            let until = last_attempt_ms.saturating_add(duration_ms(spacing));
            if until > now_ms {
                return Standing::BackingOff(until);
            }
        }
        let cannot_serve = matches!(state.last_outcome, Some(CollectorOutcome::Unsupported))
            || state.last_error_code.as_deref()
                == Some(CollectError::CredentialExpiredAwaitingAgentRefresh.code());
        let due = state.next_due_at_ms.is_none_or(|due| due <= now_ms);
        match (due, cannot_serve) {
            (true, _) => Standing::Due,
            (false, true) => Standing::CannotServe,
            (false, false) => Standing::NotDue,
        }
    }

    /// Whether `account`'s credential changed since `collector` stopped on
    /// it: its fingerprint differs from the one seen then, or, when this
    /// process did not see the stop (a restart), a credential file was
    /// modified after the attempt that stopped it.
    fn credential_changed_since_stop(
        &self,
        account: &ScheduledAccount,
        collector: &dyn AccountLimitCollector,
        state: &CollectorStateRow,
    ) -> bool {
        let key = (account.account.account_id.clone(), collector.id().as_str());
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        match memory.stopped_at_generation.get(&key) {
            Some(generation) => *generation != account.credential_generation,
            None => {
                let changed = match (account.credential_changed_at_ms, state.last_attempt_at_ms) {
                    (Some(changed_at), Some(attempt_at)) => changed_at > attempt_at,
                    _ => false,
                };
                if !changed {
                    // Remember the generation so a later change is seen even
                    // when the file times are older than the attempt.
                    memory.stopped_at_generation.insert(key, account.credential_generation);
                }
                changed
            }
        }
    }

    /// The account's freshness interval from its collector states (spec
    /// § Staleness: `next_due_at_ms - last_attempt_at_ms`).
    fn expected_interval_ms(state: Option<&CollectorStateRow>) -> Option<i64> {
        let state = state?;
        state
            .next_due_at_ms?
            .checked_sub(state.last_attempt_at_ms?)
            .filter(|interval| *interval > 0)
    }

    /// Rule 5: whether a fresh rank-1 observation of every window `collector`
    /// would produce for `account` exists.
    fn covered_by_passive(
        windows: &[WindowValues],
        expected: &[(ah_account_limits::WindowKind, String)],
        now_ms: i64,
        expected_interval_ms: Option<i64>,
    ) -> bool {
        !expected.is_empty()
            && expected.iter().all(|(kind, scope)| {
                windows.iter().any(|window| {
                    window.window_kind == *kind
                        && window.scope == *scope
                        && matches!(
                            window.source,
                            LimitSource::ProxyHeader | LimitSource::ProxyBody
                        )
                        && matches!(
                            classify_freshness(window, now_ms, expected_interval_ms),
                            Freshness::Fresh | Freshness::Held
                        )
                })
            })
    }

    async fn latest_windows(&self, account_id: &str) -> Vec<WindowValues> {
        match self.store().latest_windows(&self.deps.org_id, Some(account_id)).await {
            Ok(rows) => rows.into_iter().map(|row| row.values).collect(),
            Err(error) => {
                warn!(%error, "account limits: latest windows unreadable");
                Vec::new()
            }
        }
    }

    /// The next collection of `account` from its merged latest windows.
    async fn next_due(
        &self,
        account: &ScheduledAccount,
        settings: &AccountLimitsSettings,
        now_ms: i64,
        expected_interval_ms: Option<i64>,
    ) -> ah_account_limits::NextCollection {
        let windows = self.latest_windows(&account.account.account_id).await;
        let last_session = self.deps.sessions.last_session_at_ms(&account.account, now_ms).await;
        next_collection(
            &windows,
            bounds_of(settings),
            now_ms,
            last_session,
            expected_interval_ms,
            self.deps.jitter.draw(),
        )
    }

    fn host_lock(&self, host: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.host_locks.lock().unwrap_or_else(|poison| poison.into_inner());
        locks.entry(host.to_string()).or_default().clone()
    }

    /// The host-cap slots one collection by `collector` of `account` takes:
    /// its [`AccountLimitCollector::calls_per_collection`], at least one and
    /// at most a whole minute's worth (a collector that claimed more would
    /// otherwise never run).
    fn slots_of(collector: &dyn AccountLimitCollector, account: &AccountRef) -> usize {
        collector.calls_per_collection(account).clamp(1, HOST_CALLS_PER_MINUTE)
    }

    /// When `slots` more calls to a host fit in the minute before `now_ms`,
    /// given the start times of its recorded `calls` (oldest first): `None`
    /// when they fit now, else the time by which enough of the oldest calls
    /// have left the minute.
    fn slots_free_at(calls: &VecDeque<i64>, slots: usize, now_ms: i64) -> Option<i64> {
        let recent: Vec<i64> =
            calls.iter().copied().filter(|at| *at > now_ms - MINUTE_MS).collect();
        let over = (recent.len() + slots).checked_sub(HOST_CALLS_PER_MINUTE)?;
        if over == 0 {
            return None;
        }
        // The `over` oldest calls must leave the minute; the last of them
        // frees the final slot needed.
        recent.get(over - 1).map(|at| at + MINUTE_MS)
    }

    /// Take `slots` of `host`'s calls of this minute, all or none, or say
    /// when that many are free.
    fn take_host_slots(&self, host: &str, slots: usize, now_ms: i64) -> Result<(), i64> {
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        let calls = memory.host_calls.entry(host.to_string()).or_default();
        while calls.front().is_some_and(|at| *at <= now_ms - MINUTE_MS) {
            calls.pop_front();
        }
        if let Some(free_at_ms) = Self::slots_free_at(calls, slots, now_ms) {
            return Err(free_at_ms);
        }
        for _ in 0..slots {
            calls.push_back(now_ms);
        }
        Ok(())
    }

    /// When `slots` of `host`'s calls of this minute free up, when that many
    /// are not free at `now_ms`, without taking them
    /// ([`Self::take_host_slots`] takes them).
    fn host_slots_free_at(&self, host: &str, slots: usize, now_ms: i64) -> Option<i64> {
        let memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        Self::slots_free_at(memory.host_calls.get(host)?, slots, now_ms)
    }

    /// Run `collector` for `account` (rule 5 and the host cap first) and
    /// record the result, as `mode` says ([`RunMode`]): only a scheduled run
    /// applies rule 5 (an operator asked for the provider's own reading, and
    /// a manual refresh is rare, so it costs nothing worth saving), and an
    /// exercise's reading is compared and discarded. Returns the result and,
    /// for a recorded success, the windows collected.
    async fn run_collector(
        &self,
        account: &ScheduledAccount,
        collector: &dyn AccountLimitCollector,
        state: Option<CollectorStateRow>,
        settings: &AccountLimitsSettings,
        now_ms: i64,
        mode: RunMode<'_>,
    ) -> (CallResult, Option<Vec<WindowValues>>) {
        let reference = &account.account;
        let expected_interval_ms = Self::expected_interval_ms(state.as_ref());

        // Rule 5.
        let expected = match mode {
            RunMode::Scheduled => collector.expected_windows(reference),
            RunMode::Manual | RunMode::Stale | RunMode::Exercise(_) => Vec::new(),
        };
        if !expected.is_empty() {
            let windows = self.latest_windows(&reference.account_id).await;
            if Self::covered_by_passive(&windows, &expected, now_ms, expected_interval_ms) {
                let next = self.next_due(account, settings, now_ms, expected_interval_ms).await;
                let mut row = state.unwrap_or_else(|| empty_state(reference, collector));
                if matches!(
                    row.last_outcome,
                    Some(CollectorOutcome::SignedOut | CollectorOutcome::Invalid)
                ) {
                    // A stopped collector reaches here only after the
                    // account's credential changed, and fresh passive
                    // observations show the account in use again: the stop
                    // is over. Left in place, the moved `last_attempt_at_ms`
                    // would post-date the credential change, so the stop
                    // (and AL6's signed-out verdict) would come back after a
                    // restart, and every tick would rewrite this row.
                    row.last_outcome = None;
                    row.last_error_code = None;
                    row.consecutive_failures = 0;
                    self.forget_stop(reference, collector);
                }
                row.next_due_at_ms = Some(next.due_at_ms);
                row.last_attempt_at_ms = Some(now_ms);
                row.updated_at_ms = now_ms;
                self.save_state(&row).await;
                return (CallResult::SkippedFresh, None);
            }
        }

        // From here the run is a refresh in flight (milestone AL25): on the
        // list REST serves and the activity stream, until it ends (an
        // exercise records nothing and is not shown).
        let mut run = mode
            .trigger()
            .map(|trigger| self.start_run(&reference.account_id, collector.id().as_str(), trigger));
        let mut end = |outcome: &'static str, windows: usize, fell_back: bool| {
            if let Some(run) = run.as_mut() {
                run.finish(outcome, windows, fell_back);
            }
        };

        // The per-host cap: one in-flight collection, a bounded rate of
        // calls (a collection of several requests takes as many slots).
        let host = collector.host(reference);
        let lock = self.host_lock(&host);
        let _in_flight = lock.lock().await;
        let now_ms = self.deps.clock.now_ms();
        // A collector with its own pacing (the agent-screen collector: one run
        // per account per 15 minutes; the setup-token probe: one per
        // `probe.min-interval`) is judged again under the host lock. The
        // standing was read before the lock, so concurrent refreshes of one
        // account (a POST storm, or a manual refresh racing a tick) all
        // passed it and queued here; only the first may run.
        let mut state = state;
        // A path without its own pacing (the usage APIs) is judged again
        // too, on an active refresh (milestone AL26): an operator's refresh
        // and the account's stale turn can both have read the path as
        // callable and queued here, and the first one's failure left it
        // backing off. The second must not call it again before the backoff
        // ends; it passes the turn on instead, as for a path it had found
        // backing off. Only a run that another run of the path attempted in
        // the meantime is affected (its `last_attempt_at_ms` moved).
        if mode.walks_chain() && Self::spacing_of(collector, settings).is_none() {
            if let Ok(fresh) = self.collector_state(account, collector).await {
                let attempted_meanwhile = fresh.as_ref().and_then(|row| row.last_attempt_at_ms)
                    != state.as_ref().and_then(|row| row.last_attempt_at_ms);
                let backing_off = fresh
                    .as_ref()
                    .and_then(|row| row.backoff_until_ms)
                    .filter(|until| *until > now_ms);
                if let (true, Some(until)) = (attempted_meanwhile, backing_off) {
                    end("backoff", 0, false);
                    return (CallResult::Spaced(until), None);
                }
                state = fresh;
            }
        }
        if let Some(spacing) = Self::spacing_of(collector, settings) {
            state = match self.collector_state(account, collector).await {
                Ok(fresh) => fresh,
                // Unreadable: run nothing rather than risk a second run.
                Err(_) => {
                    end("spaced", 0, false);
                    return (
                        CallResult::Spaced(now_ms.saturating_add(duration_ms(spacing))),
                        None,
                    );
                }
            };
            if let Some(until) = state
                .as_ref()
                .and_then(|row| row.last_attempt_at_ms)
                .map(|last| last.saturating_add(duration_ms(spacing)))
                .filter(|until| *until > now_ms)
            {
                end("spaced", 0, false);
                return (CallResult::Spaced(until), None);
            }
        }
        if let Err(retry_at_ms) =
            self.take_host_slots(&host, Self::slots_of(collector, reference), now_ms)
        {
            end("host_cap", 0, false);
            return (CallResult::Deferred(retry_at_ms), None);
        }

        let ctx = CollectContext {
            device_id: self.deps.device_id.clone(),
            now_ms,
        };
        let result = collector.collect(reference, &ctx).await;
        let finished_ms = self.deps.clock.now_ms();
        // Whatever the outcome, what the run had refused locally (collection
        // mode) replaces the previous run's list.
        if let Some(refused) = collector.take_refused_requests(reference) {
            state.get_or_insert_with(|| empty_state(reference, collector)).refused_requests =
                refused;
        }
        let recorded = self
            .record(
                account,
                collector,
                state,
                settings,
                result,
                now_ms,
                finished_ms,
                expected_interval_ms,
                mode,
            )
            .await;
        if let CallResult::Called(outcome, windows, fell_back, _) = recorded.0 {
            end(outcome.as_str(), windows, fell_back);
        }
        recorded
    }

    /// Record one call's `result` and its bookkeeping.
    #[allow(clippy::too_many_arguments)]
    async fn record(
        &self,
        account: &ScheduledAccount,
        collector: &dyn AccountLimitCollector,
        state: Option<CollectorStateRow>,
        settings: &AccountLimitsSettings,
        result: Result<CollectedLimits, CollectError>,
        started_ms: i64,
        finished_ms: i64,
        expected_interval_ms: Option<i64>,
        mode: RunMode<'_>,
    ) -> (CallResult, Option<Vec<WindowValues>>) {
        let reference = &account.account;
        let mut row = state.unwrap_or_else(|| empty_state(reference, collector));
        row.last_attempt_at_ms = Some(started_ms);
        row.updated_at_ms = finished_ms;
        let failures = |row: &CollectorStateRow| {
            u32::try_from(row.consecutive_failures.saturating_add(1)).unwrap_or(u32::MAX)
        };
        // A failure, judged for a breakage report once the state is saved.
        let mut failure = None;
        // The windows of a recorded success, for the fallback exercise.
        let mut reading = None;
        // The drift of each optional member of a successful answer
        // (milestone AL27), judged for a breakage report like a failure's.
        let mut member_drifts = Vec::new();
        let exercise = match mode {
            RunMode::Exercise(primary) => Some(primary),
            RunMode::Scheduled | RunMode::Manual | RunMode::Stale => None,
        };
        if exercise.is_some() {
            row.exercise.last_at_ms = Some(started_ms);
        }
        let (outcome, windows, can_fall_back) = match (result, exercise) {
            (Ok(collected), Some(primary)) => {
                member_drifts = collected.member_drifts.clone();
                // An exercise's reading is compared and discarded: no
                // window, history row or fact is written, and the due time
                // is left alone (the fallback did not serve the account).
                // The collector's health is recorded as for any run.
                if let Some(variant) = collected.variant {
                    note_variant(&mut row, variant);
                }
                let backoff_until = collected
                    .retry_after
                    .map(|after| started_ms.saturating_add(duration_ms(after)));
                if let Some(until) = backoff_until {
                    row.next_due_at_ms =
                        Some(row.next_due_at_ms.map_or(until, |due| due.max(until)));
                }
                row.last_success_at_ms = Some(started_ms);
                row.consecutive_failures = 0;
                row.backoff_until_ms = backoff_until;
                row.last_outcome = Some(CollectorOutcome::Ok);
                row.last_error_code = None;
                self.forget_stop(reference, collector);
                self.throttle_streak(reference, collector, false);
                self.note_exercise(&mut row, collector, reference, primary, &collected);
                (CollectorOutcome::Ok, 0, false)
            }
            (Ok(collected), None) => {
                member_drifts = collected.member_drifts.clone();
                if let Some(variant) = collected.variant {
                    note_variant(&mut row, variant);
                }
                let windows = self.record_collected(&collected, finished_ms).await;
                reading = Some(
                    collected
                        .windows
                        .iter()
                        .map(|observation| observation.values.clone())
                        .collect(),
                );
                // The interval from the merged windows, observations of other
                // devices included.
                let next = self.next_due(account, settings, started_ms, expected_interval_ms).await;
                let backoff_until = collected
                    .retry_after
                    .map(|after| started_ms.saturating_add(duration_ms(after)));
                row.next_due_at_ms = Some(next.due_at_ms.max(backoff_until.unwrap_or(i64::MIN)));
                row.last_success_at_ms = Some(started_ms);
                row.consecutive_failures = 0;
                row.backoff_until_ms = backoff_until;
                row.last_outcome = Some(CollectorOutcome::Ok);
                row.last_error_code = None;
                self.forget_stop(reference, collector);
                self.throttle_streak(reference, collector, false);
                (CollectorOutcome::Ok, windows, false)
            }
            (Err(error), _) => {
                row.last_error_code = Some(error.code().to_string());
                failure = Some(error.clone());
                match error {
                    CollectError::Throttled { retry_after } => {
                        let failures = failures(&row);
                        let delay = retry_after
                            .map(duration_ms)
                            .unwrap_or_else(|| exponential_backoff_ms(failures));
                        row.consecutive_failures = i64::from(failures);
                        self.back_off(&mut row, started_ms, delay);
                        row.last_outcome = Some(CollectorOutcome::Throttled);
                        (CollectorOutcome::Throttled, 0, mode.walks_chain())
                    }
                    CollectError::Transport { .. } => {
                        let failures = failures(&row);
                        row.consecutive_failures = i64::from(failures);
                        self.back_off(&mut row, started_ms, exponential_backoff_ms(failures));
                        row.last_outcome = Some(CollectorOutcome::Error);
                        (CollectorOutcome::Error, 0, mode.walks_chain())
                    }
                    CollectError::Drift { detail, .. } => {
                        // The recognised variant whose parse failed, or
                        // `unknown`; no window is recorded (rule 5).
                        note_variant(&mut row, detail.variant);
                        row.consecutive_failures = i64::from(failures(&row));
                        self.back_off(&mut row, started_ms, DRIFT_BACKOFF_MS);
                        row.last_outcome = Some(CollectorOutcome::Drift);
                        (CollectorOutcome::Drift, 0, mode.walks_chain())
                    }
                    CollectError::SignedOut | CollectError::Invalid { .. } => {
                        let (outcome, signed_in) = if error == CollectError::SignedOut {
                            (CollectorOutcome::SignedOut, SignedInState::SignedOut)
                        } else {
                            (CollectorOutcome::Invalid, SignedInState::Invalid)
                        };
                        row.consecutive_failures = i64::from(failures(&row));
                        row.next_due_at_ms = None;
                        row.backoff_until_ms = None;
                        row.last_outcome = Some(outcome);
                        self.remember_stop(account, collector);
                        self.record_signed_in(reference, collector, signed_in, finished_ms).await;
                        info!(
                            account_id = %reference.account_id,
                            collector = %collector.id(),
                            outcome = outcome.as_str(),
                            "account limits: collector stopped until the credential changes"
                        );
                        (outcome, 0, true)
                    }
                    // A 403 from a usage endpoint (`NoUsageScope`) says the
                    // credential may not read it, not that it is invalid: it
                    // is recorded like `Unsupported` (`last_error_code` keeps
                    // which), never as a stop or a signed-in verdict, so a
                    // credential still good for inference keeps its standing.
                    CollectError::Unsupported | CollectError::NoUsageScope => {
                        row.next_due_at_ms =
                            Some(started_ms.saturating_add(duration_ms(settings.max_interval)));
                        row.backoff_until_ms = None;
                        row.last_outcome = Some(CollectorOutcome::Unsupported);
                        (CollectorOutcome::Unsupported, 0, true)
                    }
                    CollectError::CredentialExpiredAwaitingAgentRefresh => {
                        // The agent refreshes its own credential; look again
                        // after the normal interval. A more expensive
                        // collector (the browser) may serve meanwhile.
                        let next = self
                            .next_due(account, settings, started_ms, expected_interval_ms)
                            .await;
                        row.next_due_at_ms = Some(next.due_at_ms);
                        row.backoff_until_ms = None;
                        row.last_outcome = Some(CollectorOutcome::Error);
                        (CollectorOutcome::Error, 0, true)
                    }
                }
            }
        };
        self.save_state(&row).await;
        let error_code = failure.as_ref().map(CollectError::code);
        if let Some(error) = failure {
            self.report_failure(collector, reference, error, &row, started_ms);
        }
        for drift in member_drifts {
            self.report_member_drift(collector, reference, drift, started_ms);
        }
        (
            CallResult::Called(outcome, windows, can_fall_back, error_code),
            reading,
        )
    }

    /// Compare an exercised fallback's `collected` reading with the
    /// `primary`'s and record the outcome in the fallback's `row` (milestone
    /// AL23). A disagreement is logged at warn level with the window kind,
    /// the scope and the field name (and the two collectors) only: never a
    /// value, and never the account id, which is the operator's own name for
    /// a login (the fallback's row, which `ah credentials status` shows, says
    /// which account it was).
    fn note_exercise(
        &self,
        row: &mut CollectorStateRow,
        collector: &dyn AccountLimitCollector,
        account: &AccountRef,
        primary: &PrimaryReading,
        collected: &CollectedLimits,
    ) {
        let fallback: Vec<WindowValues> =
            collected.windows.iter().map(|observation| observation.values.clone()).collect();
        let comparison = compare(
            &primary.windows,
            &fallback,
            &collector.expected_windows(account),
            collector.reset_precision(collected.variant),
        );
        row.exercise.last_outcome = Some(comparison.outcome);
        row.exercise.last_primary = Some(primary.collector.to_string());
        match comparison.outcome {
            ExerciseOutcome::Agree => {
                row.exercise.consecutive_disagreements = 0;
                debug!(
                    collector = %collector.id(),
                    primary = primary.collector,
                    compared = comparison.compared,
                    rolled_over = comparison.rolled_over,
                    "account limits: the exercised fallback agrees with the primary collector"
                );
            }
            ExerciseOutcome::Disagree => {
                row.exercise.consecutive_disagreements =
                    row.exercise.consecutive_disagreements.saturating_add(1);
                for difference in &comparison.differences {
                    warn!(
                        collector = %collector.id(),
                        primary = primary.collector,
                        window_kind = difference.window_kind.as_str(),
                        scope = difference.scope.as_str(),
                        field = difference.field.as_str(),
                        "account limits: the exercised fallback disagrees with the primary \
                         collector"
                    );
                }
                // Report contract v1 has no class for a disagreement (spec
                // Open Question 8); until its owner adds one, deployed server
                // first, disagreements stay local.
                if super::breakage::REPORT_FALLBACK_DISAGREEMENTS {
                    if let Some(breakage) = &self.breakage {
                        breakage.observe_disagreement(collector.id().as_str(), &comparison);
                    }
                }
            }
        }
    }

    /// Log the fallback exercise settings' problems when they change.
    fn log_exercise_problems(&self, settings: &AccountLimitsSettings) {
        let problems = &settings.fallback_exercise.problems;
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        if memory.exercise_problems == *problems {
            return;
        }
        for problem in problems {
            // Keys and scopes only: the settings never quote a value.
            warn!(%problem, "account limits: fallback exercise configuration");
        }
        memory.exercise_problems = problems.clone();
    }

    /// Reserve one of the day's `max-per-day` exercise runs at `now_ms`, or
    /// say there is none left, counting the runs (and reservations) of the
    /// rolling day before it. The check and the reservation are one step
    /// under the memory lock: a tick runs several accounts' turns at once,
    /// and a run takes a while (an agent's screen, a browser page), so a
    /// count taken now and written after the run would let every concurrent
    /// turn pass it.
    fn reserve_exercise_run(memory: &mut Memory, max_per_day: u32, now_ms: i64) -> bool {
        while memory.exercise_runs.front().is_some_and(|at| *at <= now_ms - EXERCISE_DAY_MS) {
            memory.exercise_runs.pop_front();
        }
        if memory.exercise_runs.len() >= max_per_day as usize {
            return false;
        }
        // Kept oldest first: concurrent turns may read the clock out of order.
        let at = memory.exercise_runs.partition_point(|run| *run <= now_ms);
        memory.exercise_runs.insert(at, now_ms);
        true
    }

    /// Give back a reservation of [`Self::reserve_exercise_run`] whose run
    /// did not start.
    fn release_exercise_run(memory: &mut Memory, now_ms: i64) {
        if let Some(at) = memory.exercise_runs.iter().rposition(|run| *run == now_ms) {
            memory.exercise_runs.remove(at);
        }
    }

    /// The fallback exercise's part of an account's turn (module docs): a
    /// draw after a successful primary `reading`, then the run of the pending
    /// exercise, if any, when its fallback may run. Returns whether an
    /// exercise ran.
    async fn exercise_turn(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        settings: &AccountLimitsSettings,
        reading: Option<PrimaryReading>,
    ) -> bool {
        let account_id = account.account.account_id.as_str();
        let ratio = settings.fallback_exercise.ratio;
        let now_ms = self.deps.clock.now_ms();
        let pending = {
            let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
            if ratio <= 0.0 {
                // Turned off: nothing waits.
                memory.pending_exercises.remove(account_id);
                return false;
            }
            if let Some(primary) = reading {
                match memory.pending_exercises.get_mut(account_id) {
                    // One exercise at a time per account; it compares with
                    // the newest primary reading.
                    Some(pending) => pending.primary = primary,
                    None => {
                        if self.exercise_draw.draw() < ratio {
                            memory.pending_exercises.insert(
                                account_id.to_string(),
                                PendingExercise {
                                    drawn_at_ms: now_ms,
                                    primary,
                                },
                            );
                        }
                    }
                }
            }
            let Some(pending) = memory.pending_exercises.get(account_id).cloned() else {
                return false;
            };
            if now_ms.saturating_sub(pending.drawn_at_ms) > EXERCISE_MAX_DEFERRAL_MS {
                memory.pending_exercises.remove(account_id);
                debug!(
                    account_id,
                    "account limits: a fallback exercise waited over an hour; dropped"
                );
                return false;
            }
            if !Self::reserve_exercise_run(
                &mut memory,
                settings.fallback_exercise.max_per_day,
                now_ms,
            ) {
                // The day's runs are spent: nothing waits.
                memory.pending_exercises.remove(account_id);
                return false;
            }
            pending
        };
        let Some((collector, state)) =
            self.exercise_candidate(account, collectors, pending.primary.rank, now_ms).await
        else {
            let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
            Self::release_exercise_run(&mut memory, now_ms);
            memory.pending_exercises.remove(account_id);
            return false;
        };
        let (result, _) = self
            .run_collector(
                account,
                collector.as_ref(),
                state,
                settings,
                now_ms,
                RunMode::Exercise(&pending.primary),
            )
            .await;
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        let ran = matches!(result, CallResult::Called(..));
        if !ran {
            Self::release_exercise_run(&mut memory, now_ms);
        }
        match result {
            // The pacing or the host cap holds the fallback back: the
            // exercise waits (at most an hour after its draw).
            CallResult::Spaced(_) | CallResult::Deferred(_) => {}
            CallResult::Called(..) | CallResult::SkippedFresh => {
                memory.pending_exercises.remove(account_id);
            }
        }
        ran
    }

    /// The fallback an exercise of `account` runs: of the active collectors
    /// costlier than the primary's `primary_rank` that this device may run
    /// (`collectors`, already filtered by the settings) and that support the
    /// account, those neither stopped nor backing off nor unable to serve it;
    /// the least recently exercised one (never exercised first), then the
    /// cheapest. A collector's own pacing does not rule it out: the exercise
    /// waits for it.
    async fn exercise_candidate(
        &self,
        account: &ScheduledAccount,
        collectors: &[Arc<dyn AccountLimitCollector>],
        primary_rank: CollectorRank,
        now_ms: i64,
    ) -> Option<(Arc<dyn AccountLimitCollector>, Option<CollectorStateRow>)> {
        let mut candidates = Vec::new();
        for collector in collectors {
            let fallback_rank = matches!(
                collector.rank(),
                CollectorRank::AgentScreen | CollectorRank::BrowserPage
            );
            if !fallback_rank
                || collector.rank() <= primary_rank
                || !collector.supports(&account.account)
            {
                continue;
            }
            let Ok(state) = self.collector_state(account, collector.as_ref()).await else {
                continue;
            };
            if let Some(row) = &state {
                let stopped =
                    matches!(
                        row.last_outcome,
                        Some(CollectorOutcome::SignedOut | CollectorOutcome::Invalid)
                    ) && !self.credential_changed_since_stop(account, collector.as_ref(), row);
                let backing_off = row.backoff_until_ms.is_some_and(|until| until > now_ms);
                let cannot_serve = matches!(row.last_outcome, Some(CollectorOutcome::Unsupported))
                    || row.last_error_code.as_deref()
                        == Some(CollectError::CredentialExpiredAwaitingAgentRefresh.code());
                if stopped || backing_off || cannot_serve {
                    continue;
                }
            }
            let last_exercised = state.as_ref().and_then(|row| row.exercise.last_at_ms);
            candidates.push((last_exercised, Arc::clone(collector), state));
        }
        // `None` (never exercised) sorts first; `collectors` is already in
        // rank order, and the sort is stable.
        candidates.sort_by_key(|(last_exercised, _, _)| *last_exercised);
        candidates.into_iter().next().map(|(_, collector, state)| (collector, state))
    }

    /// Count a throttle of `collector` on `account` (or end the streak), and
    /// return the streak, this collection included.
    fn throttle_streak(
        &self,
        account: &AccountRef,
        collector: &dyn AccountLimitCollector,
        throttled: bool,
    ) -> u32 {
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        let key = (account.account_id.clone(), collector.id().as_str());
        if throttled {
            let streak = memory.throttle_streak.entry(key).or_insert(0);
            *streak = streak.saturating_add(1);
            *streak
        } else {
            memory.throttle_streak.remove(&key);
            0
        }
    }

    /// Hand a failed collection to the breakage reporting, which judges it
    /// off this path ([`super::breakage`]).
    fn report_failure(
        &self,
        collector: &dyn AccountLimitCollector,
        account: &AccountRef,
        error: CollectError,
        row: &CollectorStateRow,
        started_ms: i64,
    ) {
        let streak = self.throttle_streak(
            account,
            collector,
            matches!(error, CollectError::Throttled { .. }),
        );
        let backoff_ms =
            row.backoff_until_ms.map(|until| until.saturating_sub(started_ms)).unwrap_or(0);
        self.hand_to_breakage(collector, account, error, streak, backoff_ms, started_ms);
    }

    /// Hand the drift of one optional member of a **successful** answer
    /// (`CollectedLimits::member_drifts`, milestone AL27: a reshaped
    /// `rate_limit_reset_credits`) to the breakage reporting. The collection
    /// served the account, so the collector's state, its throttle streak and
    /// its backoff are those of the success; only the report is the drift's.
    fn report_member_drift(
        &self,
        collector: &dyn AccountLimitCollector,
        account: &AccountRef,
        drift: CollectError,
        started_ms: i64,
    ) {
        if !matches!(drift, CollectError::Drift { .. }) {
            return;
        }
        self.hand_to_breakage(collector, account, drift, 0, 0, started_ms);
    }

    /// [`SchedulerBreakage::observe`] of `error`, which `collector` met on
    /// `account`, when the scheduler reports breakage.
    fn hand_to_breakage(
        &self,
        collector: &dyn AccountLimitCollector,
        account: &AccountRef,
        error: CollectError,
        consecutive_throttles: u32,
        backoff_ms: i64,
        started_ms: i64,
    ) {
        let Some(breakage) = &self.breakage else {
            return;
        };
        // The probe is no parser surface of its own: what it reads is the
        // proxy's header family, whose drift the proxy reports. Its HTTP
        // failures have no registered surface (milestone AL25); a later
        // milestone (AL-FALLBACK-TELEMETRY) may add one.
        if collector.rank() == CollectorRank::QuotaProbe {
            return;
        }
        let Some(collector) = self
            .deps
            .collectors
            .iter()
            .find(|candidate| candidate.id() == collector.id())
            .cloned()
        else {
            return;
        };
        breakage.observe(
            collector,
            FailedCollection {
                account: account.clone(),
                error,
                consecutive_throttles,
                backoff_ms,
                started_ms,
            },
        );
    }

    fn back_off(&self, row: &mut CollectorStateRow, now_ms: i64, delay_ms: i64) {
        let until = now_ms.saturating_add(delay_ms.max(0));
        row.backoff_until_ms = Some(until);
        row.next_due_at_ms = Some(until);
    }

    fn remember_stop(&self, account: &ScheduledAccount, collector: &dyn AccountLimitCollector) {
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        memory.stopped_at_generation.insert(
            (account.account.account_id.clone(), collector.id().as_str()),
            account.credential_generation,
        );
    }

    fn forget_stop(&self, account: &AccountRef, collector: &dyn AccountLimitCollector) {
        let mut memory = self.memory.lock().unwrap_or_else(|poison| poison.into_inner());
        memory
            .stopped_at_generation
            .remove(&(account.account_id.clone(), collector.id().as_str()));
    }

    /// Store the windows and facts of a successful collection; returns how
    /// many windows were recorded.
    async fn record_collected(&self, collected: &CollectedLimits, now_ms: i64) -> usize {
        let store = self.store();
        let mut recorded = 0;
        for observation in &collected.windows {
            match store.record_observation(&self.deps.org_id, observation, None, now_ms).await {
                // The count is the windows a refresh read, as its record and
                // the CLI word it ("(3 windows)"): a 5-hour-limit marker
                // (milestone AL48) is recorded with them but is no window.
                Ok(_)
                    if is_five_hour_limit_marker(
                        observation.values.window_kind,
                        &observation.values.scope,
                    ) => {}
                Ok(_) => recorded += 1,
                Err(error) => warn!(%error, "account limits: a collected window was not recorded"),
            }
        }
        if let Some(collected_facts) = &collected.facts {
            // The merge runs inside the store's transaction on the locked
            // row, so a concurrent AL6 recomputation's expiries are never
            // overwritten with a copy read before it committed.
            if let Err(error) = store
                .merge_credential_facts(
                    &self.deps.org_id,
                    &collected_facts.account_id,
                    &collected_facts.device_id,
                    now_ms,
                    |stored| merge_collected_facts(stored, collected_facts, now_ms),
                )
                .await
            {
                warn!(%error, "account limits: collected credential facts were not recorded");
            }
        }
        recorded
    }

    /// Record `signed_in` in this device's credential facts of `account`,
    /// keeping every other fact of the stored row.
    async fn record_signed_in(
        &self,
        account: &AccountRef,
        collector: &dyn AccountLimitCollector,
        signed_in: SignedInState,
        now_ms: i64,
    ) {
        let source = collector.rank().source();
        // Merged on the locked row, like the plan tier (`record_collected`).
        let merge = |stored: Option<&CredentialFacts>| {
            let mut facts = stored.cloned().unwrap_or_else(|| CredentialFacts {
                account_id: account.account_id.clone(),
                device_id: self.deps.device_id.clone(),
                signed_in: SignedInState::Unknown,
                credential_kind: account.credential_kind,
                access_expires_at_ms: account.access_expires_at_ms,
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: None,
                last_verified_at_ms: None,
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: now_ms,
                source,
                observation_id: ObservationId::generate(now_ms),
            });
            facts.signed_in = signed_in;
            facts.observed_at_ms = facts.observed_at_ms.max(now_ms);
            facts.source = source;
            facts.observation_id = ObservationId::generate(facts.observed_at_ms);
            Some(facts)
        };
        if let Err(error) = self
            .store()
            .merge_credential_facts(
                &self.deps.org_id,
                &account.account_id,
                &self.deps.device_id,
                now_ms,
                merge,
            )
            .await
        {
            warn!(%error, "account limits: the signed-in state was not recorded");
        }
    }

    async fn save_state(&self, row: &CollectorStateRow) {
        if let Err(error) = self.store().upsert_collector_state(&self.deps.org_id, row).await {
            warn!(%error, "account limits: collector state not saved");
        }
    }

    /// Refresh `account_id` now (milestone AL11's entry point):
    /// [`Self::prepare_refresh`], then [`Self::run_refresh`].
    pub async fn refresh_account(&self, account_id: &str) -> ManualRefreshOutcome {
        match self.prepare_refresh(account_id, None).await {
            Ok(prepared) => self.run_refresh(prepared).await,
            Err(refusal) => ManualRefreshOutcome::Refused(refusal),
        }
    }

    /// Every account id the account source knows (the registry's accounts,
    /// including those no collector can be handed), for a refresh of all
    /// accounts.
    pub async fn account_ids(&self) -> anyhow::Result<Vec<String>> {
        self.deps.accounts.account_ids().await
    }

    /// The paths that could refresh `account` now, in chain order (spec
    /// § "The fallback chain of an active refresh"; the probe last, when it
    /// supports the account and an explicit refresh may probe it now), and
    /// the paths passed over because they are stopped or backing off; or
    /// why no path can run.
    async fn refresh_collectors(
        &self,
        account: &ScheduledAccount,
        settings: &AccountLimitsSettings,
        only: Option<&[String]>,
    ) -> Result<RefreshPlan, RefreshRefusal> {
        let serves = |collector: &Arc<dyn AccountLimitCollector>| {
            collector.supports(&account.account)
                && only.is_none_or(|only| only.iter().any(|id| id == collector.id().as_str()))
        };
        let mut collectors: Vec<_> =
            self.allowed_collectors(settings).into_iter().filter(|c| serves(c)).collect();
        // Stable: within one position the (rank, id) order stays.
        collectors.sort_by_key(|collector| Self::chain_position(collector.rank()));
        let probe = self.probe_collector().filter(|probe| serves(probe));
        // A setup-token account's only active path is the probe (milestone
        // AL25): an explicit refresh may always probe, within the account's
        // `probe.min-interval` and its opt-out.
        if collectors.is_empty() {
            if let Some(probe) = probe.clone() {
                return self.manual_probe(account, settings, probe).await.map(|usable| {
                    RefreshPlan {
                        usable,
                        passed: Vec::new(),
                    }
                });
            }
        }
        if collectors.is_empty() {
            // Say whether the configuration, not the credential, is why.
            // Only the ranks a refresh ever runs count (passive ranks are
            // never scheduled, whatever the settings).
            // A class that is listed but switched off by its own key (the
            // browser and agent-screen collectors, opt-in fallbacks) is not
            // what `collectors_disabled` names: the account simply has no
            // collector, and the CLI then gives the credential's reason.
            let disabled = self.deps.collectors.iter().any(|collector| {
                collector_kind(collector.rank())
                    .is_some_and(|kind| !settings.collectors.contains(&kind))
                    && serves(collector)
            });
            return Err(if disabled {
                RefreshRefusal::CollectorsDisabled
            } else {
                RefreshRefusal::NoCollector
            });
        }
        let mut usable = Vec::new();
        let mut passed = Vec::new();
        let mut refusal = RefreshRefusal::NoCollector;
        for collector in collectors {
            let now_ms = self.deps.clock.now_ms();
            let Ok(state) = self.collector_state(account, collector.as_ref()).await else {
                continue;
            };
            match self.standing(
                account,
                collector.as_ref(),
                state.as_ref(),
                now_ms,
                settings,
            ) {
                Standing::Stopped(outcome) => {
                    refusal = RefreshRefusal::Stopped { outcome };
                    passed.push((collector, state));
                }
                Standing::BackingOff(until_ms) => {
                    refusal = RefreshRefusal::Backoff { until_ms };
                    passed.push((collector, state));
                }
                Standing::Due | Standing::NotDue | Standing::CannotServe => {
                    // The per-host cap, looked at without taking a slot, so
                    // that a POST storm is refused with `409 host_cap` before
                    // anything runs; `run_collector` still takes the slot.
                    let slots = Self::slots_of(collector.as_ref(), &account.account);
                    match self.host_slots_free_at(&collector.host(&account.account), slots, now_ms)
                    {
                        Some(retry_at_ms) => refusal = RefreshRefusal::HostCap { retry_at_ms },
                        None => usable.push((collector, state)),
                    }
                }
            }
        }
        // The probe ends the chain (milestone AL26): it runs only when every
        // path before it failed or could not serve, and only within the
        // explicit refresh's bounds (AL25). When it may not run now, the
        // other paths' refusal stands.
        if let Some(probe) = probe {
            if let Ok(tail) = self.manual_probe(account, settings, probe).await {
                usable.extend(tail);
            }
        }
        if usable.is_empty() {
            return Err(refusal);
        }
        Ok(RefreshPlan { usable, passed })
    }

    /// Whether an explicit refresh may probe `account` now (milestone AL25):
    /// always, whatever `probe.enabled` says, except for an excluded
    /// account, a credential known unhealthy, a stopped or backing-off
    /// probe, the account's `probe.min-interval` and the per-host cap. The
    /// day's `probe.max-per-day` binds unattended probes only.
    async fn manual_probe(
        &self,
        account: &ScheduledAccount,
        settings: &AccountLimitsSettings,
        probe: Arc<dyn AccountLimitCollector>,
    ) -> Result<Vec<(Arc<dyn AccountLimitCollector>, Option<CollectorStateRow>)>, RefreshRefusal>
    {
        if settings.probe.excludes(&account.account.account_id) {
            return Err(RefreshRefusal::ProbeExcluded);
        }
        if let Some(reason) = account.credential_unusable {
            return Err(RefreshRefusal::CredentialUnavailable { reason });
        }
        let now_ms = self.deps.clock.now_ms();
        let state = self
            .collector_state(account, probe.as_ref())
            .await
            .map_err(|_| RefreshRefusal::NoCollector)?;
        if let Some(row) = &state {
            if let Some(until_ms) = row.backoff_until_ms.filter(|until| *until > now_ms) {
                return Err(RefreshRefusal::Backoff { until_ms });
            }
        }
        match self.standing(account, probe.as_ref(), state.as_ref(), now_ms, settings) {
            Standing::Stopped(outcome) => return Err(RefreshRefusal::Stopped { outcome }),
            // Not a provider backoff (checked above): the min-interval.
            Standing::BackingOff(until_ms) => {
                return Err(RefreshRefusal::ProbeThrottled { until_ms });
            }
            Standing::Due | Standing::NotDue | Standing::CannotServe => {}
        }
        let slots = Self::slots_of(probe.as_ref(), &account.account);
        if let Some(retry_at_ms) =
            self.host_slots_free_at(&probe.host(&account.account), slots, now_ms)
        {
            return Err(RefreshRefusal::HostCap { retry_at_ms });
        }
        Ok(vec![(probe, state)])
    }

    /// Decide, without calling anything, whether `account_id` can be
    /// refreshed now: whether or not `refresh-enabled` is on and whatever the
    /// due time, but not during `backoff_until`, a signed-out stop, while the
    /// per-host cap of this minute is spent, or for an account no collector
    /// supports. `collectors`, when given, restricts the
    /// refresh to those collector ids. The REST handler answers `409` on a
    /// refusal and `202` otherwise, before any provider call.
    pub async fn prepare_refresh(
        &self,
        account_id: &str,
        collectors: Option<Vec<String>>,
    ) -> Result<PreparedRefresh, RefreshRefusal> {
        let settings = self.deps.settings.load().map_err(|_| RefreshRefusal::SettingsInvalid)?;
        let accounts = self
            .deps
            .accounts
            .accounts()
            .await
            .map_err(|_| RefreshRefusal::UnknownAccount)?;
        let Some(account) = accounts
            .into_iter()
            .find(|candidate| candidate.account.account_id == account_id)
        else {
            return Err(
                match self.deps.accounts.unavailable_reason(account_id).await {
                    Some(reason) => RefreshRefusal::CredentialUnavailable { reason },
                    None => RefreshRefusal::UnknownAccount,
                },
            );
        };
        self.refresh_collectors(&account, &settings, collectors.as_deref()).await?;
        Ok(PreparedRefresh {
            account,
            settings,
            collectors,
        })
    }

    /// Make the call [`Self::prepare_refresh`] found possible: the paths in
    /// chain order, a later one only when the earlier could not serve or
    /// failed (spec § "The fallback chain of an active refresh", milestone
    /// AL26). The standing is checked again, and the per-host cap applies,
    /// so a refresh that waited behind another call can still be refused.
    /// The turn is recorded as the account's last refresh.
    pub async fn run_refresh(&self, prepared: PreparedRefresh) -> ManualRefreshOutcome {
        let account_ref = prepared.account.account.clone();
        let mut log = TurnLog::new(RefreshTrigger::Manual);
        let outcome = self.walk_manual(prepared, &mut log).await;
        self.record_turn(&account_ref, log);
        outcome
    }

    /// [`Self::run_refresh`]'s walk, noting each path in `log`.
    async fn walk_manual(
        &self,
        prepared: PreparedRefresh,
        log: &mut TurnLog,
    ) -> ManualRefreshOutcome {
        let PreparedRefresh {
            account,
            settings,
            collectors,
        } = prepared;
        let plan = match self.refresh_collectors(&account, &settings, collectors.as_deref()).await {
            Ok(plan) => plan,
            Err(refusal) => return ManualRefreshOutcome::Refused(refusal),
        };
        for (collector, state) in &plan.passed {
            log.passed_over(collector.as_ref(), state.as_ref());
        }
        let mut refusal = RefreshRefusal::NoCollector;
        // The last path that failed (milestone AL26): when no later path
        // serves, the refresh ends with its failure, as it did before a
        // failure passed the turn on.
        let mut failed: Option<ManualRefreshOutcome> = None;
        for (collector, state) in plan.usable {
            let now_ms = self.deps.clock.now_ms();
            match self
                .run_collector(
                    &account,
                    collector.as_ref(),
                    state,
                    &settings,
                    now_ms,
                    RunMode::Manual,
                )
                .await
                .0
            {
                // A manual refresh never applies rule 5 (`run_collector`).
                CallResult::SkippedFresh => {}
                CallResult::Deferred(retry_at_ms) => {
                    refusal = RefreshRefusal::HostCap { retry_at_ms };
                }
                CallResult::Spaced(until_ms) => {
                    refusal = if collector.rank() == CollectorRank::QuotaProbe {
                        RefreshRefusal::ProbeThrottled { until_ms }
                    } else {
                        RefreshRefusal::Backoff { until_ms }
                    };
                }
                CallResult::Called(outcome, windows, can_fall_back, error_code) => {
                    log.called(collector.as_ref(), outcome, windows, error_code);
                    if collector.rank() == CollectorRank::QuotaProbe {
                        self.count_manual_probe_run(now_ms);
                    }
                    let called = ManualRefreshOutcome::Called {
                        collector: collector.id().as_str(),
                        outcome,
                        windows,
                    };
                    if !can_fall_back {
                        return called;
                    }
                    // A failure that passed the turn on only because this is an
                    // active refresh (a refused credential or a sign-out keeps
                    // its refusal below, as before).
                    if is_path_failure(outcome.as_str(), error_code)
                        && outcome != CollectorOutcome::Invalid
                    {
                        failed = Some(called);
                        continue;
                    }
                    refusal = match outcome {
                        CollectorOutcome::SignedOut | CollectorOutcome::Invalid => {
                            RefreshRefusal::Stopped { outcome }
                        }
                        // `record` reports an expired access credential as
                        // an `error` the next collector may cover.
                        CollectorOutcome::Error => RefreshRefusal::AwaitingAgentRefresh,
                        _ => RefreshRefusal::NoCollector,
                    };
                }
            }
        }
        failed.unwrap_or(ManualRefreshOutcome::Refused(refusal))
    }
}

/// The paths a manual refresh may walk now (milestone AL26): the usable
/// ones in chain order, and those passed over (stopped or backing off).
struct RefreshPlan {
    usable: Vec<(Arc<dyn AccountLimitCollector>, Option<CollectorStateRow>)>,
    passed: Vec<(Arc<dyn AccountLimitCollector>, Option<CollectorStateRow>)>,
}

/// What a collector's `collected` facts change in this device's `stored`
/// facts of the account: the plan tier, the one fact a usage answer states
/// (ChatGPT's `plan_type`, Code Assist's tier; milestone AL12b). Every other
/// fact (the expiries, the verification, the factors) is the stored row's,
/// derived from local metadata (AL6), so that a collection never blanks it.
/// Without a stored row the collector's facts are taken whole; with one that
/// already states the same plan, nothing is written (`None`), so a routine
/// collection does not announce a credentials change. Called by the store on
/// the locked row (`AccountLimitStore::merge_credential_facts`).
fn merge_collected_facts(
    stored: Option<&CredentialFacts>,
    collected: &CredentialFacts,
    now_ms: i64,
) -> Option<CredentialFacts> {
    let Some(stored) = stored else {
        return Some(collected.clone());
    };
    if collected.plan_tier.is_none() || collected.plan_tier == stored.plan_tier {
        return None;
    }
    let mut facts = stored.clone();
    facts.plan_tier = collected.plan_tier.clone();
    facts.observed_at_ms = facts.observed_at_ms.max(now_ms);
    facts.source = collected.source;
    facts.observation_id = ObservationId::generate(facts.observed_at_ms);
    Some(facts)
}

/// The configuration class of a scheduled collector rank; `None` for the
/// passive ranks, which are never scheduled.
fn collector_kind(rank: CollectorRank) -> Option<AccountLimitsCollectorKind> {
    match rank {
        CollectorRank::ProviderApi => Some(AccountLimitsCollectorKind::ProviderApi),
        CollectorRank::AgentScreen => Some(AccountLimitsCollectorKind::AgentScreen),
        CollectorRank::BrowserPage => Some(AccountLimitsCollectorKind::BrowserPage),
        // The probe has its own table (`[credentials.account-limits.probe]`).
        CollectorRank::Passive | CollectorRank::AgentOutput | CollectorRank::QuotaProbe => None,
    }
}

fn empty_state(account: &AccountRef, collector: &dyn AccountLimitCollector) -> CollectorStateRow {
    CollectorStateRow {
        account_id: account.account_id.clone(),
        collector: collector.id().as_str().to_string(),
        next_due_at_ms: None,
        last_attempt_at_ms: None,
        last_success_at_ms: None,
        consecutive_failures: 0,
        backoff_until_ms: None,
        last_outcome: None,
        last_error_code: None,
        updated_at_ms: 0,
        refused_requests: Vec::new(),
        last_variant: None,
        exercise: Default::default(),
    }
}

/// Record `variant` as the collector's `last_variant` (spec § Collector
/// health, "Variant recognition", rule 6). A change of variant for an
/// account is logged at info level with the two ids only: on a provider A/B
/// test or canary, the accounts on each arm show which shape they get.
fn note_variant(row: &mut CollectorStateRow, variant: &'static str) {
    if row.last_variant.as_deref() == Some(variant) {
        return;
    }
    if let Some(previous) = row.last_variant.as_deref() {
        info!(
            account_id = %row.account_id,
            collector = %row.collector,
            previous,
            variant,
            "account limits: the collector's answer is another variant"
        );
    }
    row.last_variant = Some(variant.to_string());
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The interval bounds of `settings`.
pub fn bounds_of(settings: &AccountLimitsSettings) -> IntervalBounds {
    IntervalBounds {
        base_ms: duration_ms(settings.base_interval),
        min_ms: duration_ms(settings.min_interval),
        max_ms: duration_ms(settings.max_interval),
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// The running scheduler task. [`AccountLimitsSchedulerHandle::shutdown`]
/// stops it; dropping the handle aborts it.
pub struct AccountLimitsSchedulerHandle {
    cancel: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<u64>>,
    scheduler: Arc<AccountLimitsScheduler>,
}

impl AccountLimitsSchedulerHandle {
    /// The scheduler, for manual refresh (milestone AL11).
    pub fn scheduler(&self) -> &Arc<AccountLimitsScheduler> {
        &self.scheduler
    }

    /// Stop the task, abandoning a tick in progress, and return how many
    /// ticks completed.
    pub async fn shutdown(mut self) -> u64 {
        let _ = self.cancel.send(true);
        match self.task.take() {
            Some(task) => task.await.unwrap_or(0),
            None => 0,
        }
    }
}

impl Drop for AccountLimitsSchedulerHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Run `scheduler` on the current runtime: a tick at once, then one every
/// `period` (the interval driver of `ah_server::vault_sync::spawn_periodic_sync`),
/// until the handle is shut down or dropped. A tick that is still running
/// when the next is due delays it; ticks never overlap. A tick that panics is
/// logged and the next one runs; shutting down abandons a tick in progress.
pub fn spawn_account_limits_scheduler(
    scheduler: Arc<AccountLimitsScheduler>,
    period: Duration,
) -> AccountLimitsSchedulerHandle {
    let (cancel, mut cancelled) = watch::channel(false);
    let running = scheduler.clone();
    let task = tokio::spawn(async move {
        info!(
            period_secs = period.as_secs_f64(),
            "account limits: refresh scheduler started"
        );
        let mut interval = tokio::time::interval(period.max(Duration::from_millis(10)));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks = 0_u64;
        loop {
            tokio::select! {
                () = wait_for_cancel(&mut cancelled) => break,
                _ = interval.tick() => {}
            }
            // Shutdown does not wait for a tick in progress: a tick can wait
            // on several serialized provider calls (each up to its timeout),
            // and a daemon exit or hot upgrade must not. A call cut short
            // leaves its collector's state as it was, so it is simply due
            // again on the next start.
            let tick = std::panic::AssertUnwindSafe(running.tick());
            tokio::select! {
                () = wait_for_cancel(&mut cancelled) => break,
                outcome = futures::FutureExt::catch_unwind(tick) => {
                    ticks += 1;
                    if outcome.is_err() {
                        // A defect in one tick must not end unattended
                        // refresh for the daemon's lifetime; the next tick
                        // starts afresh from the stored state.
                        warn!("account limits: a refresh tick panicked; continuing");
                    }
                }
            }
        }
        info!(ticks, "account limits: refresh scheduler stopped");
        ticks
    });
    AccountLimitsSchedulerHandle {
        cancel,
        task: Some(task),
        scheduler,
    }
}

/// Resolves once the handle asks the task to stop, or is gone.
async fn wait_for_cancel(cancelled: &mut watch::Receiver<bool>) {
    // `wait_for` returns at once when the value is already `true`, and an
    // error when the sender (the handle) was dropped: both mean stop.
    let _ = cancelled.wait_for(|stop| *stop).await;
}

#[cfg(test)]
mod tests {
    //! The adaptive interval through the real scheduler, store and SQLite
    //! database, with an injected clock and jitter.
    //!
    //! # Mocks
    //!
    //! `ReadingCollector` stands in for a provider usage API: tests must not
    //! call a real provider (no real accounts in CI, external determinism),
    //! and it lets a test choose each account's used share. The account
    //! source is a fixed list of invented accounts. Everything else (the
    //! scheduler, the store, the database, the session activity query) is
    //! the production code.

    use super::*;
    use ah_account_limits::{
        AccountHeaders, LimitProvider, ResetBasis, WindowKind, WindowObservation, WindowStatus,
        freshness_budget_ms, model::CredentialKindFact,
    };
    use ah_config_types::account_limits::AccountLimitsSettings;

    const NOW: i64 = 1_800_000_000_000;
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;

    /// Answers each account with one 5-hour window at the share and reset
    /// the test chose.
    struct ReadingCollector {
        readings: HashMap<String, (f64, Option<i64>)>,
    }

    #[async_trait]
    impl AccountLimitCollector for ReadingCollector {
        fn id(&self) -> ah_account_limits::CollectorId {
            ah_account_limits::CollectorId("fixture.reading")
        }
        fn rank(&self) -> CollectorRank {
            CollectorRank::ProviderApi
        }
        fn supports(&self, _account: &AccountRef) -> bool {
            true
        }
        fn host(&self, account: &AccountRef) -> String {
            // One host per account, so the per-host cap stays out of the way.
            format!("{}.example.com", account.account_name)
        }
        async fn collect(
            &self,
            account: &AccountRef,
            ctx: &CollectContext,
        ) -> Result<CollectedLimits, CollectError> {
            let (used, reset) = self.readings[&account.account_id];
            let values = WindowValues {
                account_id: account.account_id.clone(),
                agent: "claude".into(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(used),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: reset,
                window_seconds: Some(18_000),
                observed_at_ms: ctx.now_ms,
                source: LimitSource::ProviderApi,
                source_detail: Some("/fixture/usage".into()),
                device_id: ctx.device_id.clone(),
                observation_id: ObservationId::generate(ctx.now_ms),
            };
            Ok(CollectedLimits {
                windows: vec![WindowObservation {
                    values,
                    observed_at_raw_ms: ctx.now_ms,
                    reset_basis: ResetBasis::Absolute,
                }],
                facts: None,
                retry_after: None,
                variant: None,
                member_drifts: Vec::new(),
            })
        }
    }

    struct FixedAccounts(Vec<ScheduledAccount>);

    #[async_trait]
    impl AccountSource for FixedAccounts {
        async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>> {
            Ok(self.0.clone())
        }
    }

    fn account(name: &str) -> ScheduledAccount {
        ScheduledAccount {
            account: AccountRef {
                account_id: format!("claude:{name}"),
                agent: ah_domain_types::AgentSoftware::Claude,
                account_name: name.to_string(),
                limit_provider: LimitProvider::Anthropic,
                credential_kind: Some(CredentialKindFact::RotatingToken),
                headers: AccountHeaders::default(),
                access_expires_at_ms: None,
                oauth_scopes: None,
                google_cloud_project: None,
                browser_profile: None,
            },
            credential_generation: 1,
            credential_changed_at_ms: None,
            credential_unusable: None,
        }
    }

    async fn scheduler(
        readings: &[(&str, f64, Option<i64>)],
        jitter: Arc<dyn JitterSource>,
    ) -> (AccountLimitsScheduler, Arc<Database>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("open the database"),
        );
        // A live session on every account but `idle`, so rule 4 applies to
        // that one only.
        for (name, _, _) in readings.iter().filter(|(name, _, _)| *name != "idle") {
            sqlx::query(
                "INSERT INTO sessions (id, status, started_at, associated_account) \
                 VALUES (?, 'running', ?, ?)",
            )
            .bind(format!("session-{name}"))
            .bind("2027-01-15T08:00:00Z")
            .bind(*name)
            .execute(database.pool())
            .await
            .expect("insert a live session");
        }
        let settings = AccountLimitsSettings {
            refresh_enabled: true,
            ..AccountLimitsSettings::default()
        };
        let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
            database: database.clone(),
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            device_id: "dev-al10-unit".into(),
            settings: Arc::new(move || Ok(settings.clone())),
            accounts: Arc::new(FixedAccounts(
                readings.iter().map(|(name, _, _)| account(name)).collect(),
            )),
            sessions: Arc::new(DatabaseSessionActivity::new(
                database.clone(),
                ah_local_db::DEFAULT_TENANT_ID,
            )),
            collectors: vec![Arc::new(ReadingCollector {
                readings: readings
                    .iter()
                    .map(|(name, used, reset)| (format!("claude:{name}"), (*used, *reset)))
                    .collect(),
            })],
            clock: Arc::new(ManualClock::new(NOW)),
            jitter,
        });
        (scheduler, database, dir)
    }

    async fn interval_of(database: &Database, name: &str) -> (i64, i64) {
        let row = AccountLimitStore::new(database.pool())
            .collector_state(
                ah_local_db::DEFAULT_TENANT_ID,
                &format!("claude:{name}"),
                "fixture.reading",
            )
            .await
            .expect("read the state")
            .expect("a state row");
        let attempt = row.last_attempt_at_ms.expect("an attempt");
        (row.next_due_at_ms.expect("a due time") - attempt, attempt)
    }

    /// Accounts at 50 %, 80 % and 92 % get 30, 10 and 5 minutes (exactly
    /// with no jitter, within ±20 % with it); a window resetting inside the
    /// interval schedules reset + 30 s; an idle account below 50 % gets
    /// 2 hours, and its freshness budget becomes 4 hours.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_scheduler_shortens_interval_near_limit_and_targets_reset() {
        let far = Some(NOW + 3 * 24 * HOUR);
        let reset = NOW + 20 * MINUTE;
        let readings = [
            ("half", 50.0, far),
            ("eighty", 80.0, far),
            ("ninety-two", 92.0, far),
            ("resetting", 50.0, Some(reset)),
            ("idle", 20.0, far),
        ];

        let (exact, database, _dir) = scheduler(&readings, Arc::new(FixedJitter(0.0))).await;
        let report = exact.tick().await;
        assert_eq!(report.calls, readings.len(), "{report:?}");
        assert_eq!(interval_of(&database, "half").await.0, 30 * MINUTE);
        assert_eq!(interval_of(&database, "eighty").await.0, 10 * MINUTE);
        assert_eq!(interval_of(&database, "ninety-two").await.0, 5 * MINUTE);
        let (resetting, attempt) = interval_of(&database, "resetting").await;
        assert_eq!(attempt + resetting, reset + 30_000, "reset + 30 s");
        let (idle, _) = interval_of(&database, "idle").await;
        assert_eq!(idle, 2 * HOUR);
        assert_eq!(freshness_budget_ms(Some(idle)), 4 * HOUR);
        // A second tick at the same instant makes no call: nothing is due.
        assert_eq!(exact.tick().await.calls, 0);

        for draw in [-1.0, -0.37, 0.5, 1.0] {
            let (jittered, database, _dir) =
                scheduler(&readings[..3], Arc::new(FixedJitter(draw))).await;
            jittered.tick().await;
            for (name, base) in [("half", 30), ("eighty", 10), ("ninety-two", 5)] {
                let (interval, _) = interval_of(&database, name).await;
                let base = base * MINUTE;
                let expected = (base as f64 * (1.0 + 0.2 * draw)).round() as i64;
                assert_eq!(interval, expected, "{name} at draw {draw}");
                assert!(interval >= base * 8 / 10 && interval <= base * 12 / 10);
            }
        }
        let (random, database, _dir) = scheduler(&readings[..3], Arc::new(RandomJitter)).await;
        random.tick().await;
        for (name, base) in [("half", 30), ("eighty", 10), ("ninety-two", 5)] {
            let (interval, _) = interval_of(&database, name).await;
            let base = base * MINUTE;
            assert!(
                interval >= base * 8 / 10 && interval <= base * 12 / 10,
                "{name}: {interval}"
            );
        }
    }
}
