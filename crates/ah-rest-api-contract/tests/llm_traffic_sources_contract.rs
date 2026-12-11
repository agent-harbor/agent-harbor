// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a session's LLM traffic sources declare and which capture-session ids
//! their readers accept (`specs/LLM-Traffic-Sources.md`):
//!
//! - a launch whose own events capture its traffic declares `recording: on`
//!   and how its events capture it, and uses no remote source; a launch that
//!   records no traffic by design declares `recording: off` and why;
//! - a capture-session id is 1 to 64 ASCII letters, digits and `-`
//!   (`is_valid_capture_session_id`). Readers build exchange ids and URLs
//!   from the id, so anything else (a path, a space, a control character) is
//!   ignored rather than followed.
//!
//! No test doubles: the constructors and the rule are pure.
//!
//! @tag ah-rest-api-contract
//! @spec specs/LLM-Traffic-Sources.md

use ah_rest_api_contract::llm_traffic_sources::{
    CAPTURE_LOCAL_MITM, CAPTURE_NONE, MAX_CAPTURE_SESSION_ID_LEN, OFF_CAPTURE_NOT_REQUESTED,
    OFF_MONITORING_DISABLED, SOURCES_SCHEMA, SessionEventsSource, SourcesDeclaration,
    is_valid_capture_session_id,
};
use serde_json::json;

/// A launch with recording on whose own events capture its traffic
/// (`SourcesDeclaration::own_capture`) declares `recording: on`, the capture
/// its events use and whether they hold bodies, and no remote source; on the
/// wire it is the declaration the spec shows, without `proxyCapture` and
/// `relayTunnels`.
///
/// Kills `delete field recording from struct Self expression in
/// SourcesDeclaration::own_capture` and `delete field session_events from
/// struct Self expression in SourcesDeclaration::own_capture`.
#[test]
fn an_own_capture_launch_declares_recording_on_and_how_its_events_capture() {
    for (capture, bodies) in [
        (CAPTURE_LOCAL_MITM, true),
        (CAPTURE_LOCAL_MITM, false),
        (CAPTURE_NONE, false),
    ] {
        let declared = SourcesDeclaration::own_capture(capture, bodies);
        assert_eq!(
            declared,
            SourcesDeclaration {
                schema: SOURCES_SCHEMA,
                recording: "on".to_string(),
                off_reason: None,
                session_events: SessionEventsSource {
                    capture: capture.to_string(),
                    bodies,
                },
                proxy_capture: None,
                relay_tunnels: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&declared).expect("serialize"),
            json!({
                "schema": 1,
                "recording": "on",
                "sessionEvents": { "capture": capture, "bodies": bodies }
            })
        );
    }
}

/// A launch that records no traffic by design
/// (`SourcesDeclaration::recording_off`) declares `recording: off`, names
/// why in `offReason`, and its own events capture nothing.
#[test]
fn a_launch_with_recording_off_declares_why_and_captures_nothing() {
    for reason in [OFF_MONITORING_DISABLED, OFF_CAPTURE_NOT_REQUESTED] {
        let declared = SourcesDeclaration::recording_off(reason);
        assert_eq!(
            serde_json::to_value(&declared).expect("serialize"),
            json!({
                "schema": 1,
                "recording": "off",
                "offReason": reason,
                "sessionEvents": { "capture": "none", "bodies": false }
            })
        );
    }
}

/// Kills `replace is_valid_capture_session_id -> bool with false`.
#[test]
fn a_capture_session_id_the_proxy_issues_is_accepted() {
    // The proxy issues UUIDs.
    assert!(is_valid_capture_session_id(
        "3f2504e0-4f89-11d3-9a0c-0305e82c3301"
    ));
    assert!(is_valid_capture_session_id("A"));
    assert!(is_valid_capture_session_id("0"));
    assert!(is_valid_capture_session_id("-"));
}

#[test]
fn a_capture_session_id_is_at_most_64_characters_long() {
    assert_eq!(MAX_CAPTURE_SESSION_ID_LEN, 64);
    assert!(is_valid_capture_session_id(&"a".repeat(64)));
    assert!(!is_valid_capture_session_id(&"a".repeat(65)));
    assert!(!is_valid_capture_session_id(""));
}

#[test]
fn a_capture_session_id_with_anything_but_letters_digits_and_dashes_is_ignored() {
    for bad in [
        "../etc/passwd",
        "a/b",
        "a b",
        "a_b",
        "a.b",
        "a?b",
        "a%2Fb",
        "id\n",
        "\u{e9}t\u{e9}",
    ] {
        assert!(!is_valid_capture_session_id(bad), "{bad:?}");
    }
}
