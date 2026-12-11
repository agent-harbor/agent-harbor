// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLD-M4 watcher's events and the derived-state facts they are built
//! from (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: events and
//! waiting states (CLD-M4)": "The watcher", "Events (CLD-AREQ4)", "Silent
//! sessions" and "Limit follow-up (CLD-AREQ11)"; § "States (CLD-AREQ2)":
//! rule 3 and the pending action).
//!
//! What a sink receives is pinned through the public API: a state change's
//! event is the spec's example JSON, and its summary names the change, the
//! pending request, the title and the URL; a running session is silent after
//! the default 30 minutes; a `waiting-limit` event carries its reset time or
//! says that it is unknown; a completed batch is one event at the pass's
//! time; the key that publishes a waiting session again is its pending
//! request; a `resetsAt` turns from seconds to milliseconds at 10^11; and the
//! derived state keeps an approval's tool input and recognises an attach
//! wording not captured yet.
//!
//! # Mocks
//!
//! None: [`derive_state`], [`state_key`], [`observe`] and the batch and
//! reset helpers are pure, and the clock is the `now_ms` the tests pass. The
//! inputs are hand-made sessions, events and observations in the shapes the
//! spec gives (its `cloud.waiting-approval` example of § Events), with
//! invented ids.

use ah_claude_cloud::api::{Event, Session};
use ah_claude_cloud::state::{
    CloudState, EventFacts, PendingAction, derive_state, is_repository_attach_approval,
};
use ah_claude_cloud::watch::{
    CloudEvent, DEFAULT_SILENT_AFTER_MS, KIND_BATCH_COMPLETE, KIND_SILENT, Observation,
    batch_complete_event, batch_completion, limit_reset_ms, observe, routes_to_attention,
    state_key, state_kind,
};
use serde_json::{Value, json};

// The session, batch, account, title and URL of the spec's example event
// (§ Events), and its `at_ms`.
const SESSION: &str = "cse_01AbC";
const BATCH: &str = "batch-2026-11-25-a";
const ACCOUNT: &str = "account@example.com";
const TITLE: &str = "Fix the flaky test";
const URL: &str = "https://claude.ai/code/cse_01AbC";
const NOW: i64 = 1_795_600_000_000;
const MIN: i64 = 60_000;

/// An observation of [`SESSION`] in `state`, with its record's batch,
/// account, title and URL.
fn observed(state: CloudState) -> Observation {
    Observation {
        session_id: SESSION.to_owned(),
        state: Some(state),
        batch_id: Some(BATCH.to_owned()),
        account: Some(ACCOUNT.to_owned()),
        title: Some(TITLE.to_owned()),
        url: Some(URL.to_owned()),
        ..Observation::default()
    }
}

/// A session as the API answers it.
fn session_of(value: Value) -> Session {
    serde_json::from_value(value).expect("a session")
}

/// Events as the API answers them.
fn events_of(value: Value) -> Vec<Event> {
    serde_json::from_value(value).expect("events")
}

/// The pending action [`derive_state`] gives `session` with `events` read.
fn pending_of(session: &Session, events: &[Event]) -> PendingAction {
    derive_state(session, &EventFacts::from_events(events))
        .pending_action
        .expect("a pending approval")
}

/// A change to `waiting-approval` is one `cloud.waiting-approval` event, and
/// its JSON is the spec's example (§ Events, without the `seq` the event log
/// assigns): the session, batch and account, `from` and `to`, the record's
/// state detail, the pending request, the title and the URL. Its summary
/// (`AH_CLOUD_EVENT_SUMMARY`) names the change, the pending request, the
/// title and the URL.
#[test]
fn a_state_change_event_is_the_spec_example_and_its_summary_names_it() {
    let (row, events) = observe(
        None,
        &observed(CloudState::Running),
        DEFAULT_SILENT_AFTER_MS,
        NOW - 10 * MIN,
    );
    assert!(events.is_empty(), "{events:?}");
    let waiting = Observation {
        key: "request:req_01".to_owned(),
        detail: "Bash: cargo test -p demo".to_owned(),
        pending_action: Some(PendingAction {
            tool_name: Some("Bash".to_owned()),
            request_id: Some("req_01".to_owned()),
            command: Some("cargo test -p demo".to_owned()),
            ..PendingAction::default()
        }),
        ..observed(CloudState::WaitingApproval)
    };
    let (_, events) = observe(Some(&row), &waiting, DEFAULT_SILENT_AFTER_MS, NOW);
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(
        serde_json::to_value(event).expect("the event JSON"),
        json!({
            "kind": "cloud.waiting-approval",
            "at_ms": NOW,
            "session_id": "cse_01AbC",
            "batch_id": "batch-2026-11-25-a",
            "account": "account@example.com",
            "from": "running",
            "to": "waiting-approval",
            "detail": "Bash: cargo test -p demo",
            "pending_action": {
                "tool_name": "Bash",
                "request_id": "req_01",
                "command": "cargo test -p demo"
            },
            "title": "Fix the flaky test",
            "url": "https://claude.ai/code/cse_01AbC"
        })
    );
    assert_eq!(
        event.summary(),
        "running -> waiting-approval; pending Bash: cargo test -p demo; \
         \"Fix the flaky test\"; https://claude.ai/code/cse_01AbC"
    );
}

