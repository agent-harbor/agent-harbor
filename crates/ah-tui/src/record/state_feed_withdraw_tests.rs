// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the session-state feed's withdrawal of the task ledger's classes
//! (Session-Activity-States.md T0). Split out of `record.rs` to keep it under
//! the repository's file-size limit; they reach the feed through `super`.

use super::*;

/// Session-Activity-States.md T0: once the watcher stops following the
/// main transcript it had followed (it failed closed and cleared its
/// flag), the feed withdraws the ledger's classes once, and the record
/// reads them unobservable instead of the ledger's last counts; the flag
/// set again does not make them known (issue 2026-11-11, ledger-sourced
/// sessions report no background work their screens show).
#[test]
fn the_state_feed_withdraws_the_ledger_classes_once_the_transcript_is_no_longer_followed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let followed = std::sync::Arc::new(AtomicBool::new(false));
    let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed.clone()), None)
        .expect("Claude Code with a watcher has a feed");
    let mut tracker =
        ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::none());
    let withdrawn = |signals: &[ah_agent_activity::Signal]| {
        signals
            .iter()
            .filter(|signal| matches!(signal, ah_agent_activity::Signal::ClassesWithdrawn(_)))
            .count()
    };

    let signals = feed.observe_followed(true);
    assert_eq!(
        withdrawn(&signals),
        0,
        "nothing followed, nothing to withdraw"
    );
    followed.store(true, Ordering::Relaxed);
    feed.observe_followed(true).into_iter().for_each(|signal| tracker.apply(signal));
    tracker.apply(ah_agent_activity::Signal::SubAgentStarted {
        id: "agent-1".into(),
    });
    assert_eq!(tracker.record().sub_agents.items().len(), 1);

    followed.store(false, Ordering::Relaxed);
    let signals = feed.observe_followed(true);
    assert_eq!(withdrawn(&signals), 1, "no longer followed: withdrawn");
    signals.into_iter().for_each(|signal| tracker.apply(signal));
    assert_eq!(
        tracker.record().sub_agents,
        ah_agent_activity::Observed::Unobservable,
        "the ledger's last count is not reported"
    );
    assert_eq!(withdrawn(&feed.observe_followed(true)), 0, "only once");

    followed.store(true, Ordering::Relaxed);
    let signals = feed.observe_followed(true);
    assert!(
        signals.is_empty(),
        "a withdrawn ledger is not made known again: {signals:?}"
    );
}
