// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A plugin's intent request on the wire (protocol 1.5, `specs/Intents.md` §
//! Capabilities, "Using", D5): the `intent/run` and `intent/result` goldens
//! round-trip through their typed params with nothing left untyped, the
//! builders produce the answer and the refusal the goldens show, and the
//! `intent` slot action carries its URL.
//!
//! No mocks: the goldens are the frozen wire packets.

mod common;

use ah_plugin_protocol::messages::{
    INTENT_ERROR_NOT_GRANTED, INTENT_RESULT_METHOD, INTENT_RUN_METHOD, IntentResultParams,
    IntentRunParams, Message, SlotUpsertParams,
};

#[test]
fn intent_run_and_result_goldens_round_trip() {
    let golden = common::load_golden("intent_run");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, INTENT_RUN_METHOD);
    let run: IntentRunParams = msg.params_as().unwrap();
    assert_eq!(run.plugin, "ci-status");
    assert_eq!(run.url, "agent-harbor://session/01JDX7Q3ABCDEF/popup/cost");
    assert_eq!(
        run.viewer.as_deref(),
        Some("v-3f9c2a7e51b04d6c8a1e0b7d2c4f6a90")
    );
    assert!(run.extra.is_empty(), "every golden field is typed");
    assert_eq!(
        serde_json::to_value(Message::notification(INTENT_RUN_METHOD, &run)).unwrap(),
        golden
    );

    let golden = common::load_golden("intent_result");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, INTENT_RESULT_METHOD);
    let result: IntentResultParams = msg.params_as().unwrap();
    assert_eq!(result, IntentResultParams::ran(&run));
    assert_eq!(
        serde_json::to_value(Message::notification(INTENT_RESULT_METHOD, &result)).unwrap(),
        golden
    );

    let golden = common::load_golden("intent_result_refused");
    let refused = IntentResultParams::refused(
        "ci-status:t1:2",
        "ci-status",
        INTENT_ERROR_NOT_GRANTED,
        "ci-status: not allowed to switch a session's account",
    );
    assert!(!refused.ok);
    assert_eq!(
        serde_json::to_value(Message::notification(INTENT_RESULT_METHOD, &refused)).unwrap(),
        golden
    );
}

#[test]
fn an_intent_slot_action_carries_its_url() {
    let golden = common::load_golden("slot_upsert_intent");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    let upsert: SlotUpsertParams = msg.params_as().unwrap();
    let action = upsert.action.as_ref().expect("an action");
    assert_eq!(action.kind, "intent");
    assert_eq!(
        action.url.as_deref(),
        Some("agent-harbor://session/01JDX7Q3ABCDEF/popup/cost")
    );
    assert!(
        action.extra.is_empty(),
        "url is typed, not an unknown field"
    );
    assert_eq!(
        serde_json::to_value(Message::notification("slot/upsert", &upsert)).unwrap(),
        golden
    );
}

/// A viewer takes an `intent` action only for an `agent-harbor://` URL of at
/// most 2048 bytes with no control character; any other is no action
/// (`specs/Intents.md` § A status row widget's `intent` action).
#[test]
fn an_intent_action_is_taken_only_for_an_agent_harbor_url() {
    use ah_plugin_protocol::messages::SlotAction;
    use ah_plugin_protocol::slot::StatusWidgetAction;
    let action = |url: Option<&str>| SlotAction {
        kind: "intent".to_string(),
        panel: None,
        command: None,
        href: None,
        url: url.map(str::to_string),
        extra: Default::default(),
    };
    let popup = "agent-harbor://session/01JDX7Q3ABCDEF/popup/cost";
    assert_eq!(
        StatusWidgetAction::from_wire(&action(Some(popup))),
        Some(StatusWidgetAction::Intent(popup.to_string()))
    );
    assert_eq!(
        StatusWidgetAction::from_wire(&action(Some("AGENT-HARBOR://account-limits"))),
        Some(StatusWidgetAction::Intent(
            "AGENT-HARBOR://account-limits".to_string()
        ))
    );
    for refused in [
        None,
        Some("https://example.com/"),
        Some("file:///etc/passwd"),
        Some("agent-harbor:/x"),
        Some("agent-harbor://task/abc\u{1b}[2Jdef"),
    ] {
        assert_eq!(
            StatusWidgetAction::from_wire(&action(refused)),
            None,
            "{refused:?}"
        );
    }
    let long = format!("agent-harbor://task/{}", "a".repeat(2048));
    assert_eq!(StatusWidgetAction::from_wire(&action(Some(&long))), None);
}
