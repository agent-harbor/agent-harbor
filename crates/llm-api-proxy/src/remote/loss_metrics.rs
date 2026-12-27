// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unspent Limits Loss on the proxy's exporter (milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`, requirement
//! [LOSS-AREQ1](../../../../specs/Loss-Metrics.md#loss-areq1)).
//!
//! Two counter families:
//!
//! - `ah_llm_proxy_account_unspent_limit_loss_ratio_total{agent,account,window,cause}`:
//!   the share of a limit window left at its reset, in fractions of one
//!   window; `cause` is `expired` (a loss) or `claimed` (a banked-reset claim
//!   ended the window).
//! - `ah_llm_proxy_account_windows_ended_total{agent,account,window,outcome}`:
//!   windows ended, by `loss`, `spent`, `limited`, `unknown` or `unreachable`.
//!
//! Two gauge families (milestone LSM3, [LOSS-AREQ2](../../../../specs/Loss-Metrics.md#loss-areq2))
//! make the share at risk visible while a window still runs, see
//! [`render_at_risk`]:
//!
//! - `ah_llm_proxy_account_unspent_ratio{agent,account,window}`
//! - `ah_llm_proxy_account_hours_to_reset{agent,account,window}`
//!
//! The labels are closed sets and account names (LOSS-INV3): no session id,
//! prompt, model or path can reach them, because [`render_loss`] builds every
//! label from [`ah_credentials::unspent_loss::LossTotals`], which holds none.
//!
//! **Where the numbers come from.** The proxy keeps no limit history of its
//! own: [`LossFeed`] reads the hub's stored history (AL18) through a
//! [`LimitHistorySource`] and runs the detector of
//! `ah_credentials::unspent_loss` over it, so a proxy restart judges the
//! same windows alike (LOSS-INV2). The read is cached for [`REFRESH_INTERVAL_MS`]
//! because a scrape must not become one request per account and window. A
//! history that cannot be read is skipped and logged, and the process
//! [`LossLedger`] keeps every counter from falling because of it.
//!
//! # A scrape never waits on the hub (LOSS-AREQ6)
//!
//! [`LossFeed::collect`], which the status document and `/metrics` call,
//! returns the last computed totals at once. When they are older than
//! [`REFRESH_INTERVAL_MS`] it spawns one background refresh; a refresh already
//! running is marked by a flag that a drop guard clears, so later scrapes start
//! no other and a refresh that fails or panics never blocks the next one.
//! Each history read has its own [`READ_TIMEOUT`], at most
//! [`READ_CONCURRENCY`] run at once, so a refresh over `n` account-windows ends
//! within `ceil(n / 8) x 5` seconds however slow the hub is. Two more families
//! keep a hub outage visible while the counters hold their last values:
//! `ah_llm_proxy_loss_last_refresh_timestamp_seconds` and
//! `ah_llm_proxy_loss_history_reads_total{result}`. Before D9 of LSM8 the
//! render held the cache lock across every read, and a slow hub took every
//! proxy series out of the scrape for minutes at a time.
//!
//! # Counted per process, from 0 (LOSS-AREQ7)
//!
//! Prometheus' `increase()` ignores the first sample of a series, so a series
//! born at a value hides that value: born at an account's lifetime loss (the
//! 7 to 9 account-weeks OBS-M13 saw on 2026-12-01), it made the 7-day and
//! 14-day rules read 0 while losses existed. The exporter therefore counts
//! **per process**: a window counts only when its end became certain at or
//! after the start of the process ([`LossFeed::count_from`]; unset, the first
//! scrape's clock) ([`EndedWindow::known_at_ms`]). That is the end itself,
//! except for an early provider reset, which no process can report until six
//! hours later: a restart in those hours leaves it to the new process.
//! Every account-wide window of every account in the status is declared at 0
//! from that first scrape, before any history is read
//! ([`ZERO_BORN_PRIORITY`]), so every exported value starts at 0 and only
//! rises, and a restart is an ordinary counter reset.
//!
//! The lifetime totals are the hub's: today the detector over its limit
//! history, which `ah credentials status` runs (and which history retention
//! prunes); the window-outcome rows of the Design, once they are built. The
//! exported counters are a
//! stated lower bound: a window that ends while no proxy runs, or after a process's
//! last refresh, is never in them, so `increase()` over days under-counts across restarts and outages.
//! The refresh timestamp and the read counter (LOSS-AREQ6) and the process
//! start time show where such a gap was.
//!
//! Within one process every exported value is monotone: [`LossLedger`] keeps
//! the windows this process has seen, each with its first outcome, so a
//! window the hub pruned, or one a later refresh judges otherwise, moves no
//! counter, and
//! the set of declared account-windows only grows, so no series ever
//! vanishes. This state lives in the process only: the hub holds no state
//! outside its database and the exporter adds none
//! ([MAS-INV29](../../../../specs/Credentials-Management.md)).
//!
//! # Cardinality (LOSS-INV3)
//!
//! Every account served has its `weekly` and `rolling_5h` account-windows declared, read or not
//! (Remote-LLM-Proxy.md#every-account-on-every-series). Seeding all seven series of an
//! account-window (`expired`, `claimed`, five outcomes) needs 560 series for 40 accounts, within
//! the 1000 of [LOSS-INV3](../../../../specs/Loss-Metrics.md#loss-invs), which holds all seven
//! levels for up to 142 account-windows (71 accounts with both windows). Past that, the seeds are
//! added in priority order, a whole level at a time, while the total stays within
//! [`MAX_SERIES`]; `claimed`, which no production source can produce yet, is the first left to be
//! born on its first occurrence. A series the bound leaves unseeded is born at its first event,
//! and `increase()` does not count that first event (it has no earlier sample to rise from). The
//! account-windows first declared in one scrape are granted the same number of levels, and keep
//! them for the life of the process (a level is never taken back, so a series never flips off);
//! account-windows that appear later are granted what the bound still allows, which can be fewer.
//! Seeding never takes the total past the bound, and a warning is logged when real series do.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ah_credentials::account_health::AccountHealthRecord;
use ah_credentials::unspent_loss::{
    EndedWindow, FixedClock, LimitHistorySource, LossLedger, LossTotals, MAX_SERIES, Outcome,
    RecordedStandings, WindowClass, WindowHistory, detect_windows, fault_spans,
};
use futures::StreamExt as _;

