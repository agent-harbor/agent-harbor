// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLD-AREQ2 state table (spec § States (CLD-AREQ2); milestone CLD-M2
//! test `state_mapping_table`) and the event helpers `status` uses.
//!
//! # Mocks
//!
//! None: [`derive_state`] is pure. Its inputs are the hand-made fixtures of
//! `tests/fixtures/session_states.json` (one case per table row, each
//! `unknown` cause and the paused variants) and an exhaustive grid of the
//! values the binary shows, plus unlisted ones.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use ah_claude_cloud::api::{Event, EventsPage, Session};
use ah_claude_cloud::state::{
    CloudState, EventFacts, RATE_LIMIT_STATUS_FIELD, UnknownCause, derive_state,
};
use common::fixture;
use serde_json::{Value, json};

fn events_of(case: &Value) -> Vec<Event> {
    case.get("events")
        .map(|e| serde_json::from_value(e.clone()).expect("events"))
        .unwrap_or_default()
}

#[test]
fn state_mapping_table() {
    let cases: Vec<Value> = serde_json::from_str(&fixture("session_states.json")).unwrap();
    let mut states_of_rule: BTreeMap<u8, BTreeSet<&'static str>> = BTreeMap::new();
    let mut causes = BTreeSet::new();
    let mut paused_rules = BTreeSet::new();

    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let session: Session = serde_json::from_value(case["session"].clone()).unwrap();
        let facts = EventFacts::from_events(&events_of(case));
        let derived = derive_state(&session, &facts);

        let want_state: CloudState = serde_json::from_value(case["state"].clone()).unwrap();
        let want_rule = u8::try_from(case["rule"].as_u64().unwrap()).unwrap();
        assert_eq!(derived.state, want_state, "{name}: state");
        assert_eq!(derived.rule, want_rule, "{name}: rule");
        assert_eq!(
            CloudState::of_rule(derived.rule),
            Some(derived.state),
            "{name}"
        );
        assert_eq!(derive_state(&session, &facts), derived, "{name}: pure");

        // Unknown, and only unknown, carries its cause.
        match case.get("unknown_cause") {
            Some(cause) => {
                let want: UnknownCause = serde_json::from_value(cause.clone()).unwrap();
                assert_eq!(derived.unknown_cause.as_ref(), Some(&want), "{name}: cause");
                causes.insert(want.field);
            }
            None => assert_eq!(derived.unknown_cause, None, "{name}: no cause"),
        }
        assert_eq!(
            derived.state == CloudState::Unknown,
            derived.unknown_cause.is_some()
        );

        if let Some(want) = case.get("pending_action") {
            let got = derived.pending_action.as_ref().expect("pending action");
            let field = |k: &str| want.get(k).and_then(Value::as_str);
            assert_eq!(got.tool_name.as_deref(), field("tool_name"), "{name}: tool");
            assert_eq!(
                got.request_id.as_deref(),
                field("request_id"),
                "{name}: request"
            );
            assert_eq!(got.command.as_deref(), field("command"), "{name}: command");
        }

        states_of_rule.entry(derived.rule).or_default().insert(derived.state.as_str());
        if session.status.as_deref() == Some("paused") {
            paused_rules.insert(derived.rule);
        }
    }

    // Every row is exercised, and each row maps to exactly one state.
    assert_eq!(
        states_of_rule.keys().copied().collect::<Vec<_>>(),
        (1..=10).collect::<Vec<u8>>()
    );
    for (rule, states) in &states_of_rule {
        assert_eq!(states.len(), 1, "rule {rule} gives {states:?}");
    }
    let all: BTreeSet<&str> = states_of_rule.values().flatten().copied().collect();
    assert_eq!(all.len(), CloudState::ALL.len(), "every state is reached");
    // Each unknown cause of row 10 and the paused variants are covered.
    assert_eq!(
        causes,
        [
            "status",
            "worker_status",
            "status_bucket",
            RATE_LIMIT_STATUS_FIELD
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    assert!(paused_rules.is_superset(&[4, 5, 8, 9, 10].into()));
}

/// Every combination of the values seen in the binary (plus absent and an
/// unlisted value) maps to exactly one state, and an unlisted value that
/// decides the outcome maps to `unknown` with its cause.
#[test]
fn state_mapping_grid() {
    const STATUS: [Option<&str>; 6] = [
        Some("active"),
        Some("archived"),
        Some("paused"),
        Some("failed"),
        None,
        Some("novel_status"),
    ];
    const WORKER: [Option<&str>; 6] = [
        Some("running"),
        Some("idle"),
        Some("requires_action"),
        Some("WORKER_STATUS_UNSPECIFIED"),
        None,
        Some("novel_worker"),
    ];
    const BUCKET: [Option<&str>; 5] = [
        Some("working"),
        Some("blocked"),
        Some("completed"),
        Some("failed"),
        None,
    ];
    const RATE: [Option<&str>; 5] = [
        Some("allowed"),
        Some("allowed_warning"),
        Some("rejected"),
        None,
        Some("novel_limit"),
    ];
    let mut count = 0;
    for status in STATUS {
        for worker in WORKER {
            for bucket in BUCKET {
                for rate in RATE {
                    for branches in [false, true] {
                        for rate_in_event in [false, true] {
                            let mut session = json!({"id": "session_grid"});
                            let mut md = json!({});
                            if let Some(s) = status {
                                session["status"] = s.into();
                            }
                            if let Some(w) = worker {
                                session["worker_status"] = w.into();
                            }
                            if let Some(b) = bucket {
                                session["status_bucket"] = b.into();
                            }
                            if branches {
                                md["current_branches"] = json!(["claude/grid-000001"]);
                            }
                            let mut events = Vec::new();
                            if let Some(r) = rate {
                                if rate_in_event {
                                    events.push(json!({"sequence_num": 1, "payload": {
                                        "type": "rate_limit_event",
                                        "rate_limit_info": {"status": r}}}));
                                } else {
                                    md["rate_limit_info"] = json!({"status": r});
                                }
                            }
                            session["external_metadata"] = md;
                            let session: Session = serde_json::from_value(session).unwrap();
                            let events: Vec<Event> =
                                serde_json::from_value(Value::Array(events)).unwrap();
                            let d = derive_state(&session, &EventFacts::from_events(&events));
                            let ctx =
                                format!("{status:?} {worker:?} {bucket:?} {rate:?} {branches}");
                            count += 1;

                            assert_eq!(CloudState::of_rule(d.rule), Some(d.state), "{ctx}");
                            assert_eq!(
                                d.state == CloudState::Unknown,
                                d.unknown_cause.is_some(),
                                "{ctx}"
                            );
                            if status == Some("archived") {
                                assert_eq!(d.state, CloudState::Archived, "{ctx}");
                            } else if status == Some("failed")
                                || (bucket == Some("failed") && worker != Some("running"))
                            {
                                assert_eq!(d.state, CloudState::Failed, "{ctx}");
                            } else if worker == Some("novel_worker") {
                                assert_eq!(d.state, CloudState::Unknown, "{ctx}");
                            } else if worker == Some("idle") && rate == Some("rejected") {
                                // Rule 7 fires only on `rejected`.
                                assert_eq!(d.state, CloudState::WaitingLimit, "{ctx}");
                            } else if worker == Some("idle") && rate == Some("novel_limit") {
                                // Any other value is unknown, branches or not;
                                // the cause is the first field that explains it.
                                assert_eq!(d.state, CloudState::Unknown, "{ctx}");
                                let want = if !matches!(status, Some("active" | "paused")) {
                                    "status"
                                } else if bucket == Some("blocked") {
                                    "status_bucket"
                                } else {
                                    RATE_LIMIT_STATUS_FIELD
                                };
                                assert_eq!(d.unknown_cause.as_ref().unwrap().field, want, "{ctx}");
                            } else if worker == Some("idle") && !branches {
                                // Rule 9 needs a listed status and a bucket
                                // other than `blocked`; otherwise row 10.
                                match (status, bucket) {
                                    (Some("active" | "paused"), Some("blocked")) => {
                                        assert_eq!(d.state, CloudState::Unknown, "{ctx}");
                                        let c = d.unknown_cause.as_ref().unwrap();
                                        assert_eq!(c.field, "status_bucket", "{ctx}");
                                        assert_eq!(c.value.as_deref(), Some("blocked"), "{ctx}");
                                    }
                                    (Some("active" | "paused"), _) => {
                                        assert_eq!(d.state, CloudState::Idle, "{ctx}");
                                    }
                                    _ => {
                                        assert_eq!(d.state, CloudState::Unknown, "{ctx}");
                                        assert_eq!(
                                            d.unknown_cause.as_ref().unwrap().field,
                                            "status",
                                            "{ctx}"
                                        );
                                    }
                                }
                            } else if worker == Some("idle") {
                                // Allowed (or no) reading with branches: rule 8,
                                // even for a blocked bucket.
                                assert_eq!(d.state, CloudState::Finished, "{ctx}");
                            }
                            if worker == Some("requires_action")
                                && !matches!(status, Some("archived" | "failed"))
                                && bucket != Some("failed")
                            {
                                assert_eq!(d.state, CloudState::WaitingApproval, "{ctx}");
                            }
                            if d.state == CloudState::WaitingLimit {
                                assert_eq!(worker, Some("idle"), "{ctx}");
                                assert_eq!(rate, Some("rejected"), "{ctx}");
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(count, 6 * 6 * 5 * 5 * 2 * 2);
}

#[test]
fn event_facts_from_the_fixture_stream() {
    let events: Vec<Event> = [
        "events_page1.json",
        "events_page2.json",
        "events_page3.json",
    ]
    .iter()
    .flat_map(|f| serde_json::from_str::<EventsPage>(&fixture(f)).unwrap().data)
    .collect();
    let facts = EventFacts::from_events(&events);
    let rl = facts.latest_rate_limit.as_ref().expect("rate limit");
    assert_eq!(rl.sequence_num, Some(5));
    assert_eq!(rl.status.as_deref(), Some("allowed_warning"));
    assert_eq!(
        rl.info.pointer("/unifiedWindows/five_hour/utilization"),
        Some(&json!(0.82))
    );
    let pending = facts.pending_control_request.as_ref().expect("pending");
    assert_eq!(pending.request_id.as_deref(), Some("req_push1"));
    assert_eq!(pending.tool_name.as_deref(), Some("Bash"));
    assert_eq!(
        pending.command.as_deref(),
        Some("git push origin HEAD:claude/fix-test-a1b2c3")
    );

    // A descending page gives the same facts.
    let mut reversed = events.clone();
    reversed.reverse();
    assert_eq!(EventFacts::from_events(&reversed), facts);

    // A later control_response answers the request; a non-Bash tool has no
    // command.
    let mut answered = events.clone();
    answered.push(
        serde_json::from_value(json!({"sequence_num": 9, "payload": {
            "type": "control_response",
            "response": {"subtype": "success", "request_id": "req_push1",
                         "response": {"behavior": "allow"}}}}))
        .unwrap(),
    );
    assert_eq!(
        EventFacts::from_events(&answered).pending_control_request,
        None
    );
    let edit: Event = serde_json::from_value(json!({"sequence_num": 1, "payload": {
        "type": "control_request", "request_id": "req_e",
        "request": {"subtype": "can_use_tool", "tool_name": "Write",
                    "input": {"command": "not a shell", "file_path": "x"}}}}))
    .unwrap();
    let p = EventFacts::from_events(&[edit]).pending_control_request.unwrap();
    assert_eq!(p.tool_name.as_deref(), Some("Write"));
    assert_eq!(p.command, None);
}
