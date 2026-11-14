// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session view`'s lineage total (`specs/LLM-Request-Capture.md`
//! LRC-AREQ2): the view's event feed (`session_cmd::feed_session_view_event_stream`,
//! what `feed_session_view_events` runs over the session's REST event
//! stream) resolves the conversation's earlier sessions from the local
//! daemon's store when the agent's session report arrives, and hands the
//! view a `CostLineage` event, which the view's usage source turns into the
//! lineage total.
//!
//! Layer: the real feed function and the real resolver against a real,
//! migrated daemon database (`AH_DAEMON_DB_PATH`, which the daemon's own path
//! honours) holding the earlier session as the daemon stores it. The one
//! stand-in is the event stream: the session's contract events are fed from
//! a `futures` stream of the same type the REST client's `SessionEventStream`
//! yields, instead of an SSE connection to a server, because the wiring under
//! test is what the feed does with the events, not the transport (which
//! `remote_llm_proxy_e2e` exercises against the real hub).

use std::sync::Arc;

use ah_rest_api_contract::{
    SessionAgentSessionReportEvent, SessionEvent, SessionLlmUsageEvent, TokenUsage,
};

fn usage(id: &str, input: u64, completed: u64) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: b"claude-opus-5-5".to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            output_tokens: Some(0),
            ..TokenUsage::default()
        })),
        source: b"local-proxy".to_vec(),
        started_at_ms: completed - 1_000,
        completed_at_ms: completed,
        timestamp: completed / 1000,
        ..Default::default()
    })
}

fn report(native: &str, resumed: bool) -> SessionEvent {
    SessionEvent::AgentSessionReport(SessionAgentSessionReportEvent {
        agent: b"claude".to_vec(),
        native_session_id: native.as_bytes().to_vec(),
        total_cost_micro_usd: None,
        resumed,
        timestamp: 1_794_312_000_000,
        source: b"status-line".to_vec(),
    })
}

/// Claude Opus 5.5's input rate, read from the price table as plain TOML.
fn opus_input_rate() -> f64 {
    let document: toml::Value =
        toml::from_str(include_str!("../../ah-llm-cost/data/price-table.toml")).expect("table");
    document["provider"]
        .as_array()
        .expect("providers")
        .iter()
        .flat_map(|provider| provider["model"].as_array().into_iter().flatten())
        .find(|row| row["id"].as_str() == Some("claude-opus-5-5"))
        .and_then(|row| row["input"].as_float())
        .expect("the row's input rate")
}

/// The view of session `session-b`, resumed from native session `n-1` that
/// the earlier `session-a` ran, gets a lineage of one session at A's cost,
/// after B's report, and the view's lineage total is A's and B's requests.
#[tokio::test]
async fn session_view_resolves_the_lineage_from_its_event_stream() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    // SAFETY: each nextest test runs in a process of its own.
    unsafe { std::env::set_var("AH_DAEMON_DB_PATH", &path) };
    let database = ah_local_db::Database::open_sqlite_path(&path, &Default::default())
        .await
        .expect("migrate the daemon database");
    let store = ah_local_db::session_events::SessionEventStore::new(database.pool());
    for event in [
        report("n-1", false),
        usage("a-1", 400_000, 1_794_300_000_000),
    ] {
        let (kind, payload) = ah_rest_api_contract::durable_session_event(&event).expect("json");
        store.append("session-a", &kind, Some(&payload)).await.expect("append");
    }

    let (tx, rx) = crossbeam_channel::unbounded();
    let stream = futures::stream::iter(
        [
            report("n-1", true),
            usage("b-1", 100_000, 1_794_311_000_000),
        ]
        .into_iter()
        .map(Ok::<_, String>),
    );
    ah_cli::session_cmd::feed_session_view_event_stream(stream, "session-b", &tx).await;
    let events: Vec<ah_core::SessionEvent> = rx.try_iter().collect();
    let lineage = events
        .iter()
        .find_map(|event| match event {
            ah_core::SessionEvent::CostLineage { lineage, .. } => Some(lineage.clone()),
            _ => None,
        })
        .expect("the feed resolved the lineage");
    let rate = opus_input_rate();
    assert_eq!(lineage.sessions, 1, "{lineage:?}");
    assert!(
        (lineage.api_equivalent_usd - 0.4 * rate).abs() < 1e-9,
        "{lineage:?}"
    );

    let mut view = ah_tui::view_model::context_breakdown::SessionUsage::default();
    for event in &events {
        view.ingest_event(event);
    }
    let total = view
        .cost()
        .lineage_total(ah_llm_cost::session_cost::CostChoice::ApiEquivalent)
        .expect("a lineage total");
    assert!((total.usd - 0.5 * rate).abs() < 1e-9, "{}", total.usd);
}