use super::injection::ServedAccounts;
use super::observability::{AccountStatus, WindowStatus};
use crate::admin::{MetricKind, PrometheusText};

/// How long a computed set of totals is reused before the hub's history is
/// read again.
pub const REFRESH_INTERVAL_MS: i64 = 5 * 60 * 1000;

/// How many history reads run at once.
pub const READ_CONCURRENCY: usize = 8;

/// How long one history read may take before it is skipped like a failed
/// read (LOSS-AREQ6). The exporter's own bound, independent of the HTTP
/// client's timeout, so no source can hold a refresh longer.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a scrape waits for another one to finish reading the account
/// registry, a small local file, and how long its own read may keep others out.
pub const REGISTRY_WAIT: Duration = Duration::from_secs(1);

/// The `result` label of `loss_history_reads_total`, in render order.
const READ_RESULTS: [&str; 3] = ["ok", "timeout", "failed"];
const READ_OK: usize = 0;
const READ_TIMED_OUT: usize = 1;
const READ_FAILED: usize = 2;

/// `agent, account, window label`: one account-window.
type AccountWindow = (String, String, &'static str);

/// One series an account-window is born with, at 0 (see the module docs).
#[derive(Debug, Clone, Copy)]
pub enum ZeroSeries {
    /// `account_unspent_limit_loss_ratio_total{cause="expired"}`.
    Expired,
    /// `account_unspent_limit_loss_ratio_total{cause="claimed"}`.
    Claimed,
    /// `account_windows_ended_total{outcome=...}`.
    Ended(Outcome),
}

/// The order in which the zero-born series are granted when the cardinality
/// bound cannot hold them all: the expired loss first (the loss itself), then
/// the outcomes the dashboards count per window, and `claimed` last because
/// nothing in production can claim yet (LSM2 open item). A level is added for
/// every account-window or not at all, so no account is left half seeded.
pub const ZERO_BORN_PRIORITY: [ZeroSeries; 7] = [
    ZeroSeries::Expired,
    ZeroSeries::Ended(Outcome::Loss),
    ZeroSeries::Ended(Outcome::Spent),
    ZeroSeries::Ended(Outcome::Limited),
    ZeroSeries::Ended(Outcome::Unknown),
    ZeroSeries::Ended(Outcome::Unreachable),
    ZeroSeries::Claimed,
];

type RatioKey = (String, String, &'static str, &'static str);
type EndedKey = (String, String, &'static str, &'static str);

/// The two families as exported: the ledger's totals with, for every `born`
/// account-window, the first `levels` of [`ZERO_BORN_PRIORITY`] added at 0
/// where it has no series of its own yet.
fn merged(
    totals: &LossTotals,
    born: &BTreeMap<AccountWindow, usize>,
) -> (BTreeMap<RatioKey, f64>, BTreeMap<EndedKey, f64>) {
    let mut ratio = BTreeMap::new();
    let mut ended = BTreeMap::new();
    for ((agent, account, window), levels) in born {
        for level in &ZERO_BORN_PRIORITY[..*levels] {
            let key = |label: &'static str| (agent.clone(), account.clone(), *window, label);
            match level {
                ZeroSeries::Expired => ratio.insert(key("expired"), 0.0),
                ZeroSeries::Claimed => ratio.insert(key("claimed"), 0.0),
                ZeroSeries::Ended(outcome) => ended.insert(key(outcome.label()), 0.0),
            };
        }
    }
    for (agent, account, window, cause, value) in totals.ratio_series() {
        ratio.insert(
            (agent.to_string(), account.to_string(), window, cause),
            value,
        );
    }
    for (agent, account, window, outcome, count) in totals.ended_series() {
        ended.insert(
            (agent.to_string(), account.to_string(), window, outcome),
            count as f64,
        );
    }
    (ratio, ended)
}

/// How many levels of [`ZERO_BORN_PRIORITY`] the account-windows in `fresh`
/// can all be born with, on top of the levels `born` already holds, so that the
/// two families stay within [`MAX_SERIES`]. A level that is already granted is
/// kept even when it is over the bound.
fn levels_within_bound(
    totals: &LossTotals,
    born: &BTreeMap<AccountWindow, usize>,
    fresh: &BTreeSet<AccountWindow>,
) -> usize {
    (0..=ZERO_BORN_PRIORITY.len())
        .take_while(|levels| {
            let mut trial = born.clone();
            trial.extend(fresh.iter().map(|window| (window.clone(), *levels)));
            let (ratio, ended) = merged(totals, &trial);
            ratio.len() + ended.len() <= MAX_SERIES
        })
        .last()
        .unwrap_or(0)
}

/// The ULL counters at one scrape.
#[derive(Debug, Clone, Default)]
pub struct LossStatus {
    /// What the exporter serves, from the hub's history.
    pub totals: LossTotals,
    /// The account-windows declared so far (the accounts of the status, and
    /// every window whose history was read), each with the number of
    /// [`ZERO_BORN_PRIORITY`] levels it is born with at 0.
    born: BTreeMap<AccountWindow, usize>,
    /// The history reads so far by result ([`READ_RESULTS`]); `None` without
    /// a history source, when the read counter has no series.
    pub reads: Option<[u64; 3]>,
    /// The clock (Unix ms) of the last refresh that read at least one
    /// history; `None` until one has.
    pub last_refresh_ms: Option<i64>,
}

impl LossStatus {
    /// Every sample of the two families as exported: `(ratio, ended)`.
    fn samples(&self) -> (BTreeMap<RatioKey, f64>, BTreeMap<EndedKey, f64>) {
        merged(&self.totals, &self.born)
    }
}

/// Everything [`LossFeed::collect`] reads besides the hub's history.
pub struct LossInputs<'a> {
    /// The accounts the proxy knows and the windows it has observed of them.
    pub accounts: &'a [AccountStatus],
    /// The health records, whose episodes are the observed account faults.
    pub health: &'a [AccountHealthRecord],
    /// The accounts' standing records (`MAS-AREQ8`) as
    /// [`LossFeed::read_registry`] answers them, or why the registry that holds
    /// them could not be read.
    pub standings: Result<&'a RecordedStandings, &'a str>,
    /// Now, Unix ms.
    pub now_ms: i64,
}

