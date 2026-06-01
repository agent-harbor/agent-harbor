// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 tray-icon data feed.
//!
//! Aggregates per-session token-rate samples + activity timestamps and
//! exposes a [`TrayActivity`] snapshot driving the SSE stream at
//! `GET /api/v1/metrics/tokens`. The shape mirrors the GUI contract in
//! `specs/Public/Agent-Harbor-GUI.md` §_Data source_ exactly: camelCase
//! field names, `idleSinceMs` is `null` while sessions are active, and
//! `rateHistory` carries up to 16 per-2-second buckets of recent
//! tokens/sec.

use ah_rest_api_contract::SessionEvent;
use serde::Serialize;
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
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayActivity {
    pub active_agents: u32,
    pub tokens_per_sec: f64,
    pub target_tokens_per_sec: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_since_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_history: Option<Vec<f64>>,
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
}

/// Per-session token-rate + activity aggregator. Cheap to clone.
#[derive(Clone)]
pub struct TokenRateAggregator {
    inner: Arc<Inner>,
}

struct Inner {
    per_session: Mutex<HashMap<String, SessionTokenState>>,
    last_idle_transition_ms: Mutex<Option<u64>>,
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

    /// Feed a `SessionEvent` into the aggregator. The variant determines
    /// whether token deltas and/or activity timestamps update.
    pub fn record_event(&self, session_id: &str, event: &SessionEvent) {
        let now_ms = current_unix_ms();
        let (delta, is_activity) = classify(event);
        if delta == 0 && !is_activity {
            return;
        }
        let mut guard = self.inner.per_session.lock().expect("per_session mutex");
        let state = guard.entry(session_id.to_string()).or_insert_with(|| SessionTokenState {
            samples: VecDeque::new(),
            last_activity_ms: 0,
            is_active: false,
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

        for state in guard.values_mut() {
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

        let mut transition_guard =
            self.inner.last_idle_transition_ms.lock().expect("last_idle_transition mutex");
        let idle_since_ms = if active_agents == 0 {
            // First snapshot after going idle locks in the timestamp;
            // subsequent idle snapshots reuse it. The fallback to
            // `max_last_activity_ms` covers the case where the very
            // first snapshot already shows zero active agents (e.g.,
            // no sessions ever registered).
            if transition_guard.is_none() {
                let stamp = if max_last_activity_ms == 0 {
                    now_ms
                } else {
                    max_last_activity_ms
                };
                *transition_guard = Some(stamp);
            }
            *transition_guard
        } else {
            *transition_guard = None;
            None
        };
        drop(transition_guard);

        let secs_per_bucket = RATE_HISTORY_BUCKET.as_secs_f64();
        let rate_history: Vec<f64> =
            bucket_totals.into_iter().map(|t| t as f64 / secs_per_bucket).collect();

        TrayActivity {
            active_agents,
            tokens_per_sec,
            target_tokens_per_sec: self.inner.target_tokens_per_sec,
            idle_since_ms,
            rate_history: Some(rate_history),
        }
    }

    #[doc(hidden)]
    pub fn clear_for_tests(&self) {
        self.inner.per_session.lock().expect("per_session mutex").clear();
        *self.inner.last_idle_transition_ms.lock().expect("last_idle_transition mutex") = None;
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
    match event {
        SessionEvent::LlmRequest(e) => (
            e.usage
                .as_ref()
                .and_then(|usage| {
                    usage
                        .total_tokens
                        .or_else(|| Some(usage.input_tokens?.saturating_add(usage.output_tokens?)))
                })
                .unwrap_or(0),
            true,
        ),
        SessionEvent::TurnComplete(e) => (e.input_tokens.saturating_add(e.output_tokens), true),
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
        | SessionEvent::FleetHost(_) => (0, true),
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
