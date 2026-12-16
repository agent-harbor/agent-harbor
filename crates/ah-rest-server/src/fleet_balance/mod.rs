// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance on the server (`specs/Fleet-Balance/Balance-Model.md`,
//! Interfaces and Snapshot additions; milestone FBAL-M2 of
//! `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`): where
//! `GET /api/v1/fleet/balance` and the fleet event stream read the snapshot
//! from, and the aggregator that computes it from the live fleet.
//!
//! * [`FleetBalanceSource`] is what [`AppState::fleet_balance`] holds: one
//!   snapshot per organization, so one organization's fleet is never served
//!   to another (Fleet-Capacity.md, Surfaces: "Visibility follows
//!   `ah executor list`"). A source is either *computed*
//!   ([`FleetBalanceSource::computed`]: the server's aggregator,
//!   [`start_fleet_balance_aggregator`], samples the fleet and publishes) or
//!   *scripted* ([`fleet_balance_channel`]: a test or a fixture server holds
//!   the [`FleetBalancePublisher`] and publishes whole snapshots).
//! * [`providers`] holds the seams for the inputs no code measures yet
//!   (Signal 1's host measures, Signal 3's ready work, the operator signals);
//!   their production implementations report every such input as missing, so
//!   the snapshot counts it under `unknown` instead of guessing; the ready
//!   work alone is read, from the hosted checkout's index ([`ready_work`]),
//!   and is unknown on a server that hosts none.
//! * [`signal2`] is Fleet-Capacity.md Signal 2, the account verdict, as a pure
//!   function of an account's served limits.
//! * `gather` reads the rest of the inputs from the server's own state:
//!   executors (identity, presence, features, ownership), running work per
//!   requirement class, accounts and the work waiting in the inbox.
//!
//! Each organization's snapshot sits in a [`tokio::sync::watch`] channel,
//! because the endpoints need exactly its semantics: the latest value for a
//! `GET`, and a wake-up per change for a stream, with a slow reader seeing
//! the newest snapshot rather than a backlog of stale ones. A `GET` reads the
//! cached value and never computes; the aggregator recomputes on its sample
//! interval and on relevant changes.
//!
//! [`AppState::fleet_balance`]: crate::state::AppState::fleet_balance

mod aggregator;
mod gather;
pub mod history;
pub mod metrics;
pub mod providers;
pub mod ready_work;
pub mod signal2;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_fleet_balance::BalanceConfig;
use ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot;
use tokio::sync::{Notify, watch};

pub use aggregator::start_fleet_balance_aggregator;
pub use gather::{GatherError, gather_inputs};
pub use providers::{
    HostMeasuresProvider, HostReading, OperatorSignalsProvider, ReadyWork, ReadyWorkProvider,
    UnmeasuredHosts, UnmeasuredOperator,
};
pub use ready_work::HostedCheckoutReadyWork;

/// The latest snapshot, `None` until the first is published.
pub type LatestSnapshot = Option<Arc<FleetBalanceSnapshot>>;

/// How long the aggregator waits after a change notice before it samples, so
/// a burst of changes (a batch of limit observations, several sessions
/// parking at once) costs one sample, not one per change. It is also the
/// shortest gap between two change-driven samples, unless the next interval
/// sample comes sooner (a change never defers one): on a server that keeps
/// the persisted wait state every session event but a tool call wakes the
/// inbox's change signal (`crate::inbox::InboxTracker`), so a busy daemon
/// samples at most this often.
pub const DEFAULT_CHANGE_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(2);

/// What a computed source samples with: the model's configuration and the
/// providers of the inputs no code measures yet.
#[derive(Clone)]
pub struct FleetBalanceSettings {
    /// The `fleet.balance.*` configuration (its `sample_interval` is the
    /// aggregator's interval and the snapshot's `sample_interval_seconds`).
    pub config: BalanceConfig,
    /// Signal 1: each executor's host-room verdict and measures.
    pub host_measures: Arc<dyn HostMeasuresProvider>,
    /// Signal 3: each organization's ready work per requirement class.
    pub ready_work: Arc<dyn ReadyWorkProvider>,
    /// The operator signals (Operator-Capacity.md).
    pub operator: Arc<dyn OperatorSignalsProvider>,
    /// [`DEFAULT_CHANGE_DEBOUNCE`] unless a test shortens it.
    pub change_debounce: std::time::Duration,
    /// The priors of `burn_per_session_w` until it is measured
    /// (Balance-Model.md, Inference supply `I`).
    pub burn_priors: signal2::BurnPriors,
}

impl std::fmt::Debug for FleetBalanceSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetBalanceSettings")
            .field("config", &self.config)
            .field("change_debounce", &self.change_debounce)
            .finish_non_exhaustive()
    }
}