impl LossInputs<'_> {
    /// The same, owned, so that a refresh can run after the scrape returned.
    fn to_owned_inputs(&self) -> OwnedInputs {
        OwnedInputs {
            accounts: self.accounts.to_vec(),
            health: self.health.to_vec(),
            standings: self.standings.cloned().map_err(str::to_string),
            now_ms: self.now_ms,
        }
    }
}

/// The ULL state of one proxy: where its history comes from, the standing
/// records read so far, the last computed totals and the ledger of the windows seen.
/// Cheap to share: the state lives behind one [`Arc`] so the background refresh
/// can outlive the scrape that started it.
#[derive(Default)]
pub struct LossFeed {
    state: Arc<FeedState>,
}

#[derive(Default)]
struct FeedState {
    source: OnceLock<Arc<dyn LimitHistorySource>>,
    /// The standing records read by this process, the earlier ones of each
    /// account included. Held while the registry is read, so the records are
    /// kept in the order they were read ([`LossFeed::read_registry`]).
    standings: tokio::sync::Mutex<RecordedStandings>,
    ledger: LossLedger,
    /// The account-windows ever declared or read, each with the zero-born
    /// levels it was granted when first seen: the set only grows and a granted level is
    /// never taken back, so no exported series vanishes or flaps. Process
    /// memory only (MAS-INV29).
    seeded: Mutex<BTreeMap<AccountWindow, usize>>,
    /// The last computed status and the `now_ms` it was computed for. A
    /// scrape only clones it, under a lock held for no await.
    last: Mutex<Option<(i64, LossStatus)>>,
    /// Set while a background refresh runs (single flight, LOSS-AREQ6).
    refreshing: AtomicBool,
    /// Serializes refreshes, the background one and [`LossFeed::refresh_now`],
    /// so the seeded set and the ledger see one computation at a time. Held
    /// only by refreshes, never by a scrape.
    refresh: tokio::sync::Mutex<()>,
    /// The history reads by result, indexed as [`READ_RESULTS`], and the clock
    /// of the last refresh that read at least one: under one lock, so a scrape
    /// sees both of a refresh or neither.
    published: Mutex<([u64; 3], Option<i64>)>,
    /// The start of this feed's counting ([`LossFeed::count_from`], else the
    /// clock of its first scrape): only windows whose end became certain at or
    /// after it are counted (LOSS-AREQ7).
    counted_from_ms: OnceLock<i64>,
}

