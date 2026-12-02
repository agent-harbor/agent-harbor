// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server synchronization of a workstation daemon
//! (`specs/Account-Limits-Dashboard.md` § Multi-device synchronization;
//! milestone AL16 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A device daemon whose user configuration names a `sync-server` runs one
//! [`SyncWorker`]. Each round:
//!
//! 1. **Push.** This device's history rows numbered after the server's last
//!    acknowledgement (`account_limit_sync_cursors.last_acked_local_seq`), in
//!    `local_seq` order and batches of at most 500, to
//!    `POST /api/v1/account-limits/observations:batch`, with the raw
//!    observation time and the reset on this device's clock. The server
//!    corrects them by its estimate of this device's clock skew and
//!    acknowledges the batch with that estimate only after it is committed.
//! 2. **Apply the skew.** The device moves its own rows of the acknowledged
//!    batch, and those not pushed yet, to the acknowledged skew, and
//!    re-merges their windows
//!    (`ah_local_db::AccountLimitStore::apply_acknowledged_skew`), so it
//!    compares times on the server's clock as the server does. The store
//!    corrects every later observation of this device by the same skew when
//!    it records it.
//! 3. **Pull.** `GET /api/v1/account-limits/sync/windows?changed_since=<cursor>`
//!    returns the server's stored latest rows written since the cursor; every
//!    row another device observed is merged into this database by the merge
//!    key (`record_pulled_window`). The next cursor is the answer's `now_ms`
//!    less [`PULL_OVERLAP_MS`]: a row the server stamped before its read and
//!    committed after it is served again, and merging it twice is a no-op.
//!
//! Between the push and the pull (milestone AL39; spec § "Push: every
//! collection point to the hub"), the round sends what the hub's view needs
//! beside the windows, as the batch's optional members:
//!
//! * **`facts`**: this device's own credential facts the hub has not
//!   acknowledged (an executor sends these and nothing else);
//! * **`roster`**: the daemon's registry accounts, when they changed since the
//!   hub acknowledged them and at least every [`ROSTER_RESEND_PERIOD_MS`];
//! * **`device_status`**: its collector rows, in-flight refreshes and refresh
//!   records, when they changed, and every [`REFRESHING_RESTATE_PERIOD_MS`]
//!   while a refresh runs (the hub stops serving one not restated).
//!
//! The acknowledgement names the members the hub stored (`accepted`). A hub
//! that predates AL39 names none: the windows still synchronize, the state
//! says `connected` with the reason `hub_partial`, and the members are offered
//! again only after [`ROSTER_RESEND_PERIOD_MS`].
//!
//! **Push on write.** Besides the rounds, the worker is woken by every write
//! to the account-limit tables of its database (the store's change
//! notification, which also sees another process's writes within a second),
//! debounced by [`WRITE_DEBOUNCE`]. A wake-up pushes (windows, refreshed rows
//! and members) without pulling, so a reading recorded on this device reaches
//! the hub in about one round trip; the rounds stay the floor that retries
//! and pulls.
//!
//! A device that lost its database, or restored an older copy, numbers its
//! observations again from where that copy stopped, under numbers the server
//! already stores with other observations. The server refuses such a batch
//! with `409 local_seq_conflict` and its highest number for the device, and
//! the round renumbers the device's unacknowledged observations above it
//! (`renumber_own_observations`) and posts them again, so the device is never
//! stuck on a batch the server can never store.
//!
//! A failed round leaves the cursors where the last acknowledgement put them,
//! so the next one pushes from `last_acked_local_seq + 1` again and nothing is
//! lost or duplicated (a replayed observation id is stored once). Rounds run
//! every [`ROUND_PERIOD`] while the server answers, and after a failure
//! after an exponential backoff from [`INITIAL_BACKOFF`] to [`MAX_BACKOFF`].
//!
//! The worker publishes its state in a [`SyncStatusHandle`], which the REST
//! list (`sync_status`) and the SSE stream (`sync_status` events) serve:
//! `local` (no `sync-server`), `connecting`, `connected` with the last sync,
//! or `unreachable` since the first failure. While unreachable the daemon
//! keeps recording and lists its own rows merged with the rows it last
//! pulled, each with the device that observed it.
//!
//! The transport is a trait ([`SyncTransport`]) so that the daemon supplies
//! its server credential (`ah-cli`'s `server_access::resolve_server_access`)
//! and the crate needs no client of its own.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowStatus, WindowValues,
};
use ah_local_db::{AccountLimitStore, LimitObservationRow, SyncCursorRow};
use ah_rest_api_contract::{
    ACCOUNT_LIMIT_FACTS_MAX_BATCH, ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH, AccountCredentialFactor,
    AccountCredentialFactsUpload, AccountLimitObservationUpload, AccountLimitObservationsAck,
    AccountLimitObservationsBatch, AccountLimitSyncWindow, AccountLimitsDeviceCollector,
    AccountLimitsDeviceRefreshRecord, AccountLimitsDeviceRefreshing, AccountLimitsDeviceStatus,
    AccountLimitsRoster, AccountLimitsRosterAccount, AccountLimitsSyncStatus,
    AccountLimitsSyncWindows,
};
use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::{Notify, broadcast, oneshot, watch};

/// The pause between two rounds while the server answers. A pull every few
/// seconds keeps another device's reading on this dashboard within a round,
/// and an idle round is two small requests.
pub const ROUND_PERIOD: Duration = Duration::from_secs(5);

/// The first wait after a failed round.
pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// The longest wait between two attempts while the server fails.
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How far before the previous answer's `now_ms` the next pull starts: a row
/// the server stamped before it read the rows but committed after is served
/// again, since a writer stamps `updated_at_ms` before it commits.
pub const PULL_OVERLAP_MS: i64 = 60_000;

/// How often an unchanged `connected` state is re-announced on the SSE
/// stream, so a client's "last sync N s ago" stays near the truth without a
/// re-read.
pub const STATUS_ANNOUNCE_PERIOD_MS: i64 = 30_000;

/// The longest a hub goes without this device's roster (milestone AL39:
/// "at least every 10 minutes"), and how long a device waits before offering
/// its members again to a hub that did not store them (`hub_partial`).
pub const ROSTER_RESEND_PERIOD_MS: i64 = 10 * 60_000;

/// How often a device restates its status while a refresh runs (milestone
/// AL39): well within the two minutes after which a hub stops serving an
/// in-flight refresh that was not restated
/// (`ah_local_db::REFRESHING_RESTATE_MS`).
pub const REFRESHING_RESTATE_PERIOD_MS: i64 = 30_000;

/// How long the worker waits after a write wakes it before it pushes
/// (milestone AL39), so a burst of writes (a refresh's several windows) is
/// pushed together.
pub const WRITE_DEBOUNCE: Duration = Duration::from_millis(250);

/// [`AccountLimitsSyncStatus::reason`] of a connected device whose hub stores
/// its windows but none of its facts, roster or status (milestone AL39).
pub const HUB_PARTIAL_REASON: &str = "hub_partial";

/// The pause between two rounds: [`ROUND_PERIOD`], or in a `test-support`
/// build the period the test chose
/// (`ah_account_limits::sync_test_support::ROUND_PERIOD_OVERRIDE_ENV`).
pub fn round_period() -> Duration {
    ah_account_limits::sync_test_support::round_period_override_ms()
        .map_or(ROUND_PERIOD, Duration::from_millis)
}

/// The pause between two rounds while the hub's event stream is live
/// ([`HubWake`]): the floor that retries and catches up what an event could
/// not carry, a pull of the stored rows (a window the hub retired, the
/// stamp the cursor needs). An event wakes a pull at once, so the rounds
/// stop being the way another device's reading arrives.
pub const BACKSTOP_PERIOD: Duration = Duration::from_secs(60);

/// What the hub's event stream tells the sync worker. The stream is the
/// daemon's own, shared with its relay (one connection to the hub, however
/// many readers): the daemon turns its frames into these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubWakeItem {
    /// The stream is served by the hub (a first frame, or again after an
    /// outage): the worker pulls once, since events may have been missed
    /// while it was not, and rounds slow to [`HubWake::backstop`].
    Live,
    /// The hub does not serve the stream (version skew, an outage, a local
    /// fallback): the worker is back on [`round_period`] rounds.
    Lost,
    /// The hub says a window changed (`window_updated`). The event carries
    /// the window as rendered at its time, not the stored row (no
    /// observation id, device, source or stamp), so it wakes one debounced
    /// pull rather than being merged.
    Changed,
}

/// The hub's event stream as a wake source for the sync worker
/// ([`spawn_sync_worker_with_hub_events`]).
pub struct HubWake {
    /// The stream.
    pub events: futures::stream::BoxStream<'static, HubWakeItem>,
    /// The pause between rounds while it is live ([`BACKSTOP_PERIOD`]).
    pub backstop: Duration,
}

impl HubWake {
    /// A wake source over `events` with the default backstop.
    pub fn new(events: futures::stream::BoxStream<'static, HubWakeItem>) -> Self {
        Self {
            events,
            backstop: BACKSTOP_PERIOD,
        }
    }
}

/// The state values of [`AccountLimitsSyncStatus::state`].
pub mod state {
    /// No `sync-server`: this device's data only.
    pub const LOCAL: &str = "local";
    /// A server is configured; no exchange has completed yet.
    pub const CONNECTING: &str = "connecting";
    /// The last exchange succeeded.
    pub const CONNECTED: &str = "connected";
    /// The server has failed since `unreachable_since_ms`.
    pub const UNREACHABLE: &str = "unreachable";
}

/// Why a round failed, in the fixed vocabulary of
/// [`AccountLimitsSyncStatus::reason`]. Never the server's response text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// The server could not be reached (connection refused or reset, a
    /// timeout).
    Unreachable,
    /// The server answered with an error status.
    Refused {
        /// The HTTP status.
        status: u16,
        /// The server refused the device's identity
        /// (`device_identity_required`, `device_bound_elsewhere`,
        /// `client_bound_to_another_device`).
        device_identity: bool,
    },
    /// The configured name is not a `[servers.<name>]` catalog entry, or its
    /// credential could not be set up.
    NotConfigured,
    /// This device's database failed; the round stops where it was.
    Local(String),
    /// The server already stores other observations of this device under
    /// the batch's `local_seq` numbers (`409 local_seq_conflict`: this
    /// device lost or restored its database). The round renumbers the
    /// device's unacknowledged observations above `resume_after_seq` and
    /// posts them again.
    SequenceTaken {
        /// The server's highest `local_seq` of this device.
        resume_after_seq: i64,
    },
}

