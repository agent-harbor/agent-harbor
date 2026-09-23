// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: the control messages that open an attach stream.
//!
//! These ride the enrollment channel beside `OpenTunnel`, and are told apart
//! from it by the first message on the stream rather than by a port or a
//! stream-id convention. That makes their wire shape the contract between the
//! server that opens the stream and the executor that serves it.

use ah_connectivity::control_messages::{
    AttachErr, AttachOk, AttachSessionTerminal, ControlMessage,
};

fn attach() -> AttachSessionTerminal {
    AttachSessionTerminal {
        session_id: "01J000000000000000000000".to_string(),
        execution_id: None,
        mode: "rw".to_string(),
        backlog: None,
        cols: 120,
        rows: 40,
        connection_epoch: Some(7),
    }
}

/// The attach request round-trips, and its optional fields stay optional.
#[test]
fn attach_request_round_trips_over_the_control_channel() {
    let message = ControlMessage::AttachSessionTerminal(attach());
    let encoded = serde_json::to_string(&message).expect("serialize");

    // Absent optionals are omitted rather than sent as null, so an executor
    // reading with `#[serde(default)]` sees the default rather than a null it
    // has to special-case.
    assert!(
        !encoded.contains("executionId"),
        "an unset execution id is omitted: {encoded}"
    );
    assert!(
        !encoded.contains("backlog"),
        "an unset backlog is omitted: {encoded}"
    );

    let decoded: ControlMessage = serde_json::from_str(&encoded).expect("deserialize");
    match decoded {
        ControlMessage::AttachSessionTerminal(request) => assert_eq!(request, attach()),
        other => panic!("wrong variant: {other:?}"),
    }
}

/// The connection epoch survives the round trip in both directions.
#[test]
fn the_connection_epoch_is_carried_both_ways() {
    // The epoch is what fences a superseded transport: a reconnect that raced
    // an in-flight attach must not have its output mixed into the new one, and
    // that only works if the executor echoes back what it was given.
    let request = attach();
    let ok = AttachOk {
        execution_id: "exec-1".to_string(),
        cols: 80,
        rows: 24,
        connection_epoch: request.connection_epoch,
    };
    let encoded = serde_json::to_string(&ControlMessage::AttachOk(ok.clone())).expect("serialize");
    let decoded: ControlMessage = serde_json::from_str(&encoded).expect("deserialize");
    match decoded {
        ControlMessage::AttachOk(answer) => {
            assert_eq!(answer.connection_epoch, Some(7), "the epoch must be echoed");
            // The answer carries the NEGOTIATED size, which may differ from
            // what the client asked for — it is sized to the smallest
            // attachment, not to the newest.
            assert_ne!(
                (answer.cols, answer.rows),
                (request.cols, request.rows),
                "this fixture deliberately negotiates a different size"
            );
        }
        other => panic!("wrong variant: {other:?}"),
    }
}

/// A refusal carries the documented code.
#[test]
fn attach_refusals_use_the_documented_codes() {
    for code in ["session_not_found", "no_live_execution", "already_terminal"] {
        let err = AttachErr {
            code: code.to_string(),
            message: Some("because".to_string()),
        };
        let encoded = serde_json::to_string(&ControlMessage::AttachErr(err)).expect("serialize");
        let decoded: ControlMessage = serde_json::from_str(&encoded).expect("deserialize");
        match decoded {
            ControlMessage::AttachErr(answer) => assert_eq!(answer.code, code),
            other => panic!("wrong variant: {other:?}"),
        }
    }
}

/// Attach messages do not carry a tenant, and validate against any.
#[test]
fn attach_messages_are_tenant_bound_by_the_connection_not_by_a_field() {
    let message = ControlMessage::AttachSessionTerminal(attach());

    // No org_id, exactly as the tunnel messages carry none: the tenant was
    // bound when the connection was established, and re-deriving it from a
    // field the peer supplies would weaken that rather than strengthen it.
    assert_eq!(message.org_id(), None);
    assert!(message.validate_tenant("acme").is_ok());
    assert!(message.validate_tenant("globex").is_ok());
}