/// A state change without a pending request is summarized by its detail, and
/// an empty title or URL is left out of the summary.
#[test]
fn an_empty_title_or_url_is_left_out_of_the_summary() {
    let idle = CloudEvent {
        kind: state_kind(CloudState::Idle),
        at_ms: NOW,
        session_id: Some(SESSION.to_owned()),
        from: Some(CloudState::Running),
        to: Some(CloudState::Idle),
        detail: "need_input".to_owned(),
        title: Some(String::new()),
        url: Some(String::new()),
        ..CloudEvent::default()
    };
    assert_eq!(idle.summary(), "running -> idle; need_input");
}

/// A running session is `cloud.silent` once it has shown no new event for
/// the default `silent-after` of 30 minutes, counted from the later of its
/// `last_event_at` and the moment the watcher first saw it running (spec
/// § Silent sessions). The event names the session, its batch and account,
/// how long it has been silent and its `connection_status`.
#[test]
fn a_running_session_is_silent_after_the_default_thirty_minutes() {
    let running = Observation {
        last_event_at_ms: Some(NOW - 5 * MIN),
        connection_status: Some("disconnected".to_owned()),
        ..observed(CloudState::Running)
    };
    // First seen running: recorded, nothing published.
    let (row, events) = observe(None, &running, DEFAULT_SILENT_AFTER_MS, NOW);
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(row.running_seen_ms, Some(NOW));
    // One millisecond short of 30 minutes since the watcher first saw it.
    let (row, events) = observe(
        Some(&row),
        &running,
        DEFAULT_SILENT_AFTER_MS,
        NOW + 30 * MIN - 1,
    );
    assert!(events.is_empty(), "{events:?}");
    assert!(!row.silent_published);
    // 30 minutes: silent.
    let (row, events) = observe(
        Some(&row),
        &running,
        DEFAULT_SILENT_AFTER_MS,
        NOW + 30 * MIN,
    );
    assert_eq!(events.len(), 1, "{events:?}");
    let silent = &events[0];
    assert_eq!(silent.kind, KIND_SILENT);
    assert_eq!(silent.at_ms, NOW + 30 * MIN);
    assert_eq!(silent.session_id.as_deref(), Some(SESSION));
    assert_eq!(silent.batch_id.as_deref(), Some(BATCH));
    assert_eq!(silent.account.as_deref(), Some(ACCOUNT));
    assert_eq!((silent.from, silent.to), (None, Some(CloudState::Running)));
    assert_eq!(
        silent.detail,
        "no new event for 30 min; connection_status disconnected"
    );
    assert_eq!(
        silent.summary(),
        "now running; no new event for 30 min; connection_status disconnected; \
         \"Fix the flaky test\"; https://claude.ai/code/cse_01AbC"
    );
    assert!(row.silent_published);
}