/// How often one round renumbers before it gives up: once is always enough
/// against a server that answers as specified (every new number is above
/// the server's), so a second conflict means a server this device does not
/// understand.
const MAX_RENUMBERS_PER_ROUND: usize = 2;

impl SyncError {
    /// The reason code served in [`AccountLimitsSyncStatus::reason`].
    pub fn reason(&self) -> &'static str {
        match self {
            SyncError::Unreachable => "unreachable",
            SyncError::Refused {
                device_identity: true,
                ..
            } => "device_identity_required",
            SyncError::Refused { .. } | SyncError::SequenceTaken { .. } => "refused",
            SyncError::NotConfigured => "not_configured",
            SyncError::Local(_) => "local_store",
        }
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::Refused { status, .. } => write!(f, "refused with HTTP {status}"),
            SyncError::Local(detail) => write!(f, "local store: {detail}"),
            other => f.write_str(other.reason()),
        }
    }
}

impl From<ah_local_db::Error> for SyncError {
    fn from(error: ah_local_db::Error) -> Self {
        SyncError::Local(error.to_string())
    }
}

/// The two calls a device makes to its server.
#[async_trait]
pub trait SyncTransport: Send + Sync {
    /// `POST /api/v1/account-limits/observations:batch`, naming `device_id`
    /// in the `X-AH-Device-Id` header.
    async fn post_batch(
        &self,
        device_id: &str,
        batch: &AccountLimitObservationsBatch,
    ) -> Result<AccountLimitObservationsAck, SyncError>;

    /// `GET /api/v1/account-limits/sync/windows?changed_since=…`.
    async fn pull(&self, changed_since: Option<i64>)
    -> Result<AccountLimitsSyncWindows, SyncError>;

    /// Whether a round pulls the merged state after its push. An enrolled
    /// executor only reports (milestone AL17): it shows no dashboard, so its
    /// transport answers `false` and [`Self::pull`] is never called on it.
    fn pulls(&self) -> bool {
        true
    }
}

/// The server a round synchronizes with.
#[derive(Clone)]
pub struct SyncTarget {
    /// Its `[servers.<name>]` catalog name: the cursor's `server_id` and the
    /// name the dashboard shows.
    pub server_id: String,
    /// How to reach it.
    pub transport: Arc<dyn SyncTransport>,
}

/// What the configuration says now, re-read before every round.
pub enum TargetResolution {
    /// No `sync-server`.
    Off,
    /// Synchronize with this server.
    Target(SyncTarget),
    /// A `sync-server` is set but cannot be used (named here).
    Invalid {
        /// The configured name, as the dashboard shows it.
        server_id: String,
        /// Why.
        error: SyncError,
    },
}

/// Resolves the target from the current configuration.
pub type TargetSource = Arc<dyn Fn() -> TargetResolution + Send + Sync>;

/// This device's clock (Unix milliseconds).
pub type SyncClock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Debug)]
struct StatusInner {
    status: RwLock<Option<AccountLimitsSyncStatus>>,
    /// When `connected` was last announced (see [`STATUS_ANNOUNCE_PERIOD_MS`]).
    announced_at_ms: RwLock<Option<i64>>,
    events: broadcast::Sender<AccountLimitsSyncStatus>,
    /// Milestone AL40: the pushes asked for ([`SyncStatusHandle::push_now`])
    /// that the worker has not started yet, and its wake-up.
    push_requests: std::sync::Mutex<Vec<oneshot::Sender<PushOutcome>>>,
    push_wake: Notify,
    /// Whether a worker runs ([`spawn_sync_worker`]); without one a push
    /// request is answered [`PushOutcome::NoHub`] at once.
    worker_running: AtomicBool,
}

/// What a push asked for with [`SyncStatusHandle::push_now`] came to
/// (milestone AL40).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// The hub acknowledged everything this device had to push.
    Acked,
    /// The push failed.
    Failed,
    /// No hub is configured, or no worker runs.
    NoHub,
}

/// The daemon's synchronization state, shared by the worker and the REST
/// server (`ServerConfig::account_limits_sync`), like the manual refresh's
/// handle. Empty by default: a server, and a daemon whose worker has not
/// started, serve no `sync_status`.
#[derive(Debug, Clone)]
pub struct SyncStatusHandle {
    inner: Arc<StatusInner>,
}

impl Default for SyncStatusHandle {
    fn default() -> Self {
        let (events, _) = broadcast::channel(16);
        Self {
            inner: Arc::new(StatusInner {
                status: RwLock::new(None),
                announced_at_ms: RwLock::new(None),
                events,
                push_requests: std::sync::Mutex::new(Vec::new()),
                push_wake: Notify::new(),
                worker_running: AtomicBool::new(false),
            }),
        }
    }
}

impl SyncStatusHandle {
    /// The current state, if the worker has published one.
    pub fn status(&self) -> Option<AccountLimitsSyncStatus> {
        self.inner.status.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// The state changes from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<AccountLimitsSyncStatus> {
        self.inner.events.subscribe()
    }

    /// Publish `status` at `now_ms`. It is announced to subscribers when it
    /// differs from the previous state other than by `last_sync_at_ms`, or,
    /// while `connected`, when the last announcement is
    /// [`STATUS_ANNOUNCE_PERIOD_MS`] old.
    pub fn publish(&self, status: AccountLimitsSyncStatus, now_ms: i64) {
        let previous = {
            let mut slot = self.inner.status.write().unwrap_or_else(|poison| poison.into_inner());
            slot.replace(status.clone())
        };
        // A daemon with no `sync-server` announces nothing: its first state,
        // `local`, is in every list and snapshot, and an event for it would
        // only interleave with the window events of a stream that started
        // before the worker's first round.
        let changed = match previous.as_ref() {
            None => status.state != state::LOCAL,
            Some(previous) => {
                previous.state != status.state
                    || previous.server != status.server
                    || previous.unreachable_since_ms != status.unreachable_since_ms
                    || previous.reason != status.reason
            }
        };
        let mut announced =
            self.inner.announced_at_ms.write().unwrap_or_else(|poison| poison.into_inner());
        // Only `connected` moves without changing (its last sync); an
        // unchanged `local` or `unreachable` is not re-announced.
        let due = status.state == state::CONNECTED
            && announced.is_none_or(|at| now_ms.saturating_sub(at) >= STATUS_ANNOUNCE_PERIOD_MS);
        if changed || due {
            *announced = Some(now_ms);
            // No subscriber is not an error.
            let _ = self.inner.events.send(status);
        }
    }

    /// Forget the state (the daemon runtime, when it stops the worker).
    pub fn clear(&self) {
        *self.inner.status.write().unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    /// Ask the worker to push everything pending now, and wait for the push
    /// (milestone AL40: a manual refresh's rows, before `refresh_pushed`).
    /// Everything recorded before the call is in that push: a push that
    /// finds nothing pending is [`PushOutcome::Acked`], because what it
    /// would have sent is acknowledged already. Without a running worker,
    /// or with no hub configured, [`PushOutcome::NoHub`]. The caller bounds
    /// the wait.
    pub async fn push_now(&self) -> PushOutcome {
        if !self.inner.worker_running.load(Ordering::SeqCst) {
            return PushOutcome::NoHub;
        }
        let (sender, receiver) = oneshot::channel();
        self.inner
            .push_requests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(sender);
        self.inner.push_wake.notify_one();
        // A worker stopped meanwhile drops the request.
        receiver.await.unwrap_or(PushOutcome::NoHub)
    }

    /// The push requests waiting now (the worker, before it pushes).
    fn take_push_requests(&self) -> Vec<oneshot::Sender<PushOutcome>> {
        std::mem::take(
            &mut *self.inner.push_requests.lock().unwrap_or_else(|poison| poison.into_inner()),
        )
    }

    fn set_worker_running(&self, running: bool) {
        self.inner.worker_running.store(running, Ordering::SeqCst);
        if !running {
            // Dropping the senders answers every waiting request `NoHub`.
            drop(self.take_push_requests());
        }
    }
}

/// What the worker needs.
pub struct SyncWorkerDeps {
    /// The daemon database.
    pub database: Arc<ah_local_db::Database>,
    /// The organization (the daemon's default).
    pub org_id: String,
    /// This device's id.
    pub device_id: String,
    /// The configured server, re-read every round.
    pub targets: TargetSource,
    /// This device's clock.
    pub clock: SyncClock,
    /// Where the state is published.
    pub status: SyncStatusHandle,
    /// Where a device daemon's roster and refreshes come from (milestone
    /// AL39). `None` for an enrolled executor, which holds no registry and
    /// runs no scheduler: it pushes its windows and its credential facts
    /// only.
    pub members: Option<Arc<dyn DeviceMembersSource>>,
}

/// What a device daemon pushes beside its windows and facts (milestone AL39):
/// its registry's accounts and its scheduler's in-flight refreshes and refresh
/// records. The collector rows come from the database.
#[async_trait]
pub trait DeviceMembersSource: Send + Sync {
    /// The registry's accounts, or `None` when the registry cannot be read
    /// now (the round then sends no roster rather than an empty one, which
    /// would drop every account from the hub's list).
    async fn roster(&self) -> Option<AccountLimitsRoster>;

    /// The scheduler's refreshes in flight and refresh records, by account.
    fn refreshes(
        &self,
    ) -> (
        Vec<AccountLimitsDeviceRefreshing>,
        Vec<AccountLimitsDeviceRefreshRecord>,
    );
}

/// The device daemon's [`DeviceMembersSource`]: its credential registry (the
/// account names and agents only, never a stored credential) and its manual
/// refresh handle, which knows the scheduler's runs and records.
pub struct DaemonMembers {
    /// The daemon's registry; `None` sends no roster (an empty one would
    /// drop this device's accounts from the hub's list).
    pub registry: Option<ah_credentials::CredentialsConfig>,
    /// The daemon's refresh scheduler handle.
    pub refresh: super::manual::ManualRefresh,
}

#[async_trait]
impl DeviceMembersSource for DaemonMembers {
    async fn roster(&self) -> Option<AccountLimitsRoster> {
        let Some(config) = &self.registry else {
            return None;
        };
        // Never log the error: a TOML diagnostic can quote a line of
        // `accounts.toml`, which can hold a secret.
        let Ok(registry) = ah_credentials::storage::load_registry(config).await else {
            tracing::warn!("account limits sync: the credential registry could not be loaded");
            return None;
        };
        let mut accounts: Vec<AccountLimitsRosterAccount> = registry
            .accounts
            .iter()
            .map(|account| AccountLimitsRosterAccount {
                account_id: ah_account_limits::account_id(account.agent, &account.name),
                agent: account.agent.cli_arg().to_string(),
                name: account.name.clone(),
                created_at_ms: Some(account.created.timestamp_millis()),
            })
            .collect();
        accounts.sort();
        Some(AccountLimitsRoster { accounts })
    }

