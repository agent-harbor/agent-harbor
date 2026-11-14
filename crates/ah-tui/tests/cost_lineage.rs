// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The lineage total of a resumed conversation and the agent's own total
//! (`specs/LLM-Request-Capture.md` LRC-AREQ2; `specs/Session-Viewer-Status-Bar.md`
//! § Cost popup), and the spending rate's first-usage start.
//!
//! Layer: a real daemon database (`ah_local_db`, migrated, in a temporary
//! directory) holding a real resume chain of three sessions as the daemon
//! stores them (each event the contract `SessionEvent` JSON of its
//! `session_events` row), searched by the real resolver
//! (`ah_tui::lineage::resolve_lineage_locally`, through
//! `AH_DAEMON_DB_PATH`, the variable the daemon's own path honours), and the
//! real `SessionUsage` the views read. Nothing is mocked.
//!
//! The chain, as Claude Code produces it (it keeps its session id on
//! `--resume` and takes a new one on `/clear`, Claude Code 2.1.312):
//!
//! - session A: native session `n-1`, three requests;
//! - session B: `claude --resume n-1`, two requests, then `/clear`, which
//!   starts native session `n-2`, and one more request;
//! - session C (the viewed one): `claude --resume n-2`, two requests.
//!
//! C's lineage reaches B through `n-2` and A through B's `n-1`. Expected
//! dollars are computed from the price table's rows read as plain TOML.

use std::collections::BTreeSet;
use std::sync::Arc;

use ah_llm_cost::session_cost::CostChoice;
use ah_rest_api_contract::{
    SessionAgentSessionReportEvent, SessionEvent, SessionLlmUsageEvent, TokenUsage,
};
use ah_tui::view_model::context_breakdown::SessionUsage;
use ah_tui::view_model::cost_popup::CostPopupViewModel;

const NOW_MS: u64 = 1_794_312_000_000;
const MODEL: &str = "claude-opus-5-5";

/// (input, output, cache-read multiplier, 5m write multiplier) of `MODEL`'s
/// row, read as plain TOML.
fn rates() -> (f64, f64, f64, f64) {
    let document: toml::Value =
        toml::from_str(include_str!("../../ah-llm-cost/data/price-table.toml")).expect("table");
    let number = |value: &toml::Value| {
        value
            .as_float()
            .or_else(|| value.as_integer().map(|i| i as f64))
            .expect("number")
    };
    for provider in document["provider"].as_array().expect("providers") {
        for row in provider.get("model").and_then(toml::Value::as_array).into_iter().flatten() {
            if row["id"].as_str() == Some(MODEL) {
                let read =
                    row.get("cache_read_multiplier").unwrap_or(&provider["cache_read_multiplier"]);
                return (
                    number(&row["input"]),
                    number(&row["output"]),
                    number(read),
                    number(&provider["cache_write_multipliers"]["5m"]),
                );
            }
        }
    }
    panic!("no row");
}

/// `[input, read, write, output]` tokens in dollars at `MODEL`'s row.
fn usd([input, read, write, output]: [u64; 4]) -> f64 {
    let (rate_in, rate_out, read_m, write_m) = rates();
    (input as f64 * rate_in
        + read as f64 * rate_in * read_m
        + write as f64 * rate_in * write_m
        + output as f64 * rate_out)
        / 1e6
}

fn usage(id: &str, tokens: [u64; 4], completed: u64) -> SessionEvent {
    let [input, read, write, output] = tokens;
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: MODEL.as_bytes().to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(write),
            output_tokens: Some(output),
            ..TokenUsage::default()
        })),
        source: b"local-proxy".to_vec(),
        started_at_ms: completed - 10_000,
        completed_at_ms: completed,
        timestamp: completed / 1000,
        ..Default::default()
    })
}

fn report(native: &str, resumed: bool, total_usd: Option<f64>) -> SessionEvent {
    SessionEvent::AgentSessionReport(SessionAgentSessionReportEvent {
        agent: b"claude".to_vec(),
        native_session_id: native.as_bytes().to_vec(),
        total_cost_micro_usd: total_usd.map(|usd| (usd * 1e6).round() as u64),
        resumed,
        timestamp: NOW_MS,
        source: b"status-line".to_vec(),
    })
}

