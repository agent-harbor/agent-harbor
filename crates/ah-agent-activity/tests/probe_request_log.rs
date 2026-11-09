// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mock's request log as the version probe reads it (`llm-api-proxy
//! test-server --request-log <file> --log-body --minimize-logs`): the check that
//! a resumed agent sent its earlier turns to the model asks whether a request
//! logged after a mark has the first turn's text in its body.
//!
//! The lines below are what the real mock wrote on 2026-11-09 (claude 2.1.312
//! wire, `POST /v1/messages`); the file tests use real files.

#![cfg(unix)]

use ah_agent_activity::{RequestLog, log_bodies_mention};

/// Two lines, as the real mock writes every request twice.
const REAL: &str = r#"{"type":"request","timestamp":"2026-11-09T06:10:25.583232502+00:00","agent":"claude","version":"2.1.312","wire":"chat","request_id":"req-c7badea9","tools":[],"body":{"model":"m","max_tokens":10,"stream":false,"messages":[{"role":"user","content":"probe turn one"}]},"method":"POST","path":"/v1/messages","client_format":"Anthropic","scenario":"unknown","api_key":"default-session"}
{"type":"request","timestamp":"2026-11-09T06:10:25.586698239+00:00","agent":"claude","version":"2.1.312","wire":"chat","request_id":"req-c7badea9","tools":[],"body":{"model":"m","max_tokens":10,"stream":false,"messages":[{"role":"user","content":"probe turn one"}]},"method":"POST","path":"/v1/messages","client_format":"Anthropic","scenario":"unknown","api_key":"default-session"}
"#;

#[test]
fn a_request_whose_body_holds_the_text_mentions_it() {
    assert!(log_bodies_mention(REAL, &["probe turn one"]));
}

/// Only the body is the agent's message: the text in the path, the scenario or
/// the headers is not an earlier turn.
#[test]
fn text_outside_the_body_is_not_a_mention() {
    let elsewhere = REAL.replace(
        "\"path\":\"/v1/messages\"",
        "\"path\":\"/v1/probe turn one\"",
    );
    let elsewhere = elsewhere.replace("probe turn one\"}]}", "other\"}]}");
    assert!(!log_bodies_mention(&elsewhere, &["probe turn one"]));
}

/// A line the mock is still writing, or any line that is not a request, is
/// skipped, never a mention.
#[test]
fn a_partial_or_foreign_line_is_skipped() {
    let log = format!(
        "{{\"type\":\"request\",\"body\":{{\"messages\":\"probe tu\n{}",
        "not json at all\n"
    );
    assert!(!log_bodies_mention(&log, &["probe turn one"]));
    let response = r#"{"type":"response","body":"probe turn one"}"#;
    assert!(!log_bodies_mention(response, &["probe turn one"]));
    assert!(!log_bodies_mention("", &["probe turn one"]));
}

/// The mark is the log's length when it is taken: what was logged before it
/// (the first run's own turn) is not what the resumed agent sent.
#[test]
fn only_requests_after_the_mark_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("requests.log");
    let log = RequestLog::new(&path);
    assert_eq!(log.mark(), 0, "a log that does not exist yet is empty");
    std::fs::write(&path, REAL).unwrap();
    let mark = log.mark();
    assert_eq!(mark, REAL.len() as u64);
    assert!(!log.mentions_since(mark, &["probe turn one"]).unwrap());
    assert!(log.mentions_since(0, &["probe turn one"]).unwrap());

    let mut more = REAL.to_string();
    more.push_str(&REAL.replace("probe turn one", "probe turn one probe turn two"));
    std::fs::write(&path, more).unwrap();
    assert!(log.mentions_since(mark, &["probe turn two"]).unwrap());
    assert!(!log.mentions_since(mark, &["probe turn three"]).unwrap());
}

/// The needles must share one request: a first prompt in one request and the
/// second in another is an agent that did not send its history.
#[test]
fn every_needle_must_be_in_the_same_request() {
    let apart = REAL.replace("probe turn one\"}]}", "probe turn two\"}]}");
    let both = format!("{REAL}{apart}");
    assert!(log_bodies_mention(&both, &["probe turn one"]));
    assert!(log_bodies_mention(&both, &["probe turn two"]));
    assert!(!log_bodies_mention(
        &both,
        &["probe turn one", "probe turn two"]
    ));
    let together = REAL.replace(
        "probe turn one\"}]}",
        "probe turn one\"},{\"role\":\"user\",\"content\":\"probe turn two\"}]}",
    );
    assert!(log_bodies_mention(
        &together,
        &["probe turn one", "probe turn two"]
    ));
}
