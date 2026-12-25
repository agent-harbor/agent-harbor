// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `serve-remote` admin surface's content
//! (`specs/Remote-LLM-Proxy.md` § Observability: the admin surface): the
//! inner-state document of `GET /.well-known/agent-harbor/status`
//! ([`RemoteStatus`]), the Prometheus exposition of
//! `GET /.well-known/agent-harbor/metrics` ([`render_metrics`]), rendered
//! from that same document so the two cannot disagree, and the public
//! liveness answer ([`health_body`]).
//!
//! Who may read them is decided by [`crate::admin::AdminAuth`] in the
//! listener (`super::server`); nothing here authenticates.
//!
//! # What is (and is not) in it
//!
//! Counts, states, timestamps, agent and account names, window kinds and
//! scopes, the CA's public fingerprint, and the build's version and source
//! commit. Never a token (not even a
//! digest: the live tokens are counted, not listed), a credential, a device
//! id, a capture session id or a request body.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use ah_credentials::account_health::{HealthState, SecondChannelResult, UnhealthyCause};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::account_limits::IngestSnapshot;
use crate::admin::{MetricKind, PrometheusText, Sample, flag};
use crate::cold_cache_loss::ColdCacheLossSnapshot;
use crate::mitm::MitmCapture;

/// What the listener counts of the requests it serves.
///
/// - The completed upstream exchanges (every request a tunnel or a base-URL
///   request forwarded, recorded when its capture is logged) with their
///   outcome and the time the agent waited.
/// - The authenticated listener requests in flight (a `CONNECT` tunnel
///   counts for as long as it is open).
#[derive(Debug, Default)]
pub struct TrafficCounters {
    succeeded: AtomicU64,
    failed: AtomicU64,
    duration_ms: AtomicU64,
    credential_wait_ms: AtomicU64,
    rate_limit_wait_ms: AtomicU64,
    in_flight: AtomicI64,
}

/// Counts one listener request in flight until dropped.
#[derive(Debug)]
pub(crate) struct InFlight<'a>(&'a TrafficCounters);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl TrafficCounters {
    /// Record one completed upstream exchange.
    pub fn record_exchange(&self, capture: &MitmCapture) {
        let outcome = if capture.status < 400 {
            &self.succeeded
        } else {
            &self.failed
        };
        outcome.fetch_add(1, Ordering::Relaxed);
        self.duration_ms.fetch_add(capture.timing.latency_ms, Ordering::Relaxed);
        self.credential_wait_ms
            .fetch_add(capture.timing.credential_wait_ms, Ordering::Relaxed);
        self.rate_limit_wait_ms
            .fetch_add(capture.timing.rate_limit_wait_ms, Ordering::Relaxed);
    }

    /// Count a listener request in flight while the guard lives.
    pub(crate) fn in_flight(&self) -> InFlight<'_> {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        InFlight(self)
    }

    /// The counters now.
    pub fn snapshot(&self) -> TrafficStatus {
        let succeeded = self.succeeded.load(Ordering::Relaxed);
        let failed = self.failed.load(Ordering::Relaxed);
        TrafficStatus {
            requests_total: succeeded + failed,
            requests_succeeded: succeeded,
            requests_failed: failed,
            active_requests: u64::try_from(self.in_flight.load(Ordering::Acquire)).unwrap_or(0),
            request_duration_ms_total: self.duration_ms.load(Ordering::Relaxed),
            credential_wait_ms_total: self.credential_wait_ms.load(Ordering::Relaxed),
            rate_limit_wait_ms_total: self.rate_limit_wait_ms.load(Ordering::Relaxed),
        }
    }
}

/// What the proxy counts of the new bindings it makes (`MAS-AREQ7`,
/// `specs/Credentials-Management.md` § Expiry-weighted ordering, the
/// requirement's "Observation"): one count per account, decision reason,
/// days-to-reset bucket and whether the weekly reset ordering decided it. The
/// capture-session answer's `selection_reason` is not otherwise exported.
///
/// The key set is bounded: the accounts the proxy serves times the eight
/// decision reasons, the five buckets and two flags.
#[derive(Debug, Default)]
pub struct BindingCounters {
    counts: std::sync::Mutex<std::collections::BTreeMap<BindingKey, u64>>,
}

/// One series of [`BindingCounters`]: the labels of the exported metric.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BindingKey {
    agent: String,
    account: String,
    reason: &'static str,
    days_to_reset: &'static str,
    reset_ordering_decided: bool,
}

impl BindingCounters {
    /// Count one new binding of `account` of `agent` made as `decision` says.
    /// The bucket is that of the account's **weekly** window
    /// ([`BindingDecision::days_to_reset_bucket`]).
    pub fn record(&self, agent: &str, account: &str, decision: &super::selection::BindingDecision) {
        let key = BindingKey {
            agent: agent.to_string(),
            account: account.to_string(),
            reason: decision.reason.as_str(),
            days_to_reset: decision.days_to_reset_bucket(),
            reset_ordering_decided: decision.reset_ordering_decided,
        };
        let mut counts = self.counts.lock().unwrap_or_else(|poison| poison.into_inner());
        let count = counts.entry(key).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// The counts now, in label order.
    pub fn snapshot(&self) -> Vec<BindingCount> {
        let counts = self.counts.lock().unwrap_or_else(|poison| poison.into_inner());
        counts
            .iter()
            .map(|(key, count)| BindingCount {
                agent: key.agent.clone(),
                account: key.account.clone(),
                reason: key.reason.to_string(),
                days_to_reset: key.days_to_reset.to_string(),
                reset_ordering_decided: key.reset_ordering_decided,
                count: *count,
            })
            .collect()
    }
}

/// The new bindings of one account for one decision reason and days-to-reset
/// bucket ([`BindingCounters`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindingCount {
    /// The account's agent (`cli_arg` spelling).
    pub agent: String,
    /// The account's name: the existing account label.
    pub account: String,
    /// The decision reason, the `selection_reason` spelling (`policy`,
    /// `load_fallback`, `only_account`, …).
    pub reason: String,
    /// The bucket of the account's weekly reset when it was bound
    /// ([`ah_account_limits::DAYS_TO_RESET_BUCKETS`]).
    pub days_to_reset: String,
    /// Whether the weekly reset ordering decided the binding.
    pub reset_ordering_decided: bool,
    /// New bindings since the start.
    pub count: u64,
}

/// Render the binding counts as the `account_bindings_total` family (shared by
/// [`render_metrics`] and the tests that render them alone). Labels: the
/// existing `agent` and `account`, the decision `reason`, the `days_to_reset`
/// bucket and `reset_ordering_decided`: no other account detail.
pub fn render_bindings(text: &mut PrometheusText, bindings: &[BindingCount]) {
    text.family(
        "account_bindings_total",
        MetricKind::Counter,
        "New capture-session bindings since the proxy started, by decision reason, the days \
         to the account's weekly reset (0-1, 1-2, 2-4, 4-7, unknown) and whether the weekly \
         reset ordering decided the binding.",
        bindings.iter().map(|binding| {
            (
                vec![
                    ("agent", binding.agent.clone()),
                    ("account", binding.account.clone()),
                    ("reason", binding.reason.clone()),
                    ("days_to_reset", binding.days_to_reset.clone()),
                    (
                        "reset_ordering_decided",
                        binding.reset_ordering_decided.to_string(),
                    ),
                ],
                binding.count as f64,
            )
        }),
    );
}

/// The traffic counters ([`TrafficCounters`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TrafficStatus {
    /// Completed upstream exchanges.
    pub requests_total: u64,
    /// Of which answered below `400`.
    pub requests_succeeded: u64,
    /// Of which answered `400` or above.
    pub requests_failed: u64,
    /// Authenticated listener requests in flight (open tunnels included).
    pub active_requests: u64,
    /// Summed latency of the completed exchanges, ms.
    pub request_duration_ms_total: u64,
    /// Summed proxy-attributable credential-rotation wait, ms.
    pub credential_wait_ms_total: u64,
    /// Summed proxy-attributable rate-limit wait, ms.
    pub rate_limit_wait_ms_total: u64,
}

/// The whole `serve-remote` status document.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteStatus {
    /// Always `serve-remote`.
    pub service: &'static str,
    /// The running build: its version and source commit (decision Q114).
    pub build: crate::build_info::BuildInfo,
    /// When the document was taken (Unix ms).
    pub generated_at_ms: i64,
    /// The CA in use.
    pub ca: CaStatus,
    /// Request counters.
    pub traffic: TrafficStatus,
    /// Capture sessions, live load and open connections.
    pub sessions: SessionsStatus,
    /// Every account the proxy holds state about, sorted by agent and name.
    pub accounts: Vec<AccountStatus>,
    /// New bindings by decision reason and the days to the account's weekly
    /// reset ([`BindingCounters`], `MAS-AREQ7`); only the series counted at
    /// least once. Metrics only: it is skipped in the JSON status document,
    /// whose payload EWS5 leaves unchanged (the operator's no-wire-change rule).
    #[serde(skip)]
    pub bindings: Vec<BindingCount>,
    /// Runtime switching.
    pub switching: SwitchingStatus,
    /// The limit reporter's buffer, when the proxy reports to a server.
    pub ingest: Option<IngestSnapshot>,
    /// The usage feed's drops by reason (LRC-AREQ1, LSM8-D16), when the proxy
    /// posts usage records to a server; only of the metrics exposition.
    #[serde(skip)]
    pub usage_feed: Option<super::usage_feed::FeedDrops>,
    /// The server verifier's last good answers (decision Q117); `None`
    /// (`null`) with a file verifier.
    pub verifier: Option<super::auth::VerifierStatus>,
    /// Cold Cache Loss counters (LOSS-AREQ3, milestone LSM4). Empty unless the
    /// process that renders the exposition fed them from its account cache
    /// ledger ([`RemoteStatus::with_cold_cache_loss`]).
    #[serde(skip_serializing_if = "ColdCacheLossSnapshot::is_empty")]
    pub cold_cache_loss: ColdCacheLossSnapshot,
    /// The unspent-limits-loss counters (LOSS-AREQ1, milestone LSM2); not part
    /// of the status document, only of the metrics exposition.
    #[serde(skip)]
    pub loss: super::loss_metrics::LossStatus,
    /// The usage metrics (EWS12, `super::usage_metrics`); not part of the
    /// status document, only of the metrics exposition.
    #[serde(skip)]
    pub usage: super::usage_metrics::UsageSnapshot,
    /// The selection and admission counters (OBS-AREQ17, milestone EWS11);
    /// only of the metrics exposition, never of the status document.
    #[serde(skip)]
    pub selection: SelectionSnapshot,
}

/// The CA in use (all public: `proxy-ca.json` carries the same).
#[derive(Debug, Clone, Serialize)]
pub struct CaStatus {
    /// Lowercase hex SHA-256 of the certificate.
    pub sha256: String,
    /// End of its validity.
    pub not_after: DateTime<Utc>,
    /// When it was generated.
    pub rotated_at: DateTime<Utc>,
    /// Where its key was loaded from.
    pub key_source: super::state::KeySource,
    /// The optional hosts (auth and identity hosts) the CA permits.
    pub permitted_optional_hosts: Vec<&'static str>,
}

