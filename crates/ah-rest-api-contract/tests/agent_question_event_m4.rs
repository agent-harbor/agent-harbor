// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation M4 verification: the recorded-`SessionEvent` wire
//! contract for the first-class blocking-question timeline event
//! [`SessionEvent::AgentQuestion`].
//!
//! Proves that the event carries the originating request id, the question kind,
//! the prompt, and the options; that both the JSON and SSZ encodings round-trip
//! losslessly; and that it reports its timestamp exactly like the other
//! `SessionEvent` variants.
//!
//! Spec: `specs/Agent-Question-Automation.md` §"Synchronous Blocking
//! Questions vs. Async Feedback Requests".

use ah_rest_api_contract::{SessionAgentQuestionKind, SessionAgentQuestionOption, SessionEvent};
use ssz::{Decode, Encode};

fn bytes_to_string(value: &serde_json::Value) -> String {
    if let Some(value) = value.as_str() {
        return value.to_string();
    }
    let arr = value.as_array().expect("expected string or byte array");
    let bytes: Vec<u8> = arr.iter().map(|v| v.as_u64().expect("byte") as u8).collect();
    String::from_utf8(bytes).expect("utf8")
}

/// test_session_event_agent_question_contract_roundtrip
///
/// `SessionEvent::AgentQuestion` serializes/deserializes with request id, kind,
/// prompt, and options, and reports its timestamp like the other `SessionEvent`
/// variants — asserted for every question kind, across both the JSON (SSE) and
/// SSZ (IPC) encodings.
#[test]
fn test_session_event_agent_question_contract_roundtrip() {
    let options = vec![
        SessionAgentQuestionOption {
            id: Some("opt-a".to_string()),
            label: "Use Postgres".to_string(),
            description: Some("Relational store".to_string()),
            preview: None,
            recommended: Some(true),
            permission: None,
        },
        SessionAgentQuestionOption {
            id: Some("opt-b".to_string()),
            label: "Use SQLite".to_string(),
            description: None,
            preview: None,
            recommended: None,
            permission: None,
        },
    ];

    let cases = [
        (
            SessionAgentQuestionKind::FreeForm,
            "free_form",
            "What should the module be named?",
            Vec::new(),
        ),
        (
            SessionAgentQuestionKind::SingleChoice,
            "single_choice",
            "Which database?",
            options.clone(),
        ),
        (
            SessionAgentQuestionKind::MultiChoice,
            "multi_choice",
            "Which features to enable?",
            options.clone(),
        ),
        (
            SessionAgentQuestionKind::Confirmation,
            "confirmation",
            "Delete scratch.tmp?",
            Vec::new(),
        ),
    ];

    for (idx, (kind, kind_tag, prompt, opts)) in cases.into_iter().enumerate() {
        let ts = 1_700_000_000 + idx as u64;
        let event = SessionEvent::agent_question("feedback-req-42", kind, prompt, &opts, ts);

        // Reports its timestamp like every other variant.
        assert_eq!(
            event.timestamp(),
            ts,
            "timestamp accessor mismatch for {kind_tag}"
        );

        let json = serde_json::to_value(&event).expect("serialize agent_question event");
        assert_eq!(json["type"], "agent_question", "SSE envelope type mismatch");
        assert_eq!(json["kind"], kind_tag, "kind tag mismatch");
        assert_eq!(bytes_to_string(&json["request"]), "feedback-req-42");
        assert_eq!(bytes_to_string(&json["prompt"]), prompt);
        // Options render as a JSON array (not a string) on the wire.
        let options_arr = json["options"].as_array().expect("options is an array");
        assert_eq!(
            options_arr.len(),
            opts.len(),
            "options count mismatch for {kind_tag}"
        );
        if !opts.is_empty() {
            assert_eq!(options_arr[0]["label"], opts[0].label);
            assert_eq!(options_arr[0]["id"], opts[0].id.clone().unwrap());
        }

        // JSON round-trip: SSE consumers reconstruct the exact same payload.
        let roundtripped: SessionEvent =
            serde_json::from_value(json).expect("json roundtrip agent_question event");
        assert_eq!(
            event, roundtripped,
            "json round-trip mismatch for {kind_tag}"
        );

        // SSZ round-trip: the IPC channel encodes SessionEvent via SSZ.
        let ssz_bytes = event.as_ssz_bytes();
        let ssz_roundtripped =
            SessionEvent::from_ssz_bytes(&ssz_bytes).expect("ssz roundtrip agent_question event");
        assert_eq!(
            event, ssz_roundtripped,
            "ssz round-trip mismatch for {kind_tag}"
        );

        // The decoded payload exposes the structured pieces.
        match ssz_roundtripped {
            SessionEvent::AgentQuestion(ev) => {
                assert_eq!(ev.kind, kind);
                assert_eq!(String::from_utf8(ev.prompt).unwrap(), prompt);
                let decoded_opts: Vec<SessionAgentQuestionOption> =
                    serde_json::from_slice(&ev.options_json).expect("decode options json");
                assert_eq!(decoded_opts, opts);
            }
            other => panic!("expected AgentQuestion, got {other:?}"),
        }
    }
}
