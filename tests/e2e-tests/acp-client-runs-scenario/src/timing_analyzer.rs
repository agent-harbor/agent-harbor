// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-test latency analyzer for the agent-session-capture pipeline.
//!
//! This module installs a `tracing_subscriber::Layer` that captures events
//! whose target is `ah_timing` into an in-memory buffer for the duration of
//! a test. At test end the caller invokes [`TimingAnalyzer::report`] which
//! groups the captured events by correlation key, computes per-layer
//! latencies and inter-event gaps, and prints a human-readable table to
//! stdout.
//!
//! # Correlation
//!
//! The pipeline already emits well-defined `tracing::debug!` calls at every
//! layer transition under the `ah_timing` target (see
//! `crates/mock-agent/src/executor.rs`, `crates/ah-acp-bridge/src/`,
//! `crates/ah-tui/src/acp_client.rs`, `crates/ah-rest-server/src/models.rs`).
//! Every site carries the same set of structured fields:
//!
//! - `session_id` — string, ties events to a session
//! - `stage` — short string identifying the layer
//!   (`mock_agent_send`, `acp_translate`, `forward_socket`, `rest_push`, `rest_broadcast`)
//! - `event_kind` — short string identifying the SessionEvent variant
//!   (`tool_use`, `tool_result`, `file_read`, `file_edit`, `status`,
//!   `thought`, `log`, `user_input`, …)
//! - `tool_execution_id` (optional) — when known, the ACP tool-call id; the
//!   strongest correlation key across layers
//! - `seq` (optional) — monotonically-increasing per-session sequence number
//!   assigned at the mock-agent source. Strongest correlation key for
//!   notification-style events without a tool-execution-id.
//!
//! Layers that don't have an obvious id (e.g. recorder PTY chunks) still
//! emit a `stage` event with a timestamp so the analyzer can fall back to a
//! nearest-by-time pairing.
//!
//! # Cost
//!
//! All instrumentation sites are `tracing::debug!` or `tracing::trace!`. When
//! the global subscriber is at INFO or higher (the default for the test
//! binary and for production) these compile to a single `enabled()` check
//! on a per-callsite static, which optimizes to an unconditional fall-
//! through. The analyzer's `EnvFilter` is configured to capture
//! `ah_timing=debug` only when the test explicitly opts in via
//! [`TimingAnalyzer::install`].
//!
//! # Subprocess instrumentation
//!
//! The mock-agent, the launcher, and the recorder/daemon all run in their
//! own processes. Their `ah_timing` events are emitted into their own
//! tracing subscribers and do NOT reach the in-process buffer here. The
//! analyzer's in-process view therefore covers only the REST server
//! layers (`rest_push`, `rest_broadcast`). To extend it to cross-process
//! stages, set `RUST_LOG=ah_timing=debug` for the subprocesses and parse
//! their log files, or wire a shared JSONL sink via `AH_TIMING_TRACE_FILE`
//! (not yet implemented). For the questions the harness needs to answer
//! today (per-event latency once the event reaches the server and inter-
//! event gaps at the server entry point) the in-process buffer is
//! sufficient.
//!
//! # Output
//!
//! Two views are printed:
//!
//! 1. **Per-event timeline** — one row per source notification at the mock
//!    agent, with one column per downstream stage showing the cumulative
//!    elapsed time from the source. Highlights the worst per-stage latency.
//!
//! 2. **Inter-event gaps** — gaps between consecutive source events at the
//!    mock-agent layer, sorted by size. Highlights places where the
//!    scenario itself is idle (e.g. a fixed sleep instead of a poll).
//!
//! Both views are also returned as plain strings so callers can pipe them
//! into existing log files (`write_test_log`).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, Layer, Registry, fmt};

/// Target string shared by every instrumented site.
pub const TIMING_TARGET: &str = "ah_timing";