/// A request of each session: distinct tokens so every request costs
/// something different.
fn request(session: &str, index: u64) -> ([u64; 4], SessionEvent) {
    let tokens = [100 * index, 1_000 * index, 500, 50 * index];
    (
        tokens,
        usage(
            &format!("{session}-req-{index}"),
            tokens,
            NOW_MS - 3_600_000 + index * 60_000,
        ),
    )
}

/// Store `events` of `session` as the daemon does (contract JSON per row).
async fn store(pool: &ah_local_db::AnyPool, session: &str, events: &[SessionEvent]) {
    let store = ah_local_db::session_events::SessionEventStore::new(pool);
    for event in events {
        let (kind, payload) = ah_rest_api_contract::durable_session_event(event).expect("json");
        store.append(session, &kind, Some(&payload)).await.expect("append");
    }
}

/// The chain A ← B ← C in a migrated daemon database at `AH_DAEMON_DB_PATH`;
/// returns the dollars of A and B, and C's own events.
async fn chain(dir: &std::path::Path, a_records: bool) -> (f64, Vec<SessionEvent>) {
    let path = dir.join("daemon.sqlite");
    // SAFETY: each nextest test runs in a process of its own.
    unsafe { std::env::set_var("AH_DAEMON_DB_PATH", &path) };
    let database = ah_local_db::Database::open_sqlite_path(&path, &Default::default())
        .await
        .expect("migrate the daemon database");
    let mut earlier = 0.0;
    let mut a = vec![report("n-1", false, Some(0.5))];
    for index in 1..=3 {
        let (tokens, event) = request("a", index);
        if a_records {
            earlier += usd(tokens);
            a.push(event);
        }
    }
    store(database.pool(), "session-a", &a).await;
    let mut b = vec![report("n-1", true, Some(0.6))];
    for index in 1..=2 {
        let (tokens, event) = request("b", index);
        earlier += usd(tokens);
        b.push(event);
    }
    // `/clear`: a new native session.
    b.push(report("n-2", true, Some(0.0)));
    let (tokens, event) = request("b", 3);
    earlier += usd(tokens);
    b.push(event);
    store(database.pool(), "session-b", &b).await;
    // An unrelated session of another conversation: never in the lineage.
    let (_, other) = request("x", 9);
    store(
        database.pool(),
        "session-x",
        &[report("n-9", false, None), other],
    )
    .await;
    let mut c = vec![report("n-2", true, Some(0.1))];
    for index in 1..=2 {
        c.push(request("c", index).1);
    }
    (earlier, c)
}

fn domain(event: &SessionEvent) -> ah_core::SessionEvent {
    ah_core::session_event_from_contract(event.clone())
}

/// LRC-AREQ2: the viewed session C, resumed from B (`n-2`), which was resumed
/// from A (`n-1`), has a lineage total equal to the sum of every request of
/// A, B and C, computed from the price table's rows; it never decreases as
/// C's records arrive; the unrelated session is not in it.
#[tokio::test]
async fn a_three_session_resume_chain_has_one_lineage_total() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (earlier, c) = chain(dir.path(), true).await;
    let native_ids = BTreeSet::from(["n-2".to_string()]);
    let lineage = ah_tui::lineage::resolve_lineage_locally("session-c", &native_ids, true)
        .await
        .expect("a lineage");
    assert_eq!(lineage.sessions, 2, "{lineage:?}");
    assert!(!lineage.partial, "{lineage:?}");
    assert!(
        (lineage.api_equivalent_usd - earlier).abs() < 1e-9,
        "{lineage:?} != {earlier}"
    );

    let mut view = SessionUsage::default();
    view.pin_now_ms(Some(NOW_MS));
    view.ingest_event(&domain(&c[0]));
    assert_eq!(view.lineage_query(), Some((native_ids.clone(), true)));
    view.ingest_event(&ah_core::SessionEvent::CostLineage {
        lineage,
        ts: chrono::Utc::now(),
    });
    let mut expected = earlier;
    let mut previous = 0.0;
    for (index, event) in c.iter().enumerate().skip(1) {
        view.ingest_event(&domain(event));
        expected += usd(request("c", index as u64).0);
        let total = view.cost().lineage_total(CostChoice::ApiEquivalent).expect("lineage").usd;
        assert!(total >= previous, "the lineage total decreased");
        previous = total;
    }
    assert!(
        (previous - expected).abs() < 1e-9,
        "{previous} != {expected}"
    );
    let popup = CostPopupViewModel::from_usage(&view);
    let lineage_row = popup
        .rows
        .iter()
        .find(|row| row.label.starts_with("Lineage"))
        .expect("a lineage row");
    assert_eq!(lineage_row.label, "Lineage (2 earlier sessions)");
    assert_eq!(
        lineage_row.value,
        ah_tui::view_model::context_breakdown::format_usd(expected)
    );
}