impl Default for FleetBalanceSettings {
    /// The spec's configuration and the production providers, which report
    /// every unmeasured input as missing; the ready work is read from the
    /// hosted checkout, if any.
    fn default() -> Self {
        Self {
            config: BalanceConfig::default(),
            host_measures: Arc::new(UnmeasuredHosts),
            ready_work: Arc::new(HostedCheckoutReadyWork),
            operator: Arc::new(UnmeasuredOperator),
            change_debounce: DEFAULT_CHANGE_DEBOUNCE,
            burn_priors: signal2::BurnPriors::default(),
        }
    }
}

/// One organization's channel and when a reader last asked for it.
#[derive(Debug)]
struct OrgChannel {
    sender: watch::Sender<LatestSnapshot>,
    /// The last `GET` or subscription of the organization; its creation when
    /// a publish created it.
    last_read: Instant,
    /// Whether the aggregator has sampled (or tried to sample) the
    /// organization since [`Self::last_read`]. An organization is never
    /// dropped before that: a sample slower than the idle bound (another
    /// organization's, or a debounce) would otherwise drop an organization
    /// asked about during it before its first snapshot, and it would never
    /// be computed.
    sampled_since_read: bool,
}

/// What a source and its publisher share.
#[derive(Debug)]
struct Shared {
    /// One channel per organization asked about or published for. A channel
    /// is created on the first `GET` or subscription of an organization, so
    /// the aggregator learns which organizations are asked for, and is
    /// dropped by [`Shared::forget_idle`] once nobody reads it.
    channels: Mutex<HashMap<String, OrgChannel>>,
    /// Woken when an organization is asked for the first time, so the
    /// aggregator samples it without waiting a whole interval.
    asked: Notify,
    /// `Some` for a computed source: what the aggregator samples with.
    settings: Option<FleetBalanceSettings>,
    /// How many snapshots have been published, for every organization: what
    /// a test counts to tell a `GET` served from the cache from one that
    /// computed.
    published: AtomicU64,
}

impl Shared {
    fn new(settings: Option<FleetBalanceSettings>) -> Arc<Self> {
        Arc::new(Self {
            channels: Mutex::new(HashMap::new()),
            asked: Notify::new(),
            settings,
            published: AtomicU64::new(0),
        })
    }

    /// The channel of `org_id`, created when it does not exist yet. A
    /// channel created by a reader (`announce`) is announced to the
    /// aggregator; one created by a publish is not, since its organization is
    /// being sampled already.
    fn channel(&self, org_id: &str, announce: bool) -> watch::Sender<LatestSnapshot> {
        // A poisoned lock still holds a usable map: every write to it is a
        // single insert, update or removal.
        let mut channels = self.channels.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(channel) = channels.get_mut(org_id) {
            if announce {
                channel.last_read = Instant::now();
                channel.sampled_since_read = false;
            }
            return channel.sender.clone();
        }
        let (sender, _) = watch::channel(None);
        channels.insert(
            org_id.to_string(),
            OrgChannel {
                sender: sender.clone(),
                last_read: Instant::now(),
                // A publish samples it; a reader's channel waits for one.
                sampled_since_read: !announce,
            },
        );
        drop(channels);
        if announce {
            // `notify_one` keeps a permit when the aggregator is not waiting,
            // so a request that arrives while it samples is not lost.
            self.asked.notify_one();
        }
        sender
    }

    fn known_orgs(&self) -> Vec<String> {
        let channels = self.channels.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut orgs: Vec<String> = channels.keys().cloned().collect();
        orgs.sort();
        orgs
    }

    /// Records that the aggregator sampled (or tried to sample) `org_id`.
    fn mark_sampled(&self, org_id: &str) {
        let mut channels = self.channels.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(channel) = channels.get_mut(org_id) {
            channel.sampled_since_read = true;
        }
    }

    /// Drops the channel of every organization not in `keep` that has no
    /// stream open on it, has not been read for `idle`, and has been sampled
    /// (or tried) since it was last read: the aggregator
    /// stops sampling it, and its next `GET` or subscription announces it
    /// again. Without this the registry would only grow, and an organization
    /// asked about once would be sampled for the server's lifetime.
    fn forget_idle(&self, keep: &std::collections::BTreeSet<String>, idle: Duration) {
        let mut channels = self.channels.lock().unwrap_or_else(|poison| poison.into_inner());
        channels.retain(|org, channel| {
            keep.contains(org)
                || channel.sender.receiver_count() > 0
                || !channel.sampled_since_read
                || channel.last_read.elapsed() < idle
        });
    }

