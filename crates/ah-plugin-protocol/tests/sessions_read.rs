// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `sessions.read` capability on the wire (protocol 1.3,
//! `specs/Plugin-Framework.md` § Host Capabilities, "Sessions read"; operator
//! decision of 2026-11-22, PMON-M3): the `sessions/query` and
//! `sessions/result` goldens round-trip through their typed params with
//! unknown fields kept, the refusal builder names its code, a status filter
//! must be a status word, and the grant is its own manifest declaration,
//! prompted for at install and never implied by `data.read`.

mod common;

use ah_plugin_protocol::marketplace::requested_capabilities;
use ah_plugin_protocol::messages::{
    Message, SESSIONS_ERROR_NOT_GRANTED, SESSIONS_ERROR_SHARED_TIER, SESSIONS_QUERY_METHOD,
    SESSIONS_RESULT_METHOD, SessionsQueryParams, SessionsResultParams, is_status_word,
};
use serde_json::json;

#[test]
fn sessions_query_and_result_goldens_round_trip() {
    let golden = common::load_golden("sessions_query");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, SESSIONS_QUERY_METHOD);
    let query: SessionsQueryParams = msg.params_as().unwrap();
    assert_eq!(query.plugin, "promotion-monitor");
    assert_eq!(query.status.as_deref(), Some("running"));
    assert!(query.extra.is_empty(), "every golden field is typed");
    assert_eq!(
        serde_json::to_value(Message::notification(SESSIONS_QUERY_METHOD, &query)).unwrap(),
        golden
    );

    let golden = common::load_golden("sessions_result");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, SESSIONS_RESULT_METHOD);
    let result: SessionsResultParams = msg.params_as().unwrap();
    assert_eq!(
        result.request_id, query.request_id,
        "the reply echoes the query"
    );
    let sessions = result.sessions.as_ref().expect("an answer carries sessions");
    assert_eq!(sessions.len(), 2);
    assert_eq!(
        sessions[0].id, "25afcec4-3b1e-4d6a-9c2f-7e0d1a2b3c4d",
        "full ids"
    );
    assert!(sessions[0].awaiting_input);
    assert_eq!(sessions[0].host.as_deref(), Some("high-mem-server"));
    assert_eq!(sessions[1].description, None);
    assert!(result.error.is_none() && !result.truncated);
    assert!(
        sessions.iter().all(|s| s.extra.is_empty()),
        "every golden field is typed"
    );
    assert_eq!(
        serde_json::to_value(Message::notification(SESSIONS_RESULT_METHOD, &result)).unwrap(),
        golden
    );

    let golden = common::load_golden("sessions_result_refused");
    let refused: SessionsResultParams = serde_json::from_value(golden["params"].clone()).unwrap();
    assert!(refused.sessions.is_none());
    assert_eq!(
        refused.error.as_ref().map(|e| e.code.as_str()),
        Some(SESSIONS_ERROR_NOT_GRANTED)
    );
    assert_eq!(serde_json::to_value(&refused).unwrap(), golden["params"]);
}

#[test]
fn a_newer_minors_fields_are_kept() {
    let mut newer = common::load_golden("sessions_result")["params"].clone();
    newer["cursor"] = json!("next-page");
    newer["sessions"][0]["labels"] = json!({ "campaign": "ct-core" });
    let result: SessionsResultParams = serde_json::from_value(newer.clone()).unwrap();
    assert_eq!(result.extra.get("cursor"), Some(&json!("next-page")));
    assert_eq!(serde_json::to_value(&result).unwrap(), newer);

    let mut query = common::load_golden("sessions_query")["params"].clone();
    query["labels"] = json!(["campaign"]);
    let parsed: SessionsQueryParams = serde_json::from_value(query.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), query);
}

#[test]
fn the_refusal_names_its_code_and_echoes_the_query() {
    let refused = SessionsResultParams::refused(
        "p:t1:3",
        "p",
        SESSIONS_ERROR_SHARED_TIER,
        "a shared-tier execution has no tenant",
    );
    let v = serde_json::to_value(&refused).unwrap();
    assert_eq!(
        v,
        json!({
            "requestId": "p:t1:3",
            "plugin": "p",
            "error": { "code": "shared-tier", "message": "a shared-tier execution has no tenant" },
        }),
        "no sessions key, no truncated flag on a refusal"
    );
}

#[test]
fn a_status_filter_is_a_status_word() {
    for ok in ["running", "completed", "awaiting_input", "queued-1"] {
        assert!(is_status_word(ok), "{ok}");
    }
    for bad in ["", "Running", "running; drop", "a b", "'", &"x".repeat(33)] {
        assert!(!is_status_word(bad), "{bad:?}");
    }
}

#[test]
fn install_prompts_for_sessions_read_on_its_own() {
    // Declared explicitly: prompted for as `sessions.read`.
    assert_eq!(
        requested_capabilities(&json!({ "network": ["api.github.com"], "sessions": ["read"] })),
        ["network:api.github.com", "sessions.read"]
    );
    // `data.read` does not bring it along.
    assert_eq!(
        requested_capabilities(&json!({ "data": ["read"] })),
        ["data.read"]
    );
}