/// Capture sessions and connections.
#[derive(Debug, Clone, Serialize)]
pub struct SessionsStatus {
    /// Open, unexpired capture sessions in memory.
    pub capture_sessions_active: usize,
    /// Sessions that are live load (MAS-AREQ10: an inference within
    /// [`super::selection::LIVE_INFERENCE_WINDOW`], or, with none yet,
    /// issued within [`super::selection::LIVE_GRACE_WITHOUT_INFERENCE`]) per
    /// (session agent, bound account).
    pub live_load: Vec<LiveLoad>,
    /// The live-load window after a session's last inference, seconds.
    pub live_window_secs: u64,
    /// Distinct device tokens of the authenticated connections open now.
    pub live_tokens: usize,
    /// Authenticated connections open now (tunnels, shim links, requests
    /// being answered).
    pub open_connections: usize,
    /// Capture sessions with a credential shim attached.
    pub attached_shims: usize,
}

/// The live load of one account under one session agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveLoad {
    /// The sessions' agent.
    pub agent: String,
    /// The bound account's name.
    pub account: String,
    /// Live sessions.
    pub sessions: u32,
    /// Of them, those in each cumulative idle bucket
    /// ([`super::selection::IdleBucket::ALL`] order; EWS14 D4): the
    /// `account_live_sessions_by_idle` gauge, not part of the status
    /// document.
    #[serde(skip)]
    pub by_idle: super::selection::IdleCounts,
}

/// One account's state.
#[derive(Debug, Clone, Serialize)]
pub struct AccountStatus {
    /// The account's agent (`cli_arg` spelling).
    pub agent: String,
    /// The account's name.
    pub account: String,
    /// Its health now (decision Q95; a lapsed suspect episode is healthy).
    pub state: HealthState,
    /// The latest `401`'s class of an open or recent episode.
    pub failure_class: Option<String>,
    /// The `401`s of that episode.
    pub failures: u32,
    /// The episode's latest second-channel check.
    pub second_channel: Option<SecondChannelResult>,
    /// Until when (Unix ms) the account is held back from selection.
    pub limited_until_ms: Option<i64>,
    /// Live sessions bound to it, across session agents.
    pub live_sessions: u32,
    /// The latest reading of each of its limit windows.
    pub windows: Vec<WindowStatus>,
    /// Why it is unhealthy now (`persisted`, `second_channel_confirmed`,
    /// `organization_refused`), while it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_cause: Option<String>,
    /// When its organization first refused it (Unix ms), while it does
    /// (RLP-AREQ7).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused_since_ms: Option<i64>,
    /// The re-checks of the organization refusal's episode, open or ended.
    #[serde(skip_serializing_if = "is_zero")]
    pub rechecks: u32,
    /// When the last re-check finished (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_recheck_at_ms: Option<i64>,
    /// What it found (`refused`, `restored`, `inconclusive`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_recheck_outcome: Option<String>,
    /// The provider's error code or HTTP status of the last re-check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_recheck_detail: Option<String>,
    /// When the next re-check is due (Unix ms), while the account is refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_recheck_at_ms: Option<i64>,
    /// When an organization refusal ended (Unix ms), for as long as its
    /// record is kept (30 days).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
    /// How it ended (`recheck`, `verified`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    /// The re-checks recorded since the proxy started, per outcome (the
    /// `account_refusal_rechecks_total` counter); only the outcomes counted
    /// at least once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recheck_outcomes: Vec<RecheckCount>,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// The re-checks of one account that found one outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecheckCount {
    /// `refused`, `restored` or `inconclusive`.
    pub outcome: String,
    /// Re-checks since the start.
    pub count: u64,
}

/// The latest reading of one limit window.
#[derive(Debug, Clone, Serialize)]
pub struct WindowStatus {
    /// `rolling_5h`, `weekly`, … ([`ah_account_limits::WindowKind`]).
    pub window_kind: String,
    /// `""` for the account-wide window.
    pub scope: String,
    /// `ok`, `warning`, `limited`, … ([`ah_account_limits::WindowStatus`]).
    pub status: String,
    /// Used share as a ratio (`used_percent / 100`), when known.
    pub utilization: Option<f64>,
    /// When the window resets (Unix ms), when known.
    pub reset_at_ms: Option<i64>,
    /// When it was observed (Unix ms).
    pub observed_at_ms: i64,
}

/// Runtime switching.
#[derive(Debug, Clone, Serialize)]
pub struct SwitchingStatus {
    /// Capture sessions with a credential shim attached.
    pub attached_shims: usize,
    /// Agent versions demoted to substitution after a switch they did not
    /// adopt.
    pub not_adopted: Vec<NotAdopted>,
    /// Sessions moved to another account since the start, per (session
    /// agent, reason); only the keys counted at least once.
    pub switches: Vec<SwitchCount>,
    /// The switch coordinator's outcomes since the start, per (session
    /// agent, outcome, substitution reason); only the keys counted at least
    /// once.
    pub shim_outcomes: Vec<ShimOutcomeCount>,
    /// Provider `429`s passed on to the agent since the start, per (session
    /// agent, cause); only the keys counted at least once (decision Q114).
    pub passed_on: Vec<PassedOnCount>,
}

/// The switches of one session agent for one reason
/// (`specs/Remote-LLM-Proxy.md` § Switching counters).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SwitchCount {
    /// The switched sessions' agent.
    pub agent: String,
    /// `rate_limit`, `known_limited`, `account_unhealthy` or `auth_failure`.
    pub reason: String,
    /// Switches since the start.
    pub count: u64,
}

/// The provider `429`s passed on to sessions of one agent for one cause
/// (`specs/Remote-LLM-Proxy.md` § Switching counters, decision Q114).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassedOnCount {
    /// The sessions' agent.
    pub agent: String,
    /// `no_permitted_alternate`, `named`, `replay_bound`, `detour` or
    /// `not_classified`.
    pub cause: String,
    /// `429`s passed on since the start.
    pub count: u64,
}

/// One shim outcome of one session agent (`specs/Remote-LLM-Proxy.md`
/// § Switching counters).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShimOutcomeCount {
    /// The sessions' agent.
    pub agent: String,
    /// `ordered`, `answered`, `substituted`, `adopted` or `not_adopted`.
    pub outcome: String,
    /// The substitution reason of `substituted`; `None` otherwise.
    pub reason: Option<String>,
    /// Occurrences since the start.
    pub count: u64,
}

/// One demoted agent version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotAdopted {
    /// The agent.
    pub agent: String,
    /// Its version.
    pub version: String,
}

/// Everything [`RemoteStatus::collect`] reads, borrowed from the listener.
pub(crate) struct StatusSources<'a> {
    pub ca: &'a super::state::ProxyCa,
    pub permitted_optional_hosts: &'a [&'static str],
    pub accounts: &'a super::injection::RemoteAccounts,
    /// (distinct tokens, connections) of the live tokens.
    pub live_tokens: (usize, usize),
    /// The verifier's report ([`super::auth::DeviceTokenVerifier::status`]).
    pub verifier: Option<super::auth::VerifierStatus>,
    /// The unspent-limits-loss feed (milestone LSM2).
    pub loss: &'a super::loss_metrics::LossFeed,
}

/// Split `<agent>:<name>` ([`ah_account_limits::account_id`]).
fn split_account_id(account_id: &str) -> (String, String) {
    match account_id.split_once(':') {
        Some((agent, name)) => (agent.to_string(), name.to_string()),
        None => (String::new(), account_id.to_string()),
    }
}

/// The status of `account_id` in `by_id`, created healthy and empty.
fn account_entry<'m>(
    by_id: &'m mut std::collections::BTreeMap<String, AccountStatus>,
    account_id: &str,
) -> &'m mut AccountStatus {
    by_id.entry(account_id.to_string()).or_insert_with(|| {
        let (agent, account) = split_account_id(account_id);
        AccountStatus {
            agent,
            account,
            state: HealthState::Healthy,
            failure_class: None,
            failures: 0,
            second_channel: None,
            limited_until_ms: None,
            live_sessions: 0,
            windows: Vec::new(),
            health_cause: None,
            refused_since_ms: None,
            rechecks: 0,
            last_recheck_at_ms: None,
            last_recheck_outcome: None,
            last_recheck_detail: None,
            next_recheck_at_ms: None,
            resolved_at_ms: None,
            resolved_by: None,
            recheck_outcomes: Vec::new(),
        }
    })
}

/// One row per (session agent, account) with live sessions, in agent and
/// account order, each with its idle split (no session in a bucket when the
/// split has no entry for the pair).
fn live_load_rows(
    live: &super::selection::LiveBindings,
    by_idle: &std::collections::HashMap<
        (ah_domain_types::AgentSoftware, String),
        super::selection::IdleCounts,
    >,
) -> Vec<LiveLoad> {
    let mut rows: Vec<LiveLoad> = live
        .iter()
        .map(|(key, sessions)| LiveLoad {
            agent: key.0.cli_arg().to_string(),
            account: key.1.clone(),
            sessions: *sessions,
            by_idle: by_idle.get(key).copied().unwrap_or_default(),
        })
        .collect();
    rows.sort_by(|a, b| (&a.agent, &a.account).cmp(&(&b.agent, &b.account)));
    rows
}

/// The account-wide windows every account carries on the window gauges,
/// read or not (Remote-LLM-Proxy.md#every-account-on-every-series).
const READING_WINDOW_KINDS: [&str; 2] = ["weekly", "rolling_5h"];

/// Add a row at 0 sessions for every served account with no live session
/// (Remote-LLM-Proxy.md#every-account-on-every-series), keeping agent and account order. A served
/// account's row is under its own agent; a session of another agent bound to it keeps its own row.
fn seed_live_load(rows: &mut Vec<LiveLoad>, served: &[(ah_domain_types::AgentSoftware, String)]) {
    let present: std::collections::BTreeSet<(String, String)> =
        rows.iter().map(|row| (row.agent.clone(), row.account.clone())).collect();
    let idle: std::collections::BTreeSet<(String, String)> = served
        .iter()
        .filter(|(_, name)| !name.is_empty())
        .map(|(agent, name)| (agent.cli_arg().to_string(), name.clone()))
        .filter(|key| !present.contains(key))
        .collect();
    rows.extend(idle.into_iter().map(|(agent, account)| LiveLoad {
        agent,
        account,
        sessions: 0,
        by_idle: Default::default(),
    }));
    rows.sort_by(|a, b| (&a.agent, &a.account).cmp(&(&b.agent, &b.account)));
}

