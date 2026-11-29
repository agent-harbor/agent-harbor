// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OS confirmation's timing rules against the shared fixture
//! `tests/fixtures/os-confirmation-timing.json`, which the Electron mirror
//! (`electron-app/src/main/session-intent-confirm.ts`) reads too: the same
//! cases and expected outcomes in both suites. A rule changed in one place and
//! not the other fails a test.
//!
//! The Rust side drives the real `OsConfirmationGate`. A confirm is answered
//! with `confirm`; a cancel first asks whether the timeout has passed, as the
//! surface's poll does, and is answered with `cancel` otherwise.

use std::time::{Duration, Instant};

use ah_intents::confirm::{ANSWER_TIMEOUT, ARMING_DELAY, Answer, OsConfirmationGate};
use serde_json::Value;

fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/os-confirmation-timing.json"
    );
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("read the table"))
        .expect("parse the table");
    assert_eq!(doc["schema"], "ah.intents.confirm-timing.v1");
    doc
}

#[test]
fn the_fixture_states_the_rust_constants() {
    let doc = fixture();
    assert_eq!(
        doc["arming_delay_ms"].as_u64(),
        Some(ARMING_DELAY.as_millis() as u64)
    );
    assert_eq!(
        doc["answer_timeout_ms"].as_u64(),
        Some(ANSWER_TIMEOUT.as_millis() as u64)
    );
}

#[test]
fn every_case_gives_its_expected_outcome() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases");
    assert!(!cases.is_empty());
    let origin = Instant::now();
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let shown = Duration::from_millis(case["shown_ms"].as_u64().expect("shown_ms"));
        let answered = Duration::from_millis(case["answered_ms"].as_u64().expect("answered_ms"));
        let mut gate = OsConfirmationGate::new();
        gate.open(origin + shown).expect("the gate is free");
        let at = origin + answered;
        let got = match case["answer"].as_str().expect("answer") {
            "confirm" => match gate.confirm(at) {
                Answer::Confirmed => "confirmed",
                Answer::Ignored => "refused-early",
                Answer::TimedOut => "timed-out",
                Answer::Cancelled => "cancelled",
            },
            "cancel" => {
                if gate.timed_out(at) {
                    "timed-out"
                } else {
                    assert_eq!(gate.cancel(), Answer::Cancelled, "{name}");
                    "cancelled"
                }
            }
            other => panic!("{name}: unknown answer {other}"),
        };
        assert_eq!(got, case["expect"].as_str().expect("expect"), "{name}");
    }
}
