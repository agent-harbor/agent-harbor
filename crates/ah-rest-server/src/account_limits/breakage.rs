// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The refresh scheduler's breakage reporting (`specs/Account-Limits-Dashboard.md`
//! § Collector health, "Breakage telemetry"; `specs/Breakage-Ingestion-API.md`
//! § Account limits handoff, "Where"; milestone AL22).
//!
//! The scheduler runs in the device daemon, beside the installation's one
//! outbox (`ah_breakage_report::client::OutboxService`, milestone BI5b), so it
//! hands its events to that outbox in process. For every collection that
//! failed, [`SchedulerBreakage::observe`] decides off the collection path
//! whether the failure is reportable
//! (`ah_account_limits::breakage::breakage_of`: every drift, and the HTTP
//! statuses under the handoff's persistence rules). Only then, and only when
//! the consent gate says reporting is on (sending or dry-run), is an event
//! built and counted in the outbox: with reporting off nothing is built.
//!
//! Nothing here can slow a collection or change its outcome: the decision,
//! the gate (which resolves the configuration files) and the outbox write run
//! on a spawned task after the collector's state is saved, and every failure
//! is logged at debug level by identifiers only.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ah_account_limits::breakage::{
    HttpEvidence, PROXY_SUCCESS_WINDOW_MS, ReportLimiter, breakage_of, needs_proxy_evidence,
};
use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectError, CollectorRank, LimitSource,
};
use ah_breakage_report::BreakageEvent;
use ah_breakage_report::client::{GateMode, OutboxService, SubsystemFilter};
use ah_local_db::account_limits::HISTORY_READ_LIMIT;
use ah_local_db::{AccountLimitStore, Database, WindowKey};
use tokio_util::task::TaskTracker;
use tracing::debug;

/// Whether a fallback exercise's disagreement (milestone AL23) is reported.
///
/// Off, and it stays off until the Breakage Ingestion API's owner adds a
/// report class for "two collection paths read different values"
/// (`specs/Account-Limits-Dashboard.md`, Open Question 8; report contract v1
/// has none), deployed server first. Until then a disagreement stays local:
/// the fallback's collector state, the dashboard and a warn-level log line.
/// A fallback's drift found by an exercise is reported regardless, through
/// [`SchedulerBreakage::observe`], like any drift.
pub const REPORT_FALLBACK_DISAGREEMENTS: bool = false;

/// Whether a fallback taken because the primary path **failed** (milestone
/// AL26; `specs/Account-Limits-Dashboard.md` § "The fallback chain of an
/// active refresh", "Breakage reports of a fallback taken") is reported.
///
/// Off, and it stays off until the Breakage Ingestion API's owner adds a
/// report class for it (report contract v1 has none; proposed as
/// `fallback_taken`, with the primary's collection path and surface and no
/// `changed_fields`, in
/// `issues/2026-10-24-the-breakage-ingestion-account-limits-handoff-describes-the-collectors-before-al22.org`),
/// deployed server first. Until then the fallback is visible locally (the
/// account's `last_fallback`, a debug line), and the failures on the chain
/// are reported by their own classes through [`SchedulerBreakage::observe`]:
/// the primary's drift or persistent HTTP failure, and the fallback's own.
pub const REPORT_FALLBACK_TAKEN: bool = false;

/// Where the scheduler's events go: the daemon's outbox, behind its consent
/// gate.
pub trait BreakageOutbox: Send + Sync {
    /// The subsystem allow-list when reporting is on now (the gate sends or
    /// runs dry), `None` when it is off. May read the configuration files,
    /// so it is called off the async workers.
    fn reporting(&self) -> Option<SubsystemFilter>;

    /// Count `event` in the outbox under `subsystems`.
    fn record(&self, event: &BreakageEvent, subsystems: &SubsystemFilter);
}

/// The device daemon's outbox (BI5b).
pub struct DaemonOutbox(pub Arc<OutboxService>);

impl BreakageOutbox for DaemonOutbox {
    fn reporting(&self) -> Option<SubsystemFilter> {
        // The gate rebuilt from the configuration now, with the operator's
        // consent receipt: the decision the sender would make.
        let gate = self.0.refresh_gate();
        let record = self.0.store().load().ok().flatten();
        let decision = gate.decide(record.as_ref().map(|record| &record.consent));
        match decision.mode() {
            GateMode::Off(_) => None,
            GateMode::Send | GateMode::DryRun => Some(decision.subsystems().clone()),
        }
    }

