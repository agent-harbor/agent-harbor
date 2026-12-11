// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-AREQ3: a turn that ends on an expired login waits on the operator with
//! the reason `login_expired` (`specs/Session-Activity-States.md`
//! § An expired login).
//!
//! The detector is read on the line Claude Code 2.1.322 really wrote: the
//! fixture is a home-pc transcript line of 2026-12-08, one of the four
//! sessions that ended their turns on it and were reported as idle. The
//! proxy's signal is the `Signal::LoginRejected` the recorder applies for a
//! provider `401` the proxy passed on to the agent.
//!
//! No mocks: a real `ClaudeTaskLedger`, `ActivityTracker` and
//! `StatePublisher`, fed the lines and signals the recorder applies.

use ah_agent_activity::{
    ActivityTracker, ClaudeTaskLedger, ParkKind, SessionState, Signal, StatePublisher, StateSource,
    ledger_projection, session_state,
};
use serde_json::{Value, json};

/// Claude Code 2.1.322's line for an expired login, verbatim (home-pc,
/// 2026-12-08T17:44:16Z): a `<synthetic>` assistant message with
/// `isApiErrorMessage: true` and `error: "authentication_failed"`.
const LOGIN_EXPIRED_LINE: &str =
    include_str!("fixtures/transcripts/claude-2.1.322-login-expired.jsonl");

/// When the fixture's line was written (its `timestamp`).
const EXPIRED_AT: u64 = 1_796_751_856_213;

fn claude_tracker() -> ActivityTracker {
    ActivityTracker::new(ClaudeTaskLedger::observability())
}

/// The fixture as a JSON value, with one field replaced or removed.
fn fixture_with(field: &str, value: Option<Value>) -> Value {
    let mut line: Value = serde_json::from_str(LOGIN_EXPIRED_LINE.trim()).unwrap();
    let object = line.as_object_mut().unwrap();
    match value {
        Some(value) => object.insert(field.to_owned(), value),
        None => object.remove(field),
    };
    line
}

/// A turn started by the operator's prompt, then the given transcript line.
fn turn_ending_on(line: &Value) -> ActivityTracker {
    let mut ledger = ClaudeTaskLedger::default();
    let mut tracker = claude_tracker();
    tracker.apply(Signal::Tick {
        now_ms: EXPIRED_AT - 60_000,
    });
    tracker.apply(Signal::TurnStarted);
    for signal in ledger.raw_line_signals(&line.to_string(), EXPIRED_AT) {
        tracker.apply(signal);
    }
    tracker
}

#[test]
fn the_real_expired_login_line_parks_as_login_expired() {
    let mut ledger = ClaudeTaskLedger::default();
    let signals = ledger.raw_line_signals(LOGIN_EXPIRED_LINE.trim(), 0);
    assert_eq!(
        signals,
        vec![Signal::ParkedAt {
            kind: ParkKind::LoginExpired,
            at_ms: EXPIRED_AT,
        }],
        "Claude Code's authentication_failed line ends the turn on an expired login"
    );

    let line: Value = serde_json::from_str(LOGIN_EXPIRED_LINE.trim()).unwrap();
    let tracker = turn_ending_on(&line);
    assert!(tracker.login_expired());
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);
}

#[test]
fn the_detector_keys_on_the_error_field_not_the_wording() {
    // An older release's wording ("Not logged in · Please run /login") with
    // the same `error` is the same wait.
    let reworded = fixture_with(
        "message",
        Some(json!({"model": "<synthetic>", "role": "assistant",
                    "content": [{"type": "text", "text": "Not logged in · Please run /login"}]})),
    );
    assert!(turn_ending_on(&reworded).login_expired());

    // The wording alone, without the `error`, is not: it is an ordinary
    // API-error turn end.
    let unflagged = fixture_with("error", None);
    let tracker = turn_ending_on(&unflagged);
    assert!(!tracker.login_expired());
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);
}

#[test]
fn other_api_errors_are_ordinary_turn_ends() {
    for (error, text) in [
        ("rate_limit", "You've hit your session limit · resets 5pm"),
        ("server_error", "API Error: Connection lost mid-response."),
        // The organization refusal is a 403, not an expired login: it keeps
        // its own handling (§ The organization refusal).
        (
            "oauth_org_not_allowed",
            "Your organization has disabled Claude subscription access for Claude Code",
        ),
    ] {
        let mut line = fixture_with("error", Some(error.into()));
        line["message"]["content"] = json!([{"type": "text", "text": text}]);
        let mut ledger = ClaudeTaskLedger::default();
        assert_eq!(
            ledger.raw_line_signals(&line.to_string(), 0),
            vec![Signal::ParkedAt {
                kind: ParkKind::TurnEnded,
                at_ms: EXPIRED_AT,
            }],
            "{error}"
        );
        assert!(!turn_ending_on(&line).login_expired(), "{error}");
    }
}

