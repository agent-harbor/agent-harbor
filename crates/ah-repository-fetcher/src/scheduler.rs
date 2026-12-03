// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The scheduler** (`specs/Repository-State-Fetcher.md` § "Scheduling,
//! limits, failure and offline").
//!
//! One [`FetcherService`] per daemon or server, started as a server
//! dependency task, wakes every `pass_interval` (10 s) — or at once when
//! nudged — and runs a **pass**:
//!
//! 1. the repository set is recomputed when it is older than `set_refresh`
//!    (a minute) or a registration made it stale ([`crate::set`]), and
//!    expired interests are deleted;
//! 2. the remotes of the set whose `next_due_at` has come are started, each
//!    as a round of its own task, at most `max-concurrent` at once and at
//!    most `max-per-host` against one host; a round that is running (or
//!    whose failure awaits the offline verdict below) is never started
//!    twice. Each remote is due one interval of its tier after its last
//!    success (±10 % jitter), or after a backoff of `min(interval ×
//!    2^(failures-1), max-backoff)` after a failure (`auth_required` and
//!    `not_found` straight to `max-backoff`). The probe and the fetch are
//!    killed with their process group at `probe-timeout` and
//!    `fetch-timeout`, so a hung remote holds one slot until then and delays
//!    no other remote;
//! 3. at most hourly, mirrors whose remotes have been out of the set for
//!    `mirror-retention` are retired.
//!
//! # Offline
//!
//! A network round that cannot connect (name resolution, connection refused,
//! unreachable: [`ah_local_db::RemoteState::Unreachable`]) is not recorded at
//! once. It waits for a verdict:
//!
//! * when, since the last network round that reached a remote, rounds of at
//!   least two hosts — or of every network host of the set — have failed to
//!   connect, the machine is **offline**: those failures are recorded as
//!   `offline` without counting towards the remotes' backoff, no further
//!   network round starts except one **probe** per active interval (the
//!   network remotes in turn), and the model keeps its last tips and
//!   `confirmed_at`. Local-path remotes keep being fetched;
//! * when a network round reaches a remote (it succeeds, or the remote
//!   answers `auth_required` / `not_found`), the waiting failures are
//!   recorded as ordinary failures, and if the machine was offline it is
//!   online again: every remote whose last success is older than its tier's
//!   interval is made due at once;
//! * a failure that waited a whole active interval without a verdict is
//!   recorded as an ordinary failure.
//!
//! One unreachable host among reachable ones is therefore an ordinary
//! failing remote, with its own backoff, and never stops the others.
//!
//! # Nudges
//!
//! [`FetcherService::request_refresh`] makes a remote due now, overriding its
//! backoff, and wakes the scheduler; it is coalesced with a round already
//! running or waiting, and limited to one per remote per `nudge_spacing`
//! (30 s). [`FetcherService::request_refresh_for_checkout`] nudges the remotes
//! that matter of every member repository of a checkout's workspace: session
//! finalization calls it, so the model catches the push the session made.
//!
//! # Daemon lifetime
//!
//! The scheduler is an in-process task of the server: it opens no IPC
//! connection, makes no REST request and launches no session, which are what
//! the per-user daemon counts as activity (`specs/Auto-Daemonization.md`
//! § "Activity and idle shutdown"), so its rounds never keep the daemon up.
//! A stopped daemon fetches nothing; on start every overdue remote is due.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::{InterestRecord, RemoteTier, RepositoryFetcherStore};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::config::FetcherConfig;
use crate::fetcher::{RepositoryFetcher, RoundObservation, secs};
use crate::set::{Exclusions, RepositorySet, RepositorySetSource, SetMember};

/// A remote, by `(org, remote id)`.
type RemoteRef = (String, String);

/// How often mirrors are checked for retirement.
const RETIREMENT_CHECK: Duration = Duration::from_secs(60 * 60);

/// What a nudge did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NudgeOutcome {
    /// The remote is due now and the scheduler was woken.
    Scheduled,
    /// A round of the remote is running or waiting, or it was nudged less
    /// than `nudge_spacing` ago: this nudge adds nothing.
    Coalesced,
    /// No such remote is registered (or `exclude` removes it).
    Unknown,
}

/// A connectivity failure awaiting the offline verdict.
#[derive(Debug)]
struct PendingFailure {
    observation: RoundObservation,
    host: Option<String>,
    since: Instant,
}