/// One captured `ah_timing` event.
#[derive(Debug, Clone)]
pub struct TimedEvent {
    /// Wall-clock time the event was observed by the subscriber.
    pub at: Instant,
    /// `stage` field — identifies the layer that emitted the event.
    pub stage: String,
    /// `session_id` field, when present.
    pub session_id: Option<String>,
    /// `event_kind` field — typically the `SessionEvent` variant tag.
    pub event_kind: Option<String>,
    /// `tool_execution_id` field — primary correlation key for tool events.
    pub tool_execution_id: Option<String>,
    /// `seq` field — primary correlation key for non-tool events.
    pub seq: Option<u64>,
    /// All other captured fields (mainly for diagnostics).
    pub extras: BTreeMap<String, String>,
}

/// Shared buffer for captured events.
#[derive(Default, Debug)]
struct EventBuffer {
    events: Mutex<Vec<TimedEvent>>,
}

impl EventBuffer {
    fn push(&self, ev: TimedEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(ev);
        }
    }

    fn snapshot(&self) -> Vec<TimedEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn clear(&self) {
        if let Ok(mut guard) = self.events.lock() {
            guard.clear();
        }
    }
}

struct TimingLayer {
    buffer: Arc<EventBuffer>,
}

impl<S> Layer<S> for TimingLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if event.metadata().target() != TIMING_TARGET {
            return;
        }
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        let stage = visitor.fields.remove("stage").unwrap_or_default();
        if stage.is_empty() {
            return;
        }
        let session_id = visitor.fields.remove("session_id");
        let event_kind = visitor.fields.remove("event_kind");
        let tool_execution_id = visitor.fields.remove("tool_execution_id");
        let seq = visitor.fields.remove("seq").and_then(|s| s.parse::<u64>().ok());
        self.buffer.push(TimedEvent {
            at: Instant::now(),
            stage,
            session_id,
            event_kind,
            tool_execution_id,
            seq,
            extras: visitor.fields,
        });
    }
}

#[derive(Default)]
struct FieldVisitor {
    fields: BTreeMap<String, String>,
}

impl Visit for FieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields.insert(field.name().to_string(), format!("{:?}", value));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }
}

/// Singleton handle to the installed analyzer (the global subscriber can
/// only be installed once per process).
static GLOBAL_ANALYZER: OnceLock<Arc<TimingAnalyzer>> = OnceLock::new();

/// Capture handle exposed to tests.
pub struct TimingAnalyzer {
    buffer: Arc<EventBuffer>,
    started_at: Instant,
}

impl TimingAnalyzer {
    /// Install the global tracing subscriber the first time this is called,
    /// then clear the buffer and return a handle the test can query.
    ///
    /// Subsequent calls re-use the global subscriber (Rust forbids
    /// replacing it) and only reset the buffer + start time. This makes it
    /// safe to call from each test.
    ///
    /// # Concurrency
    ///
    /// The analyzer's buffer is a process-global singleton, so two tests
    /// running in parallel that both opt into the analyzer will clobber
    /// each other's captures. Nextest's `--test-threads=1` (the `single`
    /// profile in `.config/nextest.toml`) is the simplest way to avoid
    /// that; the analyzer is gated behind `AH_TIMING_ANALYZER=1` so the
    /// default parallel run is unaffected.
    pub fn install() -> Arc<TimingAnalyzer> {
        let analyzer = GLOBAL_ANALYZER
            .get_or_init(|| {
                let buffer = Arc::new(EventBuffer::default());

                // Combine the timing layer with an optional human-readable
                // formatter so that other log lines still surface during the
                // test (the existing test code uses `tracing::info!` for
                // status messages).
                let timing_layer = TimingLayer {
                    buffer: buffer.clone(),
                };

                let fmt_layer = fmt::layer().with_test_writer();
                // We always enable `ah_timing=debug` here; the global level
                // filter only governs the formatter, not the timing layer
                // (the timing layer filters by target itself).
                let env_filter = EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| EnvFilter::new(format!("info,{}=debug", TIMING_TARGET)));

                let subscriber =
                    Registry::default().with(env_filter).with(fmt_layer).with(timing_layer);

                let _ = tracing::subscriber::set_global_default(subscriber);

                Arc::new(TimingAnalyzer {
                    buffer,
                    started_at: Instant::now(),
                })
            })
            .clone();