impl RemoteStatus {
    /// Take the document at `now`.
    pub(crate) async fn collect(sources: &StatusSources<'_>, now: DateTime<Utc>) -> Self {
        use std::collections::BTreeMap;
        let now_ms = now.timestamp_millis();
        let accounts = sources.accounts;
        let metadata = sources.ca.metadata();
        let ca = CaStatus {
            sha256: metadata.sha256.clone(),
            not_after: metadata.not_after,
            rotated_at: metadata.rotated_at,
            key_source: sources.ca.key_source(),
            permitted_optional_hosts: sources.permitted_optional_hosts.to_vec(),
        };

        // Every account the vault holds, from the moment it is added
        // (Remote-LLM-Proxy.md#every-account-on-every-series): each has a status and a live-load
        // row, at 0 while idle, so every per-account series names it.
        let super::injection::ServedAccounts {
            accounts: served,
            standings,
        } = sources.loss.read_registry(accounts.source.served_accounts()).await;
        let live = accounts.sessions.live_bindings(now);
        let mut live_load = live_load_rows(&live, &accounts.sessions.live_idle_bindings(now));
        seed_live_load(&mut live_load, &served);
        let attached_shims = accounts.coordinator.attached_count();

        // Every account the proxy serves or holds state about, keyed by
        // account id.
        let mut by_id: BTreeMap<String, AccountStatus> = BTreeMap::new();
        for (agent, name) in served.iter().filter(|(_, name)| !name.is_empty()) {
            account_entry(&mut by_id, &ah_account_limits::account_id(*agent, name));
        }
        for record in accounts.book.health().records() {
            let status = account_entry(&mut by_id, &record.account_id);
            status.state = record.state_at(now_ms);
            // The evidence of the latest episode, open or recently ended.
            status.failure_class = Some(record.failure_class.clone());
            status.failures = record.failures;
            status.second_channel = record.second_channel.clone();
            if status.state == HealthState::Unhealthy {
                status.health_cause = record.cause.map(|cause| cause.as_str().to_string());
            }
            // The organization refusal (RLP-AREQ7), while it stands and for
            // as long as the ended episode's record is kept.
            if record.needs_operator() {
                status.refused_since_ms = Some(record.refused_since());
                status.next_recheck_at_ms = record.next_recheck_at_ms;
            }
            if record.cause == Some(UnhealthyCause::OrganizationRefused) {
                status.rechecks = record.rechecks;
                status.last_recheck_at_ms = record.last_recheck_at_ms;
                status.last_recheck_outcome =
                    record.last_recheck_outcome.map(|outcome| outcome.as_str().to_string());
                status.last_recheck_detail = record.last_recheck_detail.clone();
            }
            if let Some(resolved) = record.resolved_refusal() {
                status.resolved_at_ms = Some(resolved.at_ms);
                status.resolved_by = Some(resolved.cause.as_str().to_string());
            }
        }
        for (account_id, outcome, count) in accounts.book.health().recheck_counts() {
            account_entry(&mut by_id, &account_id).recheck_outcomes.push(RecheckCount {
                outcome: outcome.as_str().to_string(),
                count,
            });
        }
        let book = accounts.book.observed(now_ms);
        for (account_id, until) in &book.limited {
            account_entry(&mut by_id, account_id).limited_until_ms = Some(*until);
        }
        for values in &book.windows {
            account_entry(&mut by_id, &values.account_id).windows.push(WindowStatus {
                window_kind: values.window_kind.as_str().to_string(),
                scope: values.scope.clone(),
                status: values.status.as_str().to_string(),
                utilization: values.used_percent.map(|percent| percent / 100.0),
                reset_at_ms: values.reset_at_ms,
                observed_at_ms: values.observed_at_ms,
            });
        }
        // An account's load counts every session bound to it, whichever
        // agent's (decision Q39: an OpenCode session on a held Codex login
        // counts toward that login); the source maps the bindings.
        for ((agent, name), sessions) in accounts.source.load_by_account(&live).await {
            let account_id = ah_account_limits::account_id(agent, &name);
            account_entry(&mut by_id, &account_id).live_sessions += sessions;
        }

        let not_adopted = accounts
            .coordinator
            .not_adopted()
            .into_iter()
            .map(|(agent, version)| NotAdopted {
                agent: agent.cli_arg().to_string(),
                version,
            })
            .collect();
        let counts = accounts.coordinator.counts();
        let switches = counts
            .switches
            .into_iter()
            .map(|(agent, reason, count)| SwitchCount {
                agent: agent.to_string(),
                reason: reason.as_str().to_string(),
                count,
            })
            .collect();
        let shim_outcomes = counts
            .outcomes
            .into_iter()
            .map(|(agent, outcome, count)| ShimOutcomeCount {
                agent: agent.to_string(),
                outcome: outcome.outcome().to_string(),
                reason: outcome.reason().map(str::to_string),
                count,
            })
            .collect();
        let passed_on = counts
            .passed_on
            .into_iter()
            .map(|(agent, cause, count)| PassedOnCount {
                agent: agent.to_string(),
                cause: cause.as_str().to_string(),
                count,
            })
            .collect();

        // The unspent-limits-loss counters (milestone LSM2): computed from the
        // hub's limit history, never from this proxy's memory.
        let statuses: Vec<AccountStatus> = by_id.into_values().collect();
        // OBS-AREQ17: every agent the proxy serves is exported at 0 for its
        // closed label sets before its first event.
        accounts.selection_counters.seed_agents(
            served
                .iter()
                .map(|(agent, _)| agent.cli_arg().to_string())
                .chain(statuses.iter().map(|status| status.agent.clone())),
        );
        accounts.selection_counters.seed_accounts(
            served
                .iter()
                .map(|(agent, name)| (agent.cli_arg().to_string(), name.clone()))
                .chain(
                    statuses.iter().map(|status| (status.agent.clone(), status.account.clone())),
                ),
        );
        // M6c: each served account's plan, for the `plan` label of its token
        // counter, resolved before the counter's series are seeded.
        accounts.usage_metrics.set_plans(accounts.source.served_plan_tiers().await);
        // RUM-AREQ5: the rare usage series of every account served exist at 0
        // before their first event.
        accounts.usage_metrics.seed_accounts(served.iter().cloned());
        // The cap in force of every account served: the bound the admission
        // stage applied at its latest selection, else the configured cap.
        let settings = accounts.source.settings();
        let mut caps: Vec<CapInForce> = served
            .iter()
            .map(|(agent, name)| CapInForce {
                agent: agent.cli_arg().to_string(),
                account: name.clone(),
                cap: accounts
                    .book
                    .bound(*agent, name)
                    .unwrap_or_else(|| settings.weights_for(agent).max_concurrent_per_account),
            })
            .collect();
        caps.sort_by(|a, b| (&a.agent, &a.account).cmp(&(&b.agent, &b.account)));
        let loss = sources
            .loss
            .collect(&super::loss_metrics::LossInputs {
                accounts: &statuses,
                health: &accounts.book.health().records(),
                standings: standings.as_ref().map_err(String::as_str),
                now_ms,
            })
            .await;

        Self {
            service: "serve-remote",
            build: crate::build_info::BuildInfo::current(),
            generated_at_ms: now_ms,
            ca,
            traffic: accounts.traffic.snapshot(),
            sessions: SessionsStatus {
                capture_sessions_active: accounts.sessions.active_count(now),
                live_load,
                live_window_secs: super::selection::LIVE_INFERENCE_WINDOW.as_secs(),
                live_tokens: sources.live_tokens.0,
                open_connections: sources.live_tokens.1,
                attached_shims,
            },
            accounts: statuses,
            bindings: accounts.bindings.snapshot(),
            switching: SwitchingStatus {
                attached_shims,
                not_adopted,
                switches,
                shim_outcomes,
                passed_on,
            },
            ingest: accounts.book.ingest_snapshot(),
            usage_feed: accounts.usage.get().and_then(|sink| sink.drops()),
            verifier: sources.verifier.clone(),
            cold_cache_loss: {
                // LOSS-AREQ3/AREQ7: every served account's cold-cache series
                // exist at 0 from the first scrape, for the fixed cause set.
                accounts.cold_cache.declare(served.iter().map(|(agent, name)| {
                    crate::cold_cache_loss::ColdCacheLabels {
                        agent: agent.cli_arg().to_string(),
                        account: name.clone(),
                    }
                }));
                accounts.cold_cache.snapshot()
            },
            loss,
            usage: accounts.usage_metrics.snapshot(),
            selection: SelectionSnapshot {
                caps,
                ..accounts.selection_counters.snapshot()
            },
        }
    }
}

// --- Cold Cache Loss (LSM4): kept apart from the other exporters' code. ---

impl RemoteStatus {
    /// This status carrying the cold-cache counters `snapshot` holds.
    pub fn with_cold_cache_loss(mut self, snapshot: ColdCacheLossSnapshot) -> Self {
        self.cold_cache_loss = snapshot;
        self
    }
}

/// Render the cold-cache loss counters (LOSS-AREQ3).
///
/// Labels are `agent`, `account` and `cause` only; the model enters through
/// the price-ratio table in [`crate::cold_cache_loss`], never as a label.
///
/// Writes nothing while no cold turn has been counted (LOSS-AREQ3: the three
/// families are absent until the first cold turn). Why no turn was cold is
/// what [`render_cold_cache_classes`] shows from the first scrape.
pub fn render_cold_cache_loss(text: &mut PrometheusText, snapshot: &ColdCacheLossSnapshot) {
    if snapshot.is_empty() {
        return;
    }
    let labels = |series: &crate::cold_cache_loss::ColdCacheSeries| {
        vec![
            ("agent", series.agent.clone()),
            ("account", series.account.clone()),
            ("cause", series.cause.as_str().to_string()),
        ]
    };
    text.family(
        "cold_cache_turns_total",
        MetricKind::Counter,
        "Completed turns that rewrote a prompt cache a cache read would have served, by cause \
         (gap, account_switch, unknown).",
        snapshot.series.iter().map(|series| (labels(series), series.turns as f64)),
    );
    text.family(
        "cold_cache_write_tokens_total",
        MetricKind::Counter,
        "Prompt-cache tokens written by cold-cache turns, by cause.",
        snapshot
            .series
            .iter()
            .map(|series| (labels(series), series.write_tokens as f64)),
    );
    text.family(
        "cold_cache_loss_input_token_equivalents_total",
        MetricKind::Counter,
        "Prefix cost paid by cold-cache turns minus the cost of a cache read of the same prefix, \
         in input-token equivalents (read 0.1, 5-minute write 1.25, 1-hour write 2.0), by cause.",
        snapshot
            .series
            .iter()
            .map(|series| (labels(series), series.loss_input_token_equivalents)),
    );
}

/// `ah_llm_proxy_cold_cache_classified_turns_total{class}`
/// (`specs/Loss-Metrics.md` LOSS-AREQ4, milestone LSM8): every completed turn
/// the cold-cache classifier saw, by the class it fell in. All seven classes
/// are written from the first scrape, at 0, so a fleet with no cold turn shows
/// which rule excluded its turns. No agent, account or session label: the
/// class set is closed and the family has exactly seven series.
pub fn render_cold_cache_classes(text: &mut PrometheusText, snapshot: &ColdCacheLossSnapshot) {
    text.family(
        "cold_cache_classified_turns_total",
        MetricKind::Counter,
        "Completed turns the cold-cache classifier saw, by class (cold, not_served, first_turn, \
         new_prefix, nothing_was_warm, cache_read, no_cache_write).",
        crate::cold_cache_loss::TURN_CLASSES
            .iter()
            .zip(snapshot.classified)
            .map(|(class, count)| (vec![("class", (*class).to_string())], count as f64)),
    );
}

// --- Selection and admission counters (OBS-AREQ17 § 4.9, EWS11): kept apart
// from the other exporters' code. ---