    fn refreshes(
        &self,
    ) -> (
        Vec<AccountLimitsDeviceRefreshing>,
        Vec<AccountLimitsDeviceRefreshRecord>,
    ) {
        let mut refreshing: Vec<AccountLimitsDeviceRefreshing> = self
            .refresh
            .refreshing()
            .into_iter()
            .map(|(account_id, refreshing)| AccountLimitsDeviceRefreshing {
                account_id,
                refreshing,
            })
            .collect();
        refreshing.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        let mut records: Vec<AccountLimitsDeviceRefreshRecord> = self
            .refresh
            .refresh_records()
            .into_iter()
            .map(
                |(account_id, (last_refresh, last_fallback))| AccountLimitsDeviceRefreshRecord {
                    account_id,
                    last_refresh,
                    last_fallback,
                },
            )
            .collect();
        records.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        (refreshing, records)
    }
}

/// What one successful round did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoundReport {
    /// Observations pushed and acknowledged.
    pub pushed: usize,
    /// Batches posted.
    pub batches: usize,
    /// Rows the pull returned that another device observed.
    pub pulled: usize,
    /// This device's refreshed latest rows pushed (`refreshed`).
    pub refreshed: usize,
    /// Credential facts rows the hub acknowledged (milestone AL39).
    pub facts: usize,
    /// Whether the hub acknowledged a roster (milestone AL39).
    pub roster: bool,
    /// Whether the hub acknowledged a device status (milestone AL39).
    pub device_status: bool,
    /// The hub stored the windows but not every member offered: it predates
    /// AL39 (`hub_partial`).
    pub hub_partial: bool,
}

impl RoundReport {
    /// Whether the round sent anything.
    fn sent_anything(&self) -> bool {
        self.batches > 0
    }
}

/// Which refreshed latest row of each window a server has acknowledged:
/// `(server, account, window kind, scope)` to the observation id.
type RefreshesSent = std::collections::HashMap<(String, String, String, String), String>;

/// What a hub has acknowledged of this device's optional members (milestone
/// AL39), so a round sends only what changed. In memory: after a restart
/// each is sent once more, and the hub stores a replay once.
#[derive(Default)]
struct MembersSent {
    /// `(server, account)` to the facts upload the hub acknowledged.
    facts: std::collections::HashMap<(String, String), AccountCredentialFactsUpload>,
    /// The server, the roster it acknowledged and when.
    roster: Option<(String, AccountLimitsRoster, i64)>,
    /// The server, the status it acknowledged and when.
    status: Option<(String, AccountLimitsDeviceStatus, i64)>,
    /// The server that did not store the members it was offered, and when
    /// (`hub_partial`).
    partial: Option<(String, i64)>,
}

/// One device's synchronization with its server (module docs).
pub struct SyncWorker {
    deps: SyncWorkerDeps,
    /// The refreshed latest rows already acknowledged (AL16 review), so a
    /// round sends only those that changed. In memory: after a restart each
    /// is sent once more, and the server recognizes it by its id.
    refreshes_sent: std::sync::Mutex<RefreshesSent>,
    /// The members already acknowledged (milestone AL39).
    members_sent: std::sync::Mutex<MembersSent>,
}

impl SyncWorker {
    /// A worker over `deps`.
    pub fn new(deps: SyncWorkerDeps) -> Self {
        Self {
            deps,
            refreshes_sent: std::sync::Mutex::new(RefreshesSent::new()),
            members_sent: std::sync::Mutex::new(MembersSent::default()),
        }
    }

    /// The published state.
    pub fn status(&self) -> &SyncStatusHandle {
        &self.deps.status
    }

    /// The daemon database the worker reads and writes.
    pub fn database(&self) -> &Arc<ah_local_db::Database> {
        &self.deps.database
    }

    fn now(&self) -> i64 {
        (self.deps.clock)()
    }

    /// Run one round against the configured server and publish the outcome.
    /// `Ok(None)` when no server is configured.
    pub async fn run_once(&self) -> Result<Option<RoundReport>, SyncError> {
        self.run(true).await
    }

    /// Push what is pending to the configured server without pulling
    /// (milestone AL39: a local write woke the worker), and publish the
    /// outcome when it sent something or failed. `Ok(None)` when no server
    /// is configured.
    pub async fn push_now(&self) -> Result<Option<RoundReport>, SyncError> {
        self.run(false).await
    }

    async fn run(&self, pull: bool) -> Result<Option<RoundReport>, SyncError> {
        match (self.deps.targets)() {
            TargetResolution::Off => {
                self.publish(AccountLimitsSyncStatus {
                    state: state::LOCAL.to_string(),
                    server: None,
                    last_sync_at_ms: None,
                    unreachable_since_ms: None,
                    reason: None,
                });
                Ok(None)
            }
            TargetResolution::Invalid { server_id, error } => {
                self.publish_failure(&server_id, &error);
                Err(error)
            }
            TargetResolution::Target(target) => {
                if self
                    .deps
                    .status
                    .status()
                    .is_none_or(|status| status.server.as_deref() != Some(&target.server_id))
                {
                    self.publish(AccountLimitsSyncStatus {
                        state: state::CONNECTING.to_string(),
                        server: Some(target.server_id.clone()),
                        last_sync_at_ms: None,
                        unreachable_since_ms: None,
                        reason: None,
                    });
                }
                match self.round_with(&target, pull).await {
                    Ok(report) => {
                        // A push that sent nothing is no exchange to report.
                        if pull || report.sent_anything() {
                            self.publish(AccountLimitsSyncStatus {
                                state: state::CONNECTED.to_string(),
                                server: Some(target.server_id.clone()),
                                last_sync_at_ms: Some(self.now()),
                                unreachable_since_ms: None,
                                reason: self
                                    .hub_is_partial(&target.server_id)
                                    .then(|| HUB_PARTIAL_REASON.to_string()),
                            });
                        }
                        Ok(Some(report))
                    }
                    Err(error) => {
                        self.publish_failure(&target.server_id, &error);
                        Err(error)
                    }
                }
            }
        }
    }

    fn publish(&self, status: AccountLimitsSyncStatus) {
        self.deps.status.publish(status, self.now());
    }

    /// `unreachable` since the first failure in a row, keeping the last sync.
    fn publish_failure(&self, server_id: &str, error: &SyncError) {
        let previous = self
            .deps
            .status
            .status()
            .filter(|status| status.server.as_deref() == Some(server_id));
        let unreachable_since_ms = previous
            .as_ref()
            .and_then(|status| status.unreachable_since_ms)
            .unwrap_or_else(|| self.now());
        self.publish(AccountLimitsSyncStatus {
            state: state::UNREACHABLE.to_string(),
            server: Some(server_id.to_string()),
            last_sync_at_ms: previous.and_then(|status| status.last_sync_at_ms),
            unreachable_since_ms: Some(unreachable_since_ms),
            reason: Some(error.reason().to_string()),
        });
    }

    /// Whether `server_id` is the hub that last did not store the members it
    /// was offered (milestone AL39, `hub_partial`).
    fn hub_is_partial(&self, server_id: &str) -> bool {
        self.members_sent
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .partial
            .as_ref()
            .is_some_and(|(server, _)| server == server_id)
    }

    /// Push, apply the acknowledged skew, push the members, then pull
    /// (module docs).
    pub async fn round(&self, target: &SyncTarget) -> Result<RoundReport, SyncError> {
        self.round_with(target, true).await
    }

    /// [`Self::round`], pulling only when `pull` (a write wake-up pushes
    /// only, milestone AL39).
    async fn round_with(&self, target: &SyncTarget, pull: bool) -> Result<RoundReport, SyncError> {
        let deps = &self.deps;
        let store = AccountLimitStore::for_database(&deps.database);
        let mut cursor =
            store
                .sync_cursor(&deps.org_id, &target.server_id)
                .await?
                .unwrap_or(SyncCursorRow {
                    server_id: target.server_id.clone(),
                    last_acked_local_seq: 0,
                    last_pulled_cursor: None,
                    clock_skew_ms: 0,
                    last_contact_at_ms: None,
                });
        let mut report = RoundReport::default();
        let batch_size = i64::try_from(ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH).unwrap_or(500);
        let mut renumbered = 0;
        loop {
            let rows = store
                .pending_uploads(
                    &deps.org_id,
                    &deps.device_id,
                    cursor.last_acked_local_seq,
                    batch_size,
                )
                .await?;
            let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
                break;
            };
            let (first_seq, last_seq) = (first.local_seq, last.local_seq);
            let batch = AccountLimitObservationsBatch {
                sent_at_ms: self.now(),
                observations: rows.iter().map(upload_of).collect(),
                refreshed: Vec::new(),
                facts: Vec::new(),
                roster: None,
                device_status: None,
                bindings: Vec::new(),
            };
            let ack = match target.transport.post_batch(&deps.device_id, &batch).await {
                // This device numbers from where an older copy of its
                // database stopped, and the server holds other observations
                // under those numbers: move the unacknowledged ones above
                // the server's and post again. Nothing of the batch was
                // stored, and an observation the server already holds under
                // an older number is recognized by its id and stored once.
                Err(SyncError::SequenceTaken { resume_after_seq })
                    if renumbered < MAX_RENUMBERS_PER_ROUND =>
                {
                    renumbered += 1;
                    let moved = store
                        .renumber_own_observations(
                            &deps.org_id,
                            &deps.device_id,
                            cursor.last_acked_local_seq,
                            resume_after_seq,
                        )
                        .await?;
                    tracing::warn!(
                        server = %target.server_id,
                        resume_after_seq,
                        moved,
                        "account limits sync: the server holds other observations under this \
                         device's numbers (a lost or restored database); renumbered the \
                         unacknowledged ones above the server's"
                    );
                    continue;
                }
                result => result?,
            };
            if ack.acked_through_seq < last_seq {
                // The server acknowledges a whole batch or refuses it; a short
                // acknowledgement is a server this device does not
                // understand, so push nothing more on it.
                tracing::warn!(
                    acked = ack.acked_through_seq,
                    sent = last_seq,
                    "account limits sync: the server acknowledged part of a batch"
                );
                return Err(SyncError::Refused {
                    status: 200,
                    device_identity: false,
                });
            }
            let now = self.now();
            store
                .apply_acknowledged_skew(
                    &deps.org_id,
                    &deps.device_id,
                    first_seq,
                    ack.clock_skew_ms,
                    now,
                )
                .await?;
            cursor.last_acked_local_seq = last_seq;
            cursor.clock_skew_ms = ack.clock_skew_ms;
            cursor.last_contact_at_ms = Some(now);
            store.write_sync_cursor(&deps.org_id, &cursor, now).await?;
            report.pushed += rows.len();
            report.batches += 1;
            tracing::debug!(
                server = %target.server_id,
                observations = rows.len(),
                acked_through_seq = last_seq,
                clock_skew_ms = ack.clock_skew_ms,
                "account limits sync: batch acknowledged"
            );
        }