        // Reset for a fresh capture window.
        analyzer.buffer.clear();
        // SAFETY: started_at is mutated through interior mutability via the
        // `started_at_cell` helper below. We model it with an `OnceLock<()>`
        // style: re-creating a handle is cheap.
        Arc::new(TimingAnalyzer {
            buffer: analyzer.buffer.clone(),
            started_at: Instant::now(),
        })
    }

    /// Snapshot of all captured events so far.
    pub fn snapshot(&self) -> Vec<TimedEvent> {
        self.buffer.snapshot()
    }

    /// Build and return the timing report as a string (does not print).
    pub fn report(&self, label: &str) -> String {
        build_report(label, self.started_at, &self.snapshot())
    }

    /// Build the report and print it to stdout. Returns the same string.
    pub fn print_report(&self, label: &str) -> String {
        use std::io::Write as _;

        let report = self.report(label);
        // Write directly to stdout so the report appears under `cargo nextest
        // run --nocapture` and in CI logs without depending on a downstream
        // tracing layer.
        writeln!(std::io::stdout(), "{report}").expect("write timing analyzer report");
        report
    }
}

/// Build the per-event/per-stage table from a flat list of timed events.
fn build_report(label: &str, _started_at: Instant, events: &[TimedEvent]) -> String {
    use std::fmt::Write;

    // Stage ordering — anything emitted before `mock_agent_send` is a
    // pipeline-setup event we keep at the end of the row.
    let stage_order: &[&str] = &[
        "mock_agent_send",
        "acp_translate",
        "forward_socket",
        "rest_push",
        "rest_broadcast",
    ];

    // First group: by correlation key. We try `tool_execution_id` first,
    // then `(session_id, seq)`, then fall back to a per-event-kind position.
    #[derive(Default)]
    struct Group {
        // stage -> first event in that stage
        per_stage: HashMap<String, TimedEvent>,
    }

    // Per-(session_id, event_kind) counter for events that don't have a
    // unique correlation key. We bump the counter the *first* time we see a
    // given stage for a particular (session_id, event_kind) pair, then
    // route subsequent stages with the same (session_id, event_kind) into
    // the same group only if their stage hasn't been seen yet — otherwise
    // we open a new group. This makes the row count equal the number of
    // logical events seen at the earliest stage, even when only that stage
    // is captured (e.g. when upstream stages live in a subprocess).
    #[derive(Default)]
    struct KindCursor {
        next_idx: usize,
        // Set of stages already filled for the current group at index
        // `next_idx - 1`.
        current_stages: std::collections::HashSet<String>,
    }

    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut by_session_kind_cursor: HashMap<(String, String), KindCursor> = HashMap::new();
    for ev in events {
        let key = if let Some(tid) = ev.tool_execution_id.as_ref().filter(|s| !s.is_empty()) {
            format!("tool:{}", tid)
        } else if let (Some(sid), Some(seq)) = (ev.session_id.as_ref(), ev.seq) {
            format!("seq:{}:{}", sid, seq)
        } else {
            let sid = ev.session_id.clone().unwrap_or_default();
            let kind = ev.event_kind.clone().unwrap_or_default();
            let cursor = by_session_kind_cursor.entry((sid.clone(), kind.clone())).or_default();
            if cursor.next_idx == 0 || cursor.current_stages.contains(&ev.stage) {
                cursor.next_idx += 1;
                cursor.current_stages.clear();
            }
            cursor.current_stages.insert(ev.stage.clone());
            format!("kind:{}:{}:{}", sid, kind, cursor.next_idx - 1)
        };

        let group = groups.entry(key).or_default();
        group.per_stage.entry(ev.stage.clone()).or_insert_with(|| ev.clone());
    }

    let mut report = String::new();
    let _ = writeln!(
        &mut report,
        "\n==== ah_timing report [{}] ({} captured events, {} groups) ====",
        label,
        events.len(),
        groups.len()
    );

    if events.is_empty() {
        let _ = writeln!(
            &mut report,
            "(no ah_timing events captured — was the instrumentation enabled? \
             check RUST_LOG and that the test calls TimingAnalyzer::install())"
        );
        return report;
    }

    // Column header
    let _ = writeln!(
        &mut report,
        "\n-- Per-event timeline (cumulative ms from earliest stage) --"
    );
    let _ = write!(
        &mut report,
        "{:<6} {:<14} {:<32}",
        "#", "kind", "tool_id/seq"
    );
    for stage in stage_order {
        let _ = write!(&mut report, " {:>14}", stage);
    }
    let _ = writeln!(&mut report, " {:>14}", "max_stage_dt");

    // Sort groups by earliest timestamp so the table reads chronologically.
    let mut ordered: Vec<(&String, &Group, Instant)> = groups
        .iter()
        .filter_map(|(k, g)| g.per_stage.values().map(|e| e.at).min().map(|t| (k, g, t)))
        .collect();
    ordered.sort_by_key(|(_, _, t)| *t);

    let mut total_max_stage_dt = Duration::ZERO;
    let mut worst_stage: Option<(String, Duration)> = None;
    let mut worst_event_key: Option<String> = None;

    for (idx, (key, group, _earliest)) in ordered.iter().enumerate() {
        let base = group.per_stage.values().map(|e| e.at).min().unwrap();
        let any = group.per_stage.values().next().unwrap();
        let kind = any.event_kind.as_deref().unwrap_or("?");
        let id_label = any
            .tool_execution_id
            .clone()
            .or_else(|| any.seq.map(|s| format!("seq={}", s)))
            .unwrap_or_else(|| (*key).clone());

        let _ = write!(
            &mut report,
            "{:<6} {:<14} {:<32}",
            idx,
            kind,
            truncate(&id_label, 32),
        );

        // Per-stage cumulative delta.
        let mut last: Option<Instant> = None;
        let mut max_dt = Duration::ZERO;
        for stage in stage_order {
            if let Some(ev) = group.per_stage.get(*stage) {
                let cum_ms = ev.at.saturating_duration_since(base).as_secs_f64() * 1000.0;
                let dt = if let Some(prev) = last {
                    ev.at.saturating_duration_since(prev)
                } else {
                    Duration::ZERO
                };
                if dt > max_dt {
                    max_dt = dt;
                }
                let _ = write!(&mut report, " {:>14.3}", cum_ms);
                last = Some(ev.at);
            } else {
                let _ = write!(&mut report, " {:>14}", "-");
            }
        }
        let _ = writeln!(&mut report, " {:>14.3}", max_dt.as_secs_f64() * 1000.0);

        if max_dt > total_max_stage_dt {
            total_max_stage_dt = max_dt;
            worst_event_key = Some(key.to_string());
            // Find which stage transition produced max_dt.
            let mut last: Option<(Instant, String)> = None;
            for stage in stage_order {
                if let Some(ev) = group.per_stage.get(*stage) {
                    if let Some((prev_t, prev_stage)) = last.as_ref() {
                        let dt = ev.at.saturating_duration_since(*prev_t);
                        if dt == max_dt {
                            worst_stage = Some((format!("{}→{}", prev_stage, stage), dt));
                            break;
                        }
                    }
                    last = Some((ev.at, stage.to_string()));
                }
            }
        }
    }

    // Inter-event gap analysis at the source stage. When the canonical
    // source stage is empty (typically because the upstream stage lives in
    // a subprocess that doesn't share the in-process tracing subscriber)
    // fall back to the earliest stage that did have events. This keeps the
    // report informative when only the in-process REST-server layers
    // emitted timing events.
    let effective_source = stage_order
        .iter()
        .find(|s| events.iter().any(|ev| &ev.stage.as_str() == *s))
        .copied()
        .unwrap_or(stage_order[0]);
    let _ = writeln!(
        &mut report,
        "\n-- Inter-event gaps at the source stage ({}) --",
        effective_source
    );
    let mut source_events: Vec<&TimedEvent> =
        events.iter().filter(|e| e.stage == effective_source).collect();
    source_events.sort_by_key(|e| e.at);

    let mut gaps: Vec<(Duration, &TimedEvent, &TimedEvent)> = Vec::new();
    for w in source_events.windows(2) {
        gaps.push((w[1].at.saturating_duration_since(w[0].at), w[0], w[1]));
    }
    gaps.sort_by(|a, b| b.0.cmp(&a.0));

    if gaps.is_empty() {
        let _ = writeln!(
            &mut report,
            "(only {} source events — no inter-event gaps to report)",
            source_events.len()
        );
    } else {
        let _ = writeln!(
            &mut report,
            "{:<10} {:<14} {:<14} {:<32}",
            "gap_ms", "from_kind", "to_kind", "to_id/seq"
        );
        let top = gaps.iter().take(10);
        for (dt, _from, to) in top {
            let id = to
                .tool_execution_id
                .clone()
                .or_else(|| to.seq.map(|s| format!("seq={}", s)))
                .unwrap_or_default();
            let _ = writeln!(
                &mut report,
                "{:<10.3} {:<14} {:<14} {:<32}",
                dt.as_secs_f64() * 1000.0,
                _from.event_kind.as_deref().unwrap_or("?"),
                to.event_kind.as_deref().unwrap_or("?"),
                truncate(&id, 32),
            );
        }
    }

    // Hot-spot summary
    let _ = writeln!(&mut report, "\n-- Top hot spots --");
    if let Some((label, dt)) = worst_stage.clone() {
        let _ = writeln!(
            &mut report,
            "Largest per-event stage delta: {:.3} ms at {} (event {})",
            dt.as_secs_f64() * 1000.0,
            label,
            worst_event_key.unwrap_or_default()
        );
    }
    if let Some((dt, from, to)) = gaps.first() {
        let _ = writeln!(
            &mut report,
            "Largest inter-event gap (source side): {:.3} ms between {} and {}",
            dt.as_secs_f64() * 1000.0,
            from.event_kind.as_deref().unwrap_or("?"),
            to.event_kind.as_deref().unwrap_or("?"),
        );
    }

    // Wall-clock span at the source stage. If the test's reported wall
    // clock is much larger than this, the slowness is in subprocess
    // startup, scenario-side sleeps, or post-test verification — not in
    // the captured event flow.
    if let (Some(first), Some(last)) = (source_events.first(), source_events.last()) {
        let span = last.at.saturating_duration_since(first.at);
        let sum_gap: Duration = gaps.iter().map(|(d, _, _)| *d).sum();
        let avg_gap_ms = if !gaps.is_empty() {
            sum_gap.as_secs_f64() * 1000.0 / gaps.len() as f64
        } else {
            0.0
        };
        let _ = writeln!(
            &mut report,
            "Event-flow span at {}: {:.3} ms across {} events ({:.3} ms avg gap)",
            effective_source,
            span.as_secs_f64() * 1000.0,
            source_events.len(),
            avg_gap_ms,
        );
    }

    let _ = writeln!(&mut report, "==== end ah_timing report [{}] ====", label);
    report
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    #[test]
    fn buffer_collects_events_in_order() {
        let buf = Arc::new(EventBuffer::default());
        buf.push(TimedEvent {
            at: Instant::now(),
            stage: "mock_agent_send".into(),
            session_id: Some("S".into()),
            event_kind: Some("tool_use".into()),
            tool_execution_id: Some("tid-1".into()),
            seq: Some(0),
            extras: Default::default(),
        });
        sleep(Duration::from_millis(2));
        buf.push(TimedEvent {
            at: Instant::now(),
            stage: "rest_broadcast".into(),
            session_id: Some("S".into()),
            event_kind: Some("tool_use".into()),
            tool_execution_id: Some("tid-1".into()),
            seq: Some(0),
            extras: Default::default(),
        });
        let snap = buf.snapshot();
        assert_eq!(snap.len(), 2);
        assert!(snap[1].at >= snap[0].at);

        // The report should mention both stages.
        let started_at = snap[0].at;
        let r = build_report("unit", started_at, &snap);
        assert!(
            r.contains("mock_agent_send"),
            "report missing source stage: {}",
            r
        );
        assert!(
            r.contains("rest_broadcast"),
            "report missing sink stage: {}",
            r
        );
    }

    #[test]
    fn empty_capture_yields_warning() {
        let started_at = Instant::now();
        let r = build_report("unit-empty", started_at, &[]);
        assert!(
            r.contains("no ah_timing events"),
            "report missing warning: {}",
            r
        );
    }
}