/// The machine is offline.
#[derive(Debug, Clone)]
struct Offline {
    /// When the last probe started.
    last_probe: Instant,
    /// The network remote probed last, so the next probe takes the next.
    last_probed: Option<RemoteRef>,
}

#[derive(Debug, Default)]
struct SchedulerState {
    set: RepositorySet,
    set_at: Option<Instant>,
    set_dirty: bool,
    /// Rounds observing now, with the host each counts against.
    observing: BTreeMap<RemoteRef, Option<String>>,
    /// Connectivity failures awaiting the offline verdict.
    pending: Vec<PendingFailure>,
    /// Rounds that have left `observing` and whose result is being written
    /// to the store: still running, as far as [`FetcherService::settle`] is
    /// concerned, so a caller that settles reads the recorded model.
    recording: usize,
    nudged: BTreeMap<RemoteRef, Instant>,
    /// Remotes whose round could not even start (an internal error), kept
    /// out until their interval passes rather than retried every pass.
    cooling: BTreeMap<RemoteRef, Instant>,
    offline: Option<Offline>,
    retired_at: Option<Instant>,
}

impl SchedulerState {
    fn in_flight(&self, key: &RemoteRef) -> bool {
        self.observing.contains_key(key)
            || self
                .pending
                .iter()
                .any(|p| p.observation.org_id == key.0 && p.observation.remote_id == key.1)
    }

    fn per_host(&self, host: &str) -> usize {
        self.observing.values().filter(|h| h.as_deref() == Some(host)).count()
    }

    /// Whether the waiting connectivity failures make the machine offline:
    /// they span two hosts, or every network host of the set.
    fn offline_evident(&self) -> bool {
        let failing: BTreeSet<Option<&str>> =
            self.pending.iter().map(|p| p.host.as_deref()).collect();
        if failing.len() >= 2 {
            return true;
        }
        let network: BTreeSet<Option<&str>> = self
            .set
            .values()
            .filter(|member| member.network)
            .map(|member| member.host.as_deref())
            .collect();
        !failing.is_empty() && network.is_subset(&failing)
    }
}

/// The fetcher's scheduler (module documentation).
pub struct FetcherService {
    fetcher: Arc<RepositoryFetcher>,
    source: Arc<dyn RepositorySetSource>,
    config: FetcherConfig,
    exclusions: Exclusions,
    state: Mutex<SchedulerState>,
    wake: Notify,
}

