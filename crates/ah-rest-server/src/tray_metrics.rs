// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 tray-icon data feed.
//!
//! Aggregates per-session token-rate samples + activity timestamps and
//! exposes a [`TrayActivity`] snapshot driving the SSE stream at
//! `GET /api/v1/metrics/tokens`. The shape mirrors the GUI contract in
//! `specs/Agent-Harbor-GUI.md` §_Data source_ exactly: camelCase
//! field names, `idleSinceMs` is `null` while sessions are active, and
//! `rateHistory` carries up to 16 per-2-second buckets of recent
//! tokens/sec.

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_rest_api_contract::SessionEvent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Window over which `tokens_per_sec` is averaged (and from which the
/// per-bucket history is derived).
pub const TOKEN_RATE_WINDOW: Duration = Duration::from_secs(30);

/// Default time-since-last-activity above which a session is considered
/// idle. Held by [`TokenRateAggregator`] and overridable in tests.
pub const DEFAULT_ACTIVE_THRESHOLD: Duration = Duration::from_secs(60);

/// Width of one bucket in [`TrayActivity::rate_history`].
pub const RATE_HISTORY_BUCKET: Duration = Duration::from_secs(2);

/// Maximum number of buckets exposed in `rateHistory`.
pub const RATE_HISTORY_LEN: usize = 16;

/// Tray activity snapshot — exact JSON shape consumed by the Electron
/// tray UI per `Agent-Harbor-GUI.md` §_Data source_.
///
/// `Deserialize` as well as `Serialize` because Fleet-Connect M7 has the daemon
/// SUBSCRIBE to these frames upstream and re-publish them locally: it has to
/// read the shape it also writes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayActivity {
    pub active_agents: u32,
    pub tokens_per_sec: f64,
    pub target_tokens_per_sec: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_since_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_history: Option<Vec<f64>>,

    // Fleet-Connect M7. Additive by construction: `scope` defaults to `local`
    // on the way in, and the two optional fields are omitted when absent, so a
    // consumer reading only the original five fields parses a fleet frame
    // unchanged.
    /// Whether these numbers describe this machine or the whole fleet.
    #[serde(default)]
    pub scope: TrayScope,
    /// Set when a fleet frame is being served from local data because the
    /// upstream subscription is unavailable. Absent means "not degraded",
    /// which is why it is an `Option<bool>` rather than a plain `bool`: a
    /// local frame has nothing to say about degradation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded: Option<bool>,
    /// Per-executor breakdown, present only on a fleet frame that has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executors: Option<Vec<ExecutorActivity>>,
}

/// Whose activity a frame describes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayScope {
    /// This machine only. The default, and what an absent `scope` means.
    #[default]
    Local,
    /// Every executor the authenticated principal runs sessions on.
    Fleet,
}

/// One executor's contribution to a fleet frame.
///
/// Carries the human-facing device name rather than an executor id: the tray
/// shows this to a person, and M6's anti-requirement about not surfacing
/// enrollment internals does not stop at the wizard.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutorActivity {
    pub device_name: String,
    pub active_agents: u32,
    pub tokens_per_sec: f64,
    pub online: bool,
}

#[derive(Clone, Copy, Debug)]
struct TokenSample {
    ts_ms: u64,
    delta_tokens: u64,
}

#[derive(Debug)]
struct SessionTokenState {
    /// Per-event token deltas keyed by their wall-clock timestamp.
    samples: VecDeque<TokenSample>,
    /// Wall-clock timestamp of the most recent activity (any signal).
    last_activity_ms: u64,
    /// Cached active flag refreshed by [`TokenRateAggregator::snapshot`].
    is_active: bool,
    /// Which machine is running this session (Fleet-Connect M7).
    ///
    /// Recorded here rather than in a separate index so the fleet breakdown
    /// de-duplicates for free: the session key IS the identity, so a session
    /// reported by two routes updates one entry instead of becoming two.
    /// `None` means this server's own host.
    device_name: Option<String>,
}

type SessionMetricKey = (Option<String>, String);

/// Per-session token-rate + activity aggregator. Cheap to clone.
#[derive(Clone)]
pub struct TokenRateAggregator {
    inner: Arc<Inner>,
}

struct Inner {
    per_session: Mutex<HashMap<SessionMetricKey, SessionTokenState>>,
    last_idle_transition_ms: Mutex<Option<u64>>,
    tenant_idle_transition_ms: Mutex<HashMap<String, u64>>,
    active_threshold: Duration,
    target_tokens_per_sec: f64,
}

impl TokenRateAggregator {
    /// Build with the documented defaults: 60 s active threshold, the
    /// `target_tokens_per_sec` knob from the daemon.
    pub fn new(target_tokens_per_sec: f64) -> Self {
        Self::with_threshold(target_tokens_per_sec, DEFAULT_ACTIVE_THRESHOLD)
    }