        // This device's latest rows that a repeated reading refreshed without
        // a history row (AL16 review): without them the server's row of such
        // a window stays as old as the reading the device last appended, for
        // up to the ten-minute deduplication period. After the history rows
        // they repeat; only those not acknowledged yet.
        let refreshed: Vec<_> = {
            let rows = store.own_refreshed_windows(&deps.org_id, &deps.device_id).await?;
            let sent = self.refreshes_sent.lock().unwrap_or_else(|poison| poison.into_inner());
            rows.into_iter()
                .filter(|pulled| {
                    sent.get(&refresh_key(&target.server_id, &pulled.row.values))
                        != Some(&pulled.row.values.observation_id.as_str().to_string())
                })
                .collect()
        };
        for chunk in refreshed.chunks(ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH) {
            let batch = AccountLimitObservationsBatch {
                sent_at_ms: self.now(),
                observations: Vec::new(),
                refreshed: chunk.iter().map(refreshed_upload_of).collect(),
                facts: Vec::new(),
                roster: None,
                device_status: None,
                bindings: Vec::new(),
            };
            // No `local_seq` is acknowledged, and the skew of a batch without
            // observations is not the server's estimate: the answer is only
            // the acknowledgement.
            target.transport.post_batch(&deps.device_id, &batch).await?;
            let mut sent = self.refreshes_sent.lock().unwrap_or_else(|poison| poison.into_inner());
            for pulled in chunk {
                sent.insert(
                    refresh_key(&target.server_id, &pulled.row.values),
                    pulled.row.values.observation_id.as_str().to_string(),
                );
            }
            report.refreshed += chunk.len();
            report.batches += 1;
        }

        // Milestone AL39: the credential facts, the roster and the device
        // status, after the windows they describe.
        self.push_members(target, &store, &mut report).await?;

        if !pull || !target.transport.pulls() {
            return Ok(report);
        }
        let since = cursor.last_pulled_cursor.as_deref().and_then(|text| text.parse::<i64>().ok());
        let pulled = target.transport.pull(since).await?;
        for window in &pulled.windows {
            if window.device_id == deps.device_id {
                // This device's own rows are authoritative here.
                continue;
            }
            let Some(values) = values_of(window) else {
                tracing::warn!(
                    account_id = %window.account_id,
                    window_kind = %window.window_kind,
                    "account limits sync: skipped a pulled row this daemon cannot read"
                );
                continue;
            };
            store
                .record_pulled_window(&deps.org_id, &values, window.local_seq, self.now())
                .await?;
            report.pulled += 1;
        }
        let now = self.now();
        cursor.last_pulled_cursor = Some(pulled.now_ms.saturating_sub(PULL_OVERLAP_MS).to_string());
        cursor.last_contact_at_ms = Some(now);
        store.write_sync_cursor(&deps.org_id, &cursor, now).await?;
        Ok(report)
    }
}

impl SyncWorker {
    /// Push this device's credential facts, roster and status that the hub
    /// has not acknowledged (milestone AL39; module docs), in batches of at
    /// most [`ACCOUNT_LIMIT_FACTS_MAX_BATCH`] facts rows, the roster and the
    /// status riding the first. A hub that stores the windows but names a
    /// carried member as not accepted predates AL39: nothing is recorded as
    /// acknowledged, the report says `hub_partial`, and the members are
    /// offered again after [`ROSTER_RESEND_PERIOD_MS`].
    async fn push_members(
        &self,
        target: &SyncTarget,
        store: &AccountLimitStore<'_>,
        report: &mut RoundReport,
    ) -> Result<(), SyncError> {
        let deps = &self.deps;
        let server = target.server_id.as_str();
        let now = self.now();
        if let Some((_, since)) = self
            .members_sent
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .partial
            .as_ref()
            .filter(|(partial_server, _)| partial_server == server)
        {
            if now.saturating_sub(*since) < ROSTER_RESEND_PERIOD_MS {
                report.hub_partial = true;
                return Ok(());
            }
        }

        // What this device holds now.
        let own_facts: Vec<AccountCredentialFactsUpload> = store
            .credential_facts(&deps.org_id, None)
            .await?
            .iter()
            .filter(|facts| facts.device_id == deps.device_id)
            .map(facts_upload_of)
            .collect();
        let (roster, status) = match &deps.members {
            Some(members) => {
                let collectors = store
                    .collector_states(&deps.org_id)
                    .await?
                    .iter()
                    .map(|row| AccountLimitsDeviceCollector {
                        account_id: row.account_id.clone(),
                        collector: crate::handlers::account_limits::collector_view(row),
                    })
                    .collect::<Vec<_>>();
                let (refreshing, last_refresh) = members.refreshes();
                let mut collectors = collectors;
                collectors.sort_by(|a, b| {
                    (&a.account_id, &a.collector.collector)
                        .cmp(&(&b.account_id, &b.collector.collector))
                });
                (
                    members.roster().await,
                    Some(AccountLimitsDeviceStatus {
                        collectors,
                        refreshing,
                        last_refresh,
                    }),
                )
            }
            None => (None, None),
        };

        // What the hub has not acknowledged.
        let (facts, roster, status) = {
            let sent = self.members_sent.lock().unwrap_or_else(|poison| poison.into_inner());
            let facts: Vec<AccountCredentialFactsUpload> = own_facts
                .into_iter()
                .filter(|upload| {
                    sent.facts.get(&(server.to_string(), upload.account_id.clone())) != Some(upload)
                })
                .collect();
            let roster = roster.filter(|roster| {
                sent.roster.as_ref().is_none_or(|(sent_server, sent_roster, at)| {
                    sent_server != server
                        || sent_roster != roster
                        || now.saturating_sub(*at) >= ROSTER_RESEND_PERIOD_MS
                })
            });
            let status = status.filter(|status| {
                sent.status.as_ref().is_none_or(|(sent_server, sent_status, at)| {
                    sent_server != server
                        || sent_status != status
                        || (!status.refreshing.is_empty()
                            && now.saturating_sub(*at) >= REFRESHING_RESTATE_PERIOD_MS)
                })
            });
            (facts, roster, status)
        };
        if facts.is_empty() && roster.is_none() && status.is_none() {
            return Ok(());
        }

        let mut chunks: Vec<Vec<AccountCredentialFactsUpload>> = facts
            .chunks(ACCOUNT_LIMIT_FACTS_MAX_BATCH)
            .map(<[AccountCredentialFactsUpload]>::to_vec)
            .collect();
        if chunks.is_empty() {
            chunks.push(Vec::new());
        }
        let mut roster = roster;
        let mut status = status;
        for chunk in chunks {
            let batch = AccountLimitObservationsBatch {
                sent_at_ms: self.now(),
                observations: Vec::new(),
                refreshed: Vec::new(),
                facts: chunk,
                roster: roster.take(),
                device_status: status.take(),
                bindings: Vec::new(),
            };
            let carried = batch.carried_members();
            // No `local_seq` is acknowledged and the skew is not the hub's
            // estimate: only `accepted` is read.
            let ack = target.transport.post_batch(&deps.device_id, &batch).await?;
            report.batches += 1;
            if carried.iter().any(|member| !ack.accepted.iter().any(|stored| stored == member)) {
                tracing::info!(
                    server = %server,
                    "account limits sync: the server stores this device's windows but not its \
                     credential facts, roster or status (it predates them); offering them again \
                     later"
                );
                self.members_sent.lock().unwrap_or_else(|poison| poison.into_inner()).partial =
                    Some((server.to_string(), now));
                report.hub_partial = true;
                return Ok(());
            }
            let mut sent = self.members_sent.lock().unwrap_or_else(|poison| poison.into_inner());
            sent.partial = None;
            for upload in &batch.facts {
                sent.facts.insert(
                    (server.to_string(), upload.account_id.clone()),
                    upload.clone(),
                );
            }
            report.facts += batch.facts.len();
            if let Some(roster) = batch.roster {
                sent.roster = Some((server.to_string(), roster, now));
                report.roster = true;
            }
            if let Some(status) = batch.device_status {
                sent.status = Some((server.to_string(), status, now));
                report.device_status = true;
            }
        }
        Ok(())
    }
}

/// The upload of a stored credential-facts row of this device (milestone
/// AL39): its fields without the device, which the hub takes from the
/// credential.
pub fn facts_upload_of(facts: &ah_account_limits::CredentialFacts) -> AccountCredentialFactsUpload {
    AccountCredentialFactsUpload {
        account_id: facts.account_id.clone(),
        observation_id: facts.observation_id.as_str().to_string(),
        signed_in: facts.signed_in.as_str().to_string(),
        credential_kind: facts.credential_kind.map(|kind| kind.as_str().to_string()),
        access_expires_at_ms: facts.access_expires_at_ms,
        refresh_expires_at_ms: facts.refresh_expires_at_ms,
        issued_token_expires_at_ms: facts.issued_token_expires_at_ms,
        session_expires_at_ms: facts.session_expires_at_ms,
        plan_tier: facts.plan_tier.clone(),
        last_verified_at_ms: facts.last_verified_at_ms,
        last_verify_result: facts.last_verify_result.map(|result| result.as_str().to_string()),
        refresh_urgency: facts.refresh_urgency.map(|urgency| urgency.as_str().to_string()),
        factors: facts
            .factors
            .iter()
            .map(|factor| AccountCredentialFactor {
                kind: factor.kind.clone(),
                label: factor.label.clone(),
                enrolled_at: factor.enrolled_at,
            })
            .collect(),
        observed_at_ms: facts.observed_at_ms,
        source: facts.source.as_str().to_string(),
    }
}