    fn publish(&self, org_id: &str, snapshot: FleetBalanceSnapshot) {
        // `send_replace` rather than `send`, which refuses to store a value
        // while no receiver is subscribed: the current snapshot must be there
        // for the next `GET` whether or not anyone is reading now.
        self.channel(org_id, false).send_replace(Some(Arc::new(snapshot)));
        self.published.fetch_add(1, Ordering::SeqCst);
    }
}

/// The writing end of a scripted source: whoever scripts the balance.
#[derive(Debug)]
pub struct FleetBalancePublisher {
    shared: Arc<Shared>,
}

/// The reading end the handlers hold, through [`AppState::fleet_balance`].
/// Cheap to clone.
///
/// [`AppState::fleet_balance`]: crate::state::AppState::fleet_balance
#[derive(Debug, Clone)]
pub struct FleetBalanceSource {
    shared: Arc<Shared>,
}

/// A connected publisher and scripted source with no snapshot yet. No
/// aggregator samples a scripted source: only the publisher writes it.
pub fn fleet_balance_channel() -> (FleetBalancePublisher, FleetBalanceSource) {
    let shared = Shared::new(None);
    (
        FleetBalancePublisher {
            shared: Arc::clone(&shared),
        },
        FleetBalanceSource { shared },
    )
}

impl FleetBalancePublisher {
    /// Makes `snapshot` the current one of `org_id` and wakes every stream
    /// open on that organization.
    pub fn publish(&self, org_id: &str, snapshot: FleetBalanceSnapshot) {
        self.shared.publish(org_id, snapshot);
    }
}

impl FleetBalanceSource {
    /// A source the server computes: [`start_fleet_balance_aggregator`]
    /// samples the fleet with `settings` and publishes into it. The unified
    /// server installs one (`ah-cli`'s `daemon::runtime`), so `ah daemon` and
    /// the hub (`ah server start`) compute the balance; the standalone
    /// `ah-rest-server` binary (`src/main.rs`, which the access point's NixOS
    /// module runs) installs none and answers `501`. Until the first sample
    /// of an organization is published its `GET` answers `501`
    /// (Balance-Model.md, Interfaces).
    pub fn computed(settings: FleetBalanceSettings) -> Self {
        Self {
            shared: Shared::new(Some(settings)),
        }
    }

    /// The current snapshot of `org_id`, if one has been published. Reading
    /// never computes; asking about an organization for the first time
    /// makes the aggregator sample it.
    pub fn current(&self, org_id: &str) -> LatestSnapshot {
        self.shared.channel(org_id, true).borrow().clone()
    }

    /// A fresh receiver for one stream subscriber of `org_id`. Its first read
    /// yields the current value (see
    /// `tokio_stream::wrappers::WatchStream::new`).
    pub fn subscribe(&self, org_id: &str) -> watch::Receiver<LatestSnapshot> {
        self.shared.channel(org_id, true).subscribe()
    }

    /// How many snapshots have been published so far, for any organization.
    pub fn published(&self) -> u64 {
        self.shared.published.load(Ordering::SeqCst)
    }

    /// The settings of a computed source; `None` for a scripted one.
    pub fn settings(&self) -> Option<&FleetBalanceSettings> {
        self.shared.settings.as_ref()
    }

    /// The organizations asked about or published for so far, sorted.
    pub(crate) fn known_orgs(&self) -> Vec<String> {
        self.shared.known_orgs()
    }

    /// Forgets the organizations nobody reads ([`Shared::forget_idle`]).
    pub(crate) fn forget_idle(&self, keep: &std::collections::BTreeSet<String>, idle: Duration) {
        self.shared.forget_idle(keep, idle);
    }

    /// Records that the aggregator sampled (or tried to sample) `org_id`
    /// ([`Shared::mark_sampled`]).
    pub(crate) fn mark_sampled(&self, org_id: &str) {
        self.shared.mark_sampled(org_id);
    }

    /// Resolves when an organization is asked about for the first time.
    pub(crate) async fn asked(&self) {
        self.shared.asked.notified().await;
    }

    pub(crate) fn publish(&self, org_id: &str, snapshot: FleetBalanceSnapshot) {
        self.shared.publish(org_id, snapshot);
    }
}

/// The organization whose snapshot a request for `org_id` reads.
///
/// A single-user deployment has one fleet: every request resolves to its one
/// organization, whatever tenant label a local gateway stamped
/// ([`crate::executor_presence::PresenceScope::for_request`]), so its
/// snapshot is kept under [`ah_local_db::DEFAULT_TENANT_ID`]. A multi-tenant
/// request reads its own organization's.
pub fn balance_org(mode: crate::config::DeploymentMode, org_id: &str) -> String {
    match mode {
        crate::config::DeploymentMode::SingleUser => ah_local_db::DEFAULT_TENANT_ID.to_string(),
        crate::config::DeploymentMode::MultiTenant => org_id.to_string(),
    }
}