/// What a refresh reads, owned so that it can run after the scrape returned.
struct OwnedInputs {
    accounts: Vec<AccountStatus>,
    health: Vec<AccountHealthRecord>,
    standings: Result<RecordedStandings, String>,
    now_ms: i64,
}

/// Clears [`FeedState::refreshing`] when the background refresh ends, however
/// it ends (a panic in the detector included).
struct RefreshFlag(Arc<FeedState>);

impl Drop for RefreshFlag {
    fn drop(&mut self) {
        self.0.refreshing.store(false, Ordering::Release);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl std::fmt::Debug for LossFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LossFeed")
            .field("source", &self.state.source.get().is_some())
            .finish_non_exhaustive()
    }
}

impl LossFeed {
    /// Read the hub's limit history from `source`. Set once; a second call is
    /// ignored and returns `false`.
    pub fn set_history_source(&self, source: Arc<dyn LimitHistorySource>) -> bool {
        self.state.source.set(source).is_ok()
    }

    /// Count the windows whose end became certain at or after `ms` (Unix ms), the start of
    /// the process (LOSS-AREQ7); `serve-remote` sets it when it starts. Unset,
    /// the clock of the first scrape is the start. Set once; a second call, or
    /// one after the first scrape, is ignored and returns `false`.
    pub fn count_from(&self, ms: i64) -> bool {
        self.state.counted_from_ms.set(ms).is_ok()
    }

    /// Read the account registry with `read`, one scrape at a time, and answer
    /// with every standing record this process has read: a record changed or
    /// cleared after a window's end hides the one in force at that end
    /// (LOSS-INV5). A scrape that has waited [`REGISTRY_WAIT`] for another one,
    /// or whose own read takes longer than that, still gets its accounts, but
    /// its standing records count as unread; the next scrape then goes ahead.
    pub async fn read_registry(
        &self,
        read: impl Future<Output = ServedAccounts>,
    ) -> ServedAccounts {
        let mut read = std::pin::pin!(read);
        let in_time = match tokio::time::timeout(REGISTRY_WAIT, self.state.standings.lock()).await {
            Ok(kept) => tokio::time::timeout(REGISTRY_WAIT, &mut read)
                .await
                .ok()
                .map(|served| (kept, served)),
            Err(_) => None,
        };
        let Some((mut kept, mut served)) = in_time else {
            let mut served = read.await;
            served.standings = Err("reading it takes too long".to_string());
            return served;
        };
        if let Ok(read) = &mut served.standings {
            *kept = std::mem::take(read).following(&kept);
            read.clone_from(&kept);
        }
        served
    }

    /// The totals to export at `inputs.now_ms`, without waiting on the hub
    /// (LOSS-AREQ6): the last computed totals, and before the first refresh
    /// has finished only the account-windows declared at 0 (LOSS-AREQ7). When they are older than
    /// [`REFRESH_INTERVAL_MS`] and no refresh runs, one is spawned on the
    /// current tokio runtime (none outside a runtime). Without a history source there is nothing to
    /// count and the families are served empty.
    pub async fn collect(&self, inputs: &LossInputs<'_>) -> LossStatus {
        if self.state.source.get().is_none() {
            return LossStatus::default();
        }
        self.state.counted_from_ms.get_or_init(|| inputs.now_ms);
        // Before the totals: a refresh publishes them in the other order.
        let published = self.state.published();
        let (stale, status) = match lock(&self.state.last).as_ref() {
            Some((at, status)) => (inputs.now_ms - *at >= REFRESH_INTERVAL_MS, status.clone()),
            None => (true, LossStatus::default()),
        };
        // Outside a tokio runtime nothing can run in the background: the last
        // values are served and no refresh starts.
        let runtime = match tokio::runtime::Handle::try_current() {
            Ok(runtime) if stale && !self.state.refreshing.swap(true, Ordering::AcqRel) => {
                Some(runtime)
            }
            _ => None,
        };
        if let Some(runtime) = runtime {
            let flag = RefreshFlag(self.state.clone());
            let owned = inputs.to_owned_inputs();
            let state = self.state.clone();
            runtime.spawn(async move {
                // Moved in, so the flag clears when this task ends.
                let _flag = flag;
                state.refresh_if_stale(&owned).await;
            });
        }
        self.state.current(status, published, inputs.accounts)
    }