/// The upload of a history row: the raw observation time, and a relative
/// reset on this device's clock (its stored correction removed), so the
/// server applies its own estimate.
pub fn upload_of(row: &LimitObservationRow) -> AccountLimitObservationUpload {
    let values = &row.observation.values;
    let correction = values.observed_at_ms.saturating_sub(row.observation.observed_at_raw_ms);
    let reset_at_ms = match row.observation.reset_basis {
        ResetBasis::Relative => values.reset_at_ms.map(|reset| reset.saturating_sub(correction)),
        ResetBasis::Absolute => values.reset_at_ms,
    };
    AccountLimitObservationUpload {
        observation_id: values.observation_id.as_str().to_string(),
        local_seq: row.local_seq,
        account_id: values.account_id.clone(),
        agent: values.agent.clone(),
        limit_provider: values.limit_provider.as_str().to_string(),
        window_kind: values.window_kind.as_str().to_string(),
        scope: values.scope.clone(),
        label: values.label.clone(),
        used_percent: values.used_percent,
        used: values.used,
        limit_value: values.limit_value,
        unit: values.unit.clone(),
        status: values.status.as_str().to_string(),
        reset_at_ms,
        window_seconds: values.window_seconds,
        observed_at_raw_ms: row.observation.observed_at_raw_ms,
        reset_basis: row.observation.reset_basis.as_str().to_string(),
        source: values.source.as_str().to_string(),
        source_detail: values.source_detail.clone(),
    }
}

/// The key of `values`' window in [`SyncWorker::refreshes_sent`].
fn refresh_key(server_id: &str, values: &WindowValues) -> (String, String, String, String) {
    (
        server_id.to_string(),
        values.account_id.clone(),
        values.window_kind.as_str().to_string(),
        values.scope.clone(),
    )
}

/// The `refreshed` element of a latest row of this device (AL16 review): its
/// values as stored, already on the server's clock, with an absolute reset,
/// and the `local_seq` of the device's newest history row of the window.
pub fn refreshed_upload_of(pulled: &ah_local_db::PulledWindowRow) -> AccountLimitObservationUpload {
    let values = &pulled.row.values;
    AccountLimitObservationUpload {
        observation_id: values.observation_id.as_str().to_string(),
        local_seq: pulled.local_seq.unwrap_or(1).max(1),
        account_id: values.account_id.clone(),
        agent: values.agent.clone(),
        limit_provider: values.limit_provider.as_str().to_string(),
        window_kind: values.window_kind.as_str().to_string(),
        scope: values.scope.clone(),
        label: values.label.clone(),
        used_percent: values.used_percent,
        used: values.used,
        limit_value: values.limit_value,
        unit: values.unit.clone(),
        status: values.status.as_str().to_string(),
        reset_at_ms: values.reset_at_ms,
        window_seconds: values.window_seconds,
        observed_at_raw_ms: values.observed_at_ms,
        reset_basis: ResetBasis::Absolute.as_str().to_string(),
        source: values.source.as_str().to_string(),
        source_detail: values.source_detail.clone(),
    }
}

/// The window values of a pulled row, or `None` for a value this daemon does
/// not know (a newer server's window kind or source).
pub fn values_of(window: &AccountLimitSyncWindow) -> Option<WindowValues> {
    Some(WindowValues {
        account_id: window.account_id.clone(),
        agent: window.agent.clone(),
        limit_provider: LimitProvider::parse(&window.limit_provider).ok()?,
        window_kind: WindowKind::parse(&window.window_kind).ok()?,
        scope: window.scope.clone(),
        label: window.label.clone(),
        used_percent: window.used_percent,
        used: window.used,
        limit_value: window.limit_value,
        unit: window.unit.clone(),
        status: WindowStatus::parse(&window.status).ok()?,
        reset_at_ms: window.reset_at_ms,
        window_seconds: window.window_seconds,
        observed_at_ms: window.observed_at_ms,
        source: LimitSource::parse(&window.source).ok()?,
        source_detail: window.source_detail.clone(),
        device_id: window.device_id.clone(),
        observation_id: ObservationId::parse(&window.observation_id).ok()?,
    })
}

/// A running worker; dropping it stops the task.
pub struct SyncWorkerHandle {
    cancel: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
    /// Milestone AL40: the refresh hand-over ([`Self::with_refresh_hand_over`]).
    hand_over: Option<tokio::task::JoinHandle<()>>,
    status: SyncStatusHandle,
}