/// A session at its limit: an idle worker whose reading is `rejected` is
/// `waiting-limit` (rule 7), its reset time is the `resetsAt` of the window
/// `rateLimitType` names, in seconds (spec § Limit follow-up), and the
/// watcher's `cloud.waiting-limit` event carries that time with the record's
/// state detail. Without a reset time the detail adds that the reset time is
/// unknown ("No reset time"). A record whose batch is empty has no batch.
#[test]
fn a_waiting_limit_event_carries_the_reset_time_or_says_it_is_unknown() {
    let info = json!({
        "status": "rejected",
        "rateLimitType": "seven_day",
        "unifiedWindows": {
            "five_hour": {"status": "allowed", "resetsAt": 1_795_610_000, "utilization": 0.4},
            "seven_day": {"status": "rejected", "resetsAt": 1_795_700_000, "utilization": 1.0}
        }
    });
    let limited = session_of(json!({
        "id": SESSION, "status": "active", "worker_status": "idle",
        "external_metadata": {"rate_limit_info": info}
    }));
    let derived = derive_state(&limited, &EventFacts::default());
    assert_eq!((derived.state, derived.rule), (CloudState::WaitingLimit, 7));
    let reset = limit_reset_ms(&info);
    assert_eq!(reset, Some(1_795_700_000_000));

    let waiting = Observation {
        detail: "seven_day".to_owned(),
        resets_at_ms: reset,
        batch_id: Some(String::new()),
        ..observed(derived.state)
    };
    let (_, events) = observe(None, &waiting, DEFAULT_SILENT_AFTER_MS, NOW);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].kind, "cloud.waiting-limit");
    assert_eq!(events[0].resets_at_ms, Some(1_795_700_000_000));
    assert_eq!(events[0].detail, "seven_day");
    assert_eq!(events[0].batch_id, None);

    let unknown = Observation {
        resets_at_ms: None,
        ..waiting
    };
    let (_, events) = observe(None, &unknown, DEFAULT_SILENT_AFTER_MS, NOW);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].resets_at_ms, None);
    assert_eq!(events[0].detail, "seven_day; reset time unknown");
}

/// The key that makes a waiting session publish again is, for
/// `waiting-approval` and `waiting-github`, the pending request's id, else
/// its tool and command, else its tool; every other state has none, even
/// with a pending action on record (spec § Events: "the key of those states
/// is the request id, else the tool and command").
#[test]
fn the_key_of_an_approval_is_its_request_else_its_tool_and_command() {
    let key_of = |session: Value, events: Value| {
        let derived = derive_state(
            &session_of(session),
            &EventFacts::from_events(&events_of(events)),
        );
        (derived.state, state_key(&derived))
    };
    let requires_action = |details: Value| {
        json!({
            "id": SESSION, "status": "active", "worker_status": "requires_action",
            "external_metadata": {"pending_action": details}
        })
    };

    assert_eq!(
        key_of(
            requires_action(json!({"tool_name": "Bash", "request_id": "req_01"})),
            json!([])
        ),
        (CloudState::WaitingApproval, "request:req_01".to_owned())
    );
    assert_eq!(
        key_of(
            requires_action(
                json!({"tool_name": "mcp__claude-code-remote__add_repo", "request_id": "req_02"})
            ),
            json!([])
        ),
        (CloudState::WaitingGithub, "request:req_02".to_owned())
    );
    // A request known only from the events, without a request id.
    assert_eq!(
        key_of(
            json!({"id": SESSION, "status": "active", "worker_status": "idle",
                   "status_bucket": "blocked"}),
            json!([{"sequence_num": 3, "payload": {
                "type": "control_request",
                "request": {"subtype": "can_use_tool", "tool_name": "Bash",
                            "input": {"command": "cargo test"}}}}])
        ),
        (CloudState::WaitingApproval, "Bash: cargo test".to_owned())
    );
    // An empty request id is no id; a tool without a command is its name.
    assert_eq!(
        key_of(
            requires_action(json!({"tool_name": "Edit", "request_id": ""})),
            json!([])
        ),
        (CloudState::WaitingApproval, "Edit".to_owned())
    );
    // Waiting without any pending details: no key.
    assert_eq!(
        key_of(
            json!({"id": SESSION, "status": "active", "worker_status": "requires_action"}),
            json!([])
        ),
        (CloudState::WaitingApproval, String::new())
    );
    // A running session has no key, whatever its record names.
    assert_eq!(
        key_of(
            json!({"id": SESSION, "status": "active", "worker_status": "running",
                   "external_metadata": {"pending_action":
                       {"tool_name": "Bash", "request_id": "req_03"}}}),
            json!([])
        ),
        (CloudState::Running, String::new())
    );
}

