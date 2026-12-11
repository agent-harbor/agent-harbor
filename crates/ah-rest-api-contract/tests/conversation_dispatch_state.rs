// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spelling of a conversation dispatch's state. The server stores a
//! dispatch's state as text (`ConversationDispatchState::as_str`) and reads it
//! back with `parse`, while the API carries it as JSON (`state` of
//! `GET /api/v1/conversation-dispatches`); a row written by one must read
//! back as the same state through the other.
//!
//! No test doubles: the state is plain data.

use ah_rest_api_contract::ConversationDispatchState as State;

const ALL: [(State, &str); 8] = [
    (State::Launching, "launching"),
    (State::Running, "running"),
    (State::Refused, "refused"),
    (State::Ready, "ready"),
    (State::Draft, "draft"),
    (State::Approved, "approved"),
    (State::Rejected, "rejected"),
    (State::Delivered, "delivered"),
];

#[test]
fn the_stored_spelling_is_the_wire_spelling_and_parses_back() {
    for (state, spelling) in ALL {
        assert_eq!(state.as_str(), spelling);
        assert_eq!(
            serde_json::to_value(state).expect("a state serializes"),
            serde_json::Value::String(spelling.to_string()),
            "the stored and the wire spelling of {state:?} agree"
        );
        assert_eq!(State::parse(spelling), Some(state));
    }
}

#[test]
fn an_unknown_stored_spelling_parses_to_no_state() {
    for unknown in ["", "Running", "in-flight", "deliver"] {
        assert_eq!(State::parse(unknown), None, "{unknown:?}");
    }
}

#[test]
fn only_a_delivered_or_rejected_dispatch_is_settled() {
    for (state, _) in ALL {
        assert_eq!(
            state.is_settled(),
            matches!(state, State::Delivered | State::Rejected),
            "{state:?}"
        );
    }
}