    /// The totals at `inputs.now_ms`, waiting for a refresh when the last one
    /// is older than [`REFRESH_INTERVAL_MS`]: for tests and offline use, never
    /// for a scrape.
    pub async fn refresh_now(&self, inputs: &LossInputs<'_>) -> LossStatus {
        if self.state.source.get().is_none() {
            return LossStatus::default();
        }
        self.state.counted_from_ms.get_or_init(|| inputs.now_ms);
        let status = self.state.refresh_if_stale(&inputs.to_owned_inputs()).await;
        self.state.current(status, self.state.published(), inputs.accounts)
    }
}

impl FeedState {
    /// The read counter and the refresh timestamp as they are now. Taken before
    /// the totals, they are never ahead of them.
    fn published(&self) -> ([u64; 3], Option<i64>) {
        *lock(&self.published)
    }

    /// `status` as exported now: every account-wide window of `accounts`
    /// declared at 0 (LOSS-AREQ7), with the read counter and the refresh
    /// timestamp of [`FeedState::published`].
    fn current(
        &self,
        mut status: LossStatus,
        (reads, last_refresh_ms): ([u64; 3], Option<i64>),
        accounts: &[AccountStatus],
    ) -> LossStatus {
        status.born = self.grant(&status.totals, declared_windows(accounts));
        status.reads = Some(reads);
        status.last_refresh_ms = last_refresh_ms;
        status
    }

    /// Recompute the totals unless a refresh for a recent enough clock has
    /// finished meanwhile, and store them as the last status.
    async fn refresh_if_stale(&self, inputs: &OwnedInputs) -> LossStatus {
        let _serial = self.refresh.lock().await;
        if let Some((at, status)) = lock(&self.last).as_ref() {
            if inputs.now_ms - *at < REFRESH_INTERVAL_MS {
                return status.clone();
            }
        }
        let Some(source) = self.source.get() else {
            return LossStatus::default();
        };
        let standings = match &inputs.standings {
            Ok(standings) => standings,
            Err(error) => {
                // A verdict stays for the life of the process, and an account
                // may have been disabled since the registry was last read, so
                // nothing is judged: a later refresh still finds every window.
                // The last values are served until then.
                tracing::warn!(
                    %error,
                    "loss metrics: the account registry could not be read; no window is counted \
                     until it can be"
                );
                let status =
                    lock(&self.last).as_ref().map(|(_, status)| status.clone()).unwrap_or_default();
                *lock(&self.last) = Some((inputs.now_ms, status.clone()));
                return status;
            }
        };
        let (ended, read, counted) = self.recompute(source.as_ref(), inputs, standings).await;
        // A window seen by an earlier refresh keeps its outcome, and one the hub
        // has pruned since stays counted. Only windows whose end became certain
        // while this process counts are counted (LOSS-AREQ7), so every exported
        // value starts at 0.
        let counted_from = self.counted_from_ms.get().copied().unwrap_or(inputs.now_ms);
        for (kind, windows) in &ended {
            self.ledger.absorb(kind, windows, counted_from);
        }
        let status = self.seed(self.ledger.totals(), read);
        *lock(&self.last) = Some((inputs.now_ms, status.clone()));
        // Published only after the totals are, so a scrape that sees this
        // refresh's reads or timestamp also sees its totals.
        let mut published = lock(&self.published);
        let (reads, last_refresh_ms) = &mut *published;
        for (total, add) in reads.iter_mut().zip(counted) {
            *total += add;
        }
        if counted[READ_OK] > 0 {
            // A refresh that read nothing leaves the timestamp where it was,
            // so a hub outage shows as a timestamp that stops advancing.
            *last_refresh_ms = Some(inputs.now_ms);
        }
        status
    }

    /// Add the account-windows just read to the process' seeded set. The ones
    /// seen for the first time are granted, together, the most zero-born
    /// levels that keep the families within the cardinality bound; the ones
    /// seen before keep what they were granted.
    fn seed(&self, totals: LossTotals, read: BTreeSet<AccountWindow>) -> LossStatus {
        let born = self.grant(&totals, read);
        let status = LossStatus {
            totals,
            born,
            ..LossStatus::default()
        };
        let (ratio, ended) = status.samples();
        if ratio.len() + ended.len() > MAX_SERIES {
            // Levels already granted and real series are never taken back.
            tracing::warn!(
                series = ratio.len() + ended.len(),
                max = MAX_SERIES,
                "loss metrics: the loss series exceed the cardinality bound (LOSS-INV3)"
            );
        }
        status
    }