#[test]
fn an_expired_login_waits_whatever_else_runs_and_outlives_the_agent() {
    let line: Value = serde_json::from_str(LOGIN_EXPIRED_LINE.trim()).unwrap();

    // Sub-agents still running would make a plain turn end
    // `waiting_on_background`; an expired login waits on the operator,
    // because nothing the agent resumes by itself can succeed without a login.
    let mut tracker = claude_tracker();
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::SubAgentStarted { id: "a1".into() });
    let mut ledger = ClaudeTaskLedger::default();
    for signal in ledger.raw_line_signals(&line.to_string(), EXPIRED_AT) {
        tracker.apply(signal);
    }
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);

    // The agent's exit does not end the wait (kind (a)).
    tracker.apply(Signal::AgentExited);
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);
}

#[test]
fn a_401_the_proxy_passed_on_makes_the_turn_end_a_login_expiry() {
    // An agent with no recognised message of its own: its turn ends with a
    // plain park, after the proxy passed the provider's 401 on to it.
    let mut tracker = claude_tracker();
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::LoginRejected { at_ms: 1_000 });
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 2_000,
    });
    assert!(tracker.login_expired());
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);
}

#[test]
fn a_401_the_agent_recovered_from_is_not_a_login_expiry() {
    // The agent re-read its login after the 401 and its next request
    // succeeded: its own output follows the rejection.
    let mut tracker = claude_tracker();
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::LoginRejected { at_ms: 1_000 });
    tracker.apply(Signal::TurnEvidence { at_ms: 1_500 });
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 2_000,
    });
    assert!(!tracker.login_expired());

    // A rejection in an earlier turn says nothing about a later one.
    let mut tracker = claude_tracker();
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::LoginRejected { at_ms: 1_000 });
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 2_000,
    });
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 4_000,
    });
    assert!(!tracker.login_expired());
}

#[test]
fn the_wait_is_published_at_once_with_its_reason_and_released_by_a_resume() {
    let line: Value = serde_json::from_str(LOGIN_EXPIRED_LINE.trim()).unwrap();
    let mut ledger = ClaudeTaskLedger::default();
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    publisher.observe(&tracker, EXPIRED_AT - 1_000);

    for signal in ledger.raw_line_signals(&line.to_string(), EXPIRED_AT) {
        tracker.apply(signal);
    }
    let update = publisher.observe(&tracker, EXPIRED_AT);
    let payload = update.payload.expect("the state changed");
    assert_eq!(payload["state"], "waiting_on_operator");
    assert_eq!(payload["reason"], "login_expired");
    // An expired login cannot resolve by itself, so it parks at once, as a
    // question does, without the turn end's quiet period.
    assert!(update.park);
    assert_eq!(update.park_kind, Some(ParkKind::LoginExpired));

    // Credential rotation resumes the session: its next turn releases the wait.
    tracker.apply(Signal::TurnStarted);
    let resumed = publisher.observe(&tracker, EXPIRED_AT + 30_000);
    assert_eq!(
        resumed.payload.expect("the state changed")["state"],
        "working"
    );
    assert!(resumed.resume);
    assert!(!tracker.login_expired());
}

#[test]
fn a_plain_turn_end_names_no_reason() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 1_000,
    });
    let update = publisher.observe(&tracker, 1_000);
    let payload = update.payload.unwrap();
    assert_eq!(payload["state"], "waiting_on_operator");
    assert!(payload.get("reason").is_none());
    assert!(!update.park, "a turn end still waits for the quiet period");
    assert_eq!(update.park_kind, None);
}

#[test]
fn the_projection_keeps_what_the_detector_reads() {
    let line: Value = serde_json::from_str(LOGIN_EXPIRED_LINE.trim()).unwrap();
    let projection = ledger_projection(&line).expect("an assistant line is projected");
    assert_eq!(projection["error"], "authentication_failed");
    let text = projection.to_string();
    assert!(
        !text.contains("Please run /login"),
        "the projection keeps no message text: {text}"
    );
    let mut rebuilt = ClaudeTaskLedger::default();
    assert_eq!(
        rebuilt.signals(&projection, false, 0),
        vec![Signal::ParkedAt {
            kind: ParkKind::LoginExpired,
            at_ms: EXPIRED_AT,
        }]
    );
}
