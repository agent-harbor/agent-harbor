// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live view's usage log line ([`super::log_counted_usage`]) at INFO:
//! one per record the ledger counted, and gap markers that repeat with no
//! new record do not flood the log
//! (`issues/2026-12-16-live-usage-gap-floods-the-cli-log.org`). Real
//! ledgers, a real tracing subscriber; nothing is mocked.

use std::sync::{Arc, Mutex};

use ah_llm_usage::{UsageLedger, usage_record};
use ah_rest_api_contract::{LLM_USAGE_SOURCE_GAP, SessionLlmUsageEvent};
use tracing_subscriber::layer::{Context, SubscriberExt as _};

use super::{LIVE_USAGE_LOG_TARGET, log_counted_usage};

/// The levels of the `ah::live_usage` events the subscriber saw, in order.
#[derive(Clone, Default)]
struct Levels(Arc<Mutex<Vec<tracing::Level>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Levels {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == LIVE_USAGE_LOG_TARGET {
            self.0.lock().expect("levels").push(*event.metadata().level());
        }
    }
}

/// Offer each of `records` to a fresh ledger and log it as the live view
/// does; the INFO lines logged.
fn info_lines(records: &[SessionLlmUsageEvent]) -> usize {
    let levels = Levels::default();
    let subscriber = tracing_subscriber::registry().with(levels.clone());
    tracing::subscriber::with_default(subscriber, || {
        let mut ledger = UsageLedger::new();
        for record in records {
            ledger.ingest(usage_record(record));
            let source = String::from_utf8_lossy(&record.source);
            log_counted_usage(&record.request_id_str(), "main", &source, &ledger);
        }
    });
    let levels = levels.0.lock().expect("levels");
    assert_eq!(levels.len(), records.len(), "one line per record offered");
    levels.iter().filter(|level| **level == tracing::Level::INFO).count()
}

fn record(request_id: &str) -> SessionLlmUsageEvent {
    SessionLlmUsageEvent {
        request_id: request_id.as_bytes().to_vec(),
        source: b"remote-proxy".to_vec(),
        ..Default::default()
    }
}

fn gap() -> SessionLlmUsageEvent {
    SessionLlmUsageEvent {
        source: LLM_USAGE_SOURCE_GAP.as_bytes().to_vec(),
        ..Default::default()
    }
}

/// An idle session (no new record) whose gap markers keep arriving, 100 of
/// them, as a minute of the xps-nixos loop brought: the record and the first
/// marker (the figures turn partial) at INFO, the rest not.
#[test]
fn an_idle_sessions_repeated_gap_markers_log_at_info_at_most_once() {
    let records: Vec<_> = std::iter::once(record("req-1"))
        .chain(std::iter::repeat_with(gap).take(100))
        .collect();
    let info = info_lines(&records);
    assert!(
        info <= 2,
        "{info} INFO lines for 1 record and 100 gap markers; at most 2"
    );
}

/// Negative control: 100 distinct records are 100 INFO lines, so the bound
/// above does not hide the records the remote-proxy e2e reads.
#[test]
fn every_counted_record_logs_at_info() {
    let records: Vec<_> = (0..100).map(|n| record(&format!("req-{n}"))).collect();
    assert_eq!(info_lines(&records), 100);
}
