// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the post-record viewer is given of the finished recording: its
//! session events, for the Session Analytics view, and its feed, which
//! carries the prevented-halts level.

use ah_rest_api_contract::SessionEvent;
use tracing::warn;

use super::recorded_usage_event_feed_with_lineage;

/// The post-record viewer's session-event feed: the recording's usage records
/// and lineage ([`recorded_usage_event_feed_with_lineage`]), then the
/// prevented-halts level the session's host publishes for `events`, the
/// recording's session events ([`recorded_session_events`]).
///
/// The level is folded by the one shared component, as the replay host folds
/// it (`specs/Prevented-Halts-Metric.md` PHM-AREQ1). The live recorder that
/// published it has stopped, so without it the post-record viewer's halts
/// indicator and popup read `0`.
pub async fn post_record_viewer_feed(
    path: &std::path::Path,
    events: &[SessionEvent],
) -> crossbeam_channel::Receiver<ah_core::SessionEvent> {
    let (tx, rx) = crossbeam_channel::unbounded();
    if let Some(usage) = recorded_usage_event_feed_with_lineage(path).await {
        for event in usage.try_iter() {
            // The receiver is held right here; a send cannot fail.
            let _ = tx.send(event);
        }
    }
    let publication =
        ah_analytics::SessionPreventedHalts::new(crate::switchable::HOSTED_SESSION_SCOPE)
            .publish_history(events);
    let _ = tx.send(ah_core::rest_task_manager::session_event_from_contract(
        publication,
    ));
    rx
}

/// The finished recording's session events at `path`, in recorded order, for
/// the post-record viewer's Session Analytics view; empty when the recording
/// cannot be read.
pub fn recorded_session_events(path: &std::path::Path) -> Vec<SessionEvent> {
    match ah_recorder::AhrReader::new(path).and_then(|mut r| r.read_all_events()) {
        Ok(events) => crate::replay::recorded_contract_events(&events),
        Err(error) => {
            warn!(%error, path = %path.display(), "cannot read the recording's session events");
            Vec::new()
        }
    }
}
