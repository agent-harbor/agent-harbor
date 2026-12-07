// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Activity UI hydration from recorded session events (catch-up).
//!
//! Session-Viewer-UI-Extensions M1. The WebUI catches a late-joining client up
//! by replaying a session's recorded events (`stream_task_events`) before it
//! follows the live SSE stream. This module gives the native Agent Activity UI
//! the same capability: rebuild the [`AgentActivityRow`] timeline from a
//! session's recorded events — reconstructed from `events.ahr`
//! (`ah_rest_server::ahr_events::reconstruct_session_events`) or the daemon
//! paginated events API — up to the viewed point, then follow live.
//!
//! The recorded events arrive as **contract** [`ah_rest_api_contract::SessionEvent`]s
//! (the durable AHR / REST shape). They are lowered into the **core**
//! [`ah_core::SessionEvent`] the view model consumes via the shared
//! [`ah_core::session_event_from_contract`] conversion — the *same* conversion the
//! live REST/SSE path uses (`RestApiClient::stream_session_events`). Because both
//! the catch-up and the live path funnel through that one conversion and the one
//! [`process_activity_event_with_clock`] fold, a hydrated timeline is row-for-row
//! identical to the timeline produced by consuming the same events live
//! (verified by `test_hydrated_timeline_matches_live_timeline`).

use std::sync::Arc;

use ah_core::session_event_from_contract;
use ah_rest_api_contract::SessionEvent as ContractSessionEvent;

use crate::clock::{Clock, SystemClock};
use crate::settings::Settings;
use crate::theme::Theme;
pub use crate::view_model::agent_session_model::AGENT_ACTIVITY_RETAIN_MAX;
use crate::view_model::agent_session_model::AgentSessionViewModel;
use crate::view_model::task_execution::{AgentActivityRow, process_activity_event_with_clock};

/// Whether the Agent Activity timeline draws `event` at all
/// (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ5): Agent Harbor's own
/// lifecycle records — a session awaiting input (and the kind of wait), a
/// session resumed, the activity heartbeat — are no native client's text
/// and no card; the status row says whether the session waits.
pub fn shown_in_timeline(event: &ContractSessionEvent) -> bool {
    !matches!(
        event,
        ContractSessionEvent::SessionActivityObservation(_)
            | ContractSessionEvent::SessionAwaitingInput(_)
            | ContractSessionEvent::SessionAwaitingInputKind(_)
            | ContractSessionEvent::SessionResumed(_)
    )
}

/// Fold recorded **contract** session events into Agent Activity timeline rows.
///
/// Each event is lowered to its core representation with
/// [`ah_core::session_event_from_contract`] and folded through
/// [`process_activity_event_with_clock`] — the identical per-event path the live
/// stream drives through `AgentSessionViewModel::handle_session_event`. `max_rows`
/// bounds the retained tail exactly as the live path does
/// (`Settings::activity_rows`). `clock` supplies the `Instant`s captured on
/// tool/user rows; pass a [`crate::clock::ManualClock`] for deterministic output.
pub fn hydrate_activity_rows(
    events: &[ContractSessionEvent],
    max_rows: usize,
    clock: &dyn Clock,
) -> Vec<AgentActivityRow> {
    let mut rows: Vec<AgentActivityRow> = Vec::new();
    for event in events.iter().filter(|event| shown_in_timeline(event)) {
        let core = session_event_from_contract(event.clone());
        process_activity_event_with_clock(&mut rows, &core, max_rows, clock);
    }
    rows
}

/// Convenience wrapper over [`hydrate_activity_rows`] using the production
/// [`SystemClock`] and the default Agent Activity retain-tail bound
/// ([`AGENT_ACTIVITY_RETAIN_MAX`]) — matching what
/// [`hydrate_agent_session_view_model`] / the live view model apply. Callers that
/// need deterministic timestamps (tests, golden snapshots) should call
/// [`hydrate_activity_rows`] with a [`crate::clock::ManualClock`].
pub fn hydrate_activity_rows_system_clock(
    events: &[ContractSessionEvent],
) -> Vec<AgentActivityRow> {
    hydrate_activity_rows(events, AGENT_ACTIVITY_RETAIN_MAX, &SystemClock)
}

/// The usage records (`specs/LLM-Request-Capture.md` LRC-AREQ1) a recording
/// holds, in recorded order, as the core session events every view feeds its
/// usage ledger from: each `AgentEvent` record's payload is a JSON contract
/// event (what the recorder writes), lowered through the same
/// [`ah_core::session_event_from_contract`] as the live path. A recording made
/// before the recorder wrote usage records yields none, and its viewer shows
/// no `N% ctx` (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3). A payload
/// that is not a contract event is skipped.
pub fn recorded_usage_events<'a>(
    events: impl IntoIterator<Item = &'a ah_recorder::AhrEvent>,
) -> Vec<ah_core::SessionEvent> {
    events
        .into_iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<ContractSessionEvent>(payload).ok()
            }
            _ => None,
        })
        // The usage records, and the agent's reports of its own session (the
        // cost popup's cross-check, LRC-AREQ2).
        .filter(|event| {
            matches!(
                event,
                ContractSessionEvent::LlmUsage(_) | ContractSessionEvent::AgentSessionReport(_)
            )
        })
        .map(session_event_from_contract)
        .collect()
}

/// Build an [`AgentSessionViewModel`] hydrated from a session's recorded events
/// (catch-up), ready to then follow live.
///
/// The events are delivered one at a time through the same
/// [`AgentSessionViewModel::handle_session_event`] entry point the live SSE loop
/// uses, so hydration is ordering-correct and idempotent with respect to the live
/// path: after this call the view model is in exactly the state it would be in had
/// it consumed the same events live. Subsequent live events are simply appended by
/// calling `handle_session_event` again — no special-casing of the boundary.
///
/// `clock` is installed on the view model so every `Instant` captured while
/// replaying the recorded tail (and any later live events) shares one monotonic
/// source; pass a [`crate::clock::ManualClock`] for deterministic tests.
pub fn hydrate_agent_session_view_model(
    title: impl Into<String>,
    events: &[ContractSessionEvent],
    viewport_rows: usize,
    settings: Settings,
    theme: Theme,
    clock: Arc<dyn Clock>,
) -> AgentSessionViewModel {
    let mut model =
        AgentSessionViewModel::new(title, Vec::new(), viewport_rows, settings, None, theme);
    model.set_clock(Arc::clone(&clock));
    for event in events.iter().filter(|event| shown_in_timeline(event)) {
        let core = session_event_from_contract(event.clone());
        model.handle_session_event(&core);
    }
    model
}