    fn record(&self, event: &BreakageEvent, subsystems: &SubsystemFilter) {
        if let Ok(mut outbox) = self.0.outbox().lock() {
            let _ = outbox.record(event, subsystems);
        }
    }
}

/// What the scheduler knows of one failed collection when it records it.
#[derive(Debug, Clone)]
pub struct FailedCollection {
    /// The account.
    pub account: AccountRef,
    /// The error.
    pub error: CollectError,
    /// Consecutive throttles of the collector on the account, this one
    /// included.
    pub consecutive_throttles: u32,
    /// The backoff the failure set, milliseconds.
    pub backoff_ms: i64,
    /// When the collection started, Unix milliseconds.
    pub started_ms: i64,
}

/// The scheduler's breakage reporting (module docs).
pub struct SchedulerBreakage {
    outbox: Arc<dyn BreakageOutbox>,
    database: Arc<Database>,
    org_id: String,
    limiter: Mutex<ReportLimiter>,
    tasks: TaskTracker,
    built: AtomicU64,
    fallbacks_taken: AtomicU64,
}

impl SchedulerBreakage {
    /// Reporting into `outbox`, reading the proxy evidence of the HTTP rules
    /// from `database` under `org_id` (the scheduler's store).
    pub fn new(outbox: Arc<dyn BreakageOutbox>, database: Arc<Database>, org_id: String) -> Self {
        Self {
            outbox,
            database,
            org_id,
            limiter: Mutex::new(ReportLimiter::new()),
            tasks: TaskTracker::new(),
            built: AtomicU64::new(0),
            fallbacks_taken: AtomicU64::new(0),
        }
    }

    /// How many events were built (each only after the gate said reporting
    /// is on).
    pub fn events_built(&self) -> u64 {
        self.built.load(Ordering::Relaxed)
    }

    /// Wait for every judgement spawned so far (tests, and a daemon about to
    /// exit that wants its last events counted).
    pub async fn idle(&self) {
        self.tasks.close();
        self.tasks.wait().await;
        self.tasks.reopen();
    }

    /// A fallback exercise's disagreement of `collector` (milestone AL23),
    /// called only while [`REPORT_FALLBACK_DISAGREEMENTS`] is on. Report
    /// contract v1 has no class for it, so nothing is built: the class and
    /// its event builder land together once the Breakage Ingestion API's
    /// owner adds the class (Open Question 8, proposed as
    /// `source_disagreement`).
    pub fn observe_disagreement(
        &self,
        collector: &'static str,
        comparison: &ah_account_limits::exercise::Comparison,
    ) {
        debug!(
            collector,
            differences = comparison.differences.len(),
            "account limits: no breakage report class for a fallback disagreement yet"
        );
    }

    /// A fallback the primary path's failure caused (milestone AL26),
    /// handed over by the scheduler when the turn that took it is recorded.
    /// Report contract v1 has no class for it, so while
    /// [`REPORT_FALLBACK_TAKEN`] is off nothing is built: the fallback is
    /// only counted ([`Self::fallbacks_taken`]) and logged by identifiers.
    /// The failures themselves were judged where they happened
    /// ([`Self::observe`]).
    pub fn observe_fallback_taken(&self, record: &super::scheduler::LastRefresh) {
        self.fallbacks_taken.fetch_add(1, Ordering::Relaxed);
        let cause = record.fallback_cause();
        debug!(
            primary = cause.map(|cause| cause.collector),
            primary_outcome = cause.map(|cause| cause.outcome),
            served_by = record.served_by,
            "account limits: no breakage report class for a fallback taken yet"
        );
        // The class and its event builder land here, behind
        // REPORT_FALLBACK_TAKEN, once the owner adds the class
        // (deployed server first); until then nothing is built.
    }

    /// How many fallbacks taken were handed over (each built nothing while
    /// [`REPORT_FALLBACK_TAKEN`] is off).
    pub fn fallbacks_taken(&self) -> u64 {
        self.fallbacks_taken.load(Ordering::Relaxed)
    }