/// The earlier sessions' records are unreachable: a session found without
/// records (recorded before usage records existed) makes the lineage
/// partial, and so does a resumed launch whose earlier session this machine
/// never recorded. A session that was not resumed and continues nothing has
/// no lineage.
#[tokio::test]
async fn an_unreachable_earlier_session_makes_the_lineage_partial() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (earlier, _) = chain(dir.path(), false).await;
    let lineage = ah_tui::lineage::resolve_lineage_locally(
        "session-c",
        &BTreeSet::from(["n-2".to_string()]),
        true,
    )
    .await
    .expect("a lineage");
    assert!(lineage.partial, "A has no records: {lineage:?}");
    assert_eq!(lineage.sessions, 2);
    assert!((lineage.api_equivalent_usd - earlier).abs() < 1e-9);
    // Resumed from a session another machine recorded.
    let elsewhere = ah_tui::lineage::resolve_lineage_locally(
        "session-c",
        &BTreeSet::from(["n-unknown".to_string()]),
        true,
    )
    .await
    .expect("a partial lineage");
    assert!(
        elsewhere.partial && elsewhere.sessions == 0,
        "{elsewhere:?}"
    );
    // Not resumed, nothing continued: no lineage.
    assert!(
        ah_tui::lineage::resolve_lineage_locally(
            "session-c",
            &BTreeSet::from(["n-unknown".to_string()]),
            false,
        )
        .await
        .is_none()
    );
}

/// § Cost popup: the agent's own total (Claude Code's `total_cost_usd`, from
/// its session report) is shown as the cross-check and never becomes the
/// figure: the row's cost stays the ledger's.
#[test]
fn the_agents_own_total_is_a_cross_check_only() {
    let mut view = SessionUsage::default();
    view.pin_now_ms(Some(NOW_MS));
    let (tokens, event) = request("c", 1);
    view.ingest_event(&domain(&event));
    let before = view.cost_segment().expect("segment");
    assert!(view.ingest_event(&domain(&report("n-2", false, Some(12.5)))).expect("taken"));
    assert_eq!(view.cost_view().agent_reported_usd, Some(12.5));
    assert_eq!(
        view.cost_segment().expect("segment"),
        before,
        "never the figure"
    );
    assert_eq!(
        before.total,
        ah_tui::view_model::context_breakdown::format_usd(usd(tokens))
    );
    let popup = CostPopupViewModel::from_usage(&view);
    let row = popup.rows.iter().find(|row| row.label == "Agent's own total").expect("row");
    assert_eq!(row.value, "$12.50");
}