/// The counters of OBS-AREQ17 (metacraft-pm `infrastructure/fleet-observability.md`
/// § 4.9, "New proxy counters"; `specs/Remote-LLM-Proxy.md` § Selection and
/// admission counters): how the account selection and the admission stage
/// decided, as the recording rules that measure `MAS-AREQ7` (a), `MAS-AREQ2`
/// and `MAS-AREQ9` read them. They report decisions and never change one.
///
/// # Zero-born series
///
/// Prometheus' `increase()` does not see the first sample of a series, so a
/// series born at its first event would hide it, and an absent series must
/// mean "not exported", not "nothing happened". Every agent the proxy serves
/// is therefore exported at 0 for the whole closed label set of each family
/// from the first scrape that knows it ([`Self::seed_agents`], the pattern of
/// the loss counters, agent-harbor `153a462e9ad`). The set of known agents only
/// grows and a count only rises, so within one process no series falls or
/// disappears; a restart starts every counter again at 0, which `increase()`
/// reads as a counter reset.
///
/// # Cardinality (LOSS-INV3)
///
/// Labels are the agent, as `account_bindings_total` writes it, and closed
/// sets: per agent 4 reset-order, 90 admission, 9 over-cap and 9 limit-event
/// series; per account served one cap series and 3 interrupted-session series.
/// No session id, prompt, model or path.
#[derive(Debug, Default)]
pub struct SelectionCounters {
    inner: std::sync::Mutex<SelectionCounts>,
}

/// The state behind [`SelectionCounters`].
#[derive(Debug, Default)]
struct SelectionCounts {
    /// Every agent whose closed sets are exported: grow-only.
    agents: std::collections::BTreeSet<String>,
    /// New bindings by (agent, reset-order outcome).
    reset_order: std::collections::BTreeMap<(String, super::selection::ResetOrderOutcome), u64>,
    /// Openings by (agent, decision, cause, window).
    admission: std::collections::BTreeMap<
        (
            String,
            super::selection::AdmissionDecision,
            super::selection::AdmissionCause,
            super::selection::AdmissionWindow,
        ),
        u64,
    >,
    /// Bindings over the cap by (agent, reason spelling).
    over_cap: std::collections::BTreeMap<(String, &'static str), u64>,
    /// Every (agent, account) whose per-account closed sets are exported:
    /// grow-only.
    accounts: std::collections::BTreeSet<(String, String)>,
    /// Limit entries by (agent, window label, cause).
    limit_events:
        std::collections::BTreeMap<(String, &'static str, super::selection::LimitCause), u64>,
    /// Sessions interrupted by a weekly limit by (agent, account, 5-hour state).
    interrupted: std::collections::BTreeMap<(String, String, &'static str), u64>,
}

/// The closed `five_hour_state` label set (AL48-SEL).
const FIVE_HOUR_STATES: [ah_account_limits::FiveHourLimitState; 3] = [
    ah_account_limits::FiveHourLimitState::Present,
    ah_account_limits::FiveHourLimitState::Absent,
    ah_account_limits::FiveHourLimitState::Unknown,
];

impl SelectionCounters {
    fn counts(&self) -> std::sync::MutexGuard<'_, SelectionCounts> {
        self.inner.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Export `agents` (the `cli_arg` spelling) at 0 from now on. An agent is
    /// never taken back, so an empty name (a health record whose id names no
    /// agent, `split_account_id`) is ignored rather than seeded for good.
    pub fn seed_agents(&self, agents: impl IntoIterator<Item = String>) {
        self.counts()
            .agents
            .extend(agents.into_iter().filter(|agent| !agent.is_empty()));
    }

    /// Count one new binding made for `agent` with reset-order `outcome`
    /// (`account_reset_order_bindings_total`).
    pub fn record_reset_order(&self, agent: &str, outcome: super::selection::ResetOrderOutcome) {
        let mut counts = self.counts();
        counts.agents.insert(agent.to_string());
        let count = counts.reset_order.entry((agent.to_string(), outcome)).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Export the per-account sets of `accounts` ((agent, name)) at 0 from now
    /// on. An account is never taken back, so one with an empty agent or name
    /// is ignored.
    pub fn seed_accounts(&self, accounts: impl IntoIterator<Item = (String, String)>) {
        self.counts().accounts.extend(
            accounts
                .into_iter()
                .filter(|(agent, account)| !agent.is_empty() && !account.is_empty()),
        );
    }

    /// Count one limit `window` (a limit-event label) an account of `agent`
    /// entered, for `cause` (`account_limit_events_total`).
    pub fn record_limit_event(
        &self,
        agent: &str,
        window: &'static str,
        cause: super::selection::LimitCause,
    ) {
        let mut counts = self.counts();
        counts.agents.insert(agent.to_string());
        let count = counts.limit_events.entry((agent.to_string(), window, cause)).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Add `sessions` interrupted by a weekly limit `account` of `agent`
    /// entered in 5-hour state `five_hour_state`
    /// (`account_weekly_limit_interrupted_sessions_total`).
    pub fn record_interrupted(
        &self,
        agent: &str,
        account: &str,
        five_hour_state: &'static str,
        sessions: u32,
    ) {
        let mut counts = self.counts();
        counts.accounts.insert((agent.to_string(), account.to_string()));
        let count = counts
            .interrupted
            .entry((agent.to_string(), account.to_string(), five_hour_state))
            .or_insert(0);
        *count = count.saturating_add(u64::from(sessions));
    }

    /// Count one capture-session opening of `agent` decided as `decision`
    /// for `cause`, on an account gated on `window`
    /// (`admission_decisions_total`).
    pub fn record_admission(
        &self,
        agent: &str,
        decision: super::selection::AdmissionDecision,
        cause: super::selection::AdmissionCause,
        window: super::selection::AdmissionWindow,
    ) {
        let mut counts = self.counts();
        counts.agents.insert(agent.to_string());
        let count = counts
            .admission
            .entry((agent.to_string(), decision, cause, window))
            .or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Count one new binding of an account of `agent` that already held as many
    /// live sessions as its cap, made for `reason`
    /// (`account_over_cap_bindings_total`).
    pub fn record_over_cap(&self, agent: &str, reason: super::selection::SelectionReason) {
        let mut counts = self.counts();
        counts.agents.insert(agent.to_string());
        let count = counts.over_cap.entry((agent.to_string(), reason.as_str())).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// The counters now, every known agent with its whole closed sets.
    pub fn snapshot(&self) -> SelectionSnapshot {
        use super::selection::{
            AdmissionCause, AdmissionDecision, AdmissionWindow, SelectionReason,
        };
        let counts = self.counts();
        let reset_order = counts
            .agents
            .iter()
            .flat_map(|agent| {
                super::selection::ResetOrderOutcome::ALL.into_iter().map(|outcome| {
                    ResetOrderCount {
                        agent: agent.clone(),
                        outcome: outcome.as_str(),
                        count: counts
                            .reset_order
                            .get(&(agent.clone(), outcome))
                            .copied()
                            .unwrap_or(0),
                    }
                })
            })
            .collect();
        let admission = counts
            .agents
            .iter()
            .flat_map(|agent| {
                AdmissionDecision::ALL.into_iter().flat_map(move |decision| {
                    AdmissionCause::ALL.into_iter().flat_map(move |cause| {
                        AdmissionWindow::ALL
                            .into_iter()
                            .map(move |window| (agent, decision, cause, window))
                    })
                })
            })
            .map(|(agent, decision, cause, window)| AdmissionCount {
                agent: agent.clone(),
                decision: decision.as_str(),
                cause: cause.as_str(),
                window: window.as_str(),
                count: counts
                    .admission
                    .get(&(agent.clone(), decision, cause, window))
                    .copied()
                    .unwrap_or(0),
            })
            .collect();
        let over_cap = counts
            .agents
            .iter()
            .flat_map(|agent| {
                SelectionReason::ALL.into_iter().map(|reason| OverCapCount {
                    agent: agent.clone(),
                    reason: reason.as_str(),
                    count: counts
                        .over_cap
                        .get(&(agent.clone(), reason.as_str()))
                        .copied()
                        .unwrap_or(0),
                })
            })
            .collect();
        let limit_events = counts
            .agents
            .iter()
            .flat_map(|agent| {
                super::selection::LIMIT_EVENT_WINDOWS.into_iter().flat_map(move |window| {
                    super::selection::LimitCause::ALL
                        .into_iter()
                        .map(move |cause| (agent, window, cause))
                })
            })
            .map(|(agent, window, cause)| LimitEventCount {
                agent: agent.clone(),
                window,
                cause: cause.as_str(),
                count: counts
                    .limit_events
                    .get(&(agent.clone(), window, cause))
                    .copied()
                    .unwrap_or(0),
            })
            .collect();
        let interrupted = counts
            .accounts
            .iter()
            .flat_map(|(agent, account)| {
                FIVE_HOUR_STATES.into_iter().map(move |state| (agent, account, state.as_str()))
            })
            .map(|(agent, account, state)| InterruptedCount {
                agent: agent.clone(),
                account: account.clone(),
                five_hour_state: state,
                sessions: counts
                    .interrupted
                    .get(&(agent.clone(), account.clone(), state))
                    .copied()
                    .unwrap_or(0),
            })
            .collect();
        SelectionSnapshot {
            reset_order,
            admission,
            over_cap,
            caps: Vec::new(),
            limit_events,
            interrupted,
        }
    }
}

/// The selection and admission counters as exported ([`SelectionCounters`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionSnapshot {
    /// `account_reset_order_bindings_total`, per agent and outcome.
    pub reset_order: Vec<ResetOrderCount>,
    /// `admission_decisions_total`, per agent, decision and cause.
    pub admission: Vec<AdmissionCount>,
    /// `account_over_cap_bindings_total`, per agent and reason.
    pub over_cap: Vec<OverCapCount>,
    /// `account_max_concurrent_sessions`, per account served (filled by
    /// [`RemoteStatus::collect`], which knows the accounts and the settings).
    pub caps: Vec<CapInForce>,
    /// `account_limit_events_total`, per agent, window and cause.
    pub limit_events: Vec<LimitEventCount>,
    /// `account_weekly_limit_interrupted_sessions_total`, per account and
    /// 5-hour state.
    pub interrupted: Vec<InterruptedCount>,
}

/// The limits one agent's accounts entered in one window for one cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitEventCount {
    /// The accounts' agent.
    pub agent: String,
    /// `weekly`, `rolling_5h` or `other`.
    pub window: &'static str,
    /// `placed`, `forced` or `outside`.
    pub cause: &'static str,
    /// Limit entries since the start.
    pub count: u64,
}

/// The sessions weekly limits of one account interrupted in one 5-hour state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptedCount {
    /// The account's agent.
    pub agent: String,
    /// The account's name, as every `account_*` family writes it.
    pub account: String,
    /// `present`, `absent` or `unknown` (AL48-SEL).
    pub five_hour_state: &'static str,
    /// Sessions live at the weekly limits it entered, since the start.
    pub sessions: u64,
}

/// The openings of one agent decided as one decision for one cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionCount {
    /// The opening's agent.
    pub agent: String,
    /// `admitted`, `denied`, `deferred`, `overridden` or `unavailable`.
    pub decision: &'static str,
    /// `five_hour`, `weekly`, `max_concurrent`, `entitlement_unknown`,
    /// `other` or `none`.
    pub cause: &'static str,
    /// `five_hour`, `weekly` or `none`: the window that gated the account
    /// the decision is about (`MAS-AREQ9`).
    pub window: &'static str,
    /// Openings since the start.
    pub count: u64,
}

/// The bindings over the cap of one agent's accounts for one reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverCapCount {
    /// The bound account's agent.
    pub agent: String,
    /// The binding's reason (the `selection_reason` spelling).
    pub reason: &'static str,
    /// Bindings since the start.
    pub count: u64,
}

/// The concurrency cap in force for one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapInForce {
    /// The account's agent.
    pub agent: String,
    /// The account's name, as every `account_*` family writes it.
    pub account: String,
    /// The most live sessions it may hold.
    pub cap: u32,
}

/// The new bindings of one agent with one reset-order outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetOrderCount {
    /// The agent, as `account_bindings_total` writes it.
    pub agent: String,
    /// `earliest`, `blocked`, `other` or `not_applicable`.
    pub outcome: &'static str,
    /// New bindings since the start.
    pub count: u64,
}