    /// Add `windows` to the declared set, granting the ones seen for the first
    /// time, together, the most zero-born levels that keep the families within
    /// the bound over `totals`; returns the declared set.
    fn grant(
        &self,
        totals: &LossTotals,
        windows: BTreeSet<AccountWindow>,
    ) -> BTreeMap<AccountWindow, usize> {
        let mut seeded = lock(&self.seeded);
        let fresh: BTreeSet<AccountWindow> =
            windows.into_iter().filter(|window| !seeded.contains_key(window)).collect();
        if !fresh.is_empty() {
            let levels = levels_within_bound(totals, &seeded, &fresh);
            seeded.extend(fresh.into_iter().map(|window| (window, levels)));
        }
        seeded.clone()
    }

    /// The ended windows of every history read, with its window kind, the
    /// account-windows whose history was read, and the reads by result.
    async fn recompute(
        &self,
        source: &dyn LimitHistorySource,
        inputs: &OwnedInputs,
        standings: &RecordedStandings,
    ) -> (
        Vec<(String, Vec<EndedWindow>)>,
        BTreeSet<AccountWindow>,
        [u64; 3],
    ) {
        let faults: BTreeMap<&str, Vec<_>> = inputs
            .health
            .iter()
            .map(|record| {
                (
                    record.account_id.as_str(),
                    fault_spans(record, inputs.now_ms),
                )
            })
            .collect();
        let reads = history_reads(&inputs.accounts);
        let clock = FixedClock::new(inputs.now_ms);
        let mut all_ended = Vec::new();
        // The account-windows whose history was read and accepted, declared at
        // 0 like the accounts of the status (LOSS-AREQ7).
        let mut read = BTreeSet::new();
        let mut failed = 0_usize;
        // The first failure's reason, for the one warning of the refresh: a
        // refused read names the scope the token lacks (LSM2b).
        let mut first_failure: Option<String> = None;
        let mut results = futures::stream::iter(reads)
            .map(|((id, kind), (agent, name))| async move {
                // A read that outlasts its timeout is dropped and skipped
                // like a failed read (LOSS-AREQ6).
                let history = tokio::time::timeout(READ_TIMEOUT, source.history(&id, &kind)).await;
                (id, kind, history, (agent, name))
            })
            .buffer_unordered(READ_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        // The reads finish in any order; the windows are counted in key order,
        // so the float sums of the loss counter do not depend on it.
        results.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let mut counted = [0_u64; 3];
        for (id, kind, history, (agent, name)) in results {
            let parsed = match history {
                Err(_elapsed) => Err((
                    READ_TIMED_OUT,
                    format!("timed out after {} s", READ_TIMEOUT.as_secs()),
                )),
                Ok(history) => history
                    .map_err(|error| format!("{error:#}"))
                    .and_then(|history| {
                        WindowHistory::from_hub_history(&history).map_err(|error| error.to_string())
                    })
                    .map_err(|error| (READ_FAILED, error)),
            };
            let history = match parsed {
                Ok(history) => {
                    counted[READ_OK] += 1;
                    history
                }
                Err((result, error)) => {
                    counted[result] += 1;
                    failed += 1;
                    tracing::debug!(account = %id, window = %kind, %error, "loss metrics: history not read");
                    first_failure.get_or_insert(error);
                    continue;
                }
            };
            let mut history = history;
            if let Some(spans) = faults.get(id.as_str()) {
                history.faults.clone_from(spans);
            }
            match detect_windows(&history, standings, &clock) {
                Ok(ended) => {
                    read.insert((agent, name, WindowClass::of_kind(&kind).label()));
                    all_ended.push((kind, ended));
                }
                Err(error) => {
                    failed += 1;
                    tracing::warn!(account = %id, window = %kind, %error, "loss metrics: history rejected");
                }
            }
        }
        if failed > 0 {
            tracing::warn!(
                failed,
                first = first_failure.as_deref().unwrap_or_default(),
                "loss metrics: some limit histories could not be read; their windows are not \
                 counted until the next refresh"
            );
        }
        (all_ended, read, counted)
    }
}

/// Every account-wide window of `accounts`: `(hub account id, window kind,
/// exported account-window)`. The hub's account id is `<agent>:<name>`
/// (`ah_account_limits::account_id`); scoped (per-model) windows are skipped,
/// as the detector reads the account-wide window only.
fn account_windows(
    accounts: &[AccountStatus],
) -> impl Iterator<Item = (String, String, AccountWindow)> + '_ {
    accounts.iter().flat_map(|account| {
        let id = format!("{}:{}", account.agent, account.account);
        account
            .windows
            .iter()
            .filter(|window| window.scope.is_empty())
            .map(move |window| {
                (
                    id.clone(),
                    window.window_kind.clone(),
                    (
                        account.agent.clone(),
                        account.account.clone(),
                        WindowClass::of_kind(&window.window_kind).label(),
                    ),
                )
            })
    })
}