    pub fn with_threshold(target_tokens_per_sec: f64, active_threshold: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                per_session: Mutex::new(HashMap::new()),
                last_idle_transition_ms: Mutex::new(None),
                tenant_idle_transition_ms: Mutex::new(HashMap::new()),
                active_threshold,
                target_tokens_per_sec,
            }),
        }
    }

    pub fn target_tokens_per_sec(&self) -> f64 {
        self.inner.target_tokens_per_sec
    }

    pub fn active_threshold(&self) -> Duration {
        self.inner.active_threshold
    }

    /// Feed an unscoped `SessionEvent` into the aggregator. This is used by
    /// the single-user daemon path, where process-wide tray metrics are the
    /// intended contract.
    pub fn record_event(&self, session_id: &str, event: &SessionEvent) {
        self.record_event_inner(None, session_id, event);
    }

    /// Feed a tenant-scoped `SessionEvent` into the aggregator. Multi-tenant
    /// REST surfaces must use tenant snapshots so one tenant cannot observe
    /// another tenant's token activity.
    /// Note which machine a session runs on (Fleet-Connect M7).
    ///
    /// Separate from recording an event because the mapping arrives from the
    /// enrollment side rather than from the session's own event stream, and
    /// because a session that has produced no tokens yet is still a session
    /// the fleet breakdown should list.
    pub fn attribute_session(&self, org_id: Option<&str>, session_id: &str, device_name: &str) {
        let mut guard = self.inner.per_session.lock().expect("per_session mutex");
        let key = (org_id.map(str::to_owned), session_id.to_string());
        let state = guard.entry(key).or_insert_with(|| SessionTokenState {
            samples: VecDeque::new(),
            last_activity_ms: current_unix_ms(),
            is_active: false,
            device_name: None,
        });
        state.device_name = Some(device_name.to_owned());
    }

    /// A fleet frame: this tenant's sessions grouped by the machine running
    /// them (Fleet-Connect M7).
    ///
    /// Returns `None` when no session has been attributed to a machine — a
    /// server with no fleet answers `local` rather than an empty fleet frame,
    /// which would read as "your fleet is idle" when the truth is "you have
    /// no fleet".
    pub fn fleet_snapshot(&self, org_id: Option<&str>) -> Option<TrayActivity> {
        let now_ms = current_unix_ms();
        let mut guard = self.inner.per_session.lock().expect("per_session mutex");
        let active_threshold_ms = self.inner.active_threshold.as_millis() as u64;
        let window_start_ms = now_ms.saturating_sub(TOKEN_RATE_WINDOW.as_millis() as u64);

        let mut per_device: std::collections::BTreeMap<String, (u32, f64)> =
            std::collections::BTreeMap::new();
        let mut any_attributed = false;
        let mut total_agents = 0u32;
        let mut total_tokens = 0u64;

        for ((session_org, _session_id), state) in guard.iter_mut() {
            if session_org.as_deref() != org_id {
                continue;
            }
            prune(state, now_ms);
            let active = now_ms.saturating_sub(state.last_activity_ms) <= active_threshold_ms;
            state.is_active = active;
            if !active {
                continue;
            }
            let tokens: u64 = state
                .samples
                .iter()
                .filter(|sample| sample.ts_ms >= window_start_ms)
                .map(|sample| sample.delta_tokens)
                .sum();

            total_agents += 1;
            total_tokens += tokens;

            if let Some(device) = &state.device_name {
                any_attributed = true;
                let entry = per_device.entry(device.clone()).or_insert((0, 0.0));
                entry.0 += 1;
                entry.1 += tokens as f64 / TOKEN_RATE_WINDOW.as_secs_f64();
            }
        }

        if !any_attributed {
            return None;
        }

        let executors = per_device
            .into_iter()
            .map(
                |(device_name, (active_agents, tokens_per_sec))| ExecutorActivity {
                    device_name,
                    active_agents,
                    tokens_per_sec,
                    // Attribution only survives while the machine reports; a
                    // session still counted here is on a machine still talking.
                    online: true,
                },
            )
            .collect();

        Some(TrayActivity {
            active_agents: total_agents,
            tokens_per_sec: total_tokens as f64 / TOKEN_RATE_WINDOW.as_secs_f64(),
            target_tokens_per_sec: self.inner.target_tokens_per_sec,
            idle_since_ms: None,
            rate_history: None,
            scope: TrayScope::Fleet,
            degraded: None,
            executors: Some(executors),
        })
    }

    pub fn record_event_for_tenant(
        &self,
        org_id: impl AsRef<str>,
        session_id: &str,
        event: &SessionEvent,
    ) {
        self.record_event_inner(Some(org_id.as_ref()), session_id, event);
    }

    fn record_event_inner(&self, org_id: Option<&str>, session_id: &str, event: &SessionEvent) {
        let now_ms = current_unix_ms();
        let (delta, is_activity) = classify(event);
        if delta == 0 && !is_activity {
            return;
        }
        let mut guard = self.inner.per_session.lock().expect("per_session mutex");
        let key = (org_id.map(str::to_owned), session_id.to_string());
        let state = guard.entry(key).or_insert_with(|| SessionTokenState {
            samples: VecDeque::new(),
            last_activity_ms: 0,
            is_active: false,
            device_name: None,
        });
        if delta > 0 {
            state.samples.push_back(TokenSample {
                ts_ms: now_ms,
                delta_tokens: delta,
            });
            prune(state, now_ms);
        }
        if is_activity || delta > 0 {
            state.last_activity_ms = now_ms;
            state.is_active = true;
        }
    }

    /// Forget any state older than [`TOKEN_RATE_WINDOW`] and re-evaluate
    /// `is_active` against `active_threshold`. Idempotent; the snapshot
    /// path also calls this so callers don't need to.
    pub fn prune(&self) {
        let now_ms = current_unix_ms();
        let mut guard = self.inner.per_session.lock().expect("per_session mutex");
        for state in guard.values_mut() {
            prune(state, now_ms);
            state.is_active = (now_ms.saturating_sub(state.last_activity_ms))
                < self.inner.active_threshold.as_millis() as u64;
        }
    }

    /// Build a fresh [`TrayActivity`] snapshot reflecting the current
    /// per-session state.
    pub fn snapshot(&self) -> TrayActivity {
        self.snapshot_inner(None)
    }

    /// Build a fresh [`TrayActivity`] snapshot for one tenant. Unscoped
    /// single-user samples are intentionally excluded from tenant-scoped
    /// snapshots.
    pub fn snapshot_for_tenant(&self, org_id: &str) -> TrayActivity {
        self.snapshot_inner(Some(org_id))
    }

    fn snapshot_inner(&self, org_id: Option<&str>) -> TrayActivity {
        let now_ms = current_unix_ms();
        let mut guard = self.inner.per_session.lock().expect("per_session mutex");

        let active_threshold_ms = self.inner.active_threshold.as_millis() as u64;
        let mut active_agents: u32 = 0;
        let mut total_tokens_in_window: u64 = 0;
        let mut max_last_activity_ms: u64 = 0;

        let window_start_ms = now_ms.saturating_sub(TOKEN_RATE_WINDOW.as_millis() as u64);
        let mut bucket_totals = vec![0u64; RATE_HISTORY_LEN];
        let bucket_ms = RATE_HISTORY_BUCKET.as_millis() as u64;
        let history_span_ms = bucket_ms * RATE_HISTORY_LEN as u64;
        let history_start_ms = now_ms.saturating_sub(history_span_ms);

        for ((state_tenant_id, _session_id), state) in guard.iter_mut() {
            if let Some(org_id) = org_id {
                if state_tenant_id.as_deref() != Some(org_id) {
                    continue;
                }
            }
            prune(state, now_ms);
            state.is_active = (now_ms.saturating_sub(state.last_activity_ms)) < active_threshold_ms;
            if state.is_active {
                active_agents += 1;
            }
            max_last_activity_ms = max_last_activity_ms.max(state.last_activity_ms);
            for sample in &state.samples {
                if sample.ts_ms >= window_start_ms {
                    total_tokens_in_window += sample.delta_tokens;
                }
                if sample.ts_ms >= history_start_ms && sample.ts_ms <= now_ms {
                    let offset_ms = sample.ts_ms - history_start_ms;
                    let idx = (offset_ms / bucket_ms) as usize;
                    let idx = idx.min(RATE_HISTORY_LEN - 1);
                    bucket_totals[idx] = bucket_totals[idx].saturating_add(sample.delta_tokens);
                }
            }
        }

        let tokens_per_sec =
            total_tokens_in_window as f64 / TOKEN_RATE_WINDOW.as_secs_f64().max(1.0);

        drop(guard);

        let idle_since_ms =
            self.idle_since_for_scope(org_id, active_agents, max_last_activity_ms, now_ms);

        let secs_per_bucket = RATE_HISTORY_BUCKET.as_secs_f64();
        let rate_history: Vec<f64> =
            bucket_totals.into_iter().map(|t| t as f64 / secs_per_bucket).collect();

        TrayActivity {
            // A snapshot from this machine's own aggregator is, by
            // definition, local: the fleet roll-up is assembled above it.
            scope: TrayScope::Local,
            degraded: None,
            executors: None,
            active_agents,
            tokens_per_sec,
            target_tokens_per_sec: self.inner.target_tokens_per_sec,
            idle_since_ms,
            rate_history: Some(rate_history),
        }
    }

    fn idle_since_for_scope(
        &self,
        org_id: Option<&str>,
        active_agents: u32,
        max_last_activity_ms: u64,
        now_ms: u64,
    ) -> Option<u64> {
        let stamp = if max_last_activity_ms == 0 {
            now_ms
        } else {
            max_last_activity_ms
        };

        if let Some(org_id) = org_id {
            let mut guard = self
                .inner
                .tenant_idle_transition_ms
                .lock()
                .expect("tenant_idle_transition mutex");
            if active_agents == 0 {
                Some(*guard.entry(org_id.to_string()).or_insert(stamp))
            } else {
                guard.remove(org_id);
                None
            }
        } else {
            let mut guard =
                self.inner.last_idle_transition_ms.lock().expect("last_idle_transition mutex");
            if active_agents == 0 {
                // First snapshot after going idle locks in the timestamp;
                // subsequent idle snapshots reuse it. The fallback to
                // `max_last_activity_ms` covers the case where the very
                // first snapshot already shows zero active agents (e.g.,
                // no sessions ever registered).
                if guard.is_none() {
                    *guard = Some(stamp);
                }
                *guard
            } else {
                *guard = None;
                None
            }
        }
    }

    #[doc(hidden)]
    pub fn clear_for_tests(&self) {
        self.inner.per_session.lock().expect("per_session mutex").clear();
        *self.inner.last_idle_transition_ms.lock().expect("last_idle_transition mutex") = None;
        self.inner
            .tenant_idle_transition_ms
            .lock()
            .expect("tenant_idle_transition mutex")
            .clear();
    }
}

fn prune(state: &mut SessionTokenState, now_ms: u64) {
    let cutoff = now_ms.saturating_sub(TOKEN_RATE_WINDOW.as_millis() as u64);
    while let Some(front) = state.samples.front() {
        if front.ts_ms < cutoff {
            state.samples.pop_front();
        } else {
            break;
        }
    }
}

fn current_unix_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Classify a `SessionEvent` into `(token_delta, is_activity)`.
///
/// Token-bearing variants: `LlmRequest` (`TokenUsage`) and
/// `TurnComplete` (input + output). Both come from the LLM API
/// response so they avoid double-counting per the contract in
/// `Agent-Harbor-GUI.md`.
///
/// Activity-only variants: `Status`, `Log`, `Thought`, `ToolUse`,
/// `ToolResult`, `Plan`, `UserInput`, `FileEdit`, `FileRead`, `Diff`,
/// `Workspace`, `SubAgent`, `Delegation`, `Orchestration`, `Error`.
fn classify(event: &SessionEvent) -> (u64, bool) {
    // Every variant this function knows about is evidence of activity; only the
    // token half differs, and it is shared with the M17 spend budget so the
    // tray's counter and `GET /tasks/{id}/budget` cannot disagree about what a
    // token is.
    (event_tokens(event), true)
}