/// LRC-AREQ2 "Spending rate": a record that says when its response's first
/// usage event arrived spreads its cost from there, not from its send. A
/// $1.20 request sent 10 minutes ago whose response streamed in the last
/// minute is, over a 1-minute window, $72.00/h; spread from its send it
/// would be $7.20/h.
#[test]
fn the_rate_spreads_a_request_from_its_first_usage_event() {
    let (_, rate_out, _, _) = rates();
    let output = (1.2 / rate_out * 1e6).round() as u64;
    let SessionEvent::LlmUsage(mut record) = usage("r", [0, 0, 0, output], NOW_MS) else {
        unreachable!()
    };
    record.started_at_ms = NOW_MS - 600_000;
    record.first_usage_at_ms = NOW_MS - 60_000;
    let mut view = SessionUsage::default();
    view.pin_now_ms(Some(NOW_MS));
    view.set_cost_rate_window(1);
    view.ingest_event(&domain(&SessionEvent::LlmUsage(record)));
    let rate = view.rate_per_hour(CostChoice::ApiEquivalent);
    assert!((rate - 72.0).abs() < 1e-6, "{rate}");
}

/// Write a recording the way the recorder writes one: some terminal output,
/// then `events` as `AgentEvent` records.
fn write_recording(path: &std::path::Path, events: &[SessionEvent]) {
    use ah_recorder::format::{RecAgentEvent, RecData, Record, session_event_kind_tag};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    let mut writer = AhrWriter::create(path, WriterConfig::default().with_brotli_quality(0))
        .expect("create the recording");
    writer
        .append_record(Record::Data(RecData::new(
            1,
            0,
            b"recorded output\r\n".to_vec(),
        )))
        .expect("data");
    for (index, event) in events.iter().enumerate() {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                2 + index as u64,
                index as u32,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event JSON"),
            )))
            .expect("agent event");
    }
    writer.finalize().expect("finalize the recording");
}

/// C's events as its recording holds them: each usage record names C's own
/// Agent Harbor session, which the recorder stamps.
fn recorded_c(c: &[SessionEvent]) -> Vec<SessionEvent> {
    c.iter()
        .cloned()
        .map(|event| match event {
            SessionEvent::LlmUsage(mut record) => {
                record.session_id = Some(b"session-c".to_vec());
                SessionEvent::LlmUsage(record)
            }
            other => other,
        })
        .collect()
}

/// The post-record viewer's feed (`recorded_usage_event_feed_with_lineage`)
/// and the `.ahr` replay viewer (`recorded_lineage_event` over the
/// recording's events) resolve the lineage of a recording whose agent
/// reported its session, from the local daemon's store, to the same two
/// earlier sessions as the live view.
#[tokio::test]
async fn the_post_record_and_replay_viewers_resolve_the_recordings_lineage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (earlier, c) = chain(dir.path(), true).await;
    let path = dir.path().join("c.ahr");
    write_recording(&path, &recorded_c(&c));

    let feed = ah_tui::record::recorded_usage_event_feed_with_lineage(&path)
        .await
        .expect("the recording's feed");
    let lineage = feed
        .try_iter()
        .find_map(|event| match event {
            ah_core::SessionEvent::CostLineage { lineage, .. } => Some(lineage),
            _ => None,
        })
        .expect("the post-record feed carries the lineage");
    assert_eq!(lineage.sessions, 2, "{lineage:?}");
    assert!((lineage.api_equivalent_usd - earlier).abs() < 1e-9);

    let recorded = ah_recorder::AhrReader::new(&path)
        .and_then(|mut reader| reader.read_all_events())
        .expect("read the recording");
    // The replay viewer's usage source, as `replay::execute` sets it.
    let usage = ah_tui::replay::recording_usage_with_lineage(&recorded).await;
    let total = usage
        .cost()
        .lineage_total(CostChoice::ApiEquivalent)
        .expect("the replay viewer's lineage total");
    let own = usage.cost().totals().api_equivalent;
    assert!(
        (total.usd - (earlier + own)).abs() < 1e-9,
        "{} != {earlier} + {own}",
        total.usd
    );
    let popup = CostPopupViewModel::from_usage(&usage);
    assert!(
        popup.rows.iter().any(|row| row.label.contains("2 earlier sessions")),
        "{:#?}",
        popup.rows
    );
}