impl std::fmt::Debug for FetcherService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetcherService")
            .field("fetcher", &self.fetcher)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl FetcherService {
    /// A scheduler running `fetcher`'s rounds over the set `source` yields,
    /// as `config` says. Fails on a malformed `exclude` pattern.
    pub fn new(
        fetcher: Arc<RepositoryFetcher>,
        source: Arc<dyn RepositorySetSource>,
        config: FetcherConfig,
    ) -> anyhow::Result<Arc<Self>> {
        let home = fetcher.environment_var("HOME").map(std::path::PathBuf::from);
        let exclusions = Exclusions::new(&config.exclude, home.as_deref())?;
        Ok(Arc::new(Self {
            fetcher,
            source,
            config,
            exclusions,
            state: Mutex::new(SchedulerState::default()),
            wake: Notify::new(),
        }))
    }

    /// The fetcher whose rounds this schedules (for consumers: reads,
    /// `keep`, `MirrorReader`).
    pub fn fetcher(&self) -> &Arc<RepositoryFetcher> {
        &self.fetcher
    }

    /// The configuration.
    pub fn config(&self) -> &FetcherConfig {
        &self.config
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SchedulerState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Run passes until the task is aborted: one at once, then one every
    /// `pass_interval` or as soon as a nudge wakes it.
    pub fn spawn(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            info!(
                interval_secs = service.config.interval.as_secs(),
                dormant_interval_secs = service.config.dormant_interval.as_secs(),
                "repository fetcher: started"
            );
            loop {
                if let Err(error) = service.pass().await {
                    warn!("repository fetcher: pass failed: {error:#}");
                }
                tokio::select! {
                    () = tokio::time::sleep(service.config.pass_interval) => {}
                    () = service.wake.notified() => {}
                }
            }
        })
    }

    /// The current repository set.
    pub fn members(&self) -> RepositorySet {
        self.lock().set.clone()
    }

    /// Whether the scheduler considers the machine offline.
    pub fn is_offline(&self) -> bool {
        self.lock().offline.is_some()
    }

    /// Whether no round is running or awaiting its verdict.
    pub fn is_idle(&self) -> bool {
        let state = self.lock();
        state.observing.is_empty() && state.pending.is_empty() && state.recording == 0
    }

    /// Wait until no round is running or awaiting its verdict, at most
    /// `limit`; answers whether that happened.
    pub async fn settle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while !self.is_idle() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        true
    }

    /// Recompute the repository set now (§ "Which repositories"), and answer
    /// it.
    pub async fn refresh_set(&self) -> anyhow::Result<RepositorySet> {
        let store = RepositoryFetcherStore::new(self.fetcher.db.pool());
        store.delete_expired_interests().await?;
        let inputs = self.source.inputs().await?;
        let set = self
            .fetcher
            .compute_set(&inputs, &self.exclusions, self.config.active_window)
            .await?;
        let mut state = self.lock();
        state.set = set.clone();
        state.set_at = Some(Instant::now());
        state.set_dirty = false;
        Ok(set)
    }

    /// Run one pass (module documentation) and answer how many rounds it
    /// started. The rounds run on their own tasks.
    pub async fn pass(self: &Arc<Self>) -> anyhow::Result<usize> {
        let stale = {
            let state = self.lock();
            state.set_dirty || state.set_at.is_none_or(|at| at.elapsed() >= self.config.set_refresh)
        };
        if stale {
            self.refresh_set().await?;
        }
        self.resolve_stale_pending().await;
        self.retire_if_due().await;
        let due = RepositoryFetcherStore::new(self.fetcher.db.pool()).due_remotes().await?;
        let started = self.pick(due);
        for key in &started {
            self.start_round(key.clone());
        }
        Ok(started.len())
    }

    /// Choose the rounds to start now from the due remotes, within the
    /// limits, and mark them observing.
    fn pick(&self, due: Vec<RemoteRef>) -> Vec<RemoteRef> {
        let mut state = self.lock();
        let interval = self.config.interval;
        state.cooling.retain(|_, at| at.elapsed() < interval);
        let mut started = Vec::new();
        let mut try_start = |state: &mut SchedulerState, key: &RemoteRef| -> bool {
            let Some(member) = state.set.get(key).cloned() else {
                return false;
            };
            if state.in_flight(key)
                || state.cooling.contains_key(key)
                || state.observing.len() >= self.config.max_concurrent.max(1)
            {
                return false;
            }
            if let Some(host) = &member.host {
                if state.per_host(host) >= self.config.max_per_host.max(1) {
                    return false;
                }
            }
            state.observing.insert(key.clone(), member.host.clone());
            started.push(key.clone());
            true
        };
        let offline = state.offline.clone();
        for key in &due {
            let network = state.set.get(key).is_some_and(|member| member.network);
            // Offline: network rounds wait for the probe below.
            if network && offline.is_some() {
                continue;
            }
            try_start(&mut state, key);
        }
        if let Some(offline) = offline {
            if offline.last_probe.elapsed() >= interval {
                // The next network remote after the one probed last.
                let network: Vec<RemoteRef> = state
                    .set
                    .iter()
                    .filter(|(_, member)| member.network)
                    .map(|(key, _)| key.clone())
                    .collect();
                let after = offline
                    .last_probed
                    .as_ref()
                    .and_then(|last| network.iter().position(|key| key > last).or(Some(0)));
                let order = network.iter().cycle().skip(after.unwrap_or(0)).take(network.len());
                for key in order.cloned().collect::<Vec<_>>() {
                    if try_start(&mut state, &key) {
                        state.offline = Some(Offline {
                            last_probe: Instant::now(),
                            last_probed: Some(key.clone()),
                        });
                        debug!(remote = %key.1, "repository fetcher: offline; probing one remote");
                        break;
                    }
                }
            }
        }
        started
    }

    fn start_round(self: &Arc<Self>, key: RemoteRef) {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let observation = service.fetcher.observe_round(&key.0, &key.1).await;
            service.finish_round(key, observation).await;
        });
    }

    /// Record a finished round, or hold a connectivity failure for the
    /// offline verdict (module documentation).
    async fn finish_round(&self, key: RemoteRef, observation: anyhow::Result<RoundObservation>) {
        let observation = match observation {
            Ok(observation) => observation,
            Err(error) => {
                warn!(remote = %key.1, "repository fetcher: the round could not run: {error:#}");
                let mut state = self.lock();
                state.observing.remove(&key);
                state.cooling.insert(key, Instant::now());
                return;
            }
        };
        enum Then {
            Wait,
            Offline(Vec<RoundObservation>),
            Record {
                observation: RoundObservation,
                failures: Vec<RoundObservation>,
                resumed: bool,
            },
        }
        let then = {
            let mut state = self.lock();
            // Counted before `observing` lets the round go, so the round is
            // never idle between the two; released after the match below.
            state.recording += 1;
            let host = state.observing.remove(&key).flatten();
            let network = state.set.get(&key).is_some_and(|member| member.network);
            if network && observation.is_connectivity_failure() {
                if state.offline.is_some() {
                    Then::Offline(vec![observation])
                } else {
                    state.pending.push(PendingFailure {
                        observation,
                        host,
                        since: Instant::now(),
                    });
                    if state.offline_evident() {
                        state.offline = Some(Offline {
                            last_probe: Instant::now(),
                            last_probed: Some(key.clone()),
                        });
                        warn!("repository fetcher: offline; network rounds pause");
                        Then::Offline(
                            state.pending.drain(..).map(|pending| pending.observation).collect(),
                        )
                    } else {
                        Then::Wait
                    }
                }
            } else if network && observation.reached_remote() {
                let resumed = state.offline.take().is_some();
                if resumed {
                    info!("repository fetcher: online again; overdue remotes are due");
                }
                Then::Record {
                    observation,
                    failures: state.pending.drain(..).map(|pending| pending.observation).collect(),
                    resumed,
                }
            } else {
                Then::Record {
                    observation,
                    failures: Vec::new(),
                    resumed: false,
                }
            }
        };
        match then {
            Then::Wait => {}
            Then::Offline(observations) => {
                for observation in observations {
                    if let Err(error) = self.fetcher.record_offline(observation).await {
                        warn!("repository fetcher: cannot record an offline round: {error:#}");
                    }
                }
            }
            Then::Record {
                observation,
                failures,
                resumed,
            } => {
                for observation in std::iter::once(observation).chain(failures) {
                    if let Err(error) = self.fetcher.record_observation(observation).await {
                        warn!("repository fetcher: cannot record a round: {error:#}");
                    }
                }
                if resumed {
                    let store = RepositoryFetcherStore::new(self.fetcher.db.pool());
                    if let Err(error) = store
                        .make_unconfirmed_due_now(
                            secs(self.config.interval),
                            secs(self.config.dormant_interval),
                        )
                        .await
                    {
                        warn!(
                            "repository fetcher: cannot reschedule after going online: {error:#}"
                        );
                    }
                    self.wake.notify_one();
                }
            }
        }
        let mut state = self.lock();
        state.recording = state.recording.saturating_sub(1);
    }

    /// Record, as ordinary failures, connectivity failures that waited a
    /// whole active interval without a verdict.
    async fn resolve_stale_pending(&self) {
        let stale: Vec<RoundObservation> = {
            let mut state = self.lock();
            let interval = self.config.interval;
            let (stale, waiting): (Vec<_>, Vec<_>) =
                state.pending.drain(..).partition(|pending| pending.since.elapsed() >= interval);
            state.pending = waiting;
            stale.into_iter().map(|pending| pending.observation).collect()
        };
        for observation in stale {
            if let Err(error) = self.fetcher.record_observation(observation).await {
                warn!("repository fetcher: cannot record a round: {error:#}");
            }
        }
    }

    /// At most once per [`RETIREMENT_CHECK`], retire the mirrors (and models)
    /// of remotes out of the set for `mirror-retention`.
    async fn retire_if_due(&self) {
        let keep: BTreeMap<String, BTreeSet<String>> = {
            let mut state = self.lock();
            if state.retired_at.is_some_and(|at| at.elapsed() < RETIREMENT_CHECK) {
                return;
            }
            state.retired_at = Some(Instant::now());
            let mut keep: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (org, remote) in state.set.keys().chain(state.observing.keys()) {
                keep.entry(org.clone()).or_default().insert(remote.clone());
            }
            keep
        };
        let store = RepositoryFetcherStore::new(self.fetcher.db.pool());
        let orgs = match store.org_ids().await {
            Ok(orgs) => orgs,
            Err(error) => {
                warn!("repository fetcher: cannot list organizations: {error:#}");
                return;
            }
        };
        for org in orgs {
            let empty = BTreeSet::new();
            let ids = keep.get(&org).unwrap_or(&empty);
            match self.fetcher.retire_unused(&org, ids, self.config.mirror_retention).await {
                Ok(retired) if !retired.is_empty() => {
                    info!(org = %org, count = retired.len(), "repository fetcher: retired unused mirrors");
                }
                Ok(_) => {}
                Err(error) => warn!(org = %org, "repository fetcher: retirement failed: {error:#}"),
            }
        }
    }

    /// Put a registered remote in the set at once (a nudge or an interest
    /// registered between set refreshes), unless `exclude` removes it.
    async fn admit(&self, org_id: &str, remote_id: &str, tier: RemoteTier) -> anyhow::Result<bool> {
        let Some(spec) = self.fetcher.spec_or_stored(org_id, remote_id).await? else {
            return Ok(false);
        };
        if self.exclusions.excludes_remote(&spec.key) {
            return Ok(false);
        }
        let mut state = self.lock();
        let member = state
            .set
            .entry((org_id.to_string(), remote_id.to_string()))
            .or_insert_with(|| SetMember::of(&spec, tier));
        if tier == RemoteTier::Active {
            member.tier = RemoteTier::Active;
        }
        Ok(true)
    }

    /// Ask for a round of a remote now (§ "Nudges"): coalesced with a round
    /// running or waiting, and with a nudge of the same remote less than
    /// `nudge_spacing` ago.
    pub async fn request_refresh(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> anyhow::Result<NudgeOutcome> {
        let key = (org_id.to_string(), remote_id.to_string());
        {
            let mut state = self.lock();
            if state.in_flight(&key)
                || state
                    .nudged
                    .get(&key)
                    .is_some_and(|at| at.elapsed() < self.config.nudge_spacing)
            {
                return Ok(NudgeOutcome::Coalesced);
            }
            let spacing = self.config.nudge_spacing;
            state.nudged.retain(|_, at| at.elapsed() < spacing);
            state.nudged.insert(key.clone(), Instant::now());
        }
        let tier = RepositoryFetcherStore::new(self.fetcher.db.pool())
            .remote(org_id, remote_id)
            .await?
            .map(|record| record.tier);
        let admitted = match tier {
            Some(tier) => self.admit(org_id, remote_id, tier).await?,
            None => false,
        };
        if !admitted
            || !RepositoryFetcherStore::new(self.fetcher.db.pool())
                .make_due_now(org_id, remote_id)
                .await?
        {
            self.lock().nudged.remove(&key);
            return Ok(NudgeOutcome::Unknown);
        }
        self.lock().cooling.remove(&key);
        self.wake.notify_one();
        Ok(NudgeOutcome::Scheduled)
    }

    /// Nudge the remotes that matter of every member repository of the
    /// workspace `path` belongs to (session finalization, § "Nudges"),
    /// registering any not yet known; answers each remote's outcome.
    pub async fn request_refresh_for_checkout(
        &self,
        org_id: &str,
        path: &Path,
    ) -> anyhow::Result<Vec<(String, NudgeOutcome)>> {
        let mut outcomes = Vec::new();
        for candidate in self.source.expand(org_id, path).await? {
            for spec in self.fetcher.register_checkout_remotes(&candidate, &self.exclusions).await {
                // The checkout was just used: its remotes are active.
                let store = RepositoryFetcherStore::new(self.fetcher.db.pool());
                store.set_tier(org_id, &spec.remote_id, RemoteTier::Active).await?;
                self.admit(org_id, &spec.remote_id, RemoteTier::Active).await?;
                let outcome = self.request_refresh(org_id, &spec.remote_id).await?;
                if !outcomes.iter().any(|(id, _)| id == &spec.remote_id) {
                    outcomes.push((spec.remote_id.clone(), outcome));
                }
            }
        }
        Ok(outcomes)
    }

    /// Register (or renew) a consumer's interest in a registered remote for
    /// `ttl` (§ "Which repositories", item 4): the remote joins the set at
    /// once, active, and stays while the interest is live.
    pub async fn register_interest(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
        ttl: Duration,
    ) -> anyhow::Result<InterestRecord> {
        let interest =
            self.fetcher.register_interest(org_id, remote_id, consumer, key, ttl).await?;
        RepositoryFetcherStore::new(self.fetcher.db.pool())
            .set_tier(org_id, remote_id, RemoteTier::Active)
            .await?;
        self.admit(org_id, remote_id, RemoteTier::Active).await?;
        Ok(interest)
    }

    /// Withdraw a consumer's interest; the remote leaves the set at the next
    /// refresh unless something else keeps it.
    pub async fn release_interest(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
    ) -> anyhow::Result<bool> {
        let released = self.fetcher.release_interest(org_id, remote_id, consumer, key).await?;
        self.lock().set_dirty = true;
        Ok(released)
    }
}
