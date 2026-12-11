// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prevented-halts developer tool: the episodes a session's history counted
//! (`SessionPreventedHalts::episodes_of_history`,
//! `specs/Prevented-Halts-Metric.md` § "The developer tool").
//!
//! The listing is the diagnostic view of the very fold that publishes the
//! session's level, so every counted episode is listed, one per count, in the
//! leaf it ends in. A resumed overload (§ "Counted Events": an overload-resume
//! episode that closed `llm_traffic_succeeded` after a wake that had the
//! recorder type its resume prompt, `specs/Halt-Discovery.md` HD-AREQ6) is
//! counted by its own rule rather than by an event selector, and is listed
//! like any other episode: in leaf `proxy.overload_resume`, under source
//! `overload_resume`, by its episode id. A wake that typed no prompt, or a
//! close for any other reason, counts nothing and lists nothing.
//!
//! Synthetic events only. Each test writes its full output to its own log
//! (`ah_otel::test_support::TestLog`), whose path is printed only when the
//! test fails.

use ah_analytics::SessionPreventedHalts;
use ah_analytics::prevented_halts::{leaf, source};
use ah_otel::test_support::TestLog;
use ah_rest_api_contract::{
    OVERLOAD_RESUME_STATE_CLOSED, OVERLOAD_RESUME_STATE_WAKE, SessionEvent,
};

/// One overload-resume event of `episode` in `state`, closed for `reason`.
fn overload_resume(episode: &str, state: &str, reason: &str, timestamp: u64) -> SessionEvent {
    SessionEvent::overload_resume(episode, state, reason, "seq-1", 1, 50, timestamp)
}

/// A wake of `episode` whose probe found the provider recovered; `prompted`
/// when it had the recorder type the resume prompt.
fn wake(episode: &str, prompted: bool, timestamp: u64) -> SessionEvent {
    let mut event = overload_resume(episode, OVERLOAD_RESUME_STATE_WAKE, "", timestamp);
    if let SessionEvent::OverloadResume(wake) = &mut event {
        wake.attempt = 1;
        wake.probe = b"recovered".to_vec();
        wake.prompted = prompted;
    }
    event
}

/// The close of `episode` for `reason`.
fn close(episode: &str, reason: &str, timestamp: u64) -> SessionEvent {
    overload_resume(episode, OVERLOAD_RESUME_STATE_CLOSED, reason, timestamp)
}

/// Three overload episodes: `ov-resumed` (prompted wake, closed once LLM
/// traffic succeeded) is counted and listed; `ov-unprompted` (its wake typed
/// no prompt) and `ov-gave-up` (closed for another reason) are neither.
#[test]
fn episodes_of_history_lists_a_resumed_overload() {
    let mut log = TestLog::new("analytics-prevented-halt-episodes-overload");
    let history = [
        wake("ov-resumed", true, 10),
        wake("ov-unprompted", false, 12),
        close("ov-unprompted", "llm_traffic_succeeded", 14),
        close("ov-resumed", "llm_traffic_succeeded", 20),
        wake("ov-gave-up", true, 30),
        close("ov-gave-up", "deadline", 40),
    ];

    let listed = SessionPreventedHalts::new("s1").episodes_of_history(&history);
    log.record("listed", &listed);

    let rows: Vec<(u64, &str, &str, Vec<&str>)> = listed
        .episodes
        .iter()
        .map(|episode| {
            (
                episode.timestamp,
                episode.leaf.key,
                episode.source,
                episode.dedup_key_parts(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![(
            20,
            leaf::PROXY_OVERLOAD_RESUME,
            source::OVERLOAD_RESUME,
            vec!["ov-resumed"]
        )],
        "the resumed overload is listed, in its leaf, from its close"
    );

    // The listing is the fold that publishes: the same history publishes one
    // prevented halt, in that leaf.
    let published = SessionPreventedHalts::new("s1").publish_history(&history);
    assert_eq!(listed.publication, published, "the same fold publishes");
    let SessionEvent::PreventedHalts(level) = &listed.publication else {
        panic!("a prevented-halts publication: {:?}", listed.publication);
    };
    assert_eq!(level.count, 1);
    let leaves: Vec<(String, u64)> = level
        .leaves
        .iter()
        .map(|entry| {
            (
                String::from_utf8_lossy(&entry.leaf).into_owned(),
                entry.count,
            )
        })
        .collect();
    assert_eq!(leaves, vec![(leaf::PROXY_OVERLOAD_RESUME.to_string(), 1)]);
}
