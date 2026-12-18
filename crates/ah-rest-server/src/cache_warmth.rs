// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server-side prompt-cache WARMTH estimate of every session
//! (`specs/Inbox-Prioritization.md` § "Where it lives"; milestone M2 of
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`).
//!
//! [`CacheWarmthTracker`] keeps, per session, what the shared estimate
//! ([`ah_llm_cost::warmth`]) needs: the captured LLM requests, the last agent
//! activity event, the session's configured agent, model and endpoint, and
//! its credentials account's auth mode and plan state. It recomputes the
//! estimate on every `LlmRequest` event, status change and plan-state
//! change, publishes it as `cacheWarmth` on session list and detail
//! responses ([`CacheWarmthTracker::session_warmth`] for a detail read,
//! [`CacheWarmthTracker::attach_held`] for a list), and broadcasts a
//! `cache_warmth` SSE event ([`SessionCacheWarmthEvent`]) whenever its state
//! or deadline changes, including the timed `warm → expiring → cold`
//! transitions: each session has exactly one pending wake-up, at the next
//! instant its state would change, so nothing is pushed once a second.
//!
//! Sources, in the spec's order of precedence: the provider's reported
//! expiry, the captured traffic, a learned lifetime, and activity alone.
//! The precedence itself is the shared function's; this module feeds it.
//! Learned-lifetime samples ((idle gap, hit) pairs on `learned` surfaces)
//! are recorded here as captured requests arrive and persisted per
//! organization ([`ah_local_db::CacheGapSampleStore`]).
//!
//! The stake the estimate carries is never serialized: [`public_warmth`] is
//! the only conversion to the client shape, and it has no field for it.
//!
//! Concurrency: one worker task applies every change (live events, history
//! installs, plan-state changes, clock wake-ups) in order; request handlers
//! read the per-session state under a short lock and hand anything that
//! needs I/O to the worker. Time comes from an injectable [`WarmthClock`] so
//! tests advance it instead of waiting out real cache lifetimes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock, Weak};

use ah_domain_types::AgentSoftware;
use ah_llm_cost::{
    ActivityAnchor, AuthMode, CacheObservation, CacheWarmth, GapSample, ObservedRequest, PlanState,
    PriceTable, ReachMargin, SessionChange, SessionChangeKind, SessionContext, SessionObservations,
    SurfaceCatalog, TimerClass, UsageBreakdown, WarmthConfidence, WarmthSource, WarmthState,
};
use ah_rest_api_contract::{
    CacheWarmthConfidence, CacheWarmthSource, CacheWarmthState, Session, SessionCacheWarmth,
    SessionCacheWarmthEvent, SessionEvent,
};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{debug, warn};

use crate::models::{SessionEventObserver, SessionStore};

/// The capacity of the `cache_warmth` broadcast. A subscriber this far behind
/// misses updates; the next list or detail read still has the estimate.
const UPDATE_CAPACITY: usize = 256;

/// The most requests kept per session. The anchor is the last session-tied
/// request; older ones only serve as delta-encoding bases and gap samples.
const MAX_REQUESTS_PER_SESSION: usize = 1_000;

/// The model selections kept per session (the newest; older ones only told
/// what an anchor long past ran).
const MAX_MODEL_SELECTIONS_PER_SESSION: usize = 64;

/// The most learned-lifetime samples kept (and loaded) per organization.
/// The fit needs 20 of one surface and model; the newest are the relevant
/// ones when a provider changes its lifetime.
pub const MAX_GAP_SAMPLES_PER_ORG: usize = 5_000;

/// How many times a history install that raced live events is retried: once
/// (production 0.6.18 HF-warmth). A busy session's every load raced a live
/// event, so up to three more whole-history reads followed each; after the
/// one reload the install is kept, and the live events from then on are
/// applied to it as they arrive.
const MAX_INSTALL_RETRIES: u32 = 1;

/// The longest prompt-cache lifetime the tracker knows (Anthropic's 1 h cache
/// write): a session with no activity for longer is cold whatever its history
/// says (production 0.6.18 HF-warmth, the operator's rule for live
/// sessions). Such a session is installed cold without reading its history,
/// and marked rebuilt, so no list, inbox or detail read queues it again; a
/// live event later starts it fresh.
fn cold_after() -> ChronoDuration {
    ChronoDuration::hours(1)
}

/// How often the tracker sweeps its sessions (HF-warmth2): a session cold by
/// age ([`TrackedSession::cold_since`]) has its observations dropped, an
/// ended one its entry.
const SWEEP_INTERVAL_SECS: i64 = 60;

/// The tracker's sweep (HF-warmth2): every session cold by age loses its
/// observations (a cold tombstone, [`TrackedSession::make_tombstone`]), an
/// ended one its entry, and an entry nothing is built for (a placeholder no
/// rebuild was queued for) goes. The tracker then holds the sessions active
/// within [`cold_after`], open sessions' tombstones, and nothing else; the
/// gauges say how much.
fn sweep_sessions(sessions: &mut HashMap<String, TrackedSession>, now: DateTime<Utc>) {
    sessions.retain(|_, tracked| {
        let placeholder = !tracked.hydrated && !tracked.hydrating;
        !(placeholder || (tracked.ended && tracked.cold_at(now)))
    });
    let mut requests = 0_usize;
    for tracked in sessions.values_mut() {
        if tracked.cold_at(now) {
            tracked.make_tombstone();
        }
        requests += tracked.observations.requests.len();
    }
    let metrics = ah_hub_metrics::hub();
    metrics.cache_warmth_tracked_sessions.with(&[]).set(sessions.len() as f64);
    metrics.cache_warmth_tracked_requests.with(&[]).set(requests as f64);
}

/// When `session` was last active, if its record knows: an ended session's
/// end (or a later update). An open session's persisted record has no
/// last-activity column (its `updatedAt` falls back to its start), so its
/// age is unknown and `None`.
fn last_activity(session: &Session) -> Option<DateTime<Utc>> {
    let ended_at = session.ended_at?;
    Some(ended_at.max(session.updated_at))
}

/// Whether `session` is cold by age at `now`: it ended more than
/// [`cold_after`] ago, so its history is not read. An open session's age is
/// not in its record: [`open_cold_by_age`] reads it.
fn cold_by_age(session: &Session, now: DateTime<Utc>) -> bool {
    last_activity(session).is_some_and(|at| now.signed_duration_since(at) > cold_after())
}

/// Whether an open `session` (no `ended_at`) is cold by age at `now`
/// (production 0.6.18 HF-cold-open): its last activity is the latest of its
/// record's `updated_at`, its wait's event times and its recording's
/// modification time ([`SessionActivitySource`]), and it is cold when that is
/// more than [`cold_after`] ago, whatever its status. Production held about
/// 1,200 `interrupted` and `stopped` sessions with no `ended_at`, and a
/// restart read each one's whole history once, for a list, at about 12 a
/// minute. With no activity source (a test tracker, the real-hosted plane)
/// an open session is never cold by age, as before.
async fn open_cold_by_age(
    activity: Option<&Arc<dyn SessionActivitySource>>,
    session: &Session,
    now: DateTime<Utc>,
) -> bool {
    if session.ended_at.is_some() {
        return false;
    }
    let Some(activity) = activity else {
        return false;
    };
    // A row active recently is warm on its record alone: no read.
    if now.signed_duration_since(session.updated_at) <= cold_after() {
        return false;
    }
    let last = activity
        .last_activity(&session.id)
        .await
        .map_or(session.updated_at, |at| at.max(session.updated_at));
    now.signed_duration_since(last) > cold_after()
}

/// Whether `session` is cold by age at `now`, ended ([`cold_by_age`]) or open
/// ([`open_cold_by_age`]).
async fn cold_by_age_now(
    activity: Option<&Arc<dyn SessionActivitySource>>,
    session: &Session,
    now: DateTime<Utc>,
) -> bool {
    cold_by_age(session, now) || open_cold_by_age(activity, session, now).await
}

/// The events installed since the last trim, and when it ran.
#[derive(Debug, Default)]
struct TrimState {
    events: usize,
    last: Option<std::time::Instant>,
}

/// Drop an installed history, and once the installs since the last trim
/// held `inner.trim_after_events` events in total, the cooldown passed and
/// the process's resident memory is above `inner.trim_above_rss` (the safety
/// valve) give the allocator's free memory back to the system, on the blocking pool
/// (HF-hydrate-bound): the histories' many small blocks went back to glibc's
/// arenas and stay resident otherwise.
fn release_after_install(inner: &Arc<Inner>, history: WarmthHistory) {
    let events = history.inputs.len();
    drop(history);
    {
        let mut state = inner.trim_state.lock().unwrap_or_else(|p| p.into_inner());
        state.events = state.events.saturating_add(events);
        let cooled = state.last.is_none_or(|last| last.elapsed() >= inner.trim_cooldown);
        if state.events < inner.trim_after_events || !cooled {
            return;
        }
        // The safety valve (production 0.6.18 HF-hydrate-bound v5): a trim
        // stalls allocation for up to ~1 s, so only a process grown past the
        // threshold pays it. The events keep counting meanwhile.
        if (inner.resident_bytes)().is_none_or(|resident| resident < inner.trim_above_rss) {
            inner.trims_skipped.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ah_hub_metrics::hub().allocator_trims_skipped_total.with(&["rss"]).inc();
            return;
        }
        state.events = 0;
        state.last = Some(std::time::Instant::now());
    }
    let trims = Arc::clone(&inner.allocator_trims);
    drop(tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        crate::allocator::trim_freed_memory();
        ah_hub_metrics::hub()
            .allocator_trim_seconds
            .with(&[])
            .observe_duration(started.elapsed());
        trims.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ah_hub_metrics::hub().cache_warmth_allocator_trims_total.with(&[]).inc();
    }));
}

/// How many histories the tracker reads at once for sessions a list asked
/// about ([`CacheWarmthTracker::attach_held`]). A page of sessions the server
/// has not read since it started is rebuilt a few at a time, so it never
/// becomes a burst of whole-history reads against a busy store. A detail
/// read is not gated, and a live event of a queued session rebuilds it at
/// once, outside the queue, which then skips it.
const LISTED_HYDRATIONS_AT_ONCE: usize = 2;

/// How many whole histories the tracker reads at once, for ANY hydration: a
/// list's, a live event's, the inbox's, a detail read's and an install's
/// retry (production 0.6.18 HF-hydrate-bound). Each read holds a whole
/// history in memory (twice while it merges the store's and the
/// recording's); only the lists' were bounded, so a few giant active
/// sessions decoded side by side (Build F: RSS 1.4 -> 4.7 GB in 20 min).
const HYDRATIONS_AT_ONCE: usize = LISTED_HYDRATIONS_AT_ONCE;

/// How many LARGE histories ([`LARGE_HISTORY_BYTES`] or more) the tracker
/// reads at once, under their own bound so they never take the
/// [`HYDRATIONS_AT_ONCE`] permits the small ones need: two giant active
/// sessions (multi-GB, minutes-long reads) would otherwise hold both and every
/// detail, inbox and list hydration would wait behind them. With both, at most
/// `HYDRATIONS_AT_ONCE + LARGE_HYDRATIONS_AT_ONCE` (3) reads run at once
/// (HF-hydrate-bound).
const LARGE_HYDRATIONS_AT_ONCE: usize = 1;

/// A session whose recording is at least this long (`recording_summaries.
/// recording_len`, read before its history) is read under the large bound: a
/// 913 MB recording decoded to about 2 GB (AH-MEM-CAP). A session with no
/// summary row (a store-only history, or none yet) counts as small.
const LARGE_HISTORY_BYTES: u64 = 256 * 1024 * 1024;

/// The installs waiting for the tracker's worker and the history events they
/// hold (HF-hydrate-bound): a backlog of whole histories behind the worker is
/// memory, exported as `ah_hub_cache_warmth_install_queue_depth` and
/// `ah_hub_cache_warmth_install_queue_events`.
#[derive(Debug, Default)]
struct InstallQueue {
    depth: std::sync::atomic::AtomicU64,
    events: std::sync::atomic::AtomicU64,
}

impl InstallQueue {
    fn queued(&self, events: usize) {
        use std::sync::atomic::Ordering::SeqCst;
        self.depth.fetch_add(1, SeqCst);
        self.events.fetch_add(u64::try_from(events).unwrap_or(u64::MAX), SeqCst);
        self.publish();
    }

    fn taken(&self, events: usize) {
        use std::sync::atomic::Ordering::SeqCst;
        let events = u64::try_from(events).unwrap_or(u64::MAX);
        let _ = self.depth.fetch_update(SeqCst, SeqCst, |depth| Some(depth.saturating_sub(1)));
        let _ = self
            .events
            .fetch_update(SeqCst, SeqCst, |held| Some(held.saturating_sub(events)));
        self.publish();
    }

    fn publish(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let metrics = ah_hub_metrics::hub();
        metrics
            .cache_warmth_install_queue_depth
            .with(&[])
            .set(self.depth.load(SeqCst) as f64);
        metrics
            .cache_warmth_install_queue_events
            .with(&[])
            .set(self.events.load(SeqCst) as f64);
    }
}