    /// Judge `failed`, a collection of `collector` that failed, off the
    /// collection path (module docs).
    pub fn observe(
        self: &Arc<Self>,
        collector: Arc<dyn AccountLimitCollector>,
        failed: FailedCollection,
    ) {
        let rank = collector.rank();
        let collector_id = collector.id().as_str();
        let credential_expired = failed.account.access_expired(failed.started_ms);
        // The cheap test first: a failure no evidence could make reportable
        // (signed out, unsupported, a timeout, …) costs nothing more.
        let best_case = HttpEvidence {
            credential_expired,
            proxy_succeeded_recently: true,
            consecutive_throttles: failed.consecutive_throttles,
            backoff_ms: failed.backoff_ms,
        };
        if breakage_of(&failed.error, collector_id, rank, &best_case).is_none() {
            return;
        }
        let this = Arc::clone(self);
        self.tasks.spawn(async move {
            this.judge(collector, rank, best_case, failed).await;
        });
    }

    async fn judge(
        &self,
        collector: Arc<dyn AccountLimitCollector>,
        rank: CollectorRank,
        best_case: HttpEvidence,
        failed: FailedCollection,
    ) {
        let collector_id = collector.id().as_str();
        let evidence = HttpEvidence {
            proxy_succeeded_recently: needs_proxy_evidence(&failed.error)
                && self.proxy_succeeded_recently(&failed.account, failed.started_ms).await,
            ..best_case
        };
        let Some(breakage) = breakage_of(&failed.error, collector_id, rank, &evidence) else {
            return;
        };
        // The consent gate, before anything is built.
        let outbox = Arc::clone(&self.outbox);
        let Ok(Some(subsystems)) = tokio::task::spawn_blocking(move || outbox.reporting()).await
        else {
            return;
        };
        // The parsed program's version, for an agent's screen only.
        let version = if rank.source() == LimitSource::AgentOutput {
            collector.component_version(&failed.account).await
        } else {
            None
        };
        let event = match breakage.event(rank.source(), version.as_deref()) {
            Ok(event) => event,
            Err(error) => {
                debug!(
                    %error,
                    collector = collector_id,
                    "account limits: no breakage event for this failure"
                );
                return;
            }
        };
        self.built.fetch_add(1, Ordering::Relaxed);
        let admitted = self
            .limiter
            .lock()
            .map(|mut limiter| limiter.admit(&event, failed.started_ms))
            .unwrap_or(false);
        if !admitted {
            return;
        }
        self.outbox.record(&event, &subsystems);
        debug!(
            surface = event.surface(),
            collection_path = event.collection_path(),
            error_class = event.error_class().as_str(),
            variant = event.variant(),
            "account limits: a breakage event was counted in the outbox"
        );
    }

    /// Whether proxied traffic of `account` succeeded within the hour before
    /// `now_ms`: a `proxy_header` or `proxy_body` observation of it exists
    /// (the proxy records only what a response carried).
    ///
    /// The history is read, not only the latest rows: a latest row holds
    /// the observation with the greatest merge key, so a newer reading of
    /// this very collector (`provider_api`) replaces the proxy's there while
    /// the proxy's observation stays in the history. Judging by the latest
    /// rows alone would miss the evidence exactly when the collector worked
    /// until a moment ago, which is the case the 401/403 rule is for.
    async fn proxy_succeeded_recently(&self, account: &AccountRef, now_ms: i64) -> bool {
        let since_ms = now_ms.saturating_sub(PROXY_SUCCESS_WINDOW_MS);
        let passive = |source: LimitSource, observed_at_ms: i64| {
            matches!(source, LimitSource::ProxyHeader | LimitSource::ProxyBody)
                && (since_ms..=now_ms).contains(&observed_at_ms)
        };
        let store = AccountLimitStore::for_database(&self.database);
        let Ok(rows) = store.latest_windows(&self.org_id, Some(&account.account_id)).await else {
            return false;
        };
        if rows.iter().any(|row| passive(row.values.source, row.values.observed_at_ms)) {
            return true;
        }
        // Every observation belongs to a window that has a latest row, so
        // the latest rows name every window whose history can hold one.
        for row in &rows {
            let window = WindowKey {
                account_id: &account.account_id,
                window_kind: row.values.window_kind,
                scope: &row.values.scope,
            };
            let Ok(history) =
                store.history(&self.org_id, window, Some(since_ms), HISTORY_READ_LIMIT).await
            else {
                continue;
            };
            if history.iter().any(|observed| {
                !observed.future_skew
                    && passive(
                        observed.observation.values.source,
                        observed.observation.values.observed_at_ms,
                    )
            }) {
                return true;
            }
        }
        false
    }
}
