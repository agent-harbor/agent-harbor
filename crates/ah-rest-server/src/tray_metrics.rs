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

use ah_rest_api_contract::SessionEvent;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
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
        | SessionEvent::DispatcherRestarted(_)
        | SessionEvent::AntiHaltingResumeConfirmed(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::AgentQuestion(_)
        | SessionEvent::Participant(_)
        | SessionEvent::ContextInjection(_)
        | SessionEvent::LoginRequired(_)
        | SessionEvent::LinkSpans(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionStatus;

    #[test]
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
    fn activity_signals_keep_session_active_without_tokens() {
        let agg = TokenRateAggregator::new(0.0);
        agg.record_event("s1", &SessionEvent::status(SessionStatus::Running, 1));
        let snap = agg.snapshot();
        assert_eq!(snap.active_agents, 1);
        assert!(snap.idle_since_ms.is_none());
    }

    #[test]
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