/// The histories a refresh reads, `(hub account id, window kind)` to `(agent,
/// account)`: the weekly and the 5-hour window of every account, also of one
/// this process has seen no traffic of (LOSS-AREQ7), and every other
/// account-wide window it has observed.
fn history_reads(accounts: &[AccountStatus]) -> BTreeMap<(String, String), (String, String)> {
    let always = accounts.iter().flat_map(|account| {
        AT_RISK_WINDOWS.into_iter().map(move |(class, _)| {
            (
                (
                    format!("{}:{}", account.agent, account.account),
                    class.label().to_string(),
                ),
                (account.agent.clone(), account.account.clone()),
            )
        })
    });
    account_windows(accounts)
        .map(|(id, kind, (agent, name, _))| ((id, kind), (agent, name)))
        .chain(always)
        .collect()
}

/// The account-windows declared at 0 (LOSS-AREQ7): every account-wide window
/// read of `accounts`, and the `weekly` and `rolling_5h` windows of every
/// account, read or not, so an account is on both families from the moment
/// it is served (Remote-LLM-Proxy.md#every-account-on-every-series).
fn declared_windows(accounts: &[AccountStatus]) -> BTreeSet<AccountWindow> {
    account_windows(accounts)
        .map(|(.., window)| window)
        .chain(accounts.iter().flat_map(|account| {
            AT_RISK_WINDOWS.into_iter().map(|(class, _)| {
                (
                    account.agent.clone(),
                    account.account.clone(),
                    class.label(),
                )
            })
        }))
        .collect()
}

/// Write the two ULL families into `text`, with the refresh timestamp and the
/// read counter that keep a hub outage visible (LOSS-AREQ6).
pub fn render_loss(text: &mut PrometheusText, loss: &LossStatus) {
    render_refresh(text, loss);
    let (ratio, ended) = loss.samples();
    text.family(
        "account_unspent_limit_loss_ratio_total",
        MetricKind::Counter,
        "Share of a limit window left unspent when it reset, in fractions of one window, summed \
         over windows that ended with more than 5% unspent, by a reading at most six hours old, \
         and were never limited (cause expired) or that a banked-reset claim ended early (cause \
         claimed). Windows of an account whose standing was not good add nothing (outcome \
         unreachable). Each window is counted once, from the start of the process.",
        ratio.into_iter().map(|((agent, account, window, cause), value)| {
            (
                vec![
                    ("agent", agent),
                    ("account", account),
                    ("window", window.to_string()),
                    ("cause", cause.to_string()),
                ],
                value,
            )
        }),
    );
    text.family(
        "account_windows_ended_total",
        MetricKind::Counter,
        "Limit windows that ended, each counted once, from the start of the process, by outcome: \
         loss, spent (at most 5% unspent at the last reading), limited (a limit was recorded in \
         it), unknown (never read, more than 5% unspent at a last reading over six hours old, or \
         cut short by a reading of another reset) \
         or unreachable (the account's standing was not good at its end).",
        ended.into_iter().map(|((agent, account, window, outcome), count)| {
            (
                vec![
                    ("agent", agent),
                    ("account", account),
                    ("window", window.to_string()),
                    ("outcome", outcome.to_string()),
                ],
                count,
            )
        }),
    );
}

/// Write `loss_last_refresh_timestamp_seconds` and `loss_history_reads_total`.
/// Both are described always; the counter has its three series, zero-born,
/// once a history source is set, and the gauge its one series once a refresh
/// has read a history.
fn render_refresh(text: &mut PrometheusText, loss: &LossStatus) {
    text.family(
        "loss_last_refresh_timestamp_seconds",
        MetricKind::Gauge,
        "Unix time of the last refresh of the unspent-limits-loss counters that read at least one \
         limit history from the hub; it stops advancing while the hub cannot be read, \
         and while the account registry cannot be.",
        loss.last_refresh_ms.map(|at| (Vec::new(), at as f64 / 1000.0)),
    );
    text.family(
        "loss_history_reads_total",
        MetricKind::Counter,
        "Reads of the hub's limit history for the unspent-limits-loss counters, by result: ok, \
         timeout (no answer within the exporter's per-read timeout) or failed.",
        loss.reads.into_iter().flat_map(|reads| {
            READ_RESULTS
                .iter()
                .zip(reads)
                .map(|(result, count)| (vec![("result", (*result).to_string())], count as f64))
        }),
    );
}

