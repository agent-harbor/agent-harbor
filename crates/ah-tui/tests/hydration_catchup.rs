// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M1 — Agent Activity UI hydrated from recorded
//! session events (catch-up).
//!
//! These tests exercise the lowest meaningful layer of the catch-up path: taking
//! a session's recorded events out of a durable `events.ahr` file (the same file
//! the WebUI `stream_task_events` replays for catch-up), reconstructing them with
//! `ah_rest_server::ahr_events::reconstruct_session_events`, and hydrating the
//! Agent Activity view model via `ah_tui::view_model::hydration`. They assert
//! that (1) hydration produces the expected timeline rows and (2) a hydrated
//! timeline is row-for-row identical to one produced by consuming the same events
//! live.

use std::sync::Arc;

use ah_core::EventStoragePolicy;
use ah_rest_api_contract::{SessionEvent, SessionToolStatus};
use ah_rest_server::ahr_events::{
    AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events,
};
use ah_tui::clock::ManualClock;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::AGENT_ACTIVITY_RETAIN_MAX;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::hydration::{hydrate_activity_rows, hydrate_agent_session_view_model};
use ah_tui::view_model::task_execution::AgentActivityRow;
use tempfile::TempDir;

/// A representative recorded transcript: a thought, a tool started + completed,
/// and a file edit. Covers exactly the four activity-bearing variants named in
/// the M1 verification (thought / tool_use / tool_result / file_edit).
fn recorded_transcript() -> Vec<SessionEvent> {
    vec![
        SessionEvent::thought("Analyzing the code".to_string(), None, 1_000),
        SessionEvent::tool_use(
            "bash".to_string(),
            "{\"cmd\":\"ls -la\"}".to_string(),
            "exec-1".to_string(),
            SessionToolStatus::Started,
            2_000,
        ),
        SessionEvent::tool_result(
            "bash".to_string(),
            "total 0\n".to_string(),
            "exec-1".to_string(),
            SessionToolStatus::Completed,
            3_000,
        ),
        SessionEvent::file_edit(
            "src/main.rs".to_string(),
            10,
            2,
            Some("refactor".to_string()),
            4_000,
        ),
    ]
}

/// Write `events` to a session's durable `events.ahr` and return `(tempdir,
/// events_ahr_path)`. The tempdir must be kept alive for the file to remain.
fn write_events_ahr(session_id: &str, events: &[SessionEvent]) -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().expect("create tempdir");
    let registry =
        AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
    for (idx, event) in events.iter().enumerate() {
        registry.write_event(session_id, event, idx as u32).expect("write event to AHR");
    }
    registry.finalize_session(session_id);
    let path = events_ahr_path(tmp.path(), session_id);
    (tmp, path)
}

/// M1 verification `test_hydrate_agent_activity_from_events_ahr`:
/// reconstructing SessionEvents from `events.ahr` and feeding them to the Agent
/// Activity view model produces the expected activity rows.
#[test]
fn test_hydrate_agent_activity_from_events_ahr() {
    let events_in = recorded_transcript();
    let (_tmp, path) = write_events_ahr("hydrate-session", &events_in);

    // Reconstruct from the durable AHR — the same read-back the WebUI catch-up
    // uses — and confirm the roundtrip preserved every recorded event.
    let reconstructed = reconstruct_session_events(&path).expect("reconstruct events");
    assert_eq!(
        reconstructed.len(),
        events_in.len(),
        "AHR reconstruction must return every recorded event"
    );

    // Hydrate the Agent Activity view model from the reconstructed events.
    let clock = Arc::new(ManualClock::new());
    let model = hydrate_agent_session_view_model(
        "hydrate-session",
        &reconstructed,
        20,
        Settings::default(),
        Theme::default(),
        clock,
    );

    let rows = model.activity();

    // Expect exactly three rows: the thought, the (now completed) tool card, and
    // the file edit. The tool_result folds into the existing ToolUse row rather
    // than adding a new one, so tool_use + tool_result collapse to one row.
    assert_eq!(
        rows.len(),
        3,
        "expected thought + tool + edit rows, got {rows:?}"
    );

    match &rows[0] {
        AgentActivityRow::AgentThought { thought } => {
            assert_eq!(thought, "Analyzing the code");
        }
        other => panic!("row 0 should be a thought, got {other:?}"),
    }

    match &rows[1] {
        AgentActivityRow::ToolUse {
            tool_name,
            tool_execution_id,
            completed,
            status,
            ..
        } => {
            assert_eq!(tool_name, "bash");
            assert_eq!(tool_execution_id, "exec-1");
            assert!(
                completed,
                "tool_result should have marked the tool completed"
            );
            assert_eq!(*status, ah_domain_types::ToolStatus::Completed);
        }
        other => panic!("row 1 should be a completed tool card, got {other:?}"),
    }

    match &rows[2] {
        AgentActivityRow::AgentEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
        } => {
            assert_eq!(file_path, "src/main.rs");
            assert_eq!(*lines_added, 10);
            assert_eq!(*lines_removed, 2);
            assert_eq!(description.as_deref(), Some("refactor"));
        }
        other => panic!("row 2 should be a file edit, got {other:?}"),
    }
}

/// M1 verification `test_hydrated_timeline_matches_live_timeline`:
/// the activity timeline built from AHR catch-up is row-for-row identical to the
/// timeline built by consuming the same events live.
#[test]
fn test_hydrated_timeline_matches_live_timeline() {
    let events_in = recorded_transcript();

    // A single shared, non-advancing clock so the `Instant`s captured on tool /
    // user rows are identical between both paths — otherwise the timelines would
    // differ only by wall-clock noise, not by content.
    let clock: Arc<ManualClock> = Arc::new(ManualClock::new());
    let settings = Settings::default();

    // --- LIVE PATH ---
    // Consume the events one at a time exactly as the live SSE loop does, through
    // `handle_session_event` on a fresh view model.
    let mut live_model = AgentSessionViewModel::new(
        "live",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    live_model.set_clock(clock.clone());
    for event in &events_in {
        let core = ah_core::session_event_from_contract(event.clone());
        live_model.handle_session_event(&core);
    }
    let live_rows: Vec<AgentActivityRow> = live_model.activity().to_vec();

    // --- CATCH-UP (AHR) PATH ---
    // Persist to a durable events.ahr, reconstruct, then hydrate in a batch.
    let (_tmp, path) = write_events_ahr("catchup-session", &events_in);
    let reconstructed = reconstruct_session_events(&path).expect("reconstruct events");
    let hydrated_rows = hydrate_activity_rows(&reconstructed, AGENT_ACTIVITY_RETAIN_MAX, &*clock);

    // Row-for-row identical: the AHR persist/reconstruct roundtrip plus batch
    // hydration reproduces the live timeline exactly.
    assert_eq!(
        hydrated_rows, live_rows,
        "hydrated (catch-up) timeline must equal the live timeline row-for-row"
    );
    assert!(
        !hydrated_rows.is_empty(),
        "sanity: timeline must be non-empty"
    );

    // Idempotence: hydrating the same events again yields the same result.
    let hydrated_again = hydrate_activity_rows(&reconstructed, AGENT_ACTIVITY_RETAIN_MAX, &*clock);
    assert_eq!(
        hydrated_again, hydrated_rows,
        "hydration must be idempotent for the same recorded events"
    );
}