/// A batch whose every member is `finished`, `archived` or `failed` is one
/// `cloud.batch-complete` event at the pass's time, naming the batch and
/// counting its members per state in its facts and detail; fleet-attention
/// receives it (spec § Events).
#[test]
fn a_completed_batch_is_one_event_at_the_pass_time() {
    let counts = batch_completion(&[
        CloudState::Finished,
        CloudState::Failed,
        CloudState::Finished,
    ])
    .expect("every member is over");
    let event = batch_complete_event(BATCH, counts, NOW);
    assert_eq!(event.kind, KIND_BATCH_COMPLETE);
    assert_eq!(event.at_ms, NOW);
    assert_eq!(event.batch_id.as_deref(), Some(BATCH));
    assert_eq!(event.session_id, None);
    assert_eq!(
        event.facts,
        json!({"members": 3, "states": {"finished": 2, "failed": 1}})
    );
    assert!(event.detail.starts_with("3 sessions: "), "{}", event.detail);
    for count in ["2 finished", "1 failed"] {
        assert!(event.detail.contains(count), "{}", event.detail);
    }
    assert!(routes_to_attention(&event.kind));
}

/// A `resetsAt` below 10^11 is epoch seconds and one at or above it epoch
/// milliseconds, as a number or a digit string; zero or a negative value is
/// no reset time (spec § Limit follow-up).
#[test]
fn a_reset_time_below_ten_to_the_eleven_is_seconds_and_from_it_milliseconds() {
    let reset =
        |resets_at: Value| limit_reset_ms(&json!({"status": "rejected", "resetsAt": resets_at}));
    assert_eq!(reset(json!(99_999_999_999_i64)), Some(99_999_999_999_000));
    assert_eq!(reset(json!(100_000_000_000_i64)), Some(100_000_000_000));
    assert_eq!(reset(json!("100000000000")), Some(100_000_000_000));
    assert_eq!(reset(json!(" 1795700000 ")), Some(1_795_700_000_000));
    assert_eq!(reset(json!(0)), None);
    assert_eq!(reset(json!(-1)), None);
}

/// Rule 3 for an attach wording not captured yet: an approval whose request
/// text mentions attaching a repository is the repository-attach approval,
/// so the session is `waiting-github`; the same tool asking for something
/// else is an ordinary `waiting-approval` (spec § States, rule 3: "A wording
/// not captured yet still counts as repository-attach when its tool name or
/// request text mentions attaching a repository or push access").
#[test]
fn an_approval_text_about_attaching_a_repository_is_waiting_github() {
    let waiting = |description: &str| {
        derive_state(
            &session_of(json!({
                "id": SESSION, "status": "active", "worker_status": "requires_action",
                "requires_action_details": {
                    "tool_name": "RequestAccess",
                    "request_id": "req_09",
                    "description": description
                }
            })),
            &EventFacts::default(),
        )
    };
    let attach = waiting("Attach the repository example-org/demo-repo to this session");
    assert_eq!((attach.state, attach.rule), (CloudState::WaitingGithub, 3));
    let pending = attach.pending_action.expect("the pending approval");
    assert_eq!(pending.request_id.as_deref(), Some("req_09"));
    assert!(is_repository_attach_approval(&pending));

    let other = waiting("Read the repository README");
    assert_eq!((other.state, other.rule), (CloudState::WaitingApproval, 4));
}

/// The pending action keeps the tool's input as the request gives it, the
/// input `ah cloud approve` echoes as `updatedInput` (spec § States, the
/// pending action; § Approvals): from the session's details when they hold
/// one, else from the pending `control_request` of the same request. A
/// `null` input is no input.
#[test]
fn the_pending_action_keeps_the_tool_input_for_the_answer() {
    let input = json!({"file_path": "src/lib.rs", "old_string": "a", "new_string": "b"});
    let requires_action = |details: Value| {
        session_of(json!({
            "id": SESSION, "status": "active", "worker_status": "requires_action",
            "external_metadata": {"pending_action": details}
        }))
    };

    let in_details =
        requires_action(json!({"tool_name": "Edit", "request_id": "req_e1", "input": input}));
    assert_eq!(pending_of(&in_details, &[]).input, Some(input.clone()));

    // A null input in the details: the same request's control_request has it.
    let null_input =
        requires_action(json!({"tool_name": "Edit", "request_id": "req_e2", "input": null}));
    let request = events_of(json!([{"sequence_num": 4, "payload": {
        "type": "control_request", "request_id": "req_e2",
        "request": {"subtype": "can_use_tool", "tool_name": "Edit", "input": input}}}]));
    assert_eq!(pending_of(&null_input, &request).input, Some(input));
    // Null, and no request read: no input.
    assert_eq!(pending_of(&null_input, &[]).input, None);
}