impl SyncWorkerHandle {
    /// Stop the task, abandoning a round in progress (its cursors are where
    /// the last acknowledgement put them), and clear the published state.
    pub async fn shutdown(mut self) {
        let _ = self.cancel.send(true);
        if let Some(hand_over) = self.hand_over.take() {
            hand_over.abort();
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        self.status.set_worker_running(false);
        self.status.clear();
    }

    /// Hand each manual refresh of `hand_over` over to the hub (milestone
    /// AL40; spec § "Real-time updates", "A refresh's result"): when a manual
    /// refresh of an account ends, wake this worker to push, and, when a hub
    /// is configured, send `refresh_pushed` on the account limits stream once
    /// the hub acknowledged the push (`acked: true`) or it failed, or after
    /// [`REFRESH_HAND_OVER_TIMEOUT`] (`false`). `clock` stamps the event.
    ///
    /// `hand_over` was subscribed before the worker was set up
    /// ([`RefreshHandOver::subscribe`]), so a refresh that ends meanwhile, or
    /// before the worker's first exchange, is handed over too.
    #[must_use]
    pub fn with_refresh_hand_over(
        mut self,
        hand_over: Option<RefreshHandOver>,
        clock: SyncClock,
    ) -> Self {
        if let Some(previous) = self.hand_over.take() {
            previous.abort();
        }
        self.hand_over = hand_over
            .map(|hand_over| spawn_refresh_hand_over(hand_over, self.status.clone(), clock));
        self
    }
}

impl Drop for SyncWorkerHandle {
    fn drop(&mut self) {
        if let Some(hand_over) = self.hand_over.take() {
            hand_over.abort();
        }
        if let Some(task) = self.task.take() {
            task.abort();
            self.status.set_worker_running(false);
        }
    }
}

/// The longest a manual refresh waits for its push before `refresh_pushed`
/// says `acked: false` (milestone AL40): two of the transport's request
/// timeouts.
pub const REFRESH_HAND_OVER_TIMEOUT: Duration = Duration::from_secs(60);

/// The manual refreshes a sync worker hands over to the hub
/// ([`SyncWorkerHandle::with_refresh_hand_over`]), subscribed to before the
/// worker exists.
pub struct RefreshHandOver {
    refresh: super::manual::ManualRefresh,
    events: broadcast::Receiver<super::manual::RefreshEvent>,
}

impl RefreshHandOver {
    /// Subscribe to `refresh`'s events now; `None` when it has no event
    /// channel. The daemon subscribes before it sets its sync worker up, so
    /// that a refresh ending meanwhile is not missed.
    pub fn subscribe(refresh: &super::manual::ManualRefresh) -> Option<Self> {
        Some(Self {
            refresh: refresh.clone(),
            events: refresh.subscribe()?,
        })
    }
}

/// The refresh hand-over task ([`SyncWorkerHandle::with_refresh_hand_over`]).
fn spawn_refresh_hand_over(
    hand_over: RefreshHandOver,
    sync: SyncStatusHandle,
    clock: SyncClock,
) -> tokio::task::JoinHandle<()> {
    use super::manual::RefreshEvent;
    let RefreshHandOver {
        refresh,
        mut events,
    } = hand_over;
    tokio::spawn(async move {
        loop {
            let finished = match events.recv().await {
                // A manual refresh's own event (an unattended one names its
                // trigger): its rows are in the store now.
                Ok(RefreshEvent::Finished(finished)) if finished.trigger.is_none() => finished,
                Ok(_) => continue,
                // A lagged hand-over missed refreshes; their rows still reach
                // the hub with the next push.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            // Whether a hub is configured is the push's to say (`NoHub`), not
            // the published status's: before the worker's first exchange
            // there is none, and a refresh made then (the one a command that
            // starts the daemon asks for) would get no `refresh_pushed`.
            let (refresh, sync, clock) = (refresh.clone(), sync.clone(), clock.clone());
            tokio::spawn(async move {
                let acked =
                    match tokio::time::timeout(REFRESH_HAND_OVER_TIMEOUT, sync.push_now()).await {
                        Ok(PushOutcome::Acked) => true,
                        // Only a daemon with a hub tells the stream about the
                        // push.
                        Ok(PushOutcome::NoHub) => return,
                        Ok(PushOutcome::Failed) | Err(_) => false,
                    };
                refresh.emit_pushed(ah_rest_api_contract::AccountLimitsRefreshPushed {
                    refresh_id: finished.refresh_id,
                    account_id: finished.account_id,
                    acked,
                    now_ms: clock(),
                });
            });
        }
    })
}

/// The wait after a round: [`ROUND_PERIOD`] after a success or with no
/// server, else the backoff for `failures` failures in a row (1 s, 2 s, 4 s,
/// … up to [`MAX_BACKOFF`]).
pub fn wait_after(failures: u32) -> Duration {
    if failures == 0 {
        return round_period();
    }
    let factor = 1u32.checked_shl(failures.saturating_sub(1)).unwrap_or(u32::MAX);
    INITIAL_BACKOFF.saturating_mul(factor).min(MAX_BACKOFF)
}

/// What woke the worker.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// The round is due: push and pull.
    Round,
    /// A local write (milestone AL39): push.
    Write,
    /// A push was asked for (milestone AL40): push, and answer the requests.
    Requested,
    /// The hub's event stream woke the worker: push and pull.
    HubPull,
}

/// Run `worker` until the handle is shut down or dropped: a round after each
/// [`wait_after`], and a push (no pull) [`WRITE_DEBOUNCE`] after a write to
/// the account-limit tables of its database wakes it (milestone AL39). A
/// wake-up while the server is failing waits for the backoff instead. A push
/// asked for with [`SyncStatusHandle::push_now`] (milestone AL40) runs at
/// once, during a backoff too, and its requests are answered with its
/// outcome.
pub fn spawn_sync_worker(worker: SyncWorker) -> SyncWorkerHandle {
    spawn_sync_worker_inner(worker, None)
}

/// [`spawn_sync_worker`] woken also by the hub's event stream (`hub`): a
/// `window_updated` wakes one pull, [`WRITE_DEBOUNCE`] after the first of a
/// burst, and while the stream is live the rounds are the
/// [`HubWake::backstop`] apart instead of [`round_period`]. A stream the hub
/// does not serve, or that ends, leaves the worker on the short rounds.
pub fn spawn_sync_worker_with_hub_events(worker: SyncWorker, hub: HubWake) -> SyncWorkerHandle {
    spawn_sync_worker_inner(worker, Some(hub))
}

fn spawn_sync_worker_inner(worker: SyncWorker, hub: Option<HubWake>) -> SyncWorkerHandle {
    let (cancel, mut cancelled) = watch::channel(false);
    let status = worker.status().clone();
    status.set_worker_running(true);
    // Subscribed before the first round, so a write during it is seen.
    let mut writes = worker.deps.database.watch_account_limit_changes();
    let task_status = status.clone();
    let task = tokio::spawn(async move {
        let status = task_status;
        let mut failures: u32 = 0;
        let mut next_round = tokio::time::Instant::now();
        let mut writes_open = true;
        // The hub's event stream, when the daemon gave one, and whether the
        // hub serves it now. Only a live stream slows the rounds.
        let backstop = hub.as_ref().map(|hub| hub.backstop);
        let mut hub_events = hub.map(|hub| hub.events);
        let mut hub_live = false;
        // The wait after a round that succeeded.
        let calm = |live: bool| match (live, backstop) {
            (true, Some(backstop)) => backstop,
            _ => wait_after(0),
        };
        loop {
            let wake = tokio::select! {
                _ = tokio::time::sleep_until(next_round) => Wake::Round,
                _ = status.inner.push_wake.notified() => Wake::Requested,
                item = async {
                    match hub_events.as_mut() {
                        Some(events) => futures::StreamExt::next(events).await,
                        None => std::future::pending().await,
                    }
                } => {
                    match item {
                        None => {
                            // The stream ended: the short rounds again.
                            hub_events = None;
                            if hub_live {
                                hub_live = false;
                                next_round = next_round.min(tokio::time::Instant::now() + wait_after(0));
                            }
                            continue;
                        }
                        Some(HubWakeItem::Lost) => {
                            if hub_live {
                                hub_live = false;
                                next_round = next_round.min(tokio::time::Instant::now() + wait_after(0));
                            }
                            continue;
                        }
                        Some(HubWakeItem::Live) => {
                            let was_live = hub_live;
                            hub_live = true;
                            if failures != 0 {
                                // The backoff decides when to try again.
                                continue;
                            }
                            if was_live {
                                continue;
                            }
                            // Events may have been missed while it was not.
                            Wake::HubPull
                        }
                        Some(HubWakeItem::Changed) => {
                            hub_live = true;
                            if failures != 0 {
                                continue;
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(WRITE_DEBOUNCE) => {}
                                _ = cancelled.changed() => return,
                            }
                            // Coalesce the burst into this one pull; a view
                            // change inside it still counts.
                            if let Some(events) = hub_events.as_mut() {
                                while let Some(next) =
                                    futures::FutureExt::now_or_never(futures::StreamExt::next(events))
                                {
                                    match next {
                                        Some(HubWakeItem::Lost) => hub_live = false,
                                        Some(_) => {}
                                        None => {
                                            hub_events = None;
                                            hub_live = false;
                                            break;
                                        }
                                    }
                                }
                            }
                            Wake::HubPull
                        }
                    }
                }
                change = writes.recv(), if failures == 0 && writes_open => {
                    if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        // The database is gone; only the rounds remain, and
                        // they will report it.
                        writes_open = false;
                        continue;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(WRITE_DEBOUNCE) => {}
                        _ = cancelled.changed() => return,
                    }
                    // Coalesce the burst into this one push.
                    while writes.try_recv().is_ok() {}
                    Wake::Write
                }
                _ = cancelled.changed() => return,
            };
            // Every request made before this push started is answered by it:
            // what it pushes was recorded before the request.
            let requests = status.take_push_requests();
            let outcome = if matches!(wake, Wake::Round | Wake::HubPull) {
                worker.run_once().await
            } else {
                worker.push_now().await
            };
            let answer = match &outcome {
                Ok(Some(_)) => PushOutcome::Acked,
                Ok(None) => PushOutcome::NoHub,
                Err(_) => PushOutcome::Failed,
            };
            for request in requests {
                // A requester that gave up is no error.
                let _ = request.send(answer);
            }
            match outcome {
                Ok(_) => {
                    if matches!(wake, Wake::Round | Wake::HubPull) || failures != 0 {
                        failures = 0;
                        next_round = tokio::time::Instant::now() + calm(hub_live);
                    }
                }
                Err(error) => {
                    failures = failures.saturating_add(1);
                    next_round = tokio::time::Instant::now() + wait_after(failures);
                    // Only a code and a status: never response text.
                    tracing::info!(
                        error = %error,
                        failures,
                        "account limits sync: the round failed; retrying with backoff"
                    );
                }
            }
        }
    });
    SyncWorkerHandle {
        cancel,
        task: Some(task),
        hand_over: None,
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Milestone AL39: the members and the push on write.
    //
    // Mocks: `CountingTransport` stands in for the hub. These tests are about
    // what the worker decides to send and how often it wakes, and a real hub
    // cannot say how many requests reached it, which is the property under
    // test (no request on a pass with nothing to send, no busy loop). The
    // database, the store, its change notification and the worker are real.
    // The hub side is covered against real processes in
    // `ah-cli/tests/account_limits_hub_view.rs`.
    // -----------------------------------------------------------------------

    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

    const DEVICE: &str = "a39d0000000000000000000000000004";

    /// A hub that counts and keeps every batch, and names the members as
    /// stored unless `older` (a hub that predates AL39).
    #[derive(Default)]
    struct CountingTransport {
        posts: AtomicUsize,
        pulls: AtomicUsize,
        older: AtomicBool,
        batches: std::sync::Mutex<Vec<AccountLimitObservationsBatch>>,
    }

    #[async_trait]
    impl SyncTransport for CountingTransport {
        async fn post_batch(
            &self,
            _device_id: &str,
            batch: &AccountLimitObservationsBatch,
        ) -> Result<AccountLimitObservationsAck, SyncError> {
            self.posts.fetch_add(1, Ordering::SeqCst);
            self.batches.lock().expect("batches").push(batch.clone());
            Ok(AccountLimitObservationsAck {
                acked_through_seq: batch.observations.last().map_or(0, |upload| upload.local_seq),
                clock_skew_ms: 0,
                accepted: if self.older.load(Ordering::SeqCst) {
                    Vec::new()
                } else {
                    batch.carried_members().into_iter().map(str::to_string).collect()
                },
            })
        }

        async fn pull(
            &self,
            _changed_since: Option<i64>,
        ) -> Result<AccountLimitsSyncWindows, SyncError> {
            self.pulls.fetch_add(1, Ordering::SeqCst);
            Ok(AccountLimitsSyncWindows {
                now_ms: 1_000,
                windows: Vec::new(),
            })
        }
    }

    /// A daemon's registry and scheduler, as values the test sets.
    struct FixedMembers {
        roster: std::sync::Mutex<AccountLimitsRoster>,
    }

    #[async_trait]
    impl DeviceMembersSource for FixedMembers {
        async fn roster(&self) -> Option<AccountLimitsRoster> {
            Some(self.roster.lock().expect("roster").clone())
        }

        fn refreshes(
            &self,
        ) -> (
            Vec<AccountLimitsDeviceRefreshing>,
            Vec<AccountLimitsDeviceRefreshRecord>,
        ) {
            (Vec::new(), Vec::new())
        }
    }

    fn roster_of(names: &[&str]) -> AccountLimitsRoster {
        AccountLimitsRoster {
            accounts: names
                .iter()
                .map(|name| AccountLimitsRosterAccount {
                    account_id: format!("claude:{name}"),
                    agent: "claude".to_string(),
                    name: (*name).to_string(),
                    created_at_ms: Some(1_000),
                })
                .collect(),
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        database: Arc<ah_local_db::Database>,
        transport: Arc<CountingTransport>,
        members: Arc<FixedMembers>,
        clock: Arc<AtomicI64>,
        target_calls: Arc<AtomicUsize>,
        status: SyncStatusHandle,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().expect("a temporary directory");
            let database = Arc::new(
                ah_local_db::Database::open_sqlite_path(
                    &dir.path().join("daemon.sqlite"),
                    &ah_local_db::PoolConfig::default(),
                )
                .await
                .expect("open the database"),
            );
            Self {
                _dir: dir,
                database,
                transport: Arc::new(CountingTransport::default()),
                members: Arc::new(FixedMembers {
                    roster: std::sync::Mutex::new(roster_of(&["work-a"])),
                }),
                clock: Arc::new(AtomicI64::new(1_800_000_000_000)),
                target_calls: Arc::new(AtomicUsize::new(0)),
                status: SyncStatusHandle::default(),
            }
        }

        fn worker(&self) -> SyncWorker {
            let transport: Arc<dyn SyncTransport> = self.transport.clone();
            let target_calls = self.target_calls.clone();
            let clock = self.clock.clone();
            let members: Arc<dyn DeviceMembersSource> = self.members.clone();
            SyncWorker::new(SyncWorkerDeps {
                database: self.database.clone(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                device_id: DEVICE.to_string(),
                targets: Arc::new(move || {
                    target_calls.fetch_add(1, Ordering::SeqCst);
                    TargetResolution::Target(SyncTarget {
                        server_id: "hub".to_string(),
                        transport: transport.clone(),
                    })
                }),
                clock: Arc::new(move || clock.load(Ordering::SeqCst)),
                status: self.status.clone(),
                members: Some(members),
            })
        }

        /// Store facts of `account_id` on this device.
        async fn record_facts(&self, account_id: &str, observed_at_ms: i64) {
            let facts = ah_account_limits::CredentialFacts {
                account_id: account_id.to_string(),
                device_id: DEVICE.to_string(),
                signed_in: ah_account_limits::SignedInState::SignedIn,
                credential_kind: None,
                access_expires_at_ms: Some(observed_at_ms + 3_600_000),
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some("max".to_string()),
                last_verified_at_ms: None,
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms,
                source: LimitSource::CredentialMetadata,
                observation_id: ObservationId::generate(observed_at_ms),
            };
            AccountLimitStore::for_database(&self.database)
                .merge_credential_facts(
                    ah_local_db::DEFAULT_TENANT_ID,
                    account_id,
                    DEVICE,
                    observed_at_ms,
                    |_| Some(facts.clone()),
                )
                .await
                .expect("store the facts");
        }

        fn posts(&self) -> usize {
            self.transport.posts.load(Ordering::SeqCst)
        }

        fn last_batch(&self) -> AccountLimitObservationsBatch {
            self.transport
                .batches
                .lock()
                .expect("batches")
                .last()
                .cloned()
                .expect("a batch")
        }

        fn reason(&self) -> Option<String> {
            self.status.status().and_then(|status| status.reason)
        }
    }

    /// AL39 (spec § "Push: every collection point to the hub", "As
    /// implemented", "The sender"): the first push carries the facts, the
    /// roster and the status; a pass with nothing new makes no request at all
    /// (so the worker's own writes, which wake it, cost no network); a
    /// changed roster is sent alone, and an unchanged one every ten minutes.
    #[tokio::test]
    async fn a_push_with_nothing_new_sends_no_request() {
        let fixture = Fixture::new().await;
        let now = fixture.clock.load(Ordering::SeqCst);
        fixture.record_facts("claude:work-a", now).await;
        let worker = fixture.worker();

        worker.push_now().await.expect("the first push");
        assert_eq!(fixture.posts(), 1, "one batch carries every member");
        let batch = fixture.last_batch();
        assert_eq!(batch.facts.len(), 1);
        assert_eq!(batch.roster, Some(roster_of(&["work-a"])));
        assert!(batch.device_status.is_some());
        let status = fixture.status.status().expect("a published state");
        assert_eq!(status.state, state::CONNECTED);
        assert_eq!(status.reason, None);

        for _ in 0..3 {
            worker.push_now().await.expect("a quiet push");
        }
        assert_eq!(fixture.posts(), 1, "nothing new, no request");
        worker.run_once().await.expect("a round");
        assert_eq!(fixture.posts(), 1, "a round with nothing new posts nothing");
        assert_eq!(
            fixture.transport.pulls.load(Ordering::SeqCst),
            1,
            "a round pulls"
        );

        *fixture.members.roster.lock().expect("roster") = roster_of(&["work-a", "fresh-b"]);
        worker.push_now().await.expect("a push of the new roster");
        assert_eq!(fixture.posts(), 2);
        let batch = fixture.last_batch();
        assert!(batch.facts.is_empty(), "acknowledged facts are not resent");
        assert!(
            batch.device_status.is_none(),
            "an unchanged status is not resent"
        );
        assert_eq!(batch.roster, Some(roster_of(&["work-a", "fresh-b"])));

        fixture.clock.fetch_add(ROSTER_RESEND_PERIOD_MS, Ordering::SeqCst);
        worker.push_now().await.expect("the periodic roster");
        assert_eq!(
            fixture.posts(),
            3,
            "the roster is restated after ten minutes"
        );
        assert!(fixture.last_batch().roster.is_some());
    }

    /// AL39 (spec § "As implemented", "The sender"): the daemon's roster is
    /// its registry's names and agents; a registry that cannot be read sends
    /// no roster (an empty one would drop this device's accounts from the
    /// hub), and a device with no registry file yet sends an empty one.
    #[tokio::test]
    async fn a_registry_that_cannot_be_read_sends_no_roster() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(dir.path().join("credentials")),
            ..Default::default()
        };
        let members = |config: &ah_credentials::CredentialsConfig| DaemonMembers {
            registry: Some(config.clone()),
            refresh: super::super::manual::ManualRefresh::default(),
        };
        let none_yet = members(&config).roster().await.expect("no registry file is no account");
        assert!(none_yet.accounts.is_empty());

        let mut registry = ah_credentials::types::AccountRegistry::new();
        let account = ah_credentials::Account::new(
            "work-a".to_string(),
            ah_credentials::AgentSoftware::Claude,
        );
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .expect("write the registry");
        let roster = members(&config).roster().await.expect("a readable registry");
        assert_eq!(
            roster.accounts,
            [AccountLimitsRosterAccount {
                account_id: "claude:work-a".to_string(),
                agent: "claude".to_string(),
                name: "work-a".to_string(),
                created_at_ms: Some(account.created.timestamp_millis()),
            }]
        );

        std::fs::write(
            config.accounts_file().expect("the registry path"),
            "[[accounts]\nname = ",
        )
        .expect("damage the registry");
        assert_eq!(
            members(&config).roster().await,
            None,
            "an unreadable registry sends no roster"
        );
        assert_eq!(
            DaemonMembers {
                registry: None,
                refresh: super::super::manual::ManualRefresh::default(),
            }
            .roster()
            .await,
            None,
            "no registry configured sends no roster"
        );
    }
    /// AL39, `hub_partial`: a hub that stores the windows but names none of
    /// the members is told apart, offered nothing more for ten minutes (no
    /// request per pass), and offered the members again after that.
    #[tokio::test]
    async fn an_older_hub_is_offered_the_members_again_only_after_ten_minutes() {
        let fixture = Fixture::new().await;
        let now = fixture.clock.load(Ordering::SeqCst);
        fixture.record_facts("claude:work-a", now).await;
        fixture.transport.older.store(true, Ordering::SeqCst);
        let worker = fixture.worker();

        worker.push_now().await.expect("the first push");
        assert_eq!(fixture.posts(), 1);
        let status = fixture.status.status().expect("a published state");
        assert_eq!(status.state, state::CONNECTED);
        assert_eq!(status.reason.as_deref(), Some(HUB_PARTIAL_REASON));

        worker.push_now().await.expect("a quiet push");
        worker.run_once().await.expect("a round");
        assert_eq!(fixture.posts(), 1, "not offered again within ten minutes");
        assert_eq!(
            fixture.reason().as_deref(),
            Some(HUB_PARTIAL_REASON),
            "a round keeps saying so"
        );

        fixture.clock.fetch_add(ROSTER_RESEND_PERIOD_MS, Ordering::SeqCst);
        fixture.transport.older.store(false, Ordering::SeqCst);
        worker.push_now().await.expect("the members offered again");
        assert_eq!(fixture.posts(), 2);
        let batch = fixture.last_batch();
        assert_eq!(batch.facts.len(), 1);
        assert!(batch.roster.is_some() && batch.device_status.is_some());
        assert_eq!(fixture.reason(), None, "an upgraded hub clears hub_partial");
    }