/// The at-risk share as PromQL (LOSS-AREQ2): the unspent share of the windows
/// that are within `N` hours of their reset (here 24), summed per window
/// class, in fractions of one window. `hours > 0` drops windows already past
/// their reset (they report 0 hours and are counted by the loss counter
/// instead); `>= 0` drops an unspent share that is NaN (no reading yet) and
/// `hours > 0` an unknown reset, so an account without a reading contributes
/// nothing (LOSS-INV1) and never turns the sum into NaN. The recording
/// rule `ah:unspent_at_risk_ratio:24h` lives in infra (LSM6), with the same
/// `>= 0` filter; it records only, with no alert (LD-2). The exporter takes
/// no `N`.
pub const AT_RISK_PROMQL_24H: &str = "sum by (window) ((ah_llm_proxy_account_unspent_ratio >= 0) \
and on (agent, account, window) \
((ah_llm_proxy_account_hours_to_reset > 0) <= 24))";

/// Seconds-to-hours divisor of the hours gauge.
const MS_PER_HOUR: f64 = 3_600_000.0;

/// Write the two at-risk gauges into `text` (LOSS-AREQ2).
///
/// - `unspent_ratio` is `1 - utilization` of the account-wide window's latest
///   reading, floored at 0 for a window that was exceeded. It is **NaN**
///   without a reading, and once the window of the reading has passed
///   ([`is_current`]; LOSS-INV1: nothing is invented), so the account is
///   still on the series (Remote-LLM-Proxy.md#every-account-on-every-series).
///   It is a share of the window, never tokens or money (LOSS-INV4).
/// - `hours_to_reset` counts down from the window's reset timestamp to
///   `now_ms` (the scrape's clock, injectable through
///   `RemoteStatus::generated_at_ms`) and is 0 once the reset has passed; NaN
///   while the reset is unknown.
///
/// Only the weekly and 5-hour windows are exported, both for every account
/// of the status: the `window` label folds every other kind into `other` (as
/// the loss counters do), and several windows folded into one label would be
/// duplicate series. Scoped windows (per-model) are skipped, like the loss
/// counters, whose detector reads the account-wide window only. Labels are
/// `agent`, `account`, `window` (LOSS-INV3), four series per account.
pub fn render_at_risk(text: &mut PrometheusText, accounts: &[AccountStatus], now_ms: i64) {
    // Every account of the status has both classes
    // (Remote-LLM-Proxy.md#every-account-on-every-series): the latest reading of its account-wide
    // window of that class, or `None` while it has none, which is written NaN.
    let windows = || {
        accounts.iter().flat_map(move |account| {
            AT_RISK_WINDOWS.into_iter().map(move |(class, length_ms)| {
                let window = account.windows.iter().find(|window| {
                    window.scope.is_empty() && WindowClass::of_kind(&window.window_kind) == class
                });
                let current = window.filter(|window| is_current(window, length_ms, now_ms));
                (account, window, current, class)
            })
        })
    };
    let labels = |account: &AccountStatus, class: WindowClass| {
        vec![
            ("agent", account.agent.clone()),
            ("account", account.account.clone()),
            ("window", class.label().to_string()),
        ]
    };
    text.family(
        "account_unspent_ratio",
        MetricKind::Gauge,
        "Share of the account's limit window still unspent (1 - used share), while the window \
         runs; NaN while the account has no reading of the current window.",
        windows().map(|(account, _, current, class)| {
            let unspent = current
                .and_then(|window| window.utilization)
                .filter(|used| used.is_finite())
                .map_or(f64::NAN, |used| (1.0 - used).max(0.0));
            (labels(account, class), unspent)
        }),
    );
    text.family(
        "account_hours_to_reset",
        MetricKind::Gauge,
        "Hours until the account's limit window resets; 0 once the reset has passed; NaN while \
         the account has no reading of its reset.",
        windows().map(|(account, window, _, class)| {
            let hours = window.and_then(|window| window.reset_at_ms).map_or(f64::NAN, |reset| {
                (reset - now_ms).max(0) as f64 / MS_PER_HOUR
            });
            (labels(account, class), hours)
        }),
    );
}

/// Whether the window `window` was read in still runs at `now_ms`: its reset has
/// not passed, or, for a reading that names no reset, less than a window length
/// has since it was observed (LOSS-AREQ2).
fn is_current(window: &WindowStatus, length_ms: i64, now_ms: i64) -> bool {
    let ends_ms = window
        .reset_at_ms
        .unwrap_or_else(|| window.observed_at_ms.saturating_add(length_ms));
    now_ms < ends_ms
}

/// The windows every account is declared, read and shown at risk with, in the
/// order of the exposition, each with its length in ms. Their labels are also
/// the hub's names of the kinds.
const AT_RISK_WINDOWS: [(WindowClass, i64); 2] = [
    (WindowClass::Weekly, 7 * 24 * 60 * 60 * 1000),
    (WindowClass::Rolling5h, 5 * 60 * 60 * 1000),
];