/// Render the selection and admission counters (OBS-AREQ17). Every family
/// writes its `# HELP` and `# TYPE` lines even with no sample (no agent known
/// yet), as every family of the exposition does.
pub fn render_selection_counters(text: &mut PrometheusText, snapshot: &SelectionSnapshot) {
    text.family(
        "admission_decisions_total",
        MetricKind::Counter,
        "Capture-session openings that reached the admission stage, by decision (admitted, \
         denied, deferred, overridden, unavailable), cause (five_hour, weekly, \
         max_concurrent, entitlement_unknown, other, none) and the window that gated the \
         account the decision is about (five_hour, weekly; none for an opening refused \
         with no account, the concurrency-cap wait and a load fallback). Named, affinity and associated \
         bindings are made without admission and not counted. No code path produces \
         entitlement_unknown yet, nor denied with max_concurrent (the load fallback binds \
         an opening whose candidates are all at the cap).",
        snapshot.admission.iter().map(|count| {
            (
                vec![
                    ("agent", count.agent.clone()),
                    ("decision", count.decision.to_string()),
                    ("cause", count.cause.to_string()),
                    ("window", count.window.to_string()),
                ],
                count.count as f64,
            )
        }),
    );
    // The `account` label is written exactly as every existing `account_*`
    // family writes it, so `account_live_sessions > on (agent, account)` this
    // gauge joins byte-equal (OBS-AREQ17 § 4.9 says "through the function the
    // existing series use (hash_account_names honoured)"; no `/metrics` family
    // hashes today, and a fleet-wide hash switch is a separate change).
    text.family(
        "account_max_concurrent_sessions",
        MetricKind::Gauge,
        "The concurrency cap in force for the account: the bound the admission stage applied \
         at its latest selection, else the configured max-concurrent-per-account.",
        snapshot.caps.iter().map(|cap| {
            (
                vec![
                    ("agent", cap.agent.clone()),
                    ("account", cap.account.clone()),
                ],
                f64::from(cap.cap),
            )
        }),
    );
    text.family(
        "account_limit_events_total",
        MetricKind::Counter,
        "Limits the agent's accounts entered (a window going from not limited to limited), by \
         window (weekly, rolling_5h, other) and cause (placed: at least one live session was \
         placed by Agent Harbor; forced: every live session was a named account or an override, \
         five_hour_override, weekly_override or cap_override; outside: no live session).",
        snapshot.limit_events.iter().map(|count| {
            (
                vec![
                    ("agent", count.agent.clone()),
                    ("window", count.window.to_string()),
                    ("cause", count.cause.to_string()),
                ],
                count.count as f64,
            )
        }),
    );
    text.family(
        "account_weekly_limit_interrupted_sessions_total",
        MetricKind::Counter,
        "Sessions live on the account when its weekly window entered a limit, by the \
         account's 5-hour limit state at that instant (present, absent, unknown).",
        snapshot.interrupted.iter().map(|count| {
            (
                vec![
                    ("agent", count.agent.clone()),
                    ("account", count.account.clone()),
                    ("five_hour_state", count.five_hour_state.to_string()),
                ],
                count.sessions as f64,
            )
        }),
    );
    text.family(
        "account_over_cap_bindings_total",
        MetricKind::Counter,
        "New capture-session bindings made while the account already held as many live \
         sessions as its cap in force, or more, by the binding's reason.",
        snapshot.over_cap.iter().map(|count| {
            (
                vec![
                    ("agent", count.agent.clone()),
                    ("reason", count.reason.to_string()),
                ],
                count.count as f64,
            )
        }),
    );
    text.family(
        "account_reset_order_bindings_total",
        MetricKind::Counter,
        "New capture-session bindings by how they stand against the weekly reset ordering \
         (MAS-AREQ7 (a)): earliest (bound to the competitor with the earliest weekly reset), \
         blocked (bound elsewhere because admission or the concurrency cap refused it), other \
         (bound elsewhere with no such refusal) and not_applicable (a binding the ordering does \
         not choose, or fewer than two competitors 6 h apart with at least 10% unspent).",
        snapshot.reset_order.iter().map(|count| {
            (
                vec![
                    ("agent", count.agent.clone()),
                    ("outcome", count.outcome.to_string()),
                ],
                count.count as f64,
            )
        }),
    );
}

/// The body of the public liveness answer: the status and the CA's public
/// fingerprint and expiry (already public on `proxy-ca.json`).
pub fn health_body(ca: &super::state::CaMetadata) -> Vec<u8> {
    serde_json::json!({
        "status": "ok",
        "service": "serve-remote",
        "ca": { "sha256": ca.sha256, "not_after": ca.not_after },
        // What this host serves beyond the first protocol, for a device to
        // read before it sends a field an older host refuses
        // (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1: a host
        // that serves strategies advertises `selection_strategies`).
        "capabilities": {
            "selection_strategies": ah_domain_types::AccountStrategy::served_names(),
        },
    })
    .to_string()
    .into_bytes()
}

/// `millis` milliseconds in seconds.
fn millis_to_seconds(millis: u64) -> f64 {
    millis as f64 / 1000.0
}

/// Render the traffic counters (shared by `serve-remote` and `proxy`).
pub fn render_traffic(text: &mut PrometheusText, traffic: &TrafficStatus) {
    text.family(
        "requests_total",
        MetricKind::Counter,
        "Completed proxied requests, by outcome (success: status below 400).",
        [
            (
                vec![("outcome", "success".to_string())],
                traffic.requests_succeeded as f64,
            ),
            (
                vec![("outcome", "failure".to_string())],
                traffic.requests_failed as f64,
            ),
        ],
    );
    text.single(
        "active_requests",
        MetricKind::Gauge,
        "Requests in flight.",
        traffic.active_requests as f64,
    );
    // Base units (seconds) as the Prometheus naming practice asks
    // (https://prometheus.io/docs/practices/naming/#base-units); the status
    // documents keep their integer milliseconds.
    text.summary(
        "request_duration_seconds",
        "Latency of the completed proxied requests, in seconds (sum and count).",
        millis_to_seconds(traffic.request_duration_ms_total),
        traffic.requests_succeeded + traffic.requests_failed,
    );
    text.single(
        "credential_wait_seconds_total",
        MetricKind::Counter,
        "Summed proxy-attributable credential-rotation wait, in seconds.",
        millis_to_seconds(traffic.credential_wait_ms_total),
    );
    text.single(
        "rate_limit_wait_seconds_total",
        MetricKind::Counter,
        "Summed proxy-attributable rate-limit wait, in seconds.",
        millis_to_seconds(traffic.rate_limit_wait_ms_total),
    );
}