/// The bounds a hydration's history read takes a permit from
/// (HF-hydrate-bound): the large one for a session known to be large, the
/// small one for every other.
#[derive(Clone)]
struct HydrationGates {
    small: Arc<tokio::sync::Semaphore>,
    large: Arc<tokio::sync::Semaphore>,
    activity: Option<Arc<dyn SessionActivitySource>>,
    large_bytes: u64,
}

impl HydrationGates {
    /// The permit `session_id`'s history read holds while it reads.
    async fn permit(&self, session_id: &str) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let bytes = match self.activity.as_ref() {
            Some(activity) => activity.history_bytes(session_id).await,
            None => None,
        };
        let gate = if bytes.is_some_and(|bytes| bytes >= self.large_bytes) {
            &self.large
        } else {
            &self.small
        };
        Arc::clone(gate).acquire_owned().await.ok()
    }
}

/// Once the installs since the last trim have held at least this many history
/// events IN TOTAL, the allocator's free memory goes back to the system
/// ([`crate::allocator::trim_freed_memory`], HF-hydrate-bound): their decoded
/// events' small blocks stay resident in glibc's arenas otherwise. Counted
/// over many installs, not per install: Build F's heap ratcheted on loads of
/// ~5,400 events each (smaps: 87% of RSS in the main arena), which a
/// per-install threshold never reached.
const TRIM_AFTER_EVENTS: usize = 100_000;

/// The least time between two trims. One `malloc_trim(0)` walks every chunk
/// of an arena under its lock, so allocation waits meanwhile: measured on a
/// fragmented ~2.8 GB glibc heap (gpu-server-002, 2026-12-02), 0.68-1.26 s
/// per trim, 0.14-0.25 s even with nothing to release
/// (`ah_hub_allocator_trim_seconds` shows it in production). The trim is a
/// safety valve, not a routine: the hydration bound (A1, A2) is the fix.
const TRIM_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(600);

/// The safety valve trims only while the process's resident memory is above
/// this (`/proc/self/statm`); a trim below it is skipped and counted
/// (`ah_hub_allocator_trims_skipped_total{reason="rss"}`).
const TRIM_ABOVE_RSS: u64 = 5 * 1024 * 1024 * 1024;

/// Where the safety valve reads the process's resident memory (tests stub it).
type ResidentBytes = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

// ---------------------------------------------------------------------------
// Clock

/// The tracker's clock. Injectable so tests move time instead of sleeping.
pub trait WarmthClock: Send + Sync + fmt::Debug {
    /// Now.
    fn now(&self) -> DateTime<Utc>;

    /// Resolve once [`Self::now`] has reached `at`.
    fn sleep_until(&self, at: DateTime<Utc>) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// The wall clock, with sleeps on tokio's timer (so paused tokio time drives
/// it too).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemWarmthClock;

impl WarmthClock for SystemWarmthClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn sleep_until(&self, at: DateTime<Utc>) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            // Re-read the wall clock after each sleep: it can be stepped.
            loop {
                let now = Utc::now();
                if now >= at {
                    return;
                }
                let wait = (at - now).to_std().unwrap_or(std::time::Duration::from_millis(1));
                tokio::time::sleep(wait).await;
            }
        })
    }
}

/// A clock that moves only when told to: the server's injectable clock for
/// tests (`ManualWarmthClock::set` / `advance` wake every pending sleep).
#[derive(Debug)]
pub struct ManualWarmthClock {
    now: watch::Sender<DateTime<Utc>>,
}

impl ManualWarmthClock {
    /// A clock reading `at`.
    pub fn new(at: DateTime<Utc>) -> Self {
        Self {
            now: watch::Sender::new(at),
        }
    }

    /// Set the clock to `at` (it may move backwards; sleeps re-check).
    pub fn set(&self, at: DateTime<Utc>) {
        self.now.send_replace(at);
    }

    /// Move the clock forward by `by`.
    pub fn advance(&self, by: ChronoDuration) {
        self.now.send_modify(|now| *now += by);
    }
}