/// Tokens one session event accounts for.
///
/// Split out of [`classify`] for [`crate::budget`], which needs the same rule
/// and must not restate it. The match stays exhaustive so a new `SessionEvent`
/// variant is a compile error here rather than silently worth zero tokens in
/// two places.
pub(crate) fn event_tokens(event: &SessionEvent) -> u64 {
    match event {
        SessionEvent::LlmRequest(e) => e
            .usage
            .as_ref()
            .and_then(|usage| {
                usage
                    .total_tokens
                    .or_else(|| Some(usage.input_tokens?.saturating_add(usage.output_tokens?)))
            })
            .unwrap_or(0),
        SessionEvent::TurnComplete(e) => e.input_tokens.saturating_add(e.output_tokens),
        // Treat any other variant as evidence the agent is doing
        // something. This keeps `idleSinceMs` tracking even when token
        // accounting is unavailable (mock providers, custom agents).
        SessionEvent::Status(_)
        | SessionEvent::Log(_)
        | SessionEvent::Error(_)
        | SessionEvent::Thought(_)
        | SessionEvent::ToolUse(_)
        | SessionEvent::ToolResult(_)
        | SessionEvent::FileEdit(_)
        | SessionEvent::FileRead(_)
        | SessionEvent::Diff(_)
        | SessionEvent::UserInput(_)
        | SessionEvent::Plan(_)
        | SessionEvent::Workspace(_)
        | SessionEvent::SubAgent(_)
        | SessionEvent::Delegation(_)
        | SessionEvent::Orchestration(_)
        | SessionEvent::ContextFiles(_)
        | SessionEvent::FleetFence(_)
        | SessionEvent::FleetHost(_)
        | SessionEvent::SessionStarted(_)
        | SessionEvent::SessionAwaitingInput(_)
        | SessionEvent::SessionResumed(_)
        | SessionEvent::SessionEnded(_)
        | SessionEvent::ProxyCredentialRotated(_)
        | SessionEvent::ProxyRateLimitAbsorbed(_)
        | SessionEvent::SpendWarning(_)
        | SessionEvent::BudgetCircuitBreakerTripped(_)
        | SessionEvent::BudgetOverrideApproved(_)
        | SessionEvent::BudgetConstraintExpired(_)
        | SessionEvent::DispatcherRestarted(_)
        | SessionEvent::AntiHaltingResumeConfirmed(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::AgentQuestion(_)
        | SessionEvent::Participant(_)
        | SessionEvent::ContextInjection(_)
        | SessionEvent::LoginRequired(_)
        | SessionEvent::ApprovalRequired(_)
        | SessionEvent::LinkSpans(_)
        | SessionEvent::IdentifierSpans(_)
        | SessionEvent::SessionWaitingForRateLimitReset(_)
        | SessionEvent::SessionRateLimitWaitCompleted(_)
        | SessionEvent::SessionAccountSwitched(_)
        | SessionEvent::PriorityChanged(_)
        | SessionEvent::LlmTraffic(_)
        | SessionEvent::LlmTrafficCapReached(_)
        | SessionEvent::ProxySilence(_)
        | SessionEvent::InvestigationVerdict(_)
        | SessionEvent::SessionAwaitingInputKind(_)
        | SessionEvent::SessionActivityObservation(_)
        | SessionEvent::ProxyRateLimitAbsorbedReason(_)
        | SessionEvent::SessionResumedKind(_)
        | SessionEvent::SessionGitCommitAttributed(_)
        | SessionEvent::SessionPullRequestAttributed(_)
        | SessionEvent::SessionRepoInventorySample(_)
        | SessionEvent::SessionGitCommitPatchId(_)
        | SessionEvent::SessionGitCommitMessageDigest(_)
        | SessionEvent::SessionPullRequestMergeObserved(_)
        | SessionEvent::SessionPullRequestBaseBranch(_)
        | SessionEvent::SessionDeepResearchCompleted(_)
        | SessionEvent::AgentCacheReport(_)
        // A usage record (LRC-AREQ1) restates the usage of the `LlmRequest` the
        // same capture writes beside it (local capture), or of a request whose
        // `LlmRequest` is absent (remote proxy, transcript). Counting it here
        // would count the local requests twice; the live usage ledger, which
        // de-duplicates by request id, is where usage records are summed.
        | SessionEvent::LlmUsage(_)
        | SessionEvent::AgentSessionReport(_)
        | SessionEvent::LlmUsageTiming(_)
        // The derived prevented-halts level (PHM-AREQ1) is a published number,
        // not activity the tray counts.
        | SessionEvent::PreventedHalts(_)
        | SessionEvent::RunnerReport(_)
        | SessionEvent::SessionAccountHandoff(_)
        // A command handed to a person, and its return, is a wait on a person,
        // not activity of the agent's (ICH1 D0).
        | SessionEvent::CommandHandedToPerson(_)
        | SessionEvent::CommandReturned(_)
        // A supervision record (§10.1) is the supervisor's, not activity.
        | SessionEvent::SessionSupervision(_)
        // HD-AREQ6: a held overload sequence and its resume episodes.
        | SessionEvent::ProxyOverloadHold(_)
        | SessionEvent::OverloadResume(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionStatus;

    #[test]
    #[serial_test::parallel(env)]
    fn empty_aggregator_reports_zero_active_and_some_idle_since() {
        let agg = TokenRateAggregator::new(0.0);
        let snap = agg.snapshot();
        assert_eq!(snap.active_agents, 0);
        assert_eq!(snap.tokens_per_sec, 0.0);
        assert!(
            snap.idle_since_ms.is_some(),
            "no sessions ever -> idleSinceMs should be Some"
        );
        let history = snap.rate_history.expect("rateHistory present");
        assert_eq!(history.len(), RATE_HISTORY_LEN);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn token_deltas_accumulate_into_rate() {
        let agg = TokenRateAggregator::new(0.0);
        // Two sessions, 300 tokens each -> 600 total -> 20 t/s averaged
        // over 30s.
        for ts in 0..3u64 {
            agg.record_event("s1", &SessionEvent::turn_complete("end_turn", 50, 50, ts));
            agg.record_event("s2", &SessionEvent::turn_complete("end_turn", 50, 50, ts));
        }
        let snap = agg.snapshot();
        assert_eq!(snap.active_agents, 2, "two sessions emitted activity");
        assert!(
            (snap.tokens_per_sec - 20.0).abs() < 1.0,
            "expected ~20 t/s, got {}",
            snap.tokens_per_sec
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tenant_snapshots_exclude_other_tenant_activity() {
        let agg = TokenRateAggregator::new(0.0);
        for ts in 0..3u64 {
            agg.record_event_for_tenant(
                "tenant-a",
                "s1",
                &SessionEvent::turn_complete("end_turn", 50, 50, ts),
            );
            agg.record_event_for_tenant(
                "tenant-b",
                "s2",
                &SessionEvent::turn_complete("end_turn", 10, 10, ts),
            );
        }

        let tenant_a = agg.snapshot_for_tenant("tenant-a");
        assert_eq!(tenant_a.active_agents, 1);
        assert!(
            (tenant_a.tokens_per_sec - 10.0).abs() < 1.0,
            "tenant A should see only its own 300-token window, got {}",
            tenant_a.tokens_per_sec
        );
        assert!(tenant_a.idle_since_ms.is_none());

        let tenant_b = agg.snapshot_for_tenant("tenant-b");
        assert_eq!(tenant_b.active_agents, 1);
        assert!(
            (tenant_b.tokens_per_sec - 2.0).abs() < 1.0,
            "tenant B should see only its own 60-token window, got {}",
            tenant_b.tokens_per_sec
        );

        let tenant_c = agg.snapshot_for_tenant("tenant-c");
        assert_eq!(tenant_c.active_agents, 0);
        assert_eq!(tenant_c.tokens_per_sec, 0.0);
        assert!(tenant_c.idle_since_ms.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tenant_snapshots_do_not_include_unscoped_single_user_samples() {
        let agg = TokenRateAggregator::new(0.0);
        agg.record_event(
            "single-user-session",
            &SessionEvent::turn_complete("end_turn", 50, 50, 1),
        );

        let tenant = agg.snapshot_for_tenant("tenant-a");
        assert_eq!(tenant.active_agents, 0);
        assert_eq!(tenant.tokens_per_sec, 0.0);

        let global = agg.snapshot();
        assert_eq!(global.active_agents, 1);
        assert!(
            global.tokens_per_sec > 0.0,
            "global single-user snapshot should preserve unscoped samples"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn activity_signals_keep_session_active_without_tokens() {
        let agg = TokenRateAggregator::new(0.0);
        agg.record_event("s1", &SessionEvent::status(SessionStatus::Running, 1));
        let snap = agg.snapshot();
        assert_eq!(snap.active_agents, 1);
        assert!(snap.idle_since_ms.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn idle_since_locks_in_after_threshold_expires() {
        // Tiny threshold so we can flip to idle in-test.
        let agg = TokenRateAggregator::with_threshold(0.0, Duration::from_millis(50));
        agg.record_event("s1", &SessionEvent::status(SessionStatus::Running, 1));
        let snap = agg.snapshot();
        assert_eq!(snap.active_agents, 1);
        assert!(snap.idle_since_ms.is_none());
        std::thread::sleep(Duration::from_millis(80));
        let snap = agg.snapshot();
        assert_eq!(snap.active_agents, 0);
        assert!(snap.idle_since_ms.is_some());
    }
}

// ---------------------------------------------------------------------------
// Fleet-Connect M7: rolling every executor's activity into one frame
// ---------------------------------------------------------------------------

/// One executor's report, as the fleet roll-up consumes it.
///
/// `sessions` are session ids rather than counts, and that is the whole point:
/// a session reachable by more than one route — the local daemon and the
/// executor it also enrolled through — is reported by both, and counting
/// reports instead of sessions would show one agent as two.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecutorReport {
    pub device_name: String,
    pub online: bool,
    /// Ids of the sessions this executor sees for the principal.
    pub sessions: Vec<String>,
    pub tokens_per_sec: f64,
    /// The principal these sessions belong to. Reports for anyone else are
    /// dropped by the roll-up rather than trusted to have been filtered.
    pub principal: String,
}

/// Roll every executor's report into one fleet frame for `principal`.
///
/// Two rules, both load-bearing and both tested:
///
/// 1. **Each session counts once.** Sessions are de-duplicated by id across
///    executors, so a session visible through two routes contributes one agent
///    and one set of token deltas.
/// 2. **Only this principal's work.** Reports naming a different principal are
///    dropped here rather than assumed to have been filtered upstream. A tray
///    that showed a colleague's agents would be a data leak, not a display bug.
///
/// Aggregation happens HERE, on the server, and never in a client: two clients
/// summing the same executors would each have to solve the de-duplication
/// above, and they would not agree.
pub fn roll_up_fleet(
    principal: &str,
    reports: &[ExecutorReport],
    target_tokens_per_sec: f64,
) -> TrayActivity {
    use std::collections::HashSet;

    let mine: Vec<&ExecutorReport> =
        reports.iter().filter(|report| report.principal == principal).collect();

    let mut counted: HashSet<&str> = HashSet::new();
    let mut executors = Vec::with_capacity(mine.len());
    let mut tokens_per_sec = 0.0;

    for report in &mine {
        // Per-executor `activeAgents` counts only the sessions this executor
        // contributes that nothing before it already claimed, so the breakdown
        // sums to the total rather than over-counting a shared session.
        let mut new_here = 0u32;
        for session in &report.sessions {
            if counted.insert(session.as_str()) {
                new_here += 1;
            }
        }
        // An offline executor's rate is not counted: it is reporting what it
        // last saw, not what is happening now.
        if report.online {
            tokens_per_sec += report.tokens_per_sec;
        }
        executors.push(ExecutorActivity {
            device_name: report.device_name.clone(),
            active_agents: new_here,
            tokens_per_sec: if report.online {
                report.tokens_per_sec
            } else {
                0.0
            },
            online: report.online,
        });
    }

    TrayActivity {
        active_agents: counted.len() as u32,
        tokens_per_sec,
        target_tokens_per_sec,
        idle_since_ms: None,
        rate_history: None,
        scope: TrayScope::Fleet,
        degraded: None,
        executors: Some(executors),
    }
}

/// Answer a `scope=fleet` request on a server that has no fleet.
///
/// Truthfully local rather than an error: a machine with no enrolled executors
/// is a supported configuration, and the tray asking about a fleet it turns out
/// not to have is not a fault. The frame says `scope: "local"` so the caller
/// renders what it actually got instead of believing it asked and received.
pub fn fleetless_frame(local: TrayActivity) -> TrayActivity {
    TrayActivity {
        scope: TrayScope::Local,
        ..local
    }
}

/// Serve a fleet frame from local data because upstream is unreachable.
///
/// The local SSE stream is never dropped for this: a tray that went blank
/// whenever the platform hiccuped would be worse than one showing fewer
/// agents, so the frame degrades and says so.
pub fn degraded_to_local(local: TrayActivity) -> TrayActivity {
    TrayActivity {
        scope: TrayScope::Local,
        degraded: Some(true),
        ..local
    }
}

// ---------------------------------------------------------------------------
// Remote-Mode M4: rolling this workstation's local sessions together with every
// connected server into one tray frame.
//
// M7 (above) rolls up the executors OF A SINGLE server for one principal. M4 is
// the layer above that: the resident daemon on a developer's workstation
// subscribes to the `GET /api/v1/metrics/tokens` stream of each server in its
// `[servers.<name>]` catalog and SUMS every server's frame with its own local
// snapshot, so the desktop tray shows "all my sessions on all servers I am
// connected to" (`specs/Remote-Mode.md` §3.4).
//
// The merge + offline semantics live in [`MultiServerAggregator`], a plain
// in-memory store with no socket, so they are testable directly. The network
// side — one reconnecting SSE subscription per server — lives in
// [`MultiServerSubscriber`], which merely feeds the store.
// ---------------------------------------------------------------------------

/// The breakdown label for this workstation's own sessions, always first in the
/// executor list and always online (`specs/Remote-Mode.md` §3.4).
pub const LOCAL_DEVICE_NAME: &str = "This Workstation (Local)";

/// One connected server's latest contribution to the aggregate tray frame.
#[derive(Clone)]
struct RemoteServerState {
    /// Human-facing label shown in the tray breakdown, e.g. `work-server
    /// (Remote)`. Derived from the catalog key so each server is attributable.
    device_name: String,
    /// The complete connection identity, including authentication. Each new
    /// subscription gets its own allocation so a cancelled task cannot publish
    /// into a replacement's cache, even when a removed entry is added unchanged.
    entry: Arc<ServerEntry>,
    /// Most recent active-agent count this server reported. Zero while it has
    /// never reported or is currently offline.
    active_agents: u32,
    /// Most recent token rate this server reported. NOT counted toward the
    /// total while offline: an unreachable server is reporting nothing, not its
    /// last-known number.
    tokens_per_sec: f64,
    /// Whether this server's subscription is currently connected. A dropped
    /// subscription flips this to `false` without removing the entry, so the
    /// breakdown keeps listing the server as offline instead of making it
    /// vanish.
    online: bool,
}

/// What changed when the connected-server catalog was reconciled: the server
/// names whose subscriptions must be started (`added`) or torn down
/// (`removed`). A URL or authentication change lands in BOTH lists — the old
/// subscription is stopped and a fresh one started with the new identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSetDelta {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// Remote-Mode M4: the local daemon's multi-server tray aggregator STORE.
///
/// Holds the latest frame from each connected server and merges them with this
/// workstation's local snapshot. Cheap to clone (shares one `Arc`).
#[derive(Clone, Default)]
pub struct MultiServerAggregator {
    servers: Arc<Mutex<BTreeMap<String, RemoteServerState>>>,
}

impl MultiServerAggregator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconcile the known-server set against the `[servers.<name>]` catalog.
    ///
    /// Only ENABLED entries are tracked. Newly-added servers start offline with
    /// no data (nothing has been streamed yet); servers dropped from the catalog
    /// are forgotten; a server whose URL or authentication changed is reset and
    /// reported as both removed and added so its subscription is rebuilt.
    ///
    /// Returns the [`ServerSetDelta`] so the subscriber can spawn/stop exactly
    /// the tasks that changed rather than restarting every subscription on every
    /// reload.
    pub fn configure(&self, catalog: &BTreeMap<String, ServerEntry>) -> ServerSetDelta {
        let mut guard = self.servers.lock().expect("multi-server mutex");
        let desired: BTreeMap<&String, &ServerEntry> =
            catalog.iter().filter(|(_, entry)| entry.enabled).collect();

        let mut delta = ServerSetDelta::default();

        // Forget servers no longer desired (removed or disabled).
        let stale: Vec<String> =
            guard.keys().filter(|name| !desired.contains_key(*name)).cloned().collect();
        for name in stale {
            guard.remove(&name);
            delta.removed.push(name);
        }

        // An unchanged URL may still identify a different principal after an
        // API-key, attribution-header, or auth-mode change.
        for (name, entry) in desired {
            match guard.get_mut(name) {
                Some(state) if state.entry.as_ref() == entry => { /* unchanged */ }
                Some(state) => {
                    // Clear the old principal's data before starting its
                    // replacement, and invalidate any in-flight callback.
                    state.entry = Arc::new(entry.clone());
                    state.active_agents = 0;
                    state.tokens_per_sec = 0.0;
                    state.online = false;
                    delta.removed.push(name.clone());
                    delta.added.push(name.clone());
                }
                None => {
                    guard.insert(
                        name.clone(),
                        RemoteServerState {
                            device_name: format!("{name} (Remote)"),
                            entry: Arc::new(entry.clone()),
                            active_agents: 0,
                            tokens_per_sec: 0.0,
                            online: false,
                        },
                    );
                    delta.added.push(name.clone());
                }
            }
        }

        delta
    }

    /// Capture the generation assigned by configure for a newly started task.
    fn subscription_entry(&self, name: &str) -> Option<Arc<ServerEntry>> {
        self.servers
            .lock()
            .expect("multi-server mutex")
            .get(name)
            .map(|state| state.entry.clone())
    }

    /// Apply a callback only while its subscription still owns this cache slot.
    /// Aborting a task is asynchronous: it may already be processing a frame on
    /// another runtime thread when reconciliation replaces or removes it.
    fn update_subscription(
        &self,
        name: &str,
        entry: &Arc<ServerEntry>,
        frame: Option<&TrayActivity>,
    ) {
        let mut guard = self.servers.lock().expect("multi-server mutex");
        if let Some(state) = guard.get_mut(name).filter(|state| Arc::ptr_eq(&state.entry, entry)) {
            if let Some(frame) = frame {
                state.active_agents = frame.active_agents;
                state.tokens_per_sec = frame.tokens_per_sec;
            }
            state.online = frame.is_some();
        }
    }

    /// Record a fresh tray frame streamed from a connected server, marking it
    /// online. A frame for a server that is not (or no longer) in the catalog is
    /// dropped rather than resurrecting a removed entry.
    pub fn record_remote_frame(&self, name: &str, frame: &TrayActivity) {
        let mut guard = self.servers.lock().expect("multi-server mutex");
        if let Some(state) = guard.get_mut(name) {
            state.active_agents = frame.active_agents;
            state.tokens_per_sec = frame.tokens_per_sec;
            state.online = true;
        }
    }

    /// Flag a server offline because its subscription dropped or is unreachable.
    ///
    /// The entry is KEPT so the breakdown still lists the server (as offline);
    /// its rate and agent count stop being summed into the total. Crucially this
    /// touches only the one server — the local feed and every other server keep
    /// flowing untouched.
    pub fn mark_offline(&self, name: &str) {
        let mut guard = self.servers.lock().expect("multi-server mutex");
        if let Some(state) = guard.get_mut(name) {
            state.online = false;
        }
    }

    /// Whether any connected server is configured. When false the daemon serves
    /// its ordinary local/fleet frame instead of a multi-server roll-up.
    pub fn has_servers(&self) -> bool {
        !self.servers.lock().expect("multi-server mutex").is_empty()
    }

    /// Merge this workstation's local snapshot with every connected server's
    /// latest contribution into one fleet frame.
    ///
    /// The local entry always leads the breakdown and is always online — the
    /// daemon cannot lose contact with itself. Each configured server follows;
    /// an offline server contributes zero to the totals but is still listed so
    /// the tooltip can show it went away. `degraded` is set when at least one
    /// server is offline, so the tray can flag a partial view without blanking.
    pub fn merge(&self, local_device_name: &str, local: TrayActivity) -> TrayActivity {
        let guard = self.servers.lock().expect("multi-server mutex");

        let mut total_agents = local.active_agents;
        let mut total_rate = local.tokens_per_sec;

        let mut executors = Vec::with_capacity(guard.len() + 1);
        executors.push(ExecutorActivity {
            device_name: local_device_name.to_string(),
            active_agents: local.active_agents,
            tokens_per_sec: local.tokens_per_sec,
            online: true,
        });

        let mut any_offline = false;
        for state in guard.values() {
            let (agents, rate) = if state.online {
                (state.active_agents, state.tokens_per_sec)
            } else {
                any_offline = true;
                (0, 0.0)
            };
            total_agents = total_agents.saturating_add(agents);
            total_rate += rate;
            executors.push(ExecutorActivity {
                device_name: state.device_name.clone(),
                active_agents: agents,
                tokens_per_sec: rate,
                online: state.online,
            });
        }

        TrayActivity {
            active_agents: total_agents,
            tokens_per_sec: total_rate,
            target_tokens_per_sec: local.target_tokens_per_sec,
            idle_since_ms: None,
            rate_history: None,
            scope: TrayScope::Fleet,
            degraded: any_offline.then_some(true),
            executors: Some(executors),
        }
    }
}

/// Remote-Mode M4: owns one reconnecting SSE subscription per connected server
/// and keeps the [`MultiServerAggregator`] fed.
///
/// Reconciled once at daemon startup and again on every `POST
/// /api/v1/config/reload {"subsystems":["servers"]}`, so adding or removing a
/// server with `ah servers add|remove` re-subscribes without a restart.
pub struct MultiServerSubscriber {
    aggregator: MultiServerAggregator,
    local_device_name: String,
    /// One background task per subscribed server, keyed by server name so a
    /// reconcile can abort exactly the tasks whose servers went away.
    tasks: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
}

impl MultiServerSubscriber {
    /// Build a subscriber whose local breakdown entry carries `local_device_name`
    /// (use [`LOCAL_DEVICE_NAME`] for the documented default).
    pub fn new(local_device_name: impl Into<String>) -> Self {
        Self {
            aggregator: MultiServerAggregator::new(),
            local_device_name: local_device_name.into(),
            tasks: Mutex::new(HashMap::new()),
        }
    }

    /// The underlying store, for tests and for the metrics endpoint's merge.
    pub fn aggregator(&self) -> &MultiServerAggregator {
        &self.aggregator
    }

    /// Merge a local snapshot with the connected servers, or `None` when no
    /// server is configured (so the caller falls back to its local/fleet frame).
    pub fn merged(&self, local: TrayActivity) -> Option<TrayActivity> {
        if self.aggregator.has_servers() {
            Some(self.aggregator.merge(&self.local_device_name, local))
        } else {
            None
        }
    }

    /// Reconcile the live subscriptions against `catalog`: spawn a subscription
    /// task for each newly-added server and abort the task for each removed one.
    ///
    /// Must be called from within a Tokio runtime (it spawns tasks). The daemon
    /// calls it at startup and the `servers` config-reload subsystem calls it
    /// after re-reading the catalog.
    pub fn reconcile(self: &Arc<Self>, catalog: &BTreeMap<String, ServerEntry>) {
        // Serialize the state transition with task replacement; concurrent
        // reloads must never start an older identity after a newer one.
        let mut tasks = self.tasks.lock().expect("subscriber tasks mutex");
        let delta = self.aggregator.configure(catalog);
        for name in &delta.removed {
            if let Some(handle) = tasks.remove(name) {
                handle.abort();
            }
        }
        for name in &delta.added {
            if let Some(entry) = self.aggregator.subscription_entry(name) {
                let handle = Self::spawn_subscription(self.aggregator.clone(), name.clone(), entry);
                if let Some(old) = tasks.insert(name.clone(), handle) {
                    old.abort();
                }
            }
        }
    }

    fn spawn_subscription(
        aggregator: MultiServerAggregator,
        name: String,
        entry: Arc<ServerEntry>,
    ) -> tokio::task::JoinHandle<()> {
        // Tasks must not retain their owner: that would prevent Drop from ever
        // cancelling them and leave authenticated connections alive indefinitely.
        tokio::spawn(async move {
            subscription_loop(aggregator, name, entry).await;
        })
    }
}

impl Drop for MultiServerSubscriber {
    fn drop(&mut self) {
        let tasks = self.tasks.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, handle) in tasks.drain() {
            handle.abort();
        }
    }
}

/// The `Authorization` / `X-User-Id` headers the daemon presents to a connected
/// server, per its `auth_mode` (`specs/Remote-Mode.md` §3.1). OAuth2 servers
/// carry their bearer in the credentials vault, not the catalog, so no header is
/// derivable here — such a server is subscribed anonymously (and will simply
/// stay offline if the server rejects it).
fn server_auth_headers(entry: &ServerEntry) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    match entry.auth_mode {
        // `resolve_api_key` honours `api_key_file` (preferred) before the
        // inline `api_key`. An unreadable key file leaves the server
        // unauthenticated (it will stay offline) rather than failing the whole
        // aggregation; the config reload already reported it loudly.
        ServerAuthMode::ApiKey => match entry.resolve_api_key() {
            Ok(Some(key)) => {
                headers.push(("Authorization".to_string(), format!("ApiKey {key}")));
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    url = %entry.url,
                    error = %err,
                    "connected server's api key could not be resolved; subscribing unauthenticated"
                );
            }
        },
        ServerAuthMode::Header | ServerAuthMode::Oauth2 => {}
    }
    if let Some(user_id) = entry.user_id.as_deref() {
        headers.push(("X-User-Id".to_string(), user_id.to_string()));
    }
    headers
}

/// Apply the auth headers to an SSE client builder, returning `None` if any
/// header is malformed. Split out because `ClientBuilder::header` consumes and
/// returns the builder, so an in-loop failure would move it out of reach — the
/// `?` here early-returns cleanly instead.
///
/// Disable redirects: eventsource-client reuses these headers at the redirected
/// destination, including on an origin change. Require the catalog to name the
/// final endpoint so credentials and user identity stay on the configured URL.
fn apply_subscription_headers(
    mut builder: eventsource_client::ClientBuilder,
    headers: &[(String, String)],
) -> Option<eventsource_client::ClientBuilder> {
    for (header, value) in headers {
        builder = builder.header(header, value).ok()?;
    }
    // eventsource-client replays every configured header after a redirect,
    // including Authorization and X-User-Id, even across origins. Refuse the
    // redirect before dialing its target; an endpoint move requires a catalog
    // update instead of granting another origin the configured credentials.
    // https://docs.rs/eventsource-client/0.13.0/eventsource_client/struct.ClientBuilder.html#method.redirect_limit
    Some(builder.redirect_limit(0))
}

/// One connected server's subscription: stream its `scope=fleet` tray frames
/// into the aggregator, and on any connection failure mark it offline and back
/// off before retrying. Runs until the task is aborted by a reconcile.
async fn subscription_loop(
    aggregator: MultiServerAggregator,
    name: String,
    entry: Arc<ServerEntry>,
) {
    use eventsource_client::{Client, ClientBuilder, SSE};
    use futures::StreamExt;

    let url = format!(
        "{}/api/v1/metrics/tokens?scope=fleet",
        entry.url.trim_end_matches('/')
    );
    let headers = server_auth_headers(&entry);
    // The entry's own CA (`ca_cert_file`) is registered for its addresses so
    // the stream below trusts it, whichever component loaded the catalog.
    ah_rest_client::trust::sync_catalog_entry(
        &entry.addresses().collect::<Vec<_>>(),
        entry.resolved_ca_cert_file().as_deref(),
    );

    let mut attempts: u32 = 0;
    loop {
        let mut builder = match ClientBuilder::for_url(&url) {
            Ok(builder) => builder,
            Err(_) => {
                // A malformed URL never becomes reachable; mark offline and wait
                // the ceiling rather than hot-looping.
                aggregator.update_subscription(&name, &entry, None);
                tokio::time::sleep(crate::fleet_feed::MAX_BACKOFF).await;
                continue;
            }
        };
        // `header` consumes and returns the builder, so applying the headers is
        // factored into a helper that early-returns on a malformed header. A
        // malformed one is a misconfiguration that will not become valid on
        // retry, so we wait the ceiling rather than hot-looping.
        builder = match apply_subscription_headers(builder, &headers) {
            Some(builder) => builder,
            None => {
                aggregator.update_subscription(&name, &entry, None);
                tokio::time::sleep(crate::fleet_feed::MAX_BACKOFF).await;
                continue;
            }
        };

        // Credentials belong to the configured endpoint. eventsource-client
        // reuses custom headers across redirects, including to other origins,
        // so refuse redirects to prevent disclosing API keys and user identity.
        // See https://docs.rs/eventsource-client/0.13.0/eventsource_client/struct.ClientBuilder.html#method.redirect_limit
        let client = builder
            .redirect_limit(0)
            .build_with_conn(ah_rest_client::sse::session_event_connector(&url));
        let mut stream = client.stream();
        loop {
            match stream.next().await {
                Some(Ok(SSE::Event(event))) => {
                    if let Ok(frame) = serde_json::from_str::<TrayActivity>(&event.data) {
                        aggregator.update_subscription(&name, &entry, Some(&frame));
                        attempts = 0;
                    }
                }
                Some(Ok(_)) => { /* connected / comment / keep-alive */ }
                Some(Err(_)) => {
                    // A dead server must not corrupt the local feed: flag this one
                    // offline and let the outer loop back off and retry.
                    aggregator.update_subscription(&name, &entry, None);
                    break;
                }
                None => {
                    aggregator.update_subscription(&name, &entry, None);
                    break;
                }
            }
        }

        attempts = attempts.saturating_add(1);
        tokio::time::sleep(crate::fleet_feed::backoff_for(attempts)).await;
    }
}

#[cfg(test)]
mod multi_server_tests {
    use super::*;

    /// Exercise the production SSE/auth builder against two loopback origins.
    /// A redirect must not extend the catalog entry's credential authority to
    /// its Location target, even if that target offers a valid SSE response.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn subscription_redirect_cannot_forward_credentials_to_another_origin() {
        use axum::{
            Router,
            http::{HeaderMap, StatusCode, header},
            routing::get,
        };
        use eventsource_client::{Client, ClientBuilder, SSE};
        use futures::StreamExt;
        use std::io::Write as _;

        let log_path = std::env::temp_dir().join(format!(
            "ah-subscription-redirect-{}.log",
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create unique test log");
        struct FailureLog(std::path::PathBuf);
        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "test log: {} ({size} bytes)",
                        self.0.display()
                    );
                }
            }
        }
        let _failure_log = FailureLog(log_path);

        let received = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
        let capture = received.clone();
        let target = Router::new().route(
            "/capture",
            get(move |headers: HeaderMap| {
                capture.lock().unwrap().push(headers);
                async {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {}\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_url = format!("http://{}/capture", listener.local_addr().unwrap());
        let target_task = tokio::spawn(async move { axum::serve(listener, target).await.unwrap() });

        let origin_headers = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
        let origin_capture = origin_headers.clone();
        let origin = Router::new().route(
            "/metrics",
            get(move |headers: HeaderMap| {
                origin_capture.lock().unwrap().push(headers);
                let location = target_url.clone();
                async {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, location)],
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/metrics", listener.local_addr().unwrap());
        let origin_task = tokio::spawn(async move { axum::serve(listener, origin).await.unwrap() });

        let entry = ServerEntry {
            fallback_urls: Vec::new(),
            url: url.clone(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("fixture-key".to_string()),
            api_key_file: None,
            user_id: Some("alice".to_string()),
            enabled: true,
            ca_cert_file: None,
        };
        let client = apply_subscription_headers(
            ClientBuilder::for_url(&url).unwrap(),
            &server_auth_headers(&entry),
        )
        .unwrap()
        .build();
        let outcome = tokio::time::timeout(Duration::from_secs(5), async {
            let mut stream = client.stream();
            loop {
                match stream.next().await {
                    Some(Ok(SSE::Connected(_))) | Some(Ok(SSE::Comment(_))) => {}
                    other => break other,
                }
            }
        })
        .await;
        origin_task.abort();
        target_task.abort();
        let origin_headers = origin_headers.lock().unwrap();
        let received = received.lock().unwrap();
        writeln!(
            log,
            "origin requests={} redirected requests={} outcome={outcome:?}",
            origin_headers.len(),
            received.len()
        )
        .unwrap();
        for headers in received.iter() {
            writeln!(
                log,
                "authorization leaked={} identity leaked={}",
                headers
                    .get(header::AUTHORIZATION)
                    .is_some_and(|value| value == "ApiKey fixture-key"),
                headers.get("x-user-id").is_some_and(|value| value == "alice"),
            )
            .unwrap();
        }
        assert_eq!(
            origin_headers.len(),
            1,
            "the configured origin must be contacted"
        );
        assert_eq!(
            origin_headers[0][header::AUTHORIZATION],
            "ApiKey fixture-key"
        );
        assert_eq!(origin_headers[0]["x-user-id"], "alice");
        assert!(
            received.is_empty(),
            "an unconfigured origin received a credential-bearing request"
        );
        assert!(
            matches!(
                outcome,
                Ok(Some(Err(
                    eventsource_client::Error::MaxRedirectLimitReached(0)
                )))
            ),
            "{outcome:?}"
        );
    }

    /// Drive callbacks after replacement synchronously, reproducing the window
    /// between a reconcile's abort request and a running task noticing it.
    #[test]
    #[serial_test::parallel(env)]
    fn stale_subscription_cannot_update_replaced_or_recreated_identity() {
        use std::io::Write as _;

        let (mut log, log_path) = tempfile::Builder::new()
            .prefix("stale-subscription-")
            .suffix(".log")
            .tempfile()
            .unwrap()
            .keep()
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let agg = MultiServerAggregator::new();
            let mut catalog = catalog(&[("work", "https://work.example", true)]);
            agg.configure(&catalog);
            let old = agg.subscription_entry("work").unwrap();
            agg.update_subscription("work", &old, Some(&remote_frame(7, 7.0)));

            catalog.get_mut("work").unwrap().user_id = Some("replacement-user".to_string());
            agg.configure(&catalog);
            agg.update_subscription("work", &old, Some(&remote_frame(99, 99.0)));
            writeln!(
                log,
                "delivered old principal's callback after identity replacement"
            )
            .unwrap();
            let merged = agg.merge("local", local_frame(0, 0.0));
            assert_eq!(merged.active_agents, 0);
            assert_eq!(merged.tokens_per_sec, 0.0);
            assert_eq!(merged.degraded, Some(true));

            let replaced = agg.subscription_entry("work").unwrap();
            agg.configure(&BTreeMap::new());
            agg.configure(&catalog);
            let current = agg.subscription_entry("work").unwrap();
            assert_eq!(replaced.as_ref(), current.as_ref());
            assert!(!Arc::ptr_eq(&replaced, &current));
            agg.update_subscription("work", &current, Some(&remote_frame(3, 3.0)));
            // Identical config does not authorize the previously removed task
            // either to overwrite data or to mark its replacement offline.
            agg.update_subscription("work", &replaced, Some(&remote_frame(99, 99.0)));
            agg.update_subscription("work", &replaced, None);
            writeln!(
                log,
                "delivered frame and disconnect callbacks from the removed generation"
            )
            .unwrap();
            let merged = agg.merge("local", local_frame(0, 0.0));
            assert_eq!(merged.active_agents, 3);
            assert_eq!(merged.tokens_per_sec, 3.0);
            assert!(merged.degraded.is_none());
        }));
        if let Err(error) = outcome {
            let size = log.metadata().unwrap().len();
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                log_path.display()
            );
            std::panic::resume_unwind(error);
        }
    }

    /// Use the production header/client setup against two loopback origins.
    /// A redirect must never forward the configured server's credentials or
    /// cooperative identity to the second origin.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn subscription_redirect_does_not_disclose_authentication_headers() {
        use axum::{Router, http::HeaderMap, response::Redirect, routing::get};
        use eventsource_client::Client;
        use futures::StreamExt;
        use std::io::Write;

        struct TestLog(std::fs::File, std::path::PathBuf);
        impl Drop for TestLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = self.0.metadata().map(|meta| meta.len()).unwrap_or_default();
                    let _ = writeln!(
                        std::io::stderr(),
                        "test log: {} ({size} bytes)",
                        self.1.display()
                    );
                }
            }
        }
        struct ServerTask(tokio::task::JoinHandle<()>);
        impl Drop for ServerTask {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let (file, path) = tempfile::Builder::new()
            .prefix("tray-subscription-secrets-")
            .suffix(".log")
            .tempfile()
            .unwrap()
            .keep()
            .unwrap();
        let mut log = TestLog(file, path);

        for key in [
            "sk-proj-reviewfixture-7c94f08cb49c4c5bb07974bf9179366a",
            "ghp_0123456789abcdefghijklmnopqrstuvwxyzABCD",
        ] {
            let redirected_headers = Arc::new(Mutex::new(Vec::new()));
            let capture = redirected_headers.clone();
            let destination = Router::new().route(
                "/",
                get(move |headers: HeaderMap| {
                    let capture = capture.clone();
                    async move {
                        capture.lock().unwrap().push(headers);
                        ([("content-type", "text/event-stream")], "data: {}\n\n")
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let destination_url = format!("http://{}/", listener.local_addr().unwrap());
            let _destination = ServerTask(tokio::spawn(async move {
                axum::serve(listener, destination).await.unwrap();
            }));

            let original_headers = Arc::new(Mutex::new(Vec::new()));
            let capture = original_headers.clone();
            let origin = Router::new().route(
                "/",
                get(move |headers: HeaderMap| {
                    let capture = capture.clone();
                    let destination_url = destination_url.clone();
                    async move {
                        capture.lock().unwrap().push(headers);
                        Redirect::temporary(&destination_url)
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin_url = format!("http://{}/", listener.local_addr().unwrap());
            let _origin = ServerTask(tokio::spawn(async move {
                axum::serve(listener, origin).await.unwrap();
            }));
            let entry = ServerEntry {
                fallback_urls: Vec::new(),
                url: origin_url.clone(),
                auth_mode: ServerAuthMode::ApiKey,
                api_key: Some(key.to_string()),
                api_key_file: None,
                user_id: Some("private-account-identity".to_string()),
                enabled: true,
                ca_cert_file: None,
            };
            let builder = eventsource_client::ClientBuilder::for_url(&origin_url).unwrap();
            let client = apply_subscription_headers(builder, &server_auth_headers(&entry))
                .unwrap()
                .build();
            let mut stream = client.stream();
            let result = tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .expect("bounded request");
            writeln!(
                log.0,
                "first origin requests={}, redirected requests={}",
                original_headers.lock().unwrap().len(),
                redirected_headers.lock().unwrap().len()
            )
            .unwrap();
            let original = original_headers.lock().unwrap();
            assert_eq!(
                original.len(),
                1,
                "authenticated request reached configured origin"
            );
            assert_eq!(original[0]["authorization"], format!("ApiKey {key}"));
            assert_eq!(original[0]["x-user-id"], "private-account-identity");
            assert!(
                redirected_headers.lock().unwrap().is_empty(),
                "redirect destination received credential-bearing request"
            );
            assert!(
                matches!(
                    result,
                    Some(Err(eventsource_client::Error::MaxRedirectLimitReached(0)))
                ),
                "redirect must fail closed"
            );
        }
    }

    fn catalog(entries: &[(&str, &str, bool)]) -> BTreeMap<String, ServerEntry> {
        entries
            .iter()
            .map(|(name, url, enabled)| {
                (
                    name.to_string(),
                    ServerEntry {
                        fallback_urls: Vec::new(),
                        url: url.to_string(),
                        auth_mode: ServerAuthMode::Header,
                        api_key: None,
                        api_key_file: None,
                        user_id: None,
                        enabled: *enabled,
                        ca_cert_file: None,
                    },
                )
            })
            .collect()
    }

    /// The tray's per-server fleet subscription reaches a hub behind an
    /// internal CA through that catalog entry's own `ca_cert_file` (M2 item
    /// 0). Real TLS, no mock: a server behind a throwaway CA completes a
    /// handshake with the subscription only when its catalog entry names the
    /// CA file; an entry without it, for another such server, never does. The
    /// canned answer is not an event stream, so the subscription goes offline
    /// and retries; only the handshake is asserted.
    #[tokio::test]
    async fn fleet_subscription_trusts_the_catalog_entrys_ca_file() {
        use ah_rest_client::trust::test_tls::TestTlsServer;
        use std::sync::atomic::Ordering;

        let with_ca = TestTlsServer::start("{}").await;
        let without_ca = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();
        let ca_file = with_ca.write_ca_file(dir.path(), "hub");

        let mut entries = catalog(&[
            ("pinned", with_ca.url.as_str(), true),
            ("plain", without_ca.url.as_str(), true),
        ]);
        entries.get_mut("pinned").unwrap().ca_cert_file = Some(ca_file);
        let subscriber = Arc::new(MultiServerSubscriber::new("local"));
        subscriber.reconcile(&entries);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while with_ca.handshakes.load(Ordering::SeqCst) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the subscription never completed a handshake with the pinned hub"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            without_ca.handshakes.load(Ordering::SeqCst),
            0,
            "an entry without a ca_cert_file must not trust an unknown root"
        );
    }

    fn remote_frame(active: u32, rate: f64) -> TrayActivity {
        TrayActivity {
            active_agents: active,
            tokens_per_sec: rate,
            target_tokens_per_sec: 0.0,
            idle_since_ms: None,
            rate_history: None,
            scope: TrayScope::Fleet,
            degraded: None,
            executors: None,
        }
    }

    fn local_frame(active: u32, rate: f64) -> TrayActivity {
        TrayActivity {
            active_agents: active,
            tokens_per_sec: rate,
            target_tokens_per_sec: 100.0,
            idle_since_ms: None,
            rate_history: None,
            scope: TrayScope::Local,
            degraded: None,
            executors: None,
        }
    }

    fn exec<'a>(frame: &'a TrayActivity, device: &str) -> &'a ExecutorActivity {
        frame
            .executors
            .as_ref()
            .expect("a fleet frame carries its breakdown")
            .iter()
            .find(|entry| entry.device_name == device)
            .unwrap_or_else(|| panic!("no executor entry for {device}"))
    }

    /// The aggregate rate and agent count are the local snapshot plus every
    /// connected server's latest frame — the core M4 roll-up.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tray_metrics_aggregates_local_and_remote_token_rates() {
        let agg = MultiServerAggregator::new();
        let delta = agg.configure(&catalog(&[
            ("work", "https://work.example", true),
            ("lab", "https://lab.example", true),
        ]));
        assert_eq!(
            delta.added.len(),
            2,
            "both enabled servers are newly tracked"
        );
        assert!(delta.removed.is_empty());

        agg.record_remote_frame("work", &remote_frame(2, 850.5));
        agg.record_remote_frame("lab", &remote_frame(1, 250.0));

        let merged = agg.merge(LOCAL_DEVICE_NAME, local_frame(1, 320.0));

        assert_eq!(merged.scope, TrayScope::Fleet);
        assert_eq!(
            merged.active_agents,
            1 + 2 + 1,
            "activeAgents sums local + work + lab"
        );
        assert!(
            (merged.tokens_per_sec - (320.0 + 850.5 + 250.0)).abs() < 1e-9,
            "tokensPerSec sums local + work + lab, got {}",
            merged.tokens_per_sec
        );
        assert!(
            merged.degraded.is_none(),
            "every server is online, so the view is complete"
        );
    }

    /// The breakdown carries one entry per server (local + each remote), each
    /// attributable by device name, and the entries sum to the totals.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tray_metrics_reports_per_server_executor_breakdown() {
        let agg = MultiServerAggregator::new();
        agg.configure(&catalog(&[
            ("work", "https://work.example", true),
            ("lab", "https://lab.example", true),
        ]));
        agg.record_remote_frame("work", &remote_frame(2, 850.5));
        agg.record_remote_frame("lab", &remote_frame(1, 250.0));

        let merged = agg.merge(LOCAL_DEVICE_NAME, local_frame(1, 320.0));
        let executors = merged.executors.as_ref().expect("breakdown present");
        assert_eq!(executors.len(), 3, "local workstation + two remote servers");

        let local = exec(&merged, LOCAL_DEVICE_NAME);
        assert!(local.online);
        assert_eq!(local.active_agents, 1);
        assert!((local.tokens_per_sec - 320.0).abs() < 1e-9);

        let work = exec(&merged, "work (Remote)");
        assert!(work.online);
        assert_eq!(work.active_agents, 2);
        assert!((work.tokens_per_sec - 850.5).abs() < 1e-9);

        let lab = exec(&merged, "lab (Remote)");
        assert!(lab.online);
        assert_eq!(lab.active_agents, 1);
        assert!((lab.tokens_per_sec - 250.0).abs() < 1e-9);

        // The breakdown must reconcile with the totals, not merely coexist.
        let summed_agents: u32 = executors.iter().map(|e| e.active_agents).sum();
        assert_eq!(summed_agents, merged.active_agents);
        let summed_rate: f64 = executors.iter().map(|e| e.tokens_per_sec).sum();
        assert!((summed_rate - merged.tokens_per_sec).abs() < 1e-9);
    }

    /// A disconnected server is flagged offline and stops contributing, while the
    /// local feed and the still-connected servers keep publishing — the tray
    /// shows fewer agents rather than going blank.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tray_metrics_marks_disconnected_server_offline_without_clearing_local_feed() {
        let agg = MultiServerAggregator::new();
        agg.configure(&catalog(&[
            ("work", "https://work.example", true),
            ("lab", "https://lab.example", true),
        ]));
        agg.record_remote_frame("work", &remote_frame(2, 850.5));
        agg.record_remote_frame("lab", &remote_frame(1, 250.0));

        let before = agg.merge(LOCAL_DEVICE_NAME, local_frame(1, 320.0));
        assert_eq!(before.active_agents, 4);
        assert!(before.degraded.is_none());

        // The work server's subscription drops.
        agg.mark_offline("work");
        let after = agg.merge(LOCAL_DEVICE_NAME, local_frame(1, 320.0));

        // The local feed is untouched: same agent count, same rate, still online.
        let local = exec(&after, LOCAL_DEVICE_NAME);
        assert!(local.online, "the daemon never loses contact with itself");
        assert_eq!(local.active_agents, 1);
        assert!((local.tokens_per_sec - 320.0).abs() < 1e-9);

        // The downed server is listed but flagged offline and contributes nothing.
        let work = exec(&after, "work (Remote)");
        assert!(
            !work.online,
            "a dropped subscription is offline, not removed"
        );
        assert_eq!(work.active_agents, 0);
        assert_eq!(work.tokens_per_sec, 0.0);

        // The other remote server keeps flowing.
        let lab = exec(&after, "lab (Remote)");
        assert!(lab.online);
        assert_eq!(lab.active_agents, 1);
        assert!((lab.tokens_per_sec - 250.0).abs() < 1e-9);

        // Totals dropped only the offline server's share, and the frame is marked
        // degraded so the tooltip can say why — but it is NOT blank.
        assert_eq!(after.active_agents, 1 + 1);
        assert!((after.tokens_per_sec - (320.0 + 250.0)).abs() < 1e-9);
        assert_eq!(after.degraded, Some(true));

        // A reconnect restores the server's contribution and clears degradation.
        agg.record_remote_frame("work", &remote_frame(3, 900.0));
        let recovered = agg.merge(LOCAL_DEVICE_NAME, local_frame(1, 320.0));
        assert!(recovered.degraded.is_none());
        assert_eq!(recovered.active_agents, 1 + 3 + 1);
        assert!((recovered.tokens_per_sec - (320.0 + 900.0 + 250.0)).abs() < 1e-9);
    }

    /// Reconfiguring the catalog tracks additions, drops removed/disabled
    /// servers, and re-points a changed URL — the delta a reload feeds the
    /// subscriber.
    #[test]
    #[serial_test::parallel(env)]
    fn configure_tracks_added_removed_and_disabled_servers() {
        let agg = MultiServerAggregator::new();
        agg.configure(&catalog(&[
            ("work", "https://work.example", true),
            ("lab", "https://lab.example", true),
        ]));
        agg.record_remote_frame("work", &remote_frame(2, 850.5));

        // Drop `lab`, disable nothing new, add `cloud`, and re-point `work`.
        let delta = agg.configure(&catalog(&[
            ("work", "https://work-2.example", true),
            ("cloud", "https://cloud.example", true),
            ("paused", "https://paused.example", false),
        ]));
        assert!(
            delta.removed.contains(&"lab".to_string()),
            "lab was dropped"
        );
        assert!(
            delta.removed.contains(&"work".to_string()),
            "work was re-pointed"
        );
        assert!(
            delta.added.contains(&"work".to_string()),
            "work re-subscribed"
        );
        assert!(delta.added.contains(&"cloud".to_string()), "cloud is new");
        assert!(
            !delta.added.contains(&"paused".to_string()),
            "a disabled server is never subscribed"
        );

        // The re-pointed server's stale numbers were reset.
        let merged = agg.merge(LOCAL_DEVICE_NAME, local_frame(0, 0.0));
        let work = exec(&merged, "work (Remote)");
        assert!(
            !work.online,
            "a re-pointed server starts offline until it streams"
        );
        assert_eq!(work.active_agents, 0);

        // The disabled server never appears in the breakdown.
        assert!(
            merged
                .executors
                .as_ref()
                .unwrap()
                .iter()
                .all(|e| e.device_name != "paused (Remote)"),
            "a disabled server is not tracked"
        );
    }
}