    /// AL39, push on write: the running worker's own writes (its cursor after
    /// every round) wake it, and that wake-up finds nothing to send, so it
    /// neither posts nor loops; a reading recorded on the device is pushed
    /// well before the next 5 s round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_workers_own_writes_wake_it_without_a_request_or_a_loop() {
        let fixture = Fixture::new().await;
        let handle = spawn_sync_worker(fixture.worker());
        // The first round posts the members and pulls, then writes its
        // cursor, which the database's watcher sees within a second.
        tokio::time::sleep(Duration::from_millis(3_000)).await;
        assert_eq!(fixture.posts(), 1, "only the first round's members");
        assert_eq!(fixture.transport.pulls.load(Ordering::SeqCst), 1);
        let passes = fixture.target_calls.load(Ordering::SeqCst);
        assert!(
            passes >= 2,
            "the round's cursor write woke the worker ({passes} passes)"
        );
        assert!(passes <= 4, "the wake-ups settle ({passes} passes)");

        let now = fixture.clock.load(Ordering::SeqCst);
        let observation = ah_account_limits::WindowObservation {
            values: WindowValues {
                account_id: "claude:work-a".to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(42.0),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(now + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: now,
                source: LimitSource::ProxyHeader,
                source_detail: None,
                device_id: DEVICE.to_string(),
                observation_id: ObservationId::generate(now),
            },
            observed_at_raw_ms: now,
            reset_basis: ResetBasis::Absolute,
        };
        AccountLimitStore::for_database(&fixture.database)
            .record_observation(ah_local_db::DEFAULT_TENANT_ID, &observation, None, now)
            .await
            .expect("record a reading");
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1_500);
        while fixture.posts() < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(fixture.posts(), 2, "the reading is pushed on its write");
        assert_eq!(fixture.last_batch().observations.len(), 1);
        // The push's own cursor write wakes the worker once more, to no
        // request.
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert_eq!(fixture.posts(), 2, "no request follows the push");
        handle.shutdown().await;
    }

    // -----------------------------------------------------------------------
    // The hub's event stream wakes the pull (OBS-M16 (g)). Mocks as above:
    // `CountingTransport` counts the pulls that reach the hub, which a real
    // hub cannot say; the stream is a channel the test feeds, the frames the
    // daemon makes of the relay's. Database, store and worker are real.
    // -----------------------------------------------------------------------

    /// A wake source over a channel, with `backstop` between rounds while live.
    fn hub_wake(backstop: Duration) -> (tokio::sync::mpsc::Sender<HubWakeItem>, HubWake) {
        let (sender, receiver) = tokio::sync::mpsc::channel(16);
        let events = tokio_stream::wrappers::ReceiverStream::new(receiver);
        (
            sender,
            HubWake {
                events: Box::pin(events),
                backstop,
            },
        )
    }

    /// Wait until the hub has been pulled `count` times, at most `within`.
    async fn pulls_reach(fixture: &Fixture, count: usize, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        while fixture.transport.pulls.load(Ordering::SeqCst) < count {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        true
    }

    /// A burst of `window_updated` events costs one pull, soon after the
    /// first, and while the stream is live the 5 s rounds are gone: nothing
    /// pulls in a stretch longer than one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_burst_of_hub_events_costs_one_pull_and_a_live_stream_ends_the_five_second_rounds() {
        let fixture = Fixture::new().await;
        let (events, hub) = hub_wake(Duration::from_secs(600));
        let handle = spawn_sync_worker_with_hub_events(fixture.worker(), hub);
        assert!(
            pulls_reach(&fixture, 1, Duration::from_secs(3)).await,
            "the first round pulls"
        );
        // The stream becoming live pulls once (events may have been missed).
        events.send(HubWakeItem::Live).await.expect("send");
        assert!(
            pulls_reach(&fixture, 2, Duration::from_secs(2)).await,
            "going live catches up"
        );
        // Five events in a burst: one pull, well inside a round.
        for _ in 0..5 {
            events.send(HubWakeItem::Changed).await.expect("send");
        }
        assert!(
            pulls_reach(&fixture, 3, Duration::from_secs(2)).await,
            "the burst pulls"
        );
        // Longer than a round (5 s): no further pull while live.
        tokio::time::sleep(Duration::from_millis(5_800)).await;
        assert_eq!(
            fixture.transport.pulls.load(Ordering::SeqCst),
            3,
            "one pull for the burst, none from the 5 s rounds"
        );
        handle.shutdown().await;
    }

    /// The backstop is the floor while live: with no event at all, a pull
    /// still comes every backstop (what an event cannot carry, a lost event).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_live_stream_still_pulls_every_backstop() {
        let fixture = Fixture::new().await;
        let (events, hub) = hub_wake(Duration::from_millis(700));
        let handle = spawn_sync_worker_with_hub_events(fixture.worker(), hub);
        assert!(pulls_reach(&fixture, 1, Duration::from_secs(3)).await);
        events.send(HubWakeItem::Live).await.expect("send");
        // The catch-up pull, then one per backstop: three more within ~2.5 s.
        assert!(
            pulls_reach(&fixture, 4, Duration::from_millis(3_500)).await,
            "{} pulls",
            fixture.transport.pulls.load(Ordering::SeqCst)
        );
        handle.shutdown().await;
    }

    /// A hub that does not serve the stream (none opened, or it never says
    /// live) keeps the 5 s rounds: the worker behaves as it did.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_the_hub_does_not_serve_keeps_the_five_second_rounds() {
        let fixture = Fixture::new().await;
        let (_events, hub) = hub_wake(Duration::from_secs(600));
        let handle = spawn_sync_worker_with_hub_events(fixture.worker(), hub);
        assert!(pulls_reach(&fixture, 1, Duration::from_secs(3)).await);
        assert!(
            pulls_reach(&fixture, 2, Duration::from_millis(6_500)).await,
            "a round pulls again within about 5 s"
        );
        handle.shutdown().await;
    }

    /// A stream that goes down (the hub stops serving it, or it ends) puts
    /// the worker back on the short rounds at once, not after the backstop.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn losing_the_stream_returns_the_worker_to_the_short_rounds() {
        let fixture = Fixture::new().await;
        let (events, hub) = hub_wake(Duration::from_secs(600));
        let handle = spawn_sync_worker_with_hub_events(fixture.worker(), hub);
        assert!(pulls_reach(&fixture, 1, Duration::from_secs(3)).await);
        events.send(HubWakeItem::Live).await.expect("send");
        assert!(pulls_reach(&fixture, 2, Duration::from_secs(2)).await);
        events.send(HubWakeItem::Lost).await.expect("send");
        assert!(
            pulls_reach(&fixture, 3, Duration::from_millis(6_500)).await,
            "back on the 5 s rounds after Lost"
        );
        // And a stream that ends does the same.
        events.send(HubWakeItem::Live).await.expect("send");
        assert!(pulls_reach(&fixture, 4, Duration::from_secs(2)).await);
        drop(events);
        assert!(
            pulls_reach(&fixture, 5, Duration::from_millis(6_500)).await,
            "back on the 5 s rounds after the stream ended"
        );
        handle.shutdown().await;
    }

    /// AL40, the refresh hand-over (spec § "Real-time updates", "A refresh's
    /// result"): a manual refresh that ends while the daemon is still setting
    /// its sync worker up, before any exchange with the hub, gets its
    /// `refresh_pushed` once the worker's first push is acknowledged; an
    /// unattended refresh gets none. A command that starts the daemon and
    /// refreshes at once makes exactly that refresh, and waits for the event.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refresh_ended_before_the_first_exchange_is_handed_over() {
        use super::super::manual::{ManualRefresh, RefreshEvent};
        let fixture = Fixture::new().await;
        let refresh = ManualRefresh::default();
        let mut stream = refresh.subscribe().expect("the refresh events");
        let hand_over = RefreshHandOver::subscribe(&refresh);
        let finished = |refresh_id: &str, trigger: Option<&str>| {
            RefreshEvent::Finished(ah_rest_api_contract::AccountLimitsRefreshFinished {
                refresh_id: refresh_id.to_string(),
                account_id: "claude:work-a".to_string(),
                outcome: "ok".to_string(),
                collector: Some("provider_api".to_string()),
                windows: 1,
                until_ms: None,
                detail: None,
                now_ms: 1_000,
                trigger: trigger.map(str::to_string),
            })
        };
        // Both refreshes end before the worker exists.
        refresh.emit(finished("al40-unattended", Some("stale")));
        refresh.emit(finished("al40-manual", None));
        assert!(fixture.status.status().is_none(), "no exchange yet");

        let handle =
            spawn_sync_worker(fixture.worker()).with_refresh_hand_over(hand_over, Arc::new(|| 7));
        let pushed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match stream.recv().await {
                    Ok(RefreshEvent::Pushed(pushed)) => return pushed,
                    Ok(_) => {}
                    Err(error) => panic!("the refresh events ended: {error}"),
                }
            }
        })
        .await
        .expect("refresh_pushed for the refresh made before the first exchange");
        assert_eq!(pushed.refresh_id, "al40-manual", "{pushed:?}");
        assert!(pushed.acked, "{pushed:?}");
        assert_eq!(pushed.now_ms, 7);
        assert!(fixture.posts() >= 1, "the hub acknowledged a push");
        let another = tokio::time::timeout(Duration::from_millis(1_500), async {
            loop {
                if let Ok(RefreshEvent::Pushed(pushed)) = stream.recv().await {
                    return pushed;
                }
            }
        })
        .await;
        assert!(
            another.is_err(),
            "an unattended refresh gets no refresh_pushed: {another:?}"
        );
        handle.shutdown().await;
    }

    /// Spec § Secrets: what a device sends its server is window observations
    /// only. Every field of a batch, an observation and a refreshed row is
    /// on this list, so a field added to the wire types (a token, a cookie,
    /// a response body) fails here until it is reviewed; and the device id
    /// travels in a header, never in the payload.
    #[test]
    fn a_batch_carries_window_observations_and_nothing_else() {
        let values = WindowValues {
            account_id: "claude:work-a".to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: Some("Current session".to_string()),
            used_percent: Some(42.0),
            used: Some(1.0),
            limit_value: Some(2.0),
            unit: Some("messages".to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: Some(2_000),
            window_seconds: Some(18_000),
            observed_at_ms: 1_000,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".to_string()),
            device_id: "a16000000000000000000000000000ab".to_string(),
            observation_id: ObservationId::generate(1_000),
        };
        let row = LimitObservationRow {
            observation: ah_account_limits::WindowObservation {
                values: values.clone(),
                observed_at_raw_ms: 1_000,
                reset_basis: ResetBasis::Relative,
            },
            local_seq: 7,
            received_at_ms: 1_000,
            future_skew: false,
        };
        let refreshed = ah_local_db::PulledWindowRow {
            row: ah_local_db::LatestWindowRow {
                values,
                updated_at_ms: 1_000,
            },
            local_seq: Some(7),
        };
        let batch = AccountLimitObservationsBatch {
            sent_at_ms: 1_000,
            observations: vec![upload_of(&row)],
            refreshed: vec![refreshed_upload_of(&refreshed)],
            facts: Vec::new(),
            roster: None,
            device_status: None,
            bindings: Vec::new(),
        };
        let json = serde_json::to_value(&batch).expect("encode");
        let keys = |value: &serde_json::Value| -> Vec<String> {
            let mut keys: Vec<String> =
                value.as_object().expect("an object").keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(keys(&json), ["observations", "refreshed", "sent_at_ms"]);
        let observation_fields = [
            "account_id",
            "agent",
            "label",
            "limit_provider",
            "limit_value",
            "local_seq",
            "observation_id",
            "observed_at_raw_ms",
            "reset_at_ms",
            "reset_basis",
            "scope",
            "source",
            "source_detail",
            "status",
            "unit",
            "used",
            "used_percent",
            "window_kind",
            "window_seconds",
        ];
        for list in ["observations", "refreshed"] {
            for element in json[list].as_array().expect("a list") {
                assert_eq!(keys(element), observation_fields, "{list}");
            }
        }
        assert!(
            !json.to_string().contains("a16000000000000000000000000000ab"),
            "the device id is the header's, never the payload's"
        );
    }

    #[test]
    fn the_backoff_doubles_from_a_second_to_its_ceiling() {
        assert_eq!(wait_after(0), ROUND_PERIOD);
        assert_eq!(wait_after(1), Duration::from_secs(1));
        assert_eq!(wait_after(2), Duration::from_secs(2));
        assert_eq!(wait_after(3), Duration::from_secs(4));
        assert_eq!(wait_after(6), Duration::from_secs(30));
        assert_eq!(wait_after(u32::MAX), MAX_BACKOFF);
    }

    #[test]
    fn a_status_is_announced_on_change_and_periodically() {
        let handle = SyncStatusHandle::default();
        let mut events = handle.subscribe();
        let connected = |at| AccountLimitsSyncStatus {
            state: state::CONNECTED.to_string(),
            server: Some("hub".to_string()),
            last_sync_at_ms: Some(at),
            unreachable_since_ms: None,
            reason: None,
        };
        handle.publish(connected(1_000), 1_000);
        assert_eq!(
            events.try_recv().expect("first").last_sync_at_ms,
            Some(1_000)
        );
        handle.publish(connected(6_000), 6_000);
        assert!(events.try_recv().is_err(), "an unchanged state waits");
        assert_eq!(handle.status().and_then(|s| s.last_sync_at_ms), Some(6_000));
        handle.publish(connected(31_000), 31_000);
        assert_eq!(
            events.try_recv().expect("periodic").last_sync_at_ms,
            Some(31_000)
        );
        let mut down = connected(31_000);
        down.state = state::UNREACHABLE.to_string();
        down.unreachable_since_ms = Some(32_000);
        handle.publish(down, 32_000);
        assert_eq!(events.try_recv().expect("change").state, state::UNREACHABLE);
        let mut unchanged = handle.status().expect("published");
        unchanged.last_sync_at_ms = Some(31_000);
        handle.publish(unchanged, 90_000);
        assert!(
            events.try_recv().is_err(),
            "an unchanged outage is not re-announced"
        );
    }

    #[test]
    fn a_daemon_without_a_sync_server_announces_nothing() {
        let handle = SyncStatusHandle::default();
        let mut events = handle.subscribe();
        let local = || AccountLimitsSyncStatus {
            state: state::LOCAL.to_string(),
            server: None,
            last_sync_at_ms: None,
            unreachable_since_ms: None,
            reason: None,
        };
        handle.publish(local(), 1_000);
        handle.publish(local(), 60_000);
        assert!(events.try_recv().is_err());
        assert_eq!(
            handle.status().map(|status| status.state),
            Some(state::LOCAL.to_string())
        );
    }
}