impl WarmthClock for ManualWarmthClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.borrow()
    }

    fn sleep_until(&self, at: DateTime<Utc>) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let mut moved = self.now.subscribe();
        Box::pin(async move {
            loop {
                if *moved.borrow_and_update() >= at {
                    return;
                }
                if moved.changed().await.is_err() {
                    // The clock is gone: it will never reach `at`.
                    std::future::pending::<()>().await;
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Injected sources

/// Where learned-lifetime samples persist.
#[async_trait]
pub trait GapSampleStore: Send + Sync + fmt::Debug {
    /// Record one sample of `org_id` (idempotent per request).
    async fn record(
        &self,
        org_id: &str,
        sample: &ah_local_db::CacheGapSampleRow,
    ) -> anyhow::Result<()>;
    /// The newest `limit` samples of `org_id`.
    async fn recent(
        &self,
        org_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<ah_local_db::CacheGapSampleRow>>;
}

/// [`GapSampleStore`] over the server's database
/// ([`ah_local_db::CacheGapSampleStore`]).
#[derive(Debug, Clone)]
pub struct DatabaseGapSamples {
    db: Arc<ah_local_db::Database>,
}

impl DatabaseGapSamples {
    pub fn new(db: Arc<ah_local_db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl GapSampleStore for DatabaseGapSamples {
    async fn record(
        &self,
        org_id: &str,
        sample: &ah_local_db::CacheGapSampleRow,
    ) -> anyhow::Result<()> {
        ah_local_db::CacheGapSampleStore::new(self.db.pool())
            .record(org_id, sample)
            .await?;
        Ok(())
    }

    async fn recent(
        &self,
        org_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<ah_local_db::CacheGapSampleRow>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        Ok(ah_local_db::CacheGapSampleStore::new(self.db.pool())
            .recent(org_id, limit)
            .await?)
    }
}

/// The plan state of a credentials account (`specs/Inbox-Prioritization.md`
/// § "Surface identification": a Claude Code subscription drawing on usage
/// credits drops to the 5-minute lifetime).
#[async_trait]
pub trait PlanStates: Send + Sync + fmt::Debug {
    /// The plan state of `account_id` (`<agent>:<name>`) of `org_id` at `now`.
    async fn plan_state(&self, org_id: &str, account_id: &str, now: DateTime<Utc>) -> PlanState;
}

/// [`PlanStates`] from the account limits the server's database records
/// (the windows `ah-account-limits` reads from the proxy's limit headers),
/// by [`ah_credentials::LimitSnapshotSource::draws_on_usage_credits`].
#[derive(Debug, Clone)]
pub struct DatabasePlanStates {
    db: Arc<ah_local_db::Database>,
}

impl DatabasePlanStates {
    pub fn new(db: Arc<ah_local_db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl PlanStates for DatabasePlanStates {
    async fn plan_state(&self, org_id: &str, account_id: &str, now: DateTime<Utc>) -> PlanState {
        use ah_credentials::LimitSnapshotSource as _;
        let store = ah_local_db::AccountLimitStore::new(self.db.pool());
        match ah_credentials::StoreLimitSnapshots::load_account(&store, org_id, account_id).await {
            Ok(snapshots) => PlanState::from_usage_credits(
                snapshots.draws_on_usage_credits(account_id, now.timestamp_millis()),
            ),
            Err(error) => {
                // Unknown is the documented within-plan default; the next
                // change notification reads again.
                warn!(%error, "cache warmth: could not read the account's limit windows");
                PlanState::Unknown
            }
        }
    }
}

/// [`PlanStates`] over any per-window source held in memory (an embedder
/// that already holds the windows, and the unit tests).
#[derive(Debug, Default)]
pub struct SnapshotPlanStates<S> {
    source: RwLock<S>,
}

impl<S: ah_credentials::LimitSnapshotSource> SnapshotPlanStates<S> {
    pub fn new(source: S) -> Self {
        Self {
            source: RwLock::new(source),
        }
    }

    /// Replace the windows; follow with
    /// [`CacheWarmthTracker::plan_state_changed`].
    pub fn replace(&self, source: S) {
        *self.source.write().unwrap_or_else(|poison| poison.into_inner()) = source;
    }
}

#[async_trait]
impl<S: ah_credentials::LimitSnapshotSource + 'static> PlanStates for SnapshotPlanStates<S> {
    async fn plan_state(&self, _org_id: &str, account_id: &str, now: DateTime<Utc>) -> PlanState {
        let source = self.source.read().unwrap_or_else(|poison| poison.into_inner());
        PlanState::from_usage_credits(
            source.draws_on_usage_credits(account_id, now.timestamp_millis()),
        )
    }
}

/// The authentication mode of a credentials account: subscription or API
/// key (`specs/Inbox-Prioritization.md` § "Surface identification").
#[async_trait]
pub trait AccountAuthModes: Send + Sync + fmt::Debug {
    /// The mode of the account `account_id` (`<agent>:<name>`, the account
    /// named `name` of `agent`) in `org_id`, `None` when unknown.
    async fn auth_mode(
        &self,
        org_id: &str,
        account_id: &str,
        agent: AgentSoftware,
        name: &str,
    ) -> Option<AuthMode>;
}

/// [`AccountAuthModes`] from the credential registry: the account's limit
/// provider, as the account limits dashboard classifies its stored
/// credential (`ah_credentials::account_limits::account_ref_for`).
#[derive(Debug, Clone)]
pub struct RegistryAuthModes {
    registry: ah_credentials::CredentialsConfig,
}

impl RegistryAuthModes {
    pub fn new(registry: ah_credentials::CredentialsConfig) -> Self {
        Self { registry }
    }
}

/// The auth mode a limit provider implies, `None` where it does not say.
fn auth_mode_of_limit_provider(provider: ah_account_limits::LimitProvider) -> Option<AuthMode> {
    use ah_account_limits::LimitProvider as P;
    match provider {
        P::AnthropicApi | P::OpenAiApi | P::GoogleApi => Some(AuthMode::ApiKey),
        P::Anthropic
        | P::OpenAiChatgpt
        | P::GoogleCodeAssist
        | P::GithubCopilot
        | P::Cursor
        | P::Qwen => Some(AuthMode::Subscription),
        _ => None,
    }
}

#[async_trait]
impl AccountAuthModes for RegistryAuthModes {
    async fn auth_mode(
        &self,
        org_id: &str,
        _account_id: &str,
        agent: AgentSoftware,
        name: &str,
    ) -> Option<AuthMode> {
        // The server's own registry is the default organization's (as the
        // account limits handler reads it); another tenant's accounts are
        // never answered from it.
        if org_id != ah_local_db::DEFAULT_TENANT_ID {
            return None;
        }
        // Never log the registry's own diagnostic: it can quote a secret.
        let registry = ah_credentials::storage::load_registry(&self.registry).await.ok()?;
        let account = registry
            .accounts
            .iter()
            .find(|account| account.agent == agent && account.name == name)?;
        let reference = ah_credentials::account_limits::account_ref_for(&self.registry, account)
            .await
            .ok()?;
        auth_mode_of_limit_provider(reference.limit_provider)
    }
}

/// [`AccountAuthModes`] from a fixed map of account ids (`<agent>:<name>`),
/// for embedders that know their accounts' modes, and the unit tests.
#[derive(Debug, Clone, Default)]
pub struct FixedAuthModes(pub HashMap<String, AuthMode>);

#[async_trait]
impl AccountAuthModes for FixedAuthModes {
    async fn auth_mode(
        &self,
        _org_id: &str,
        account_id: &str,
        _agent: AgentSoftware,
        _name: &str,
    ) -> Option<AuthMode> {
        self.0.get(account_id).copied()
    }
}

/// [`AccountAuthModes`] from the account limits this server's database holds:
/// the limit provider its windows name. On a hub that includes the accounts
/// collection points pushed to it (`specs/Account-Limits-Dashboard.md`,
/// AL17), so a remote-mode session's serving account, which only the remote
/// proxy host's registry holds, still has a mode here
/// (`specs/Inbox-Prioritization.md` § "How the REST server does it").
#[derive(Debug, Clone)]
pub struct DatabaseAuthModes {
    db: Arc<ah_local_db::Database>,
}

impl DatabaseAuthModes {
    pub fn new(db: Arc<ah_local_db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl AccountAuthModes for DatabaseAuthModes {
    async fn auth_mode(
        &self,
        org_id: &str,
        account_id: &str,
        _agent: AgentSoftware,
        _name: &str,
    ) -> Option<AuthMode> {
        let store = ah_local_db::AccountLimitStore::new(self.db.pool());
        match store.latest_windows(org_id, Some(account_id)).await {
            // Every window of one account names the same provider.
            Ok(rows) => rows
                .iter()
                .find_map(|row| auth_mode_of_limit_provider(row.values.limit_provider)),
            Err(error) => {
                warn!(%error, "cache warmth: could not read the account's limit windows");
                None
            }
        }
    }
}

/// [`AccountAuthModes`] that asks each source in turn and takes the first
/// answer: the server's own credential registry, then the account limits.
#[derive(Debug, Clone, Default)]
pub struct ChainedAuthModes(pub Vec<Arc<dyn AccountAuthModes>>);

#[async_trait]
impl AccountAuthModes for ChainedAuthModes {
    async fn auth_mode(
        &self,
        org_id: &str,
        account_id: &str,
        agent: AgentSoftware,
        name: &str,
    ) -> Option<AuthMode> {
        for source in &self.0 {
            if let Some(mode) = source.auth_mode(org_id, account_id, agent, name).await {
                return Some(mode);
            }
        }
        None
    }
}

/// Loads a session's record and history for the tracker's own hydration (a
/// live event for a session it has not seen yet).
#[async_trait]
pub trait SessionHistorySource: Send + Sync {
    async fn session(&self, session_id: &str) -> Option<Session>;
    async fn history(&self, session_id: &str) -> Vec<SessionEvent>;

    /// The session's history as the estimate folds it (HF-warmth-stream):
    /// by default the whole history reduced; a source over the server's
    /// stores reads each as a stream and keeps only the inputs.
    async fn warmth_history(&self, session_id: &str) -> WarmthHistory {
        WarmthHistory::of_events(&self.history(session_id).await)
    }
}

/// [`SessionHistorySource`] over a session store, holding it weakly (the
/// store holds the tracker as an observer).
struct StoreHistory {
    store: Weak<dyn SessionStore>,
    recordings_dir: Option<PathBuf>,
}

#[async_trait]
impl SessionHistorySource for StoreHistory {
    async fn session(&self, session_id: &str) -> Option<Session> {
        let store = self.store.upgrade()?;
        match store.get_session(session_id).await {
            Ok(session) => session.map(|internal| internal.session),
            Err(error) => {
                debug!(%session_id, %error, "cache warmth: could not read the session");
                None
            }
        }
    }

    async fn history(&self, session_id: &str) -> Vec<SessionEvent> {
        let Some(store) = self.store.upgrade() else {
            return Vec::new();
        };
        crate::handlers::sessions::load_session_history(
            store.as_ref(),
            self.recordings_dir.as_deref(),
            session_id,
            "cache_warmth",
        )
        .await
    }

    async fn warmth_history(&self, session_id: &str) -> WarmthHistory {
        let Some(store) = self.store.upgrade() else {
            return WarmthHistory::default();
        };
        let (inputs, events_read) = crate::handlers::sessions::load_session_history_reduced(
            store.as_ref(),
            self.recordings_dir.as_deref(),
            session_id,
            "cache_warmth",
            warmth_input,
        )
        .await;
        WarmthHistory {
            inputs,
            events_read,
        }
    }
}

/// When an open session was last active besides its record's `updatedAt`
/// (production 0.6.18 HF-cold-open): read before its history, so a session
/// idle for longer than [`cold_after`] is installed cold without the read.
#[async_trait]
pub trait SessionActivitySource: Send + Sync {
    /// The latest activity of `session_id` known outside its record, if any.
    async fn last_activity(&self, session_id: &str) -> Option<DateTime<Utc>>;

    /// How large `session_id`'s whole history is, in recording bytes, if
    /// known before reading it (HF-hydrate-bound): a large one is read under
    /// its own bound ([`LARGE_HYDRATIONS_AT_ONCE`]).
    async fn history_bytes(&self, _session_id: &str) -> Option<u64> {
        None
    }
}

/// [`SessionActivitySource`] from this server's database: the session's wait
/// row's event times (its state's start `state_since` and its wait's start
/// `entered_at`, HF-cold-open2; not the row's `updated_at`, which is when it
/// was written) and its recording's modification time
/// (`recording_summaries.recording_modified_ms`, the file's), one small read
/// each on the read pool.
#[derive(Debug, Clone)]
pub struct DatabaseSessionActivity {
    db: Arc<ah_local_db::Database>,
}

impl DatabaseSessionActivity {
    pub fn new(db: Arc<ah_local_db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SessionActivitySource for DatabaseSessionActivity {
    async fn last_activity(&self, session_id: &str) -> Option<DateTime<Utc>> {
        let pool = self.db.read_pool();
        // The wait's own event times (HF-cold-open2), never the row's write
        // time: a backfill or a lazy derive writes an idle session's row now.
        let waited =
            match ah_local_db::SessionWaitStateStore::event_times_of(pool, session_id).await {
                Ok(times) => times.and_then(|(state_since, entered_at)| {
                    let since = state_since.and_then(DateTime::<Utc>::from_timestamp_millis);
                    let entered = entered_at
                        .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
                        .map(|at| at.with_timezone(&Utc));
                    since.max(entered)
                }),
                Err(error) => {
                    debug!(%session_id, %error, "cache warmth: could not read the wait's times");
                    None
                }
            };
        let recorded = match ah_local_db::RecordingSummaries::modified_ms_of(pool, session_id).await
        {
            Ok(ms) => ms.and_then(DateTime::<Utc>::from_timestamp_millis),
            Err(error) => {
                debug!(%session_id, %error, "cache warmth: could not read the recording's time");
                None
            }
        };
        waited.max(recorded)
    }

    async fn history_bytes(&self, session_id: &str) -> Option<u64> {
        match ah_local_db::RecordingSummaries::recording_len_of(self.db.read_pool(), session_id)
            .await
        {
            Ok(len) => len.and_then(|len| u64::try_from(len).ok()),
            Err(error) => {
                debug!(%session_id, %error, "cache warmth: could not read the recording's length");
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The client shape

fn public_state(state: WarmthState) -> CacheWarmthState {
    match state {
        WarmthState::Warm => CacheWarmthState::Warm,
        WarmthState::Expiring => CacheWarmthState::Expiring,
        WarmthState::Cold => CacheWarmthState::Cold,
        WarmthState::Neutral => CacheWarmthState::Neutral,
        WarmthState::Unknown => CacheWarmthState::Unknown,
    }
}

fn public_confidence(confidence: WarmthConfidence) -> CacheWarmthConfidence {
    match confidence {
        WarmthConfidence::Exact => CacheWarmthConfidence::Exact,
        WarmthConfidence::Estimated => CacheWarmthConfidence::Estimated,
        WarmthConfidence::Learned => CacheWarmthConfidence::Learned,
    }
}

fn public_source(source: WarmthSource) -> CacheWarmthSource {
    match source {
        WarmthSource::Agent => CacheWarmthSource::Agent,
        WarmthSource::Provider => CacheWarmthSource::Provider,
        WarmthSource::Capture => CacheWarmthSource::Capture,
        WarmthSource::Learned => CacheWarmthSource::Learned,
        WarmthSource::Activity => CacheWarmthSource::Activity,
    }
}

/// The estimate as clients see it. The ONLY conversion to the wire shape:
/// the stake (an internal ranking weight, `specs/Inbox-Prioritization.md`
/// § "Stake") has no field in [`SessionCacheWarmth`] and is dropped here.
pub fn public_warmth(estimate: &CacheWarmth) -> SessionCacheWarmth {
    SessionCacheWarmth {
        state: public_state(estimate.state),
        deadline: estimate.deadline,
        confidence: public_confidence(estimate.confidence),
        surface: estimate.surface.as_ref().map(|surface| surface.as_str().to_string()),
        ttl_secs: estimate.ttl_secs,
        anchor: estimate.anchor,
        prefix_tokens: estimate.prefix_tokens,
        source: estimate.source.map(public_source),
    }
}

/// The instant `estimate`'s state next changes on its own: the end of the
/// reach margin while `warm` (the first instant it reads `expiring`, so
/// 1 ms past `deadline - margin`: at exactly that instant the margin is not
/// yet "less than"), the deadline while `expiring`; never otherwise.
fn next_transition(estimate: &CacheWarmth, reach_margin: ReachMargin) -> Option<DateTime<Utc>> {
    let deadline = estimate.deadline?;
    match estimate.state {
        WarmthState::Warm => {
            let margin = reach_margin.secs_for(estimate.ttl_secs.unwrap_or(0));
            let margin = ChronoDuration::seconds(i64::try_from(margin).unwrap_or(i64::MAX / 4));
            Some(deadline - margin + ChronoDuration::milliseconds(1))
        }
        WarmthState::Expiring => Some(deadline),
        WarmthState::Cold | WarmthState::Neutral | WarmthState::Unknown => None,
    }
}

// ---------------------------------------------------------------------------
// Per-session state

/// What the session's record says about its cache surface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SessionProfile {
    org_id: String,
    agent: Option<AgentSoftware>,
    agent_version: Option<String>,
    model: Option<String>,
    /// The host of the session's configured endpoint (`llmProvider`), else
    /// the agent's own provider host.
    configured_host: Option<String>,
    /// The session names its own endpoint and API key (`llmProvider`).
    explicit_api_endpoint: bool,
}

/// The host (with an explicit port) of `url`, as the catalog matches hosts.
fn url_host(url: &url::Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

impl SessionProfile {
    fn of(session: &Session) -> Self {
        let software = session.agent.agent.software;
        let version = session.agent.agent.version.trim();
        let configured_host = match &session.llm_provider {
            Some(provider) => url_host(&provider.base_url),
            None => software
                .provider_model()
                .production_redirect_hosts()
                .next()
                .map(|host| host.host.to_string()),
        };
        Self {
            org_id: session
                .org_id
                .clone()
                .filter(|org| !org.is_empty())
                .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string()),
            agent: Some(software),
            // A placeholder such as "test" is no version at all.
            agent_version: ah_llm_cost::surfaces::AgentVersion::parse(version)
                .map(|_| version.to_string()),
            // A stand-in such as `default` names no model.
            model: ah_rest_api_contract::reported_agent_detail(&session.agent.model)
                .map(str::to_string),
            configured_host,
            explicit_api_endpoint: session.llm_provider.is_some(),
        }
    }
}

/// A learned-lifetime sample a request produced, with where it belongs.
#[derive(Debug, Clone)]
struct NewSample {
    org_id: String,
    row: ah_local_db::CacheGapSampleRow,
}

#[derive(Debug, Default)]
struct TrackedSession {
    profile: SessionProfile,
    /// The shared estimate's input; requests are appended in place.
    observations: SessionObservations,
    /// The provider host the capture last reported for this session.
    capture_host: Option<String>,
    /// The serving credentials account of the last request (`<agent>:<name>`).
    account: Option<String>,
    /// The account's name as the registry knows it.
    account_name: Option<String>,
    /// The auth mode and plan state resolved for `account`.
    account_auth: Option<AuthMode>,
    account_resolved: Option<String>,
    plan_state: PlanState,
    /// The last agent activity event (the activity-only anchor).
    activity_at: Option<DateTime<Utc>>,
    /// The models the session selected (`model_selected`), oldest first.
    model_selections: Vec<(DateTime<Utc>, String)>,
    /// What was last broadcast for the session.
    published: Option<SessionCacheWarmth>,
    /// The session's one pending wake-up.
    wake_at: Option<DateTime<Utc>>,
    /// Whether the state was rebuilt from the session's history.
    hydrated: bool,
    /// A hydration is under way.
    hydrating: bool,
    /// The hydration under way is a list's, still waiting for a permit
    /// ([`LISTED_HYDRATIONS_AT_ONCE`]): a live event takes it over. Cleared
    /// once the list's load starts.
    queued_by_list: bool,
    /// Live events observed so far: a history install loaded before the
    /// latest of them would miss it and is retried.
    live_events: u64,
    /// When the session was last known active before anything was observed
    /// of it: its record's last activity when installed (an ended session's
    /// end), else the install's time (HF-warmth2).
    active_at: Option<DateTime<Utc>>,
    /// The session's record said it ended (HF-warmth2): once cold by age
    /// its entry is dropped, not kept as a tombstone, since its row alone
    /// says it is cold ([`cold_by_age`]).
    ended: bool,
    /// The entry is a cold tombstone (HF-warmth2): built, with nothing
    /// observed and no heap of its own, until a live event warms it again.
    tombstone: bool,
}

impl TrackedSession {
    /// When the session was last active as the tracker saw it: its last
    /// request, agent activity or model selection, else when it was
    /// installed.
    fn last_active(&self) -> Option<DateTime<Utc>> {
        let requests = self.observations.requests.iter().map(|request| request.started_at).max();
        let selection = self.model_selections.last().map(|(at, _)| *at);
        [requests, self.activity_at, selection, self.active_at]
            .into_iter()
            .flatten()
            .max()
    }

    /// Whether the session is cold by age at `now` (HF-warmth2): built, not
    /// being built, and inactive for longer than [`cold_after`].
    fn cold_at(&self, now: DateTime<Utc>) -> bool {
        self.hydrated
            && !self.hydrating
            && self
                .last_active()
                .is_some_and(|at| now.signed_duration_since(at) > cold_after())
    }

    /// Make this entry a cold tombstone (HF-warmth2): built, nothing observed,
    /// no heap of its own (every `String` and `Vec` emptied, the profile
    /// too), so it costs `size_of::<TrackedSession>()` and its key. A live
    /// event starts it fresh; its last activity is kept so it is not swept
    /// again.
    fn make_tombstone(&mut self) {
        if self.tombstone {
            return;
        }
        *self = TrackedSession {
            hydrated: true,
            live_events: self.live_events,
            active_at: self.last_active(),
            ended: self.ended,
            tombstone: true,
            ..TrackedSession::default()
        };
    }

    /// The model the session ran at `at`: the last it selected at or before
    /// then, else its configured model, else the first it selected after. A
    /// native agent's selection is the model its transcript shows on a turn's
    /// first answer (Claude Code's, read by the recorder), so a session that
    /// named no model at launch reports the model of its first turn only once
    /// that turn is under way.
    fn model_at(&self, at: DateTime<Utc>) -> Option<String> {
        self.model_selections
            .iter()
            .rev()
            .find(|(selected_at, _)| *selected_at <= at)
            .map(|(_, model)| model.clone())
            .or_else(|| self.profile.model.clone())
            .or_else(|| self.model_selections.first().map(|(_, model)| model.clone()))
    }

    /// Record a selection of `model` at `at`, kept in time order (a history
    /// replay can deliver them out of order, and twice).
    fn select_model(&mut self, at: DateTime<Utc>, model: String) {
        let selection = (at, model);
        if self.model_selections.contains(&selection) {
            return;
        }
        let at = selection.0;
        let index = self.model_selections.partition_point(|(selected_at, _)| *selected_at <= at);
        let model = selection.1;
        self.model_selections.insert(index, (at, model));
        if self.model_selections.len() > MAX_MODEL_SELECTIONS_PER_SESSION {
            let excess = self.model_selections.len() - MAX_MODEL_SELECTIONS_PER_SESSION;
            self.model_selections.drain(..excess);
        }
    }

    /// Whether anything was observed to estimate from.
    fn has_material(&self) -> bool {
        !self.observations.requests.is_empty()
            || self.activity_at.is_some()
            || self.observations.agent_report.is_some()
    }
}

/// The estimate's input from an agent's cache report; `None` when its time
/// cannot be read.
fn agent_cache_report(
    event: &ah_rest_api_contract::SessionAgentCacheReportEvent,
) -> Option<ah_llm_cost::AgentCacheReport> {
    Some(ah_llm_cost::AgentCacheReport {
        reported_at: crate::handlers::sessions::event_timestamp_to_datetime(event.timestamp)?,
        warm: event.warm,
        ttl_secs: event.ttl_secs,
        expires_at: event
            .expires_at
            .and_then(|secs| i64::try_from(secs).ok())
            .and_then(|secs| DateTime::from_timestamp(secs, 0)),
        recache_tokens_if_cold: event.recache_tokens_if_cold,
    })
}

/// The timestamp of an event as a time (seconds or milliseconds on the wire).
fn event_time(event: &SessionEvent) -> Option<DateTime<Utc>> {
    crate::handlers::sessions::event_timestamp_to_datetime(event.timestamp())
}

/// Whether `event` is agent activity: the activity-only anchor is the last
/// of them (`specs/Inbox-Prioritization.md` § "Sources", item 5). Reasoning,
/// tool calls and their results, file edits and reads, plan updates, the
/// turn's own completion, and the agent parking for the user at the end of
/// its turn (`session_awaiting_input`, which a native agent's stop hook
/// reports, and `agent_question`) are the agent at work or ending it. Status
/// changes, user input, logs (a native session's transcript is ingested
/// after the turn, stamped with the time it was read) and lifecycle
/// bookkeeping are not.
fn is_agent_activity(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Thought(_)
            | SessionEvent::ToolUse(_)
            | SessionEvent::ToolResult(_)
            | SessionEvent::FileEdit(_)
            | SessionEvent::FileRead(_)
            | SessionEvent::Plan(_)
            | SessionEvent::TurnComplete(_)
            | SessionEvent::SessionAwaitingInput(_)
            | SessionEvent::AgentQuestion(_)
    )
}

/// The model a `model_selected` event names: the model an ACP agent
/// acknowledged, or the one a native agent's transcript reports
/// (`specs/Auto-Daemonization.md` § AHR streaming upstream, step 0). `None`
/// for any other event and for a stand-in such as `default`.
fn selected_model(event: &SessionEvent) -> Option<String> {
    let SessionEvent::Orchestration(orchestration) = event else {
        return None;
    };
    if orchestration.kind.as_slice() != b"model_selected" {
        return None;
    }
    let payload: serde_json::Value =
        serde_json::from_slice(orchestration.payload.as_deref()?).ok()?;
    ah_rest_api_contract::reported_agent_detail(payload["model"].as_str()?).map(str::to_string)
}

/// Whether the tracker acts on `event` at all.
/// Whether `event` shows the session working (a request, agent activity, a
/// model selection), as opposed to a status or an agent's cache report
/// (HF-hydrate-bound A2).
fn is_progress(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::LlmRequest(_))
        || is_agent_activity(event)
        || selected_model(event).is_some()
}

fn is_relevant(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::LlmRequest(_) | SessionEvent::Status(_) | SessionEvent::AgentCacheReport(_)
    ) || is_agent_activity(event)
        || selected_model(event).is_some()
}

/// Whether `host` is the bare loopback name a capture reports for Agent
/// Harbor's OWN loopback capture listener rather than for a provider: Claude
/// Code is pointed at the listener (`ANTHROPIC_BASE_URL={mitm_url}` and the
/// loopback route of `ah_cli::agent_launchers::append_loopback_mitm_route`),
/// so its captured requests carry the loopback host the capture normalizes to. The provider is then the session's own (its configured
/// or agent host). A local inference server always has a port and is not one.
fn is_loopback_mitm_alias(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// What the estimate reads of one event of a session's history
/// ([`CacheWarmthTracker`]'s fold): nothing else of the event is kept
/// (HF-warmth-stream). `None` from [`warmth_input`] for every event the fold
/// passes over.
#[derive(Debug, Clone)]
pub(crate) enum WarmthInput {
    /// Agent activity, at its time.
    Activity(DateTime<Utc>),
    /// A model selection, at its time.
    Model(DateTime<Utc>, String),
    /// An agent's own cache report.
    CacheReport(ah_llm_cost::AgentCacheReport),
    /// An LLM request: the fields the fold reads.
    Request(Box<RequestInput>),
}

/// The fields of an `LlmRequest` the fold reads ([`WarmthInput::Request`]).
#[derive(Debug, Clone)]
pub(crate) struct RequestInput {
    started_at: DateTime<Utc>,
    is_session_tied: bool,
    model: String,
    usage: UsageBreakdown,
    /// The captured provider host, lowercased, unless a loopback alias.
    provider_host: Option<String>,
    /// The serving credential's account as recorded (`agent:name` or `name`).
    account: Option<String>,
    observation: Option<CacheObservation>,
}

/// Events the tracker's fold has examined so far: every event `apply` is
/// handed (the live path, one per event whatever its kind) and every input a
/// hydration's install folds (tests only: the W1 guard).
#[cfg(test)]
static FOLD_STEPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// [`FOLD_STEPS`] (tests only).
#[cfg(test)]
pub(crate) fn fold_steps() -> usize {
    FOLD_STEPS.load(std::sync::atomic::Ordering::SeqCst)
}

/// What the estimate reads of `event`, if anything ([`WarmthInput`]).
pub(crate) fn warmth_input(event: &SessionEvent) -> Option<WarmthInput> {
    if is_agent_activity(event) {
        return event_time(event).map(WarmthInput::Activity);
    }
    if let Some(model) = selected_model(event) {
        return event_time(event).map(|at| WarmthInput::Model(at, model));
    }
    if let SessionEvent::AgentCacheReport(report) = event {
        return agent_cache_report(report).map(WarmthInput::CacheReport);
    }
    let SessionEvent::LlmRequest(request) = event else {
        return None;
    };
    let started_at = event_time(event)?;
    let usage = request
        .usage
        .as_ref()
        .map(|usage| UsageBreakdown::from_usage(&ah_domain_types::TokenUsage::from(usage.as_ref())))
        .unwrap_or_default();
    let capture = request.capture.as_deref();
    Some(WarmthInput::Request(Box::new(RequestInput {
        started_at,
        is_session_tied: request.is_session_tied,
        model: String::from_utf8_lossy(&request.model).into_owned(),
        usage,
        provider_host: capture
            .and_then(|capture| capture.provider_host.as_deref())
            .and_then(utf8)
            .map(|host| host.to_ascii_lowercase())
            .filter(|host| !is_loopback_mitm_alias(host)),
        account: request.serving_credential_account.as_deref().and_then(utf8),
        observation: capture
            .and_then(|capture| capture.cache_observation.as_deref())
            .and_then(|bytes| CacheObservation::from_json_slice(bytes).ok()),
    })))
}

/// A session's history as the estimate folds it (HF-warmth-stream): its
/// inputs in the merged history's order, and how many events were read.
#[derive(Debug, Clone, Default)]
pub struct WarmthHistory {
    pub(crate) inputs: Vec<WarmthInput>,
    /// Every event read, folded or not: `0` for no history at all.
    pub(crate) events_read: usize,
}

impl WarmthHistory {
    /// A history already reduced to its inputs as it was read.
    pub(crate) fn from_inputs(inputs: Vec<WarmthInput>, events_read: usize) -> Self {
        Self {
            inputs,
            events_read,
        }
    }

    /// The inputs of a whole merged history ([`warmth_input`]).
    pub fn of_events(events: &[SessionEvent]) -> Self {
        Self {
            inputs: events.iter().filter_map(warmth_input).collect(),
            events_read: events.len(),
        }
    }
}

fn utf8(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    (!text.is_empty()).then_some(text)
}

// ---------------------------------------------------------------------------
// The tracker

/// How a [`CacheWarmthTracker`] is put together. Every source is optional:
/// the default tracker estimates from what the sessions carry, on the wall
/// clock, without persistence.
#[derive(Default)]
pub struct CacheWarmthTrackerBuilder {
    clock: Option<Arc<dyn WarmthClock>>,
    samples: Option<Arc<dyn GapSampleStore>>,
    plan_states: Option<Arc<dyn PlanStates>>,
    plan_changes: Option<Arc<ah_local_db::AccountLimitChanges>>,
    auth_modes: Option<Arc<dyn AccountAuthModes>>,
    agent_env_keys: HashSet<String>,
    recordings_dir: Option<PathBuf>,
    reach_margin: ReachMargin,
    activity: Option<Arc<dyn SessionActivitySource>>,
    trim_after_events: Option<usize>,
    trim_cooldown: Option<std::time::Duration>,
    trim_above_rss: Option<u64>,
    resident_bytes: Option<ResidentBytes>,
    large_history_bytes: Option<u64>,
}

impl CacheWarmthTrackerBuilder {
    pub fn clock(mut self, clock: Arc<dyn WarmthClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Persist learned-lifetime samples there.
    pub fn gap_samples(mut self, samples: Arc<dyn GapSampleStore>) -> Self {
        self.samples = Some(samples);
        self
    }

    /// Read plan states there. `changes`, when given, announces this
    /// process's writes of limit windows, on which the plan states of the
    /// sessions on the written account are re-read; every captured request
    /// re-reads its account's too, which covers the capture proxy's own
    /// writes (another process).
    pub fn plan_states(
        mut self,
        plan_states: Arc<dyn PlanStates>,
        changes: Option<Arc<ah_local_db::AccountLimitChanges>>,
    ) -> Self {
        self.plan_states = Some(plan_states);
        self.plan_changes = changes;
        self
    }

    pub fn auth_modes(mut self, auth_modes: Arc<dyn AccountAuthModes>) -> Self {
        self.auth_modes = Some(auth_modes);
        self
    }

    /// The environment the server gives every agent it launches
    /// (`execution.agent_env_overrides`): an agent given its provider's API
    /// key variable authenticates with that key.
    pub fn agent_env<'a>(mut self, env: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        self.agent_env_keys = env
            .into_iter()
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(key, _)| key.to_string())
            .collect();
        self
    }

    /// Where the server keeps session recordings (history hydration reads
    /// their events too).
    pub fn recordings_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.recordings_dir = dir;
        self
    }

    pub fn reach_margin(mut self, margin: ReachMargin) -> Self {
        self.reach_margin = margin;
        self
    }

    /// Read a session whose recording is at least `bytes` long under the
    /// large bound (default [`LARGE_HISTORY_BYTES`]; tests use a small one).
    pub fn large_history_bytes(mut self, bytes: u64) -> Self {
        self.large_history_bytes = Some(bytes);
        self
    }

    /// Trim the allocator once the installs since the last trim held at
    /// least `events` history events in total (default [`TRIM_AFTER_EVENTS`];
    /// tests use a small one).
    pub fn trim_after_events(mut self, events: usize) -> Self {
        self.trim_after_events = Some(events);
        self
    }

    /// The least time between two trims (default [`TRIM_COOLDOWN`]).
    pub fn trim_cooldown(mut self, cooldown: std::time::Duration) -> Self {
        self.trim_cooldown = Some(cooldown);
        self
    }

    /// Trim only while resident memory is above `bytes` (default
    /// [`TRIM_ABOVE_RSS`]), read from `resident` (default
    /// [`crate::allocator::resident_bytes`]; tests stub it).
    pub fn trim_above_rss(
        mut self,
        bytes: u64,
        resident: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    ) -> Self {
        self.trim_above_rss = Some(bytes);
        self.resident_bytes = Some(resident);
        self
    }

    /// Read an open session's last activity there before its history
    /// ([`open_cold_by_age`], HF-cold-open).
    pub fn session_activity(mut self, activity: Arc<dyn SessionActivitySource>) -> Self {
        self.activity = Some(activity);
        self
    }

    pub fn build(self) -> CacheWarmthTracker {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (updates, _) = broadcast::channel(UPDATE_CAPACITY);
        let inner = Arc::new(Inner {
            clock: RwLock::new(self.clock.unwrap_or_else(|| Arc::new(SystemWarmthClock))),
            sessions: Mutex::new(HashMap::new()),
            samples: Mutex::new(HashMap::new()),
            sample_store: self.samples,
            plan_states: self.plan_states,
            auth_modes: self.auth_modes,
            agent_env_keys: self.agent_env_keys,
            history: RwLock::new(None),
            recordings_dir: self.recordings_dir,
            reach_margin: self.reach_margin,
            activity: self.activity.clone(),
            updates,
            commands,
            queued_hydrations: std::sync::atomic::AtomicU64::new(0),
            hydrations_in_flight: std::sync::atomic::AtomicU64::new(0),
            next_sweep: Mutex::new(None),
            cold_installs: std::sync::atomic::AtomicU64::new(0),
            pending: Mutex::new(Some(PendingWorker {
                receiver,
                plan_changes: self.plan_changes,
            })),
            gates: HydrationGates {
                small: Arc::new(tokio::sync::Semaphore::new(HYDRATIONS_AT_ONCE)),
                large: Arc::new(tokio::sync::Semaphore::new(LARGE_HYDRATIONS_AT_ONCE)),
                activity: self.activity.clone(),
                large_bytes: self.large_history_bytes.unwrap_or(LARGE_HISTORY_BYTES),
            },
            trim_after_events: self.trim_after_events.unwrap_or(TRIM_AFTER_EVENTS),
            trim_cooldown: self.trim_cooldown.unwrap_or(TRIM_COOLDOWN),
            trim_above_rss: self.trim_above_rss.unwrap_or(TRIM_ABOVE_RSS),
            resident_bytes: self
                .resident_bytes
                .unwrap_or_else(|| Arc::new(crate::allocator::resident_bytes)),
            trims_skipped: std::sync::atomic::AtomicU64::new(0),
            trim_state: Mutex::new(TrimState::default()),
            install_queue: Arc::default(),
            allocator_trims: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        });
        CacheWarmthTracker { inner }
    }
}

/// The worker's inputs, until the worker starts (on first use inside a
/// tokio runtime).
struct PendingWorker {
    receiver: mpsc::UnboundedReceiver<Command>,
    plan_changes: Option<Arc<ah_local_db::AccountLimitChanges>>,
}

struct Inner {
    clock: RwLock<Arc<dyn WarmthClock>>,
    sessions: Mutex<HashMap<String, TrackedSession>>,
    /// Per organization: samples keyed by (request time ms, session), so the
    /// oldest is evicted first and a replayed request is one sample.
    samples: Mutex<HashMap<String, OrgSamples>>,
    sample_store: Option<Arc<dyn GapSampleStore>>,
    plan_states: Option<Arc<dyn PlanStates>>,
    auth_modes: Option<Arc<dyn AccountAuthModes>>,
    agent_env_keys: HashSet<String>,
    history: RwLock<Option<Arc<dyn SessionHistorySource>>>,
    recordings_dir: Option<PathBuf>,
    reach_margin: ReachMargin,
    /// An open session's last activity besides its record (HF-cold-open).
    activity: Option<Arc<dyn SessionActivitySource>>,
    updates: broadcast::Sender<SessionCacheWarmthEvent>,
    commands: mpsc::UnboundedSender<Command>,
    /// How many hydrations [`CacheWarmthTracker::warmth_or_queue_hydration`]
    /// queued in the background.
    queued_hydrations: std::sync::atomic::AtomicU64,
    /// Background hydrations ([`Worker::spawn_hydration`]) whose history is
    /// still being read or whose install is not applied yet:
    /// [`CacheWarmthTracker::settled`] waits for them.
    hydrations_in_flight: std::sync::atomic::AtomicU64,
    /// Sessions installed cold by age without a history read (HF-warmth),
    /// or listed cold by their row and not tracked at all (HF-warmth2).
    cold_installs: std::sync::atomic::AtomicU64,
    /// When the worker next sweeps the sessions ([`SWEEP_INTERVAL_SECS`]).
    next_sweep: Mutex<Option<DateTime<Utc>>>,
    pending: Mutex<Option<PendingWorker>>,
    /// The permits of the background rebuilds a list asked for
    /// ([`HYDRATIONS_AT_ONCE`], and [`LARGE_HYDRATIONS_AT_ONCE`] for a large
    /// history), for every hydration (HF-hydrate-bound).
    gates: HydrationGates,
    /// The installs' events, in total since the last trim, that trim the
    /// allocator.
    trim_after_events: usize,
    /// The least time between two trims.
    trim_cooldown: std::time::Duration,
    /// The safety valve's resident-memory threshold, and where it reads it.
    trim_above_rss: u64,
    resident_bytes: ResidentBytes,
    /// Trims due but skipped under the threshold (tests, the revert check).
    trims_skipped: std::sync::atomic::AtomicU64,
    /// The events installed since the last trim, and when it ran.
    trim_state: Mutex<TrimState>,
    /// The installs waiting for the worker (HF-hydrate-bound).
    install_queue: Arc<InstallQueue>,
    /// How many allocator trims ran (tests, and the revert check).
    allocator_trims: Arc<std::sync::atomic::AtomicU64>,
}

#[derive(Debug, Default)]
struct OrgSamples {
    loaded: bool,
    samples: BTreeMap<(i64, String), GapSample>,
}

enum Command {
    /// A live event the store published. Boxed: a `SessionEvent` is far
    /// larger than the other commands, and every command is that size.
    Event {
        session_id: String,
        event: Box<SessionEvent>,
    },
    /// A session's record and history, loaded at `generation` live events.
    Install {
        session_id: String,
        session: Option<Box<Session>>,
        history: WarmthHistory,
        generation: u64,
        attempt: u32,
        reply: Option<oneshot::Sender<Option<SessionCacheWarmth>>>,
        /// The read's hydration permit, held until this install is applied
        /// (HF-hydrate-bound A1): a history read and waiting in this queue
        /// still counts against the bound, so at most
        /// HYDRATIONS_AT_ONCE + LARGE_HYDRATIONS_AT_ONCE whole histories are
        /// alive at once, read or queued.
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    },
    /// Hydrate a session the tracker has not seen, in the background
    /// ([`CacheWarmthTracker::warmth_or_queue_hydration`]), as of `generation`
    /// live events.
    HydrateById { session_id: String, generation: u64 },
    /// Rebuild a session a list showed without its estimate, in the
    /// background (at `generation` live events), from the record the list
    /// showed: the store may not hold it (a connected server's session, one
    /// known only from its recording).
    Hydrate { session: Box<Session> },
    /// An account's plan state may have changed (`None`: any).
    PlanChanged {
        org_id: Option<String>,
        account_id: Option<String>,
    },
    /// The clock was replaced or moved in a way the worker's sleep misses.
    Rescan,
    /// For tests: answer once every command sent before has been applied.
    Barrier(oneshot::Sender<()>),
}

/// The server's cache-warmth estimates (module docs). Cloning shares it.
#[derive(Clone)]
pub struct CacheWarmthTracker {
    inner: Arc<Inner>,
}

impl Default for CacheWarmthTracker {
    fn default() -> Self {
        Self::builder().build()
    }
}

impl fmt::Debug for CacheWarmthTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sessions = self.inner.sessions.lock().map(|sessions| sessions.len()).unwrap_or(0);
        f.debug_struct("CacheWarmthTracker")
            .field("sessions", &sessions)
            .finish_non_exhaustive()
    }
}

/// The shipped surface catalog, loaded once.
fn catalog() -> Option<&'static SurfaceCatalog> {
    static CATALOG: std::sync::OnceLock<Result<SurfaceCatalog, String>> =
        std::sync::OnceLock::new();
    match CATALOG.get_or_init(|| SurfaceCatalog::builtin().map_err(|error| error.to_string())) {
        Ok(catalog) => Some(catalog),
        Err(error) => {
            // A shipped catalog that does not load is a build defect its own
            // unit tests catch; estimates are then simply unavailable.
            warn!(%error, "cache warmth: the surface catalog does not load");
            None
        }
    }
}

fn prices() -> Option<&'static PriceTable> {
    match crate::budget::price_table() {
        Ok(table) => Some(table),
        Err(error) => {
            warn!(%error, "cache warmth: the price table does not load");
            None
        }
    }
}

/// The variables through which each agent is handed an API key.
fn api_key_variables(agent: AgentSoftware) -> &'static [&'static str] {
    match agent {
        AgentSoftware::Claude => &["ANTHROPIC_API_KEY"],
        AgentSoftware::Codex => &["OPENAI_API_KEY"],
        AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        AgentSoftware::Grok => &["XAI_API_KEY"],
        _ => &[],
    }
}

/// Clears a session's `hydrating` mark when dropped while armed: the caller
/// that set it went away before handing its history to the worker, whose
/// install would otherwise clear it ([`CacheWarmthTracker::session_warmth`]).
struct HydratingMark<'a> {
    inner: &'a Inner,
    session_id: &'a str,
    armed: bool,
}

impl Drop for HydratingMark<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(tracked) = sessions.get_mut(self.session_id) {
                tracked.hydrating = false;
            }
        }
    }
}

impl CacheWarmthTracker {
    pub fn builder() -> CacheWarmthTrackerBuilder {
        CacheWarmthTrackerBuilder::default()
    }

    /// Watch `store`: every event it publishes reaches the tracker, and a
    /// session it has not seen yet is hydrated from the store's history.
    /// Returns whether the store supports observers.
    pub fn watch_store(&self, store: &Arc<dyn SessionStore>) -> bool {
        *self.inner.history.write().unwrap_or_else(|poison| poison.into_inner()) =
            Some(Arc::new(StoreHistory {
                store: Arc::downgrade(store),
                recordings_dir: self.inner.recordings_dir.clone(),
            }));
        store.add_event_observer(Arc::new(self.clone()) as Arc<dyn SessionEventObserver>)
    }

    /// Hydrate sessions through `source` instead of a store.
    pub fn set_history_source(&self, source: Arc<dyn SessionHistorySource>) {
        *self.inner.history.write().unwrap_or_else(|poison| poison.into_inner()) = Some(source);
    }

    /// Replace the clock (the server's injectable clock: tests install a
    /// [`ManualWarmthClock`] before driving a session).
    pub fn use_clock(&self, clock: Arc<dyn WarmthClock>) {
        *self.inner.clock.write().unwrap_or_else(|poison| poison.into_inner()) = clock;
        self.send(Command::Rescan);
    }

    /// The clock in use.
    pub fn clock(&self) -> Arc<dyn WarmthClock> {
        self.inner.clock.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// Every later `cache_warmth` update, of every session.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionCacheWarmthEvent> {
        self.inner.updates.subscribe()
    }

    /// An account's plan state may have changed: re-read it for the sessions
    /// on it (`None` matches any) and recompute their estimates.
    pub fn plan_state_changed(&self, org_id: Option<&str>, account_id: Option<&str>) {
        self.send(Command::PlanChanged {
            org_id: org_id.map(str::to_string),
            account_id: account_id.map(str::to_string),
        });
    }

    /// The session's estimate now, for a list or detail response. A session
    /// the tracker has not hydrated is installed from `history` first.
    /// `None` when nothing was observed to estimate from, and while another
    /// caller's hydration of the session is under way: one history is read
    /// per session at a time. Before, every caller that found the session not
    /// hydrated read the whole history itself; for a recording of 913 MB on
    /// bare-001 (AH-MEM-CAP, 2026-11-25) the decodes ran side by side, about
    /// 2 GB each, every one kept by the allocator of the thread that ran it.
    pub async fn session_warmth<F, Fut>(
        &self,
        session: &Session,
        history: F,
    ) -> Option<SessionCacheWarmth>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Vec<SessionEvent>>,
    {
        self.session_warmth_reduced(session, || async {
            WarmthHistory::of_events(&history().await)
        })
        .await
    }

    /// [`Self::session_warmth`] from a history the caller reduced as it read
    /// it ([`WarmthHistory`], HF-warmth-stream): the server's own session
    /// detail reads only the estimate's inputs, never the whole history.
    pub async fn session_warmth_reduced<F, Fut>(
        &self,
        session: &Session,
        history: F,
    ) -> Option<SessionCacheWarmth>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = WarmthHistory>,
    {
        self.ensure_worker();
        let generation = {
            let mut sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let tracked = sessions.entry(session.id.clone()).or_default();
            if tracked.hydrated {
                return self.inner.current(tracked);
            }
            if tracked.hydrating {
                return None;
            }
            tracked.hydrating = true;
            tracked.live_events
        };
        // A caller dropped before its history reaches the worker (a client
        // that went away) leaves the session to the next caller.
        let mut mark = HydratingMark {
            inner: &self.inner,
            session_id: &session.id,
            armed: true,
        };
        // Cold by age: installed without a history read (HF-warmth; an open
        // session by its last activity, HF-cold-open).
        let (history, permit) =
            if cold_by_age_now(self.inner.activity.as_ref(), session, self.inner.now()).await {
                self.inner.cold_installs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (WarmthHistory::default(), None)
            } else {
                // One of the bound's reads (HF-hydrate-bound), held until the
                // worker applied the install (A1), not while this caller waits for
                // its answer after that.
                let permit = self.inner.gates.permit(&session.id).await;
                (history().await, permit)
            };
        mark.armed = false;
        let (reply, answer) = oneshot::channel();
        self.inner.install_queue.queued(history.inputs.len());
        self.send(Command::Install {
            session_id: session.id.clone(),
            session: Some(Box::new(session.clone())),
            history,
            generation,
            attempt: 0,
            reply: Some(reply),
            permit,
        });
        answer.await.ok().flatten()
    }

    /// The session's estimate now if the tracker has hydrated it; otherwise
    /// `None` at once, with the session's hydration queued in the background
    /// (once: a read that finds it queued or under way queues nothing), so a
    /// later read carries the estimate. For a reader that must not wait for a
    /// session's history to be read: the inbox
    /// (`specs/Session-Activity-States.md` § The wait state is kept per
    /// session, amendment 7; `specs/REST-Service/API.md` § Inbox,
    /// `cacheWarmth`).
    pub fn warmth_or_queue_hydration(&self, session_id: &str) -> Option<SessionCacheWarmth> {
        self.ensure_worker();
        let generation = {
            let mut sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let tracked = sessions.entry(session_id.to_string()).or_default();
            if tracked.hydrated {
                return self.inner.current(tracked);
            }
            if tracked.hydrating {
                return None;
            }
            tracked.hydrating = true;
            tracked.live_events
        };
        self.inner.queued_hydrations.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.send(Command::HydrateById {
            session_id: session_id.to_string(),
            generation,
        });
        None
    }

    /// The session's estimate now if the tracker has hydrated it
    /// (`Some(estimate)`); `None` for a session it has not hydrated. Reads no
    /// history and queues nothing.
    pub fn hydrated_warmth(&self, session_id: &str) -> Option<Option<SessionCacheWarmth>> {
        let mut sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let tracked = sessions.get_mut(session_id).filter(|tracked| tracked.hydrated)?;
        Some(self.inner.current(tracked))
    }

    /// How many hydrations [`Self::warmth_or_queue_hydration`] queued so far:
    /// each reads the session's history once, in the background.
    pub fn queued_hydrations(&self) -> u64 {
        self.inner.queued_hydrations.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The requests the tracker holds for `session_id` (`None`: not
    /// tracked).
    #[cfg(test)]
    pub(crate) fn tracked_requests(&self, session_id: &str) -> Option<usize> {
        let sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.get(session_id).map(|tracked| tracked.observations.requests.len())
    }

    /// How many sessions, and requests over all of them, the tracker holds.
    #[cfg(test)]
    pub(crate) fn tracked_totals(&self) -> (usize, usize) {
        let sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let requests = sessions.values().map(|tracked| tracked.observations.requests.len()).sum();
        (sessions.len(), requests)
    }

    /// Whether `session_id`'s entry is a cold tombstone with no heap of its
    /// own (every `String` and `Vec` of it empty, capacity included).
    #[cfg(test)]
    pub(crate) fn is_heap_free_tombstone(&self, session_id: &str) -> bool {
        let sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.get(session_id).is_some_and(|tracked| {
            tracked.tombstone
                && tracked.hydrated
                && tracked.observations.requests.capacity() == 0
                && tracked.observations.changes.capacity() == 0
                && tracked.model_selections.capacity() == 0
                && tracked.observations.agent_report.is_none()
                && tracked.capture_host.is_none()
                && tracked.account.is_none()
                && tracked.account_name.is_none()
                && tracked.account_resolved.is_none()
                && tracked.published.is_none()
                && tracked.profile.org_id.capacity() == 0
                && tracked.profile.agent_version.is_none()
                && tracked.profile.model.is_none()
                && tracked.profile.configured_host.is_none()
        })
    }

    /// The byte size of one tracked entry's value without heap: a cold
    /// tombstone's whole cost besides its key.
    #[cfg(test)]
    pub(crate) fn tombstone_size() -> usize {
        std::mem::size_of::<TrackedSession>()
    }

    /// How many sessions were answered cold by age without a history read:
    /// installed empty (HF-warmth) or, listed, not tracked at all (HF-warmth2).
    pub fn cold_installs(&self) -> u64 {
        self.inner.cold_installs.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The installs waiting for the worker and the history events they hold
    /// (HF-hydrate-bound).
    pub fn install_queue(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::SeqCst;
        (
            self.inner.install_queue.depth.load(SeqCst),
            self.inner.install_queue.events.load(SeqCst),
        )
    }

    /// How many trims were due but skipped under the resident-memory
    /// threshold (HF-hydrate-bound v5).
    pub fn allocator_trims_skipped(&self) -> u64 {
        self.inner.trims_skipped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many times an install trimmed the allocator (HF-hydrate-bound).
    pub fn allocator_trims(&self) -> u64 {
        self.inner.allocator_trims.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Attach to each of `sessions` the estimate the tracker already holds,
    /// without waiting for any history (`specs/Inbox-Prioritization.md`
    /// § "Where it lives"): the session list's path.
    ///
    /// A session the tracker has not rebuilt yet is left without
    /// `cacheWarmth` and rebuilt in the background, at most
    /// [`LISTED_HYDRATIONS_AT_ONCE`] at a time; a later read shows its
    /// estimate and its `cache_warmth` SSE frame announces it. Waiting here
    /// instead made a page cost one whole-history read per session, one
    /// after another, on every page the server had not served since it
    /// started.
    ///
    /// `rebuild_missing` is `false` for a request of the whole table
    /// (`perPage=0`): a request for every session must not queue a rebuild
    /// of every history in the store.
    pub fn attach_held(&self, sessions: &mut [Session], rebuild_missing: bool) {
        self.ensure_worker();
        // With no history source a rebuild could only install an empty
        // history and mark the session rebuilt for good.
        let rebuild_missing = rebuild_missing
            && self.inner.history.read().unwrap_or_else(|p| p.into_inner()).is_some();
        let mut rebuild = Vec::new();
        {
            let mut tracked_sessions =
                self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let now = self.inner.now();
            for session in sessions.iter_mut() {
                let building = tracked_sessions
                    .get(&session.id)
                    .is_some_and(|tracked| tracked.hydrated || tracked.hydrating);
                // Cold by age by its row (HF-warmth): not tracked at all, no
                // read (HF-warmth2: an entry per ended session listed would
                // be the next slow growth; the row says it again next time).
                if !building && cold_by_age(session, now) {
                    tracked_sessions.remove(&session.id);
                    self.inner.cold_installs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    session.activity.cache_warmth = None;
                    continue;
                }
                if !building && !rebuild_missing {
                    session.activity.cache_warmth = None;
                    continue;
                }
                let tracked = tracked_sessions.entry(session.id.clone()).or_default();
                session.activity.cache_warmth = if tracked.hydrated {
                    self.inner.current(tracked)
                } else {
                    if !tracked.hydrating {
                        tracked.hydrating = true;
                        tracked.queued_by_list = true;
                        rebuild.push(Box::new(session.clone()));
                    }
                    None
                };
            }
        }
        for session in rebuild {
            self.send(Command::Hydrate { session });
        }
    }

    /// The full estimate of a session the tracker holds, stake included, at
    /// the clock's now: for in-process consumers that rank by the stake (the
    /// inbox selector) and never for a response. `None` for a session it has
    /// not hydrated or has nothing to estimate from.
    pub fn estimate(&self, session_id: &str) -> Option<CacheWarmth> {
        let mut sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let tracked = sessions.get_mut(session_id).filter(|tracked| tracked.hydrated)?;
        let now = self.inner.now();
        self.inner.estimate(tracked, now)
    }

    /// The session's pending wake-up, if any (exactly one per session).
    pub fn scheduled_wake_up(&self, session_id: &str) -> Option<DateTime<Utc>> {
        let sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.get(session_id).and_then(|tracked| tracked.wake_at)
    }

    /// Every session's pending wake-up, for inspection.
    pub fn scheduled_wake_ups(&self) -> Vec<(String, DateTime<Utc>)> {
        let sessions = self.inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let mut wake_ups: Vec<_> = sessions
            .iter()
            .filter_map(|(id, tracked)| tracked.wake_at.map(|at| (id.clone(), at)))
            .collect();
        wake_ups.sort();
        wake_ups
    }

    /// Resolve once every change sent before has been applied, background
    /// hydrations included (tests use it instead of sleeping): a session a
    /// live event or the inbox queued for hydration is hydrated once this
    /// returns.
    pub async fn settled(&self) {
        loop {
            self.ensure_worker();
            let (done, wait) = oneshot::channel();
            self.send(Command::Barrier(done));
            let _ = wait.await;
            if self.inner.hydrations_in_flight.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                return;
            }
            // A hydration still reads its history; its install follows.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    fn send(&self, command: Command) {
        self.ensure_worker();
        // The receiver lives as long as `inner`; a send fails only while the
        // tracker is being dropped.
        let _ = self.inner.commands.send(command);
    }

    /// Start the worker once, inside the current tokio runtime. Outside one
    /// (a synchronous caller) the commands wait for the first async use.
    fn ensure_worker(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let pending = self.inner.pending.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(pending) = pending {
            let worker = Worker {
                inner: Arc::downgrade(&self.inner),
                commands: self.inner.commands.clone(),
            };
            let plan_changes = pending.plan_changes.map(|changes| changes.subscribe());
            runtime.spawn(worker.run(pending.receiver, plan_changes));
        }
    }
}

impl SessionEventObserver for CacheWarmthTracker {
    fn observe(&self, session_id: &str, event: &SessionEvent) {
        if is_relevant(event) {
            self.send(Command::Event {
                session_id: session_id.to_string(),
                event: Box::new(event.clone()),
            });
        }
    }
}

impl Inner {
    fn now(&self) -> DateTime<Utc> {
        self.clock.read().unwrap_or_else(|poison| poison.into_inner()).now()
    }

    fn org_samples(&self, org_id: &str) -> Vec<GapSample> {
        let samples = self.samples.lock().unwrap_or_else(|p| p.into_inner());
        samples
            .get(org_id)
            .map(|org| org.samples.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Keep `sample` in memory (evicting the oldest past the cap); returns
    /// whether it is new.
    fn remember_sample(&self, org_id: &str, row: &ah_local_db::CacheGapSampleRow) -> bool {
        let mut samples = self.samples.lock().unwrap_or_else(|p| p.into_inner());
        let org = samples.entry(org_id.to_string()).or_default();
        let key = (row.request_at_ms, row.session_id.clone());
        if org.samples.contains_key(&key) {
            return false;
        }
        org.samples.insert(
            key,
            GapSample {
                surface: ah_llm_cost::SurfaceId(row.surface.clone()),
                model: row.model.clone(),
                gap_secs: row.gap_secs,
                hit: row.hit,
            },
        );
        while org.samples.len() > MAX_GAP_SAMPLES_PER_ORG {
            org.samples.pop_first();
        }
        true
    }

    /// The auth mode the session runs with: its own API endpoint, else its
    /// account's mode, else an API key the server hands the agent.
    fn auth_of(&self, tracked: &TrackedSession) -> Option<AuthMode> {
        if tracked.profile.explicit_api_endpoint {
            return Some(AuthMode::ApiKey);
        }
        if let Some(mode) = tracked.account_auth {
            return Some(mode);
        }
        let agent = tracked.profile.agent?;
        api_key_variables(agent)
            .iter()
            .any(|key| self.agent_env_keys.contains(*key))
            .then_some(AuthMode::ApiKey)
    }

    /// The estimate of `tracked` at `now`, `None` without material.
    fn estimate(&self, tracked: &mut TrackedSession, now: DateTime<Utc>) -> Option<CacheWarmth> {
        // Cold by age (HF-warmth2): its observations can only say cold; they
        // are dropped at the first read after the hour (the sweep drops the
        // rest).
        if tracked.cold_at(now) {
            tracked.make_tombstone();
        }
        if !tracked.has_material() {
            return None;
        }
        let (catalog, prices) = (catalog()?, prices()?);
        tracked.observations.context = SessionContext {
            host: tracked
                .capture_host
                .clone()
                .or_else(|| tracked.profile.configured_host.clone())
                .unwrap_or_default(),
            agent: tracked.profile.agent,
            agent_version: tracked.profile.agent_version.clone(),
            auth: self.auth_of(tracked),
            plan: None,
            plan_state: tracked.plan_state,
        };
        tracked.observations.activity = tracked
            .activity_at
            .and_then(|at| tracked.model_at(at).map(|model| ActivityAnchor { at, model }));
        // Each selection is a change of the model the next turn uses, which
        // makes a cache stored on another model cold
        // (`specs/Inbox-Prioritization.md` § Invalidation); one of the model
        // already in use changes nothing.
        tracked.observations.changes = tracked
            .model_selections
            .iter()
            .map(|(at, model)| SessionChange {
                at: *at,
                kind: SessionChangeKind::Model(model.clone()),
            })
            .collect();
        tracked.observations.gap_samples = self.org_samples(&tracked.profile.org_id);
        tracked.observations.reach_margin = self.reach_margin;
        Some(ah_llm_cost::warmth(
            &tracked.observations,
            catalog,
            prices,
            now,
        ))
    }

    /// The client shape of the estimate now.
    fn current(&self, tracked: &mut TrackedSession) -> Option<SessionCacheWarmth> {
        let now = self.now();
        self.estimate(tracked, now).map(|estimate| public_warmth(&estimate))
    }

    /// Recompute, broadcast when the state or deadline changed, and keep the
    /// one pending wake-up at the next transition.
    fn recompute_and_publish(&self, session_id: &str, tracked: &mut TrackedSession) {
        let now = self.now();
        let Some(estimate) = self.estimate(tracked, now) else {
            tracked.wake_at = None;
            return;
        };
        // The wake-up is set before the update goes out, so a subscriber that
        // reacts to the update sees the schedule that goes with it.
        tracked.wake_at = next_transition(&estimate, self.reach_margin);
        let public = public_warmth(&estimate);
        let changed = tracked.published.as_ref().is_none_or(|published| {
            published.state != public.state || published.deadline != public.deadline
        });
        if changed {
            tracked.published = Some(public.clone());
            let _ = self.updates.send(SessionCacheWarmthEvent {
                session_id: session_id.to_string(),
                cache_warmth: public,
            });
        }
    }

    /// Apply one event to `tracked`; returns the sample it produced.
    fn apply(
        &self,
        session_id: &str,
        tracked: &mut TrackedSession,
        event: &SessionEvent,
    ) -> Option<NewSample> {
        #[cfg(test)]
        FOLD_STEPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let input = warmth_input(event)?;
        self.apply_input(session_id, tracked, &input)
    }

    /// [`Self::apply`] for what the estimate reads of one event
    /// ([`warmth_input`]): a history reduced to its inputs as it is read
    /// (HF-warmth-stream) folds to the same estimate and gap samples as the
    /// whole history.
    fn apply_input(
        &self,
        session_id: &str,
        tracked: &mut TrackedSession,
        input: &WarmthInput,
    ) -> Option<NewSample> {
        let request = match input {
            WarmthInput::Activity(at) => {
                let at = *at;
                tracked.activity_at = Some(tracked.activity_at.map_or(at, |last| last.max(at)));
                return None;
            }
            WarmthInput::Model(at, model) => {
                tracked.select_model(*at, model.clone());
                return None;
            }
            WarmthInput::CacheReport(report) => {
                // The latest report stands; one replayed out of order does not
                // replace a newer one.
                let newer = tracked
                    .observations
                    .agent_report
                    .as_ref()
                    .is_none_or(|last| report.reported_at >= last.reported_at);
                if newer {
                    tracked.observations.agent_report = Some(report.clone());
                }
                return None;
            }
            WarmthInput::Request(request) => request,
        };
        let started_at = request.started_at;
        if let Some(host) = &request.provider_host {
            tracked.capture_host = Some(host.clone());
        }
        if let Some(name) = request.account.clone() {
            let id = match (name.contains(':'), tracked.profile.agent) {
                (false, Some(agent)) => ah_account_limits::account_id(agent, &name),
                _ => name.clone(),
            };
            tracked.account_name =
                Some(name.split_once(':').map_or(name.clone(), |(_, n)| n.to_string()));
            tracked.account = Some(id);
        }
        let observed = ObservedRequest {
            started_at,
            is_session_tied: request.is_session_tied,
            model: request.model.clone(),
            observation: request.observation.clone(),
            usage: request.usage,
            shape: Default::default(),
            agent_version: None,
        };
        let previous = tracked
            .observations
            .requests
            .iter()
            .rev()
            .find(|request| request.is_session_tied)
            .cloned();
        let tied = observed.is_session_tied;
        tracked.observations.requests.push(observed.clone());
        if tracked.observations.requests.len() > MAX_REQUESTS_PER_SESSION {
            let excess = tracked.observations.requests.len() - MAX_REQUESTS_PER_SESSION;
            tracked.observations.requests.drain(..excess);
        }
        if !tied {
            return None;
        }
        self.gap_sample(session_id, tracked, previous.as_ref(), &observed)
    }

    /// The learned-lifetime sample `request` gives after `previous`: only on
    /// a `learned` surface, and only once the session's prompts have shown
    /// they are cached at all, by this request's read or by an earlier
    /// request's billed read or write. A miss on a prompt the provider never
    /// caches (one below its cacheable minimum) says nothing of the lifetime.
    /// An implicit cache bills no write, so the session's first hit is what
    /// shows it.
    fn gap_sample(
        &self,
        session_id: &str,
        tracked: &mut TrackedSession,
        previous: Option<&ObservedRequest>,
        request: &ObservedRequest,
    ) -> Option<NewSample> {
        let previous = previous?;
        let earlier = &tracked.observations.requests;
        let session_caches = request.usage.cache_read > 0
            || earlier.iter().any(|earlier| {
                earlier.is_session_tied
                    && earlier.started_at < request.started_at
                    && (earlier.usage.cache_read > 0 || earlier.usage.cache_write() > 0)
            });
        if !session_caches {
            return None;
        }
        let gap = (request.started_at - previous.started_at).num_seconds();
        let gap_secs = u64::try_from(gap).ok()?;
        let surface = self.estimate(tracked, request.started_at)?.surface?;
        let row = catalog()?.row(surface.as_str())?;
        if row.timer_class != TimerClass::Learned {
            return None;
        }
        Some(NewSample {
            org_id: tracked.profile.org_id.clone(),
            row: ah_local_db::CacheGapSampleRow {
                session_id: session_id.to_string(),
                request_at_ms: request.started_at.timestamp_millis(),
                surface: surface.as_str().to_string(),
                model: request.model.clone(),
                gap_secs,
                hit: request.usage.cache_read > 0,
            },
        })
    }
}

// ---------------------------------------------------------------------------
// The worker

struct Worker {
    inner: Weak<Inner>,
    commands: mpsc::UnboundedSender<Command>,
}

impl Worker {
    async fn run(
        self,
        mut receiver: mpsc::UnboundedReceiver<Command>,
        mut plan_changes: Option<broadcast::Receiver<ah_local_db::AccountLimitChange>>,
    ) {
        loop {
            let Some(inner) = self.inner.upgrade() else {
                return;
            };
            let clock = inner.clock.read().unwrap_or_else(|p| p.into_inner()).clone();
            let next_sweep =
                *inner.next_sweep.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(
                    || inner.now() + ChronoDuration::seconds(SWEEP_INTERVAL_SECS),
                );
            let next_wake = {
                let sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
                sessions
                    .values()
                    .filter_map(|tracked| tracked.wake_at)
                    .chain([next_sweep])
                    .min()
            };
            // Do not keep the tracker alive while waiting.
            drop(inner);
            let wake = async {
                match next_wake {
                    Some(at) => clock.sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let plan_change = async {
                match plan_changes.as_mut() {
                    Some(changes) => changes.recv().await.map(Some),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                command = receiver.recv() => {
                    let Some(command) = command else { return };
                    // HHP-M1: each command is timed as `cache_warmth`.
                    ah_hub_metrics::time_job(ah_hub_metrics::Job::CacheWarmth, self.handle(command)).await;
                }
                change = plan_change => match change {
                    Ok(Some(change)) => {
                        self.plan_changed(change.org_id, change.account_id).await;
                    }
                    Ok(None) => {}
                    // A lagged receiver missed some: re-read all of them.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        self.plan_changed(None, None).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => plan_changes = None,
                },
                () = wake => self.fire_due(),
            }
        }
    }

    async fn handle(&self, command: Command) {
        match command {
            Command::Event { session_id, event } => self.live_event(session_id, *event).await,
            Command::Install {
                session_id,
                session,
                history,
                generation,
                attempt,
                reply,
                permit,
            } => {
                // A background hydration's install (it has no reply): no
                // longer in flight once applied, a retry it spawns counted
                // again.
                let background = reply.is_none();
                if let Some(inner) = self.inner.upgrade() {
                    inner.install_queue.taken(history.inputs.len());
                    if background {
                        inner
                            .hydrations_in_flight
                            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                self.install(session_id, session, history, generation, attempt, reply).await;
                // Only now may another whole history be read (A1).
                drop(permit);
            }
            Command::HydrateById {
                session_id,
                generation,
            } => {
                if let Some(inner) = self.inner.upgrade() {
                    // A read's hydration: a session cold by age is installed
                    // without a history read (HF-warmth).
                    self.spawn_known_hydration_unless_cold(&inner, session_id, generation);
                }
            }
            Command::Hydrate { session } => self.hydrate_listed(session),
            Command::PlanChanged { org_id, account_id } => {
                self.plan_changed(org_id, account_id).await;
            }
            Command::Rescan => self.fire_due(),
            Command::Barrier(done) => {
                let _ = done.send(());
            }
        }
    }

    /// Recompute every session whose wake-up is due.
    fn fire_due(&self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let now = inner.now();
        let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        for (session_id, tracked) in sessions.iter_mut() {
            if tracked.wake_at.is_some_and(|at| at <= now) {
                inner.recompute_and_publish(session_id, tracked);
            }
        }
        let sweep = {
            let mut next = inner.next_sweep.lock().unwrap_or_else(|p| p.into_inner());
            let due = next.is_none_or(|at| at <= now);
            if due {
                *next = Some(now + ChronoDuration::seconds(SWEEP_INTERVAL_SECS));
            }
            due
        };
        if sweep {
            sweep_sessions(&mut sessions, now);
        }
    }

    async fn live_event(&self, session_id: String, event: SessionEvent) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut rewarm = None;
        let (sample, needs_hydration) = {
            let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let tracked = sessions.entry(session_id.clone()).or_default();
            tracked.live_events += 1;
            if tracked.tombstone {
                // A cold tombstone (HF-warmth2) warms again from its record
                // and this event; its history, older than any cache
                // lifetime, is not read.
                tracked.hydrated = false;
                tracked.tombstone = false;
                tracked.hydrating = true;
                rewarm = Some(tracked.live_events);
                (None, None)
            } else if tracked.hydrated {
                let sample = inner.apply(&session_id, tracked, &event);
                (sample, None)
            } else if tracked.hydrating && !tracked.queued_by_list {
                (None, None)
            } else {
                // A session a list queued is rebuilt now, outside the
                // list's queue, which then skips it.
                tracked.hydrating = true;
                tracked.queued_by_list = false;
                (None, Some(tracked.live_events))
            }
        };
        if let Some(generation) = needs_hydration {
            // The history the store already holds includes this event. An
            // event that is not activity (a status, an agent's cache report)
            // says nothing of the session being active: its record decides,
            // and a session cold by age is installed without a read
            // (HF-hydrate-bound A2). The sweep drops an ended session's
            // entry once cold, and each such event read its whole history
            // again.
            if is_progress(&event) {
                self.spawn_hydration(&inner, session_id, generation, 0);
            } else {
                self.spawn_known_hydration_unless_cold(&inner, session_id, generation);
            }
            return;
        }
        if let Some(generation) = rewarm {
            self.spawn_rewarm(&inner, session_id, generation, event);
            return;
        }
        if let Some(sample) = sample {
            self.keep_sample(&inner, sample);
        }
        // A request is when an account's plan state is most likely to have
        // moved: its response's limit headers were just recorded, by this
        // process or by the capture proxy's recorder (whose writes no
        // in-process notification announces).
        let refresh_plan = matches!(event, SessionEvent::LlmRequest(_));
        self.resolve_account(&inner, &session_id, refresh_plan).await;
        let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tracked) = sessions.get_mut(&session_id) {
            inner.recompute_and_publish(&session_id, tracked);
        }
    }

    /// Rebuild a session a list showed without its estimate
    /// ([`CacheWarmthTracker::attach_held`]), behind the list's permits.
    ///
    /// The generation is read once the permit is held, so live events that
    /// arrived while the session waited do not make the load stale; a
    /// session rebuilt meanwhile (a detail read, a live event that took the
    /// rebuild over) is skipped.
    fn hydrate_listed(&self, session: Box<Session>) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let gates = inner.gates.clone();
        let source = inner.history.read().unwrap_or_else(|p| p.into_inner()).clone();
        let commands = self.commands.clone();
        let queue = Arc::clone(&inner.install_queue);
        let weak = self.inner.clone();
        // In flight from now until its install is applied, as every
        // background hydration is: the install's handler counts it back
        // down, and `CacheWarmthTracker::settled` waits for none in flight.
        // A rebuild skipped below counts itself back down instead.
        inner.hydrations_in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            // The semaphore is never closed, so an error here cannot happen.
            let permit = gates.permit(&session.id).await;
            let generation = {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
                match sessions.get_mut(&session.id) {
                    Some(tracked) if !tracked.hydrated && tracked.queued_by_list => {
                        // Loading now: a live event no longer takes it over.
                        tracked.queued_by_list = false;
                        tracked.live_events
                    }
                    _ => {
                        inner
                            .hydrations_in_flight
                            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        return;
                    }
                }
            };
            // Cold by age by now (it waited for a permit): no read (HF-warmth;
            // an open session by its last activity, HF-cold-open).
            let cold = match weak.upgrade() {
                Some(inner) => {
                    let (activity, now) = (inner.activity.clone(), inner.now());
                    drop(inner);
                    let cold = cold_by_age_now(activity.as_ref(), &session, now).await;
                    if let Some(inner) = weak.upgrade().filter(|_| cold) {
                        inner.cold_installs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    cold
                }
                None => false,
            };
            let history = match source {
                Some(source) if !cold => source.warmth_history(&session.id).await,
                _ => WarmthHistory::default(),
            };
            queue.queued(history.inputs.len());
            let _ = commands.send(Command::Install {
                session_id: session.id.clone(),
                session: Some(session),
                history,
                generation,
                attempt: 0,
                reply: None,
                permit,
            });
        });
    }

    /// [`Self::spawn_hydration`] for a read that is not a live event (the
    /// inbox's): the session's record is read first, and a session cold by
    /// age ([`cold_by_age`]) is installed without reading its history.
    fn spawn_known_hydration_unless_cold(
        &self,
        inner: &Arc<Inner>,
        session_id: String,
        generation: u64,
    ) {
        let source = inner.history.read().unwrap_or_else(|p| p.into_inner()).clone();
        let commands = self.commands.clone();
        let queue = Arc::clone(&inner.install_queue);
        let weak = self.inner.clone();
        let gates = inner.gates.clone();
        inner.hydrations_in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            // One of HYDRATIONS_AT_ONCE reads (HF-hydrate-bound).
            let permit = gates.permit(&session_id).await;
            let (session, history) = match source {
                Some(source) => {
                    let session = source.session(&session_id).await.map(Box::new);
                    // An open session by its last activity too (HF-cold-open).
                    let known = weak.upgrade().map(|inner| (inner.activity.clone(), inner.now()));
                    let cold = match (session.as_deref(), known) {
                        (Some(session), Some((activity, now))) => {
                            cold_by_age_now(activity.as_ref(), session, now).await
                        }
                        _ => false,
                    };
                    if let Some(inner) = weak.upgrade().filter(|_| cold) {
                        inner.cold_installs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    let history = if cold {
                        WarmthHistory::default()
                    } else {
                        source.warmth_history(&session_id).await
                    };
                    (session, history)
                }
                None => (None, WarmthHistory::default()),
            };
            queue.queued(history.inputs.len());
            let _ = commands.send(Command::Install {
                session_id,
                session,
                history,
                generation,
                attempt: 0,
                reply: None,
                permit,
            });
        });
    }

    /// Warm a cold tombstone again (HF-warmth2): its record, and `event`
    /// as its whole history.
    fn spawn_rewarm(
        &self,
        inner: &Arc<Inner>,
        session_id: String,
        generation: u64,
        event: SessionEvent,
    ) {
        let source = inner.history.read().unwrap_or_else(|p| p.into_inner()).clone();
        let commands = self.commands.clone();
        let queue = Arc::clone(&inner.install_queue);
        inner.hydrations_in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            let session = match source {
                Some(source) => source.session(&session_id).await.map(Box::new),
                None => None,
            };
            // Queued and taken by the same count (the inputs).
            let history = WarmthHistory::of_events(std::slice::from_ref(&event));
            queue.queued(history.inputs.len());
            let _ = commands.send(Command::Install {
                session_id,
                session,
                history,
                generation,
                attempt: 0,
                reply: None,
                permit: None,
            });
        });
    }

    fn spawn_hydration(
        &self,
        inner: &Arc<Inner>,
        session_id: String,
        generation: u64,
        attempt: u32,
    ) {
        self.spawn_known_hydration(inner, session_id, None, generation, attempt);
    }

    /// Load the session's history, and its record unless `known` is given,
    /// and install them.
    fn spawn_known_hydration(
        &self,
        inner: &Arc<Inner>,
        session_id: String,
        known: Option<Box<Session>>,
        generation: u64,
        attempt: u32,
    ) {
        let source = inner.history.read().unwrap_or_else(|p| p.into_inner()).clone();
        let commands = self.commands.clone();
        let queue = Arc::clone(&inner.install_queue);
        let gates = inner.gates.clone();
        inner.hydrations_in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            // One of HYDRATIONS_AT_ONCE reads: a live event's and a retry's
            // too (HF-hydrate-bound).
            let permit = gates.permit(&session_id).await;
            let (session, history) = match source {
                Some(source) => {
                    let session = match known {
                        Some(session) => Some(session),
                        None => source.session(&session_id).await.map(Box::new),
                    };
                    (session, source.warmth_history(&session_id).await)
                }
                None => (known, WarmthHistory::default()),
            };
            queue.queued(history.inputs.len());
            let _ = commands.send(Command::Install {
                session_id,
                session,
                history,
                generation,
                attempt,
                reply: None,
                permit,
            });
        });
    }

    async fn install(
        &self,
        session_id: String,
        session: Option<Box<Session>>,
        history: WarmthHistory,
        generation: u64,
        attempt: u32,
        reply: Option<oneshot::Sender<Option<SessionCacheWarmth>>>,
    ) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let profile = match session.as_ref() {
            Some(session) => Some(SessionProfile::of(session)),
            None => {
                let source = inner.history.read().unwrap_or_else(|p| p.into_inner()).clone();
                match source {
                    Some(source) => {
                        source.session(&session_id).await.map(|s| SessionProfile::of(&s))
                    }
                    None => None,
                }
            }
        };
        if let Some(profile) = &profile {
            self.load_org_samples(&inner, &profile.org_id).await;
        }
        let mut samples = Vec::new();
        let retry = {
            let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let tracked = sessions.entry(session_id.clone()).or_default();
            if tracked.hydrated {
                let answer = inner.current(tracked);
                if let Some(reply) = reply {
                    let _ = reply.send(answer);
                }
                return;
            }
            let stale = tracked.live_events != generation;
            let mut rebuilt = TrackedSession {
                profile: profile.unwrap_or_default(),
                published: tracked.published.take(),
                live_events: tracked.live_events,
                // HF-warmth2: the sweep's age and whether to drop the entry.
                active_at: Some(
                    session.as_deref().and_then(last_activity).unwrap_or_else(|| inner.now()),
                ),
                ended: session.as_ref().is_some_and(|session| session.ended_at.is_some()),
                ..TrackedSession::default()
            };
            for input in &history.inputs {
                #[cfg(test)]
                FOLD_STEPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(sample) = inner.apply_input(&session_id, &mut rebuilt, input) {
                    samples.push(sample);
                }
            }
            if stale && attempt < MAX_INSTALL_RETRIES {
                // A live event arrived after this history was read: answer
                // from it, but load again before trusting it.
                let answer = inner.current(&mut rebuilt);
                if let Some(reply) = reply {
                    let _ = reply.send(answer);
                }
                tracked.published = rebuilt.published;
                tracked.hydrating = true;
                tracked.queued_by_list = false;
                Some(tracked.live_events)
            } else {
                rebuilt.hydrated = true;
                *tracked = rebuilt;
                if let Some(reply) = reply {
                    let _ = reply.send(inner.current(tracked));
                }
                None
            }
        };
        // No event read at all (not: none folded), as before HF-warmth-stream.
        let history_was_empty = history.events_read == 0;
        release_after_install(&inner, history);
        if let Some(generation) = retry {
            // Load again from the same record: one the store does not hold
            // (a listed connected-server session) keeps its profile.
            self.spawn_known_hydration(&inner, session_id, session, generation, attempt + 1);
            return;
        }
        for sample in samples {
            self.keep_sample(&inner, sample);
        }
        // A session installed cold by age (HF-warmth, no history read) has
        // nothing to estimate: its account is resolved on its first live
        // event, not here (a list of thousands of ended sessions reads no
        // plan state for them).
        let cold = history_was_empty
            && session.as_ref().is_some_and(|session| cold_by_age(session, inner.now()));
        if !cold {
            self.resolve_account(&inner, &session_id, true).await;
        }
        let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tracked) = sessions.get_mut(&session_id) {
            inner.recompute_and_publish(&session_id, tracked);
        }
    }

    /// Load the persisted samples of `org_id` once.
    async fn load_org_samples(&self, inner: &Arc<Inner>, org_id: &str) {
        let Some(store) = inner.sample_store.clone() else {
            return;
        };
        {
            let samples = inner.samples.lock().unwrap_or_else(|p| p.into_inner());
            if samples.get(org_id).is_some_and(|org| org.loaded) {
                return;
            }
        }
        match store.recent(org_id, MAX_GAP_SAMPLES_PER_ORG).await {
            Ok(rows) => {
                for row in &rows {
                    inner.remember_sample(org_id, row);
                }
                let mut samples = inner.samples.lock().unwrap_or_else(|p| p.into_inner());
                samples.entry(org_id.to_string()).or_default().loaded = true;
            }
            Err(error) => {
                // Retried on the next install of a session of the org.
                warn!(%error, "cache warmth: could not load the learned-lifetime samples");
            }
        }
    }

    /// Keep a new sample in memory and persist it (in the background: the
    /// fit does not wait for the database).
    fn keep_sample(&self, inner: &Arc<Inner>, sample: NewSample) {
        if !inner.remember_sample(&sample.org_id, &sample.row) {
            return;
        }
        if let Some(store) = inner.sample_store.clone() {
            tokio::spawn(async move {
                if let Err(error) = store.record(&sample.org_id, &sample.row).await {
                    warn!(%error, "cache warmth: could not persist a learned-lifetime sample");
                }
            });
        }
    }

    /// Resolve the auth mode of the session's account when the account is new
    /// to it, and its plan state then and whenever `refresh_plan`.
    async fn resolve_account(&self, inner: &Arc<Inner>, session_id: &str, refresh_plan: bool) {
        let pending = {
            let sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            sessions.get(session_id).and_then(|tracked| {
                let account = tracked.account.clone()?;
                let new_account = tracked.account_resolved.as_ref() != Some(&account);
                (new_account || refresh_plan).then(|| {
                    (
                        account,
                        new_account,
                        tracked.account_name.clone(),
                        tracked.profile.agent,
                        tracked.profile.org_id.clone(),
                    )
                })
            })
        };
        let Some((account, new_account, name, agent, org_id)) = pending else {
            return;
        };
        let auth = match (new_account, &inner.auth_modes, agent, name.as_deref()) {
            (true, Some(modes), Some(agent), Some(name)) => {
                Some(modes.auth_mode(&org_id, &account, agent, name).await)
            }
            (true, ..) => Some(None),
            (false, ..) => None,
        };
        let plan_state = match &inner.plan_states {
            Some(plan_states) => plan_states.plan_state(&org_id, &account, inner.now()).await,
            None => PlanState::Unknown,
        };
        let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tracked) = sessions.get_mut(session_id) {
            if tracked.account.as_ref() == Some(&account) {
                if let Some(auth) = auth {
                    tracked.account_auth = auth;
                }
                tracked.plan_state = plan_state;
                tracked.account_resolved = Some(account);
            }
        }
    }

    /// Re-read the plan state of the sessions on the changed account(s), and
    /// their auth mode while it is still unknown: an account's limits can
    /// reach the server after its first request (a remote proxy host pushes
    /// them on their own schedule), and they are what names its mode.
    async fn plan_changed(&self, org_id: Option<String>, account_id: Option<String>) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.plan_states.is_none() && inner.auth_modes.is_none() {
            return;
        }
        type Affected = (String, String, String, Option<(AgentSoftware, String)>);
        let affected: Vec<Affected> = {
            let sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            sessions
                .iter()
                .filter_map(|(id, tracked)| {
                    let account = tracked.account.clone()?;
                    let org_matches =
                        org_id.as_ref().is_none_or(|org| org == &tracked.profile.org_id);
                    let account_matches = account_id.as_ref().is_none_or(|a| a == &account);
                    let unknown_auth = match (tracked.account_auth, tracked.profile.agent) {
                        (None, Some(agent)) => {
                            tracked.account_name.clone().map(|name| (agent, name))
                        }
                        _ => None,
                    };
                    (tracked.hydrated && org_matches && account_matches).then(|| {
                        (
                            id.clone(),
                            tracked.profile.org_id.clone(),
                            account,
                            unknown_auth,
                        )
                    })
                })
                .collect()
        };
        for (session_id, org, account, unknown_auth) in affected {
            let plan_state = match &inner.plan_states {
                Some(plan_states) => {
                    Some(plan_states.plan_state(&org, &account, inner.now()).await)
                }
                None => None,
            };
            let auth = match (&inner.auth_modes, unknown_auth) {
                (Some(modes), Some((agent, name))) => {
                    modes.auth_mode(&org, &account, agent, &name).await
                }
                _ => None,
            };
            let mut sessions = inner.sessions.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(tracked) = sessions.get_mut(&session_id) {
                if tracked.account.as_ref() != Some(&account) {
                    continue;
                }
                let mut changed = false;
                if let Some(plan_state) = plan_state {
                    changed |= tracked.plan_state != plan_state;
                    tracked.plan_state = plan_state;
                }
                if auth.is_some() && tracked.account_auth.is_none() {
                    tracked.account_auth = auth;
                    changed = true;
                }
                if changed {
                    inner.recompute_and_publish(&session_id, tracked);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "cache_warmth_tests.rs"]
mod tests;