/// A bare `.ahr` copied from another machine: the daemon store here does
/// not exist, so a resumed recording's lineage is shown partial, not left
/// out silently; a recording that was not resumed has none.
#[tokio::test]
async fn a_recording_away_from_its_daemon_has_a_partial_lineage() {
    let dir = tempfile::tempdir().expect("tempdir");
    // SAFETY: each nextest test runs in a process of its own.
    unsafe { std::env::set_var("AH_DAEMON_DB_PATH", dir.path().join("absent.sqlite")) };
    let mut c = vec![report("n-2", true, None)];
    c.push(request("c", 1).1);
    let events: Vec<ah_core::SessionEvent> = recorded_c(&c).iter().map(domain).collect();
    let Some(ah_core::SessionEvent::CostLineage { lineage, .. }) =
        ah_tui::lineage::recorded_lineage_event(&events).await
    else {
        panic!("a partial lineage");
    };
    assert!(lineage.partial && lineage.sessions == 0, "{lineage:?}");
    let mut view = SessionUsage::default();
    for event in events.iter().chain(std::iter::once(&ah_core::SessionEvent::CostLineage {
        lineage,
        ts: chrono::Utc::now(),
    })) {
        view.ingest_event(event);
    }
    let popup = CostPopupViewModel::from_usage(&view);
    assert!(
        popup.rows.iter().any(|row| row.label.contains("partial")),
        "{:#?}",
        popup.rows
    );
    let not_resumed = vec![report("n-2", false, None), request("c", 1).1];
    let events: Vec<ah_core::SessionEvent> = recorded_c(&not_resumed).iter().map(domain).collect();
    assert!(ah_tui::lineage::recorded_lineage_event(&events).await.is_none());
}

/// A Codex rollout's first line as Codex writes it (`SessionMetaLine`:
/// `third-party/codex/codex-rs/protocol/src/protocol.rs`), through the
/// recorder's real Codex parser and the report its header makes.
fn codex_report(thread: &str, resumed: bool) -> SessionEvent {
    let rollout = format!(
        "{{\"timestamp\":\"2026-11-10T09:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{{\"session_id\":\"{thread}\",\"id\":\"{thread}\",\"timestamp\":\"2026-11-10T09:00:00.000Z\",\"cwd\":\"/work\",\"originator\":\"codex_cli_rs\",\"cli_version\":\"0.130.0\",\"source\":\"cli\"}}}}\n"
    );
    let mut parser = ah_agents::session_watchers::codex::CodexSessionEventParser::new(0);
    let header = parser
        .parse_new_content(rollout.as_bytes())
        .into_iter()
        .flat_map(|events| events.expect("parses"))
        .find(|event| {
            matches!(
                event.entry_type,
                ah_agents::SessionEntryType::SessionHeader { .. }
            )
        })
        .expect("the rollout's header");
    SessionEvent::AgentSessionReport(
        ah_tui::lineage::agent_session_report_from_header(&header, resumed, NOW_MS)
            .expect("a report"),
    )
}

/// LRC-AREQ2 for Codex: `codex resume <id>` keeps the thread, whose rollout
/// header the recorder reports; the resolver finds the earlier session that
/// reported the same thread.
#[tokio::test]
async fn a_codex_resume_finds_its_earlier_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    // SAFETY: each nextest test runs in a process of its own.
    unsafe { std::env::set_var("AH_DAEMON_DB_PATH", &path) };
    let database = ah_local_db::Database::open_sqlite_path(&path, &Default::default())
        .await
        .expect("migrate");
    let (tokens, first) = request("codex-a", 1);
    store(
        database.pool(),
        "codex-a",
        &[codex_report("019a-thread", false), first],
    )
    .await;
    let SessionEvent::AgentSessionReport(resumed) = codex_report("019a-thread", true) else {
        unreachable!()
    };
    assert!(resumed.resumed && resumed.agent == b"codex");
    let lineage = ah_tui::lineage::resolve_lineage_locally(
        "codex-b",
        &BTreeSet::from(["019a-thread".to_string()]),
        resumed.resumed,
    )
    .await
    .expect("a lineage");
    assert_eq!(lineage.sessions, 1);
    assert!((lineage.api_equivalent_usd - usd(tokens)).abs() < 1e-9);
}