/// The Prometheus exposition of `status`.
pub fn render_metrics(status: &RemoteStatus) -> String {
    let mut text = PrometheusText::new();
    render_traffic(&mut text, &status.traffic);
    render_cold_cache_loss(&mut text, &status.cold_cache_loss);
    render_cold_cache_classes(&mut text, &status.cold_cache_loss);
    super::usage_metrics::render_usage(&mut text, &status.usage);
    render_selection_counters(&mut text, &status.selection);

    let account_labels = |account: &AccountStatus| {
        vec![
            ("agent", account.agent.clone()),
            ("account", account.account.clone()),
        ]
    };
    text.family(
        "account_healthy",
        MetricKind::Gauge,
        "1 when the account is healthy, 0 while it is suspect or unhealthy (decision Q95).",
        status.accounts.iter().map(|account| {
            (
                account_labels(account),
                flag(account.state == HealthState::Healthy),
            )
        }),
    );
    text.family(
        "account_health_state",
        MetricKind::Gauge,
        "The account's health state, one-hot over healthy, suspect and unhealthy.",
        status.accounts.iter().flat_map(|account| {
            [
                HealthState::Healthy,
                HealthState::Suspect,
                HealthState::Unhealthy,
            ]
            .into_iter()
            .map(move |state| {
                let mut labels = account_labels(account);
                labels.push(("state", state.as_str().to_string()));
                (labels, flag(account.state == state))
            })
        }),
    );
    // RLP-AREQ7: an account its organization refuses, its re-checks and the
    // resolution. Labels are agent, account, a fixed cause and a fixed
    // outcome: never a note, a message or a status text.
    text.family(
        "account_health_cause",
        MetricKind::Gauge,
        "1 for the cause of the account's current unhealthy mark (persisted, \
         second_channel_confirmed, organization_refused); no sample while it is not unhealthy.",
        status.accounts.iter().filter_map(|account| {
            let cause = account.health_cause.as_ref()?;
            let mut labels = account_labels(account);
            labels.push(("cause", cause.clone()));
            Some((labels, 1.0))
        }),
    );
    text.family(
        "account_refused_since_timestamp_seconds",
        MetricKind::Gauge,
        "When the account's organization first refused it, Unix seconds, while the refusal stands.",
        status.accounts.iter().filter_map(|account| {
            account
                .refused_since_ms
                .map(|since| (account_labels(account), since as f64 / 1000.0))
        }),
    );
    text.family(
        "account_refusal_last_recheck_timestamp_seconds",
        MetricKind::Gauge,
        "When the account's organization refusal was last re-checked, Unix seconds, while the \
         refusal stands, labelled with that re-check's outcome (refused, inconclusive).",
        status.accounts.iter().filter_map(|account| {
            account.refused_since_ms?;
            // One series per refused account: the outcome of the latest
            // re-check (a closed set, never its detail), so a changed outcome
            // replaces the series instead of adding one.
            let (at, outcome) = (
                account.last_recheck_at_ms?,
                account.last_recheck_outcome.as_ref()?,
            );
            // The label set is closed (Remote-LLM-Proxy.md § Metrics): an
            // outcome a later build wrote ("unrecognised" here) or one that
            // ends the refusal has no series rather than a guessed label; the
            // status document still carries it.
            if !matches!(outcome.as_str(), "refused" | "inconclusive") {
                return None;
            }
            let mut labels = account_labels(account);
            labels.push(("outcome", outcome.clone()));
            Some((labels, at as f64 / 1000.0))
        }),
    );
    text.family(
        "account_refusal_rechecks_total",
        MetricKind::Counter,
        "Re-checks of accounts their organization refuses since the proxy started, by outcome \
         (refused, restored, inconclusive).",
        status.accounts.iter().flat_map(|account| {
            account.recheck_outcomes.iter().map(move |counted| {
                let mut labels = account_labels(account);
                labels.push(("outcome", counted.outcome.clone()));
                (labels, counted.count as f64)
            })
        }),
    );
    text.family(
        "account_refusal_resolved_timestamp_seconds",
        MetricKind::Gauge,
        "When an organization refusal of the account ended, Unix seconds, by what ended it \
         (recheck, verified); kept for 30 days.",
        status.accounts.iter().filter_map(|account| {
            let (at, cause) = (account.resolved_at_ms?, account.resolved_by.as_ref()?);
            let mut labels = account_labels(account);
            labels.push(("cause", cause.clone()));
            Some((labels, at as f64 / 1000.0))
        }),
    );
    text.family(
        "account_limited",
        MetricKind::Gauge,
        "1 while the account is held back from selection after a limit or account fault.",
        status.accounts.iter().map(|account| {
            (
                account_labels(account),
                flag(account.limited_until_ms.is_some()),
            )
        }),
    );
    let window_labels = |account: &AccountStatus, window: &WindowStatus| {
        let mut labels = account_labels(account);
        labels.push(("window", window.window_kind.clone()));
        labels.push(("scope", window.scope.clone()));
        labels
    };
    // Every account carries its account-wide weekly and 5-hour windows
    // (Remote-LLM-Proxy.md#every-account-on-every-series): the latest reading, or NaN while it has
    // none. Windows of other kinds and scoped windows exist once read.
    let windows = || {
        status.accounts.iter().flat_map(|account| {
            let missing = READING_WINDOW_KINDS
                .into_iter()
                .filter(|kind| {
                    !account
                        .windows
                        .iter()
                        .any(|window| window.scope.is_empty() && window.window_kind == *kind)
                })
                .map(|kind| WindowStatus {
                    window_kind: kind.to_string(),
                    scope: String::new(),
                    status: String::new(),
                    utilization: None,
                    reset_at_ms: None,
                    observed_at_ms: 0,
                });
            account
                .windows
                .iter()
                .cloned()
                .chain(missing)
                .map(move |window| (account, window))
        })
    };
    text.family(
        "account_window_utilization_ratio",
        MetricKind::Gauge,
        "Used share of the account's limit window (1 = the limit; above 1 while exceeded); NaN \
         while the account has no reading.",
        windows().map(|(account, window)| {
            (
                window_labels(account, &window),
                window.utilization.unwrap_or(f64::NAN),
            )
        }),
    );
    text.family(
        "account_window_reset_timestamp_seconds",
        MetricKind::Gauge,
        "When the account's limit window resets, Unix seconds; NaN while the account has no \
         reading of its reset.",
        windows().map(|(account, window)| {
            (
                window_labels(account, &window),
                window.reset_at_ms.map_or(f64::NAN, |reset| reset as f64 / 1000.0),
            )
        }),
    );

    render_bindings(&mut text, &status.bindings);
    text.single(
        "capture_sessions_active",
        MetricKind::Gauge,
        "Open, unexpired capture sessions.",
        status.sessions.capture_sessions_active as f64,
    );
    text.family(
        "account_live_sessions",
        MetricKind::Gauge,
        "Open capture sessions bound to the account that are live load, per session agent: \
         their last answered inference is less than 3 hours old, or, with none yet, they were \
         issued less than 30 minutes ago (MAS-AREQ10).",
        status.sessions.live_load.iter().map(|load| {
            (
                vec![
                    ("agent", load.agent.clone()),
                    ("account", load.account.clone()),
                ],
                f64::from(load.sessions),
            )
        }),
    );
    text.family(
        "account_live_sessions_by_idle",
        MetricKind::Gauge,
        "Live capture sessions bound to the account, per session agent, by the time since \
         their last answered inference. The buckets are CUMULATIVE (lt_5m: under 5 minutes, \
         lt_30m: under 30 minutes, lt_3h: under 3 hours; lt_5m <= lt_30m <= lt_3h): do not sum \
         them across idle. A session live only by the 30-minute grace (no inference yet) is \
         in no bucket, so account_live_sessions minus lt_3h is the sessions live by the grace.",
        status.sessions.live_load.iter().flat_map(|load| {
            super::selection::IdleBucket::ALL.into_iter().zip(load.by_idle).map(
                move |(bucket, sessions)| {
                    (
                        vec![
                            ("agent", load.agent.clone()),
                            ("account", load.account.clone()),
                            ("idle", bucket.label().to_string()),
                        ],
                        f64::from(sessions),
                    )
                },
            )
        }),
    );
    text.single(
        "live_tokens_active",
        MetricKind::Gauge,
        "Distinct device tokens of the authenticated connections open now.",
        status.sessions.live_tokens as f64,
    );
    text.single(
        "live_connections",
        MetricKind::Gauge,
        "Authenticated connections open now, holding the live device tokens (tunnels included).",
        status.sessions.open_connections as f64,
    );
    text.single(
        "attached_shims",
        MetricKind::Gauge,
        "Capture sessions with a credential shim attached.",
        status.switching.attached_shims as f64,
    );
    text.single(
        "switch_not_adopted_versions",
        MetricKind::Gauge,
        "Agent versions demoted to substitution after a switch they did not adopt.",
        status.switching.not_adopted.len() as f64,
    );
    text.family(
        "account_switches_total",
        MetricKind::Counter,
        "Capture sessions moved to another account, by session agent and reason.",
        status.switching.switches.iter().map(|switch| {
            (
                vec![
                    ("agent", switch.agent.clone()),
                    ("reason", switch.reason.clone()),
                ],
                switch.count as f64,
            )
        }),
    );
    text.family(
        "switch_shim_outcomes_total",
        MetricKind::Counter,
        "How the switch coordinator answered switches and whether agents adopted them, by session \
         agent, outcome and substitution reason (empty unless substituted).",
        status.switching.shim_outcomes.iter().map(|outcome| {
            (
                vec![
                    ("agent", outcome.agent.clone()),
                    ("outcome", outcome.outcome.clone()),
                    ("reason", outcome.reason.clone().unwrap_or_default()),
                ],
                outcome.count as f64,
            )
        }),
    );
    text.family(
        "limits_passed_on_total",
        MetricKind::Counter,
        "Provider 429s passed on to the agent instead of held or switched, by session agent and \
         cause (decision Q114).",
        status.switching.passed_on.iter().map(|passed_on| {
            (
                vec![
                    ("agent", passed_on.agent.clone()),
                    ("cause", passed_on.cause.clone()),
                ],
                passed_on.count as f64,
            )
        }),
    );

    let ingest: Vec<Sample<'_>> = status
        .ingest
        .iter()
        .map(|ingest| (Vec::new(), ingest.buffered as f64))
        .collect();
    text.family(
        "ingest_buffer_entries",
        MetricKind::Gauge,
        "Limit observations waiting for the server's ingest.",
        ingest,
    );
    // AL17 sink (c), "Bound and drops" (LSM8-D14): both reasons at 0 once
    // the reporter exists; the sum over `reason` is every dropped
    // observation, as the unlabelled counter was before.
    text.family(
        "ingest_dropped_total",
        MetricKind::Counter,
        "Limit observations dropped because the ingest buffer was full, by reason: full_plain (a \
         reading a newer one would have replaced) or full_transition (a first, newest-before-reset \
         or limited reading). The sum over reason is every dropped observation.",
        status.ingest.iter().flat_map(|ingest| {
            [
                ("full_plain", ingest.dropped_plain),
                ("full_transition", ingest.dropped_transition),
            ]
            .map(|(reason, count)| (vec![("reason", reason.to_string())], count as f64))
        }),
    );
    text.family(
        "ingest_rejected_total",
        MetricKind::Counter,
        "Limit observations the server's ingest refused for good.",
        status.ingest.iter().map(|ingest| (Vec::new(), ingest.rejected as f64)),
    );
    // LRC-AREQ1 "Record numbers", LSM8-D16: each reason at 0 once the feed
    // exists, so a loss shows as a rise from 0.
    text.family(
        "usage_feed_dropped_total",
        MetricKind::Counter,
        "Usage records the feed to the server dropped, by reason (queue_full, backlog_full, \
         refused, backlog_file).",
        status.usage_feed.iter().flat_map(|drops| {
            drops
                .by_reason()
                .map(|(reason, count)| (vec![("reason", reason.to_string())], count as f64))
        }),
    );

    text.family(
        "token_verifier_last_good_tokens",
        MetricKind::Gauge,
        "Device tokens whose last good answer from the Agent Harbor server is held (decision Q117).",
        status
            .verifier
            .iter()
            .map(|verifier| (Vec::new(), verifier.last_good_tokens as f64)),
    );
    text.family(
        "token_verifier_stale_acceptances_total",
        MetricKind::Counter,
        "Admissions and token rechecks answered from a last good answer because the server did not answer.",
        status
            .verifier
            .iter()
            .map(|verifier| (Vec::new(), verifier.stale_acceptances as f64)),
    );

    super::loss_metrics::render_loss(&mut text, &status.loss);
    super::loss_metrics::render_at_risk(&mut text, &status.accounts, status.generated_at_ms);

    text.single(
        "ca_not_after_timestamp_seconds",
        MetricKind::Gauge,
        "When the proxy CA certificate expires, Unix seconds.",
        status.ca.not_after.timestamp() as f64,
    );
    let mut out = text.finish();
    // The proxy's build, as every Agent Harbor component that serves metrics
    // reports it (`ah_build_info{component, version}`): outside the
    // `ah_llm_proxy_` prefix, so one query covers every component.
    out.push_str(&ah_domain_types::build_info_exposition("llm-proxy"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> RemoteStatus {
        let not_after = DateTime::parse_from_rfc3339("2036-01-02T03:04:05Z")
            .expect("date")
            .with_timezone(&Utc);
        RemoteStatus {
            service: "serve-remote",
            build: crate::build_info::BuildInfo {
                version: "1.2.3",
                commit: "abc1234".to_string(),
            },
            generated_at_ms: 1,
            cold_cache_loss: ColdCacheLossSnapshot::default(),
            usage: Default::default(),
            ca: CaStatus {
                sha256: "ab".repeat(32),
                not_after,
                rotated_at: not_after,
                key_source: super::super::state::KeySource::File,
                permitted_optional_hosts: vec!["auth.openai.com"],
            },
            traffic: TrafficStatus {
                requests_total: 3,
                requests_succeeded: 2,
                requests_failed: 1,
                active_requests: 1,
                request_duration_ms_total: 120,
                credential_wait_ms_total: 5,
                rate_limit_wait_ms_total: 7,
            },
            sessions: SessionsStatus {
                capture_sessions_active: 2,
                live_load: vec![LiveLoad {
                    agent: "claude".to_string(),
                    account: "work".to_string(),
                    sessions: 2,
                    by_idle: [1, 2, 2],
                }],
                live_window_secs: 1800,
                live_tokens: 1,
                open_connections: 3,
                attached_shims: 0,
            },
            bindings: vec![BindingCount {
                agent: "claude".to_string(),
                account: "work".to_string(),
                reason: "policy".to_string(),
                days_to_reset: "0-1".to_string(),
                reset_ordering_decided: true,
                count: 4,
            }],
            accounts: vec![
                AccountStatus {
                    agent: "claude".to_string(),
                    account: "work".to_string(),
                    state: HealthState::Suspect,
                    failure_class: Some("authentication_error".to_string()),
                    failures: 1,
                    second_channel: None,
                    limited_until_ms: Some(2_000_000_000_000),
                    live_sessions: 2,
                    windows: vec![WindowStatus {
                        window_kind: "rolling_5h".to_string(),
                        scope: String::new(),
                        status: "warning".to_string(),
                        utilization: Some(0.8),
                        reset_at_ms: Some(1_900_000_000_500),
                        observed_at_ms: 1,
                    }],
                    health_cause: None,
                    refused_since_ms: None,
                    rechecks: 0,
                    last_recheck_at_ms: None,
                    last_recheck_outcome: None,
                    last_recheck_detail: None,
                    next_recheck_at_ms: None,
                    resolved_at_ms: None,
                    resolved_by: None,
                    recheck_outcomes: Vec::new(),
                },
                AccountStatus {
                    agent: "claude".to_string(),
                    account: "refused".to_string(),
                    state: HealthState::Unhealthy,
                    failure_class: Some("oauth_org_not_allowed".to_string()),
                    failures: 2,
                    second_channel: None,
                    limited_until_ms: None,
                    live_sessions: 0,
                    windows: Vec::new(),
                    health_cause: Some("organization_refused".to_string()),
                    refused_since_ms: Some(1_800_000_000_250),
                    rechecks: 3,
                    last_recheck_at_ms: Some(1_800_003_600_500),
                    last_recheck_outcome: Some("refused".to_string()),
                    last_recheck_detail: Some("permission_error".to_string()),
                    next_recheck_at_ms: Some(1_800_007_200_500),
                    resolved_at_ms: None,
                    resolved_by: None,
                    recheck_outcomes: vec![
                        RecheckCount {
                            outcome: "refused".to_string(),
                            count: 2,
                        },
                        RecheckCount {
                            outcome: "inconclusive".to_string(),
                            count: 1,
                        },
                    ],
                },
                AccountStatus {
                    agent: "claude".to_string(),
                    account: "resolved".to_string(),
                    state: HealthState::Healthy,
                    failure_class: Some("oauth_org_not_allowed".to_string()),
                    failures: 1,
                    second_channel: None,
                    limited_until_ms: None,
                    live_sessions: 0,
                    windows: Vec::new(),
                    health_cause: None,
                    refused_since_ms: None,
                    rechecks: 1,
                    last_recheck_at_ms: Some(1_800_003_600_500),
                    last_recheck_outcome: Some("restored".to_string()),
                    last_recheck_detail: Some("200".to_string()),
                    next_recheck_at_ms: None,
                    resolved_at_ms: Some(1_800_003_600_500),
                    resolved_by: Some("recheck".to_string()),
                    recheck_outcomes: vec![RecheckCount {
                        outcome: "restored".to_string(),
                        count: 1,
                    }],
                },
            ],
            switching: SwitchingStatus {
                attached_shims: 0,
                not_adopted: Vec::new(),
                switches: vec![SwitchCount {
                    agent: "goose".to_string(),
                    reason: "rate_limit".to_string(),
                    count: 2,
                }],
                shim_outcomes: vec![
                    ShimOutcomeCount {
                        agent: "goose".to_string(),
                        outcome: "adopted".to_string(),
                        reason: None,
                        count: 1,
                    },
                    ShimOutcomeCount {
                        agent: "goose".to_string(),
                        outcome: "substituted".to_string(),
                        reason: Some("no_shim".to_string()),
                        count: 1,
                    },
                ],
                passed_on: vec![PassedOnCount {
                    agent: "claude".to_string(),
                    cause: "no_permitted_alternate".to_string(),
                    count: 3,
                }],
            },
            ingest: Some(IngestSnapshot {
                buffered: 4,
                capacity: 10,
                dropped: 3,
                rejected: 2,
                dropped_plain: 1,
                dropped_transition: 2,
            }),
            usage_feed: Some(super::super::usage_feed::FeedDrops {
                queue_full: 1,
                backlog_full: 2,
                refused: 3,
                backlog_file: 4,
            }),
            verifier: Some(super::super::auth::VerifierStatus {
                last_good_tokens: 5,
                stale_acceptances: 7,
                unanswered_since: None,
            }),
            loss: super::super::loss_metrics::LossStatus::default(),
            selection: SelectionSnapshot::default(),
        }
    }

    #[test]
    fn the_exposition_carries_the_proxy_build() {
        let text = render_metrics(&status());
        let sample = format!(
            "ah_build_info{{component=\"llm-proxy\",version=\"{}\"}} 1",
            ah_domain_types::build_info_version()
        );
        assert_eq!(
            text.lines().filter(|line| *line == sample).count(),
            1,
            "{text}"
        );
        assert!(text.contains("# TYPE ah_build_info gauge\n"), "{text}");
    }

    #[test]
    fn the_exposition_carries_every_family_from_the_status() {
        let text = render_metrics(&status());
        for line in [
            "ah_llm_proxy_requests_total{outcome=\"success\"} 2",
            "ah_llm_proxy_requests_total{outcome=\"failure\"} 1",
            "ah_llm_proxy_active_requests 1",
            "ah_llm_proxy_request_duration_seconds_sum 0.12",
            "ah_llm_proxy_request_duration_seconds_count 3",
            "ah_llm_proxy_credential_wait_seconds_total 0.005",
            "ah_llm_proxy_rate_limit_wait_seconds_total 0.007",
            "ah_llm_proxy_live_connections 3",
            "ah_llm_proxy_account_switches_total{agent=\"goose\",reason=\"rate_limit\"} 2",
            "ah_llm_proxy_switch_shim_outcomes_total{agent=\"goose\",outcome=\"adopted\",reason=\"\"} 1",
            "ah_llm_proxy_switch_shim_outcomes_total{agent=\"goose\",outcome=\"substituted\",reason=\"no_shim\"} 1",
            "ah_llm_proxy_limits_passed_on_total{agent=\"claude\",cause=\"no_permitted_alternate\"} 3",
            "ah_llm_proxy_account_healthy{agent=\"claude\",account=\"work\"} 0",
            "ah_llm_proxy_account_health_state{agent=\"claude\",account=\"work\",state=\"suspect\"} 1",
            "ah_llm_proxy_account_health_cause{agent=\"claude\",account=\"refused\",cause=\"organization_refused\"} 1",
            "ah_llm_proxy_account_refused_since_timestamp_seconds{agent=\"claude\",account=\"refused\"} 1800000000.25",
            "ah_llm_proxy_account_refusal_last_recheck_timestamp_seconds{agent=\"claude\",account=\"refused\",outcome=\"refused\"} 1800003600.5",
            "ah_llm_proxy_account_refusal_rechecks_total{agent=\"claude\",account=\"refused\",outcome=\"refused\"} 2",
            "ah_llm_proxy_account_refusal_rechecks_total{agent=\"claude\",account=\"refused\",outcome=\"inconclusive\"} 1",
            "ah_llm_proxy_account_refusal_rechecks_total{agent=\"claude\",account=\"resolved\",outcome=\"restored\"} 1",
            "ah_llm_proxy_account_refusal_resolved_timestamp_seconds{agent=\"claude\",account=\"resolved\",cause=\"recheck\"} 1800003600.5",
            "ah_llm_proxy_account_limited{agent=\"claude\",account=\"work\"} 1",
            "ah_llm_proxy_account_window_utilization_ratio{agent=\"claude\",account=\"work\",window=\"rolling_5h\",scope=\"\"} 0.8",
            "ah_llm_proxy_account_window_reset_timestamp_seconds{agent=\"claude\",account=\"work\",window=\"rolling_5h\",scope=\"\"} 1900000000.5",
            "ah_llm_proxy_account_bindings_total{agent=\"claude\",account=\"work\",reason=\"policy\",days_to_reset=\"0-1\",reset_ordering_decided=\"true\"} 4",
            "ah_llm_proxy_capture_sessions_active 2",
            "ah_llm_proxy_account_live_sessions{agent=\"claude\",account=\"work\"} 2",
            "ah_llm_proxy_account_live_sessions_by_idle{agent=\"claude\",account=\"work\",idle=\"lt_5m\"} 1",
            "ah_llm_proxy_account_live_sessions_by_idle{agent=\"claude\",account=\"work\",idle=\"lt_30m\"} 2",
            "ah_llm_proxy_account_live_sessions_by_idle{agent=\"claude\",account=\"work\",idle=\"lt_3h\"} 2",
            "ah_llm_proxy_live_tokens_active 1",
            "ah_llm_proxy_attached_shims 0",
            "ah_llm_proxy_ingest_buffer_entries 4",
            "ah_llm_proxy_ingest_dropped_total{reason=\"full_plain\"} 1",
            "ah_llm_proxy_ingest_dropped_total{reason=\"full_transition\"} 2",
            "ah_llm_proxy_ingest_rejected_total 2",
            "ah_llm_proxy_usage_feed_dropped_total{reason=\"queue_full\"} 1",
            "ah_llm_proxy_usage_feed_dropped_total{reason=\"backlog_full\"} 2",
            "ah_llm_proxy_usage_feed_dropped_total{reason=\"refused\"} 3",
            "ah_llm_proxy_usage_feed_dropped_total{reason=\"backlog_file\"} 4",
            "ah_llm_proxy_token_verifier_last_good_tokens 5",
            "ah_llm_proxy_token_verifier_stale_acceptances_total 7",
            "ah_llm_proxy_ca_not_after_timestamp_seconds 2082855845",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "missing {line:?} in\n{text}"
            );
        }
    }

    /// The last re-check gauge names the outcome of the latest re-check (not
    /// the most counted one), exactly once per refused account, and never
    /// the free-text detail.
    #[test]
    fn the_last_recheck_gauge_labels_the_latest_outcome_only() {
        let mut status = status();
        let refused = status
            .accounts
            .iter_mut()
            .find(|account| account.account == "refused")
            .expect("the refused account");
        // Two refused, one inconclusive counted; the latest was inconclusive.
        refused.last_recheck_outcome = Some("inconclusive".to_string());
        refused.last_recheck_detail = Some("secret free text 503".to_string());
        let text = render_metrics(&status);
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| {
                line.starts_with("ah_llm_proxy_account_refusal_last_recheck_timestamp_seconds{")
            })
            .collect();
        assert_eq!(
            lines,
            [
                "ah_llm_proxy_account_refusal_last_recheck_timestamp_seconds{agent=\"claude\",account=\"refused\",outcome=\"inconclusive\"} 1800003600.5"
            ],
            "{text}"
        );
        assert!(!text.contains("secret free text"), "{text}");

        // An outcome outside the closed set never becomes a label.
        for other in ["unrecognised", "restored", "free text"] {
            let refused = status
                .accounts
                .iter_mut()
                .find(|account| account.account == "refused")
                .expect("the refused account");
            refused.last_recheck_outcome = Some(other.to_string());
            let text = render_metrics(&status);
            assert!(
                !text.contains(
                    "refusal_last_recheck_timestamp_seconds{agent=\"claude\",account=\"refused\""
                ),
                "{other}: {text}"
            );
        }
    }

    /// EWS11 T11 (the reset-order family): described with no agent known,
    /// exactly the closed outcome set per agent once one is, and the
    /// pre-existing families are unchanged by it.
    #[test]
    fn the_reset_order_family_has_its_closed_set_per_agent() {
        let mut status = status();
        let plain = render_metrics(&status);
        assert!(plain.contains("# TYPE ah_llm_proxy_account_reset_order_bindings_total counter"));
        assert!(!plain.contains("ah_llm_proxy_account_reset_order_bindings_total{"));

        let counters = SelectionCounters::default();
        counters.seed_agents(["claude".to_string()]);
        status.selection = counters.snapshot();
        let text = render_metrics(&status);
        let outcomes: Vec<&str> = text
            .lines()
            .filter_map(|line| {
                line.strip_prefix(
                    "ah_llm_proxy_account_reset_order_bindings_total{agent=\"claude\",outcome=\"",
                )
            })
            .map(|rest| rest.split('"').next().expect("outcome"))
            .collect();
        assert_eq!(
            outcomes,
            ["earliest", "blocked", "other", "not_applicable"],
            "{text}"
        );
        // Every other line is the same as without the counters.
        let others = |text: &str| -> Vec<String> {
            text.lines()
                .filter(|line| {
                    ![
                        "ah_llm_proxy_account_reset_order_bindings_total{",
                        "ah_llm_proxy_admission_decisions_total{",
                        "ah_llm_proxy_account_over_cap_bindings_total{",
                        "ah_llm_proxy_account_limit_events_total{",
                    ]
                    .iter()
                    .any(|family| line.starts_with(family))
                })
                .map(str::to_string)
                .collect()
        };
        assert_eq!(others(&text), others(&plain));
    }

    /// EWS11, the S1 review: an empty agent or account name (a health record
    /// whose id has no `<agent>:` part) seeds nothing, since a seeded series is
    /// never taken back.
    #[test]
    fn an_empty_name_seeds_no_series() {
        let counters = SelectionCounters::default();
        counters.seed_agents([String::new(), "claude".to_string()]);
        counters.seed_accounts([
            (String::new(), "orphan".to_string()),
            ("claude".to_string(), String::new()),
            ("claude".to_string(), "work".to_string()),
        ]);
        let mut status = status();
        status.selection = counters.snapshot();
        let text = render_metrics(&status);
        assert!(!text.contains("agent=\"\""), "{text}");
        assert!(!text.contains("account=\"\""), "{text}");
        assert!(!text.contains("orphan"), "{text}");
        assert!(text.contains(
            "ah_llm_proxy_account_reset_order_bindings_total{agent=\"claude\",outcome=\"earliest\"} 0"
        ));
        assert!(text.contains(
            "ah_llm_proxy_account_weekly_limit_interrupted_sessions_total{agent=\"claude\",account=\"work\",five_hour_state=\"absent\"} 0"
        ));
    }

    /// EWS11 T11 (the admission, cap and over-cap families): described with no
    /// sample, then exactly their closed sets (90 admission (5 decisions x 6
    /// causes x 3 windows) and 9 over-cap series per agent, one cap series per account), the account label as
    /// the other `account_*` families write it.
    #[test]
    fn the_admission_and_cap_families_have_their_closed_sets() {
        let mut status = status();
        let plain = render_metrics(&status);
        for family in [
            "admission_decisions_total counter",
            "account_max_concurrent_sessions gauge",
            "account_over_cap_bindings_total counter",
        ] {
            assert!(
                plain.contains(&format!("# TYPE ah_llm_proxy_{family}")),
                "{family}"
            );
        }
        let counters = SelectionCounters::default();
        counters.seed_agents(["claude".to_string()]);
        status.selection = SelectionSnapshot {
            caps: vec![CapInForce {
                agent: "claude".to_string(),
                account: "work".to_string(),
                cap: 25,
            }],
            ..counters.snapshot()
        };
        let text = render_metrics(&status);
        let count = |prefix: &str| text.lines().filter(|line| line.starts_with(prefix)).count();
        assert_eq!(
            count("ah_llm_proxy_admission_decisions_total{agent=\"claude\","),
            90,
            "{text}"
        );
        assert_eq!(
            count("ah_llm_proxy_account_over_cap_bindings_total{agent=\"claude\","),
            11,
            "{text}"
        );
        assert!(
            text.lines().any(|line| line
                == "ah_llm_proxy_account_max_concurrent_sessions{agent=\"claude\",account=\"work\"} 25"),
            "{text}"
        );
        // The same account label as `account_live_sessions`.
        assert!(
            text.contains("ah_llm_proxy_account_live_sessions{agent=\"claude\",account=\"work\"}")
        );
    }

    /// The `account_live_sessions_by_idle` samples of `text`, as (label
    /// pairs in order, value).
    fn idle_samples(text: &str) -> Vec<(Vec<(String, String)>, String)> {
        text.lines()
            .filter_map(|line| line.strip_prefix("ah_llm_proxy_account_live_sessions_by_idle{"))
            .map(|rest| {
                let (labels, value) = rest.split_once("} ").expect("a sample line");
                let pairs = labels
                    .split("\",")
                    .map(|pair| {
                        let (key, value) = pair.split_once("=\"").expect("a label");
                        (key.to_string(), value.trim_end_matches('"').to_string())
                    })
                    .collect();
                (pairs, value.to_string())
            })
            .collect()
    }

    /// `n` live (agent, account) pairs with neutral account names, each
    /// with `by_idle`.
    fn live_rows(n: usize, by_idle: super::super::selection::IdleCounts) -> Vec<LiveLoad> {
        (1..=n)
            .map(|i| LiveLoad {
                agent: if i % 2 == 0 { "codex" } else { "claude" }.to_string(),
                account: format!("a-{i}"),
                sessions: by_idle[2] + 1,
                by_idle,
            })
            .collect()
    }

    /// EWS14 D4 (observability-mgr's bound, 2026-12-07): the `idle` label is
    /// one of exactly `lt_5m`, `lt_30m`, `lt_3h`, and the labels are exactly
    /// `agent`, `account` and `idle` (the raw account label of the other
    /// `account_*` families), whatever the counts.
    #[test]
    fn the_idle_gauge_writes_only_the_closed_labels() {
        let mut status = status();
        status.sessions.live_load = [
            live_rows(3, [0, 0, 0]),
            live_rows(3, [1, 1, 1]),
            live_rows(3, [0, 5, 9]),
        ]
        .concat();
        let samples = idle_samples(&render_metrics(&status));
        assert_eq!(samples.len(), 27, "three per row, zeros included");
        let mut seen = std::collections::BTreeSet::new();
        for (labels, _) in &samples {
            let keys: Vec<&str> = labels.iter().map(|(key, _)| key.as_str()).collect();
            assert_eq!(keys, ["agent", "account", "idle"]);
            assert!(
                labels[1].1.starts_with("a-"),
                "the raw account name: {labels:?}"
            );
            seen.insert(labels[2].1.clone());
        }
        let expected: std::collections::BTreeSet<String> =
            ["lt_5m", "lt_30m", "lt_3h"].map(str::to_string).into();
        assert_eq!(seen, expected);
    }

    /// EWS14 D4: 35 accounts with live sessions give 105 series, the bound
    /// observability-mgr approved; a pair with no live session writes none.
    #[test]
    fn the_idle_gauge_has_three_series_per_live_pair() {
        let mut status = status();
        status.sessions.live_load = live_rows(35, [0, 1, 2]);
        let samples = idle_samples(&render_metrics(&status));
        assert_eq!(samples.len(), 105);
        let pairs: std::collections::BTreeSet<(String, String)> = samples
            .iter()
            .map(|(labels, _)| (labels[0].1.clone(), labels[1].1.clone()))
            .collect();
        assert_eq!(pairs.len(), 35);
        status.sessions.live_load.clear();
        let text = render_metrics(&status);
        assert!(idle_samples(&text).is_empty());
        assert!(text.contains("# TYPE ah_llm_proxy_account_live_sessions_by_idle gauge"));
    }

    /// EWS14 D4: the gauge's HELP says its buckets are cumulative, so nobody
    /// sums them.
    #[test]
    fn the_idle_gauge_help_says_the_buckets_are_cumulative() {
        let text = render_metrics(&status());
        let help = text
            .lines()
            .find(|line| line.starts_with("# HELP ah_llm_proxy_account_live_sessions_by_idle "))
            .unwrap_or_else(|| panic!("no HELP for the idle gauge in\n{text}"));
        assert!(help.contains("CUMULATIVE"), "{help}");
        assert!(help.contains("do not sum"), "{help}");
    }

    #[test]
    fn without_a_reporter_the_ingest_families_have_no_sample() {
        let mut status = status();
        status.ingest = None;
        let text = render_metrics(&status);
        assert!(text.contains("# TYPE ah_llm_proxy_ingest_buffer_entries gauge"));
        assert!(!text.lines().any(|line| line.starts_with("ah_llm_proxy_ingest_buffer_entries")));
    }

    #[test]
    fn without_a_usage_feed_its_drop_family_has_no_sample() {
        let mut status = status();
        status.usage_feed = None;
        let text = render_metrics(&status);
        assert!(text.contains("# TYPE ah_llm_proxy_usage_feed_dropped_total counter"));
        assert!(!text.lines().any(|line| line.starts_with("ah_llm_proxy_usage_feed_dropped")));
    }

    #[test]
    fn with_a_file_verifier_the_token_verifier_families_have_no_sample() {
        let mut status = status();
        status.verifier = None;
        let text = render_metrics(&status);
        assert!(text.contains("# TYPE ah_llm_proxy_token_verifier_last_good_tokens gauge"));
        assert!(!text.lines().any(|line| line.starts_with("ah_llm_proxy_token_verifier_last")));
        assert!(!text.lines().any(|line| line.starts_with("ah_llm_proxy_token_verifier_stale")));
    }

    #[test]
    fn traffic_counts_exchanges_by_outcome_and_requests_in_flight() {
        let counters = TrafficCounters::default();
        let capture = |status: u16, latency_ms: u64| MitmCapture {
            origin_host: "api.anthropic.com".to_string(),
            upstream_url: String::new(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            status,
            request_body_bytes: 0,
            response_body_bytes: 0,
            timing: crate::mitm::RequestTiming {
                latency_ms,
                credential_wait_ms: 1,
                rate_limit_wait_ms: 2,
                ..Default::default()
            },
            usage_headers: Default::default(),
            local_answer: false,
        };
        counters.record_exchange(&capture(200, 10));
        counters.record_exchange(&capture(429, 30));
        let guard = counters.in_flight();
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.requests_total, 2);
        assert_eq!(snapshot.requests_succeeded, 1);
        assert_eq!(snapshot.requests_failed, 1);
        assert_eq!(snapshot.request_duration_ms_total, 40);
        assert_eq!(snapshot.credential_wait_ms_total, 2);
        assert_eq!(snapshot.rate_limit_wait_ms_total, 4);
        assert_eq!(snapshot.active_requests, 1);
        drop(guard);
        assert_eq!(counters.snapshot().active_requests, 0);
    }
}
