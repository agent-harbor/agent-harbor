// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure transport units: bounded framing, nesting scan, envelope
//! classification and generation-scoped correlation.

mod support;

use ah_plugin_host::{
    Inbound, LineFramer, PendingTable, RequestId, ViolationKind, decode_line, exceeds_depth,
};
use serde_json::{Value, json};
use support::*;

fn frame(max: usize, chunks: &[&[u8]]) -> Result<Vec<Vec<u8>>, ViolationKind> {
    let mut framer = LineFramer::new(max);
    let mut out = Vec::new();
    for chunk in chunks {
        framer.feed(chunk, &mut out)?;
    }
    Ok(out)
}

#[test]
fn line_framer_splits_bounds_and_strips_crlf() {
    run(
        "line_framer_splits_bounds_and_strips_crlf",
        TEST_BUDGET,
        |log| async move {
            let lines = frame(16, &[b"ab", b"c\nde", b"f\r\n", b"\n", b"gh"]).expect("frames");
            log.line(format!("{lines:?}"));
            check!(
                log,
                lines == vec![b"abc".to_vec(), b"def".to_vec(), Vec::new()],
                "split across chunks, CRLF stripped, blank kept, partial retained: {lines:?}"
            );
            let mut framer = LineFramer::new(4);
            let mut out = Vec::new();
            framer.feed(b"abcd", &mut out).expect("exactly the limit unterminated");
            check!(log, framer.pending_len() == 4, "partial retained");
            framer
                .feed(b"\r", &mut out)
                .expect("a trailing CR may still precede the newline");
            framer.feed(b"\n", &mut out).expect("terminated at the limit");
            check!(
                log,
                out == vec![b"abcd".to_vec()],
                "limit is inclusive: {out:?}"
            );
            check!(
                log,
                framer.pending_len() == 0,
                "nothing pending after a newline"
            );
            check!(
                log,
                frame(4, &[b"abcde"]) == Err(ViolationKind::OversizedLine),
                "unterminated overflow"
            );
            check!(
                log,
                frame(4, &[b"abc", b"de"]) == Err(ViolationKind::OversizedLine),
                "overflow across chunks"
            );
            check!(
                log,
                frame(4, &[b"abcde\n"]) == Err(ViolationKind::OversizedLine),
                "terminated overflow"
            );
            check!(
                log,
                frame(4, &[b"abcd\r", b"x"]) == Err(ViolationKind::OversizedLine),
                "CR allowance is one byte"
            );
            check!(
                log,
                frame(4, &[b"abcdX\n"]) == Err(ViolationKind::OversizedLine),
                "a non-CR fifth byte overflows"
            );
            check!(
                log,
                frame(4, &[b"abcdx\r"]) == Err(ViolationKind::OversizedLine),
                "two bytes over the limit fail even when the last is a CR"
            );
            check!(
                log,
                frame(4, &[b"abcd", b"x\r"]) == Err(ViolationKind::OversizedLine),
                "the same across chunks"
            );
            check!(
                log,
                frame(4, &[b"ab\nabcd\n"]) == Ok(vec![b"ab".to_vec(), b"abcd".to_vec()]),
                "several lines per chunk"
            );
            check!(
                log,
                frame(0, &[b"\n\n"]) == Ok(vec![Vec::new(), Vec::new()]),
                "zero limit admits only blank lines"
            );
        },
    );
}

#[test]
fn nesting_scan_ignores_brackets_inside_strings() {
    run(
        "nesting_scan_ignores_brackets_inside_strings",
        TEST_BUDGET,
        |log| async move {
            check!(log, !exceeds_depth(b"{}", 1), "depth 1 at limit 1");
            check!(log, exceeds_depth(b"{\"a\":[]}", 1), "depth 2 over limit 1");
            check!(log, !exceeds_depth(b"{\"a\":[]}", 2), "depth 2 at limit 2");
            check!(
                log,
                !exceeds_depth(b"[][][][]", 1),
                "siblings do not accumulate"
            );
            check!(
                log,
                !exceeds_depth(br#"{"s":"[[[[{{{{"}"#, 1),
                "brackets in strings ignored"
            );
            check!(
                log,
                !exceeds_depth(br#"{"s":"\"[[[["}"#, 1),
                "escaped quote does not end the string"
            );
            check!(
                log,
                exceeds_depth(br#"{"s":"\\"}[[]"#, 1),
                "escaped backslash then real close quote"
            );
            check!(
                log,
                !exceeds_depth(br#"{"s":"\\\"[["}"#, 1),
                "escaped backslash then escaped quote"
            );
            check!(
                log,
                !exceeds_depth(b"]]]]{}", 1),
                "unbalanced closers do not underflow"
            );
            let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
            check!(
                log,
                exceeds_depth(deep.as_bytes(), 128),
                "deep input caught before parsing"
            );
            check!(
                log,
                !exceeds_depth(deep.as_bytes(), 200),
                "exactly at the limit"
            );
        },
    );
}

#[test]
fn envelopes_are_classified_strictly() {
    run(
        "envelopes_are_classified_strictly",
        TEST_BUDGET,
        |log| async move {
            let decode = |text: &str| decode_line(text.as_bytes(), 16);
            check!(
                log,
                decode(r#"{"jsonrpc":"2.0","id":"1:1","result":{"a":1}}"#)
                    == Ok(Inbound::Response {
                        id: json!("1:1"),
                        outcome: Ok(json!({"a":1}))
                    }),
                "response"
            );
            let error = decode(r#"{"id":"1:1","error":{"code":-1,"message":"m","data":[1]}}"#);
            check!(
                log,
                matches!(&error, Ok(Inbound::Response { outcome: Err(e), .. }) if e.code == -1 && e.message == "m" && e.data == Some(json!([1]))),
                "error response: {error:?}"
            );
            let note = decode(r#"{"method":"m","params":{"x":1},"tenant":"t1"}"#);
            check!(
                log,
                matches!(&note, Ok(Inbound::Notification { method, params, extra }) if method == "m" && *params == Some(json!({"x":1})) && extra.get("tenant") == Some(&json!("t1"))),
                "notification keeps unknown members: {note:?}"
            );
            let bare = decode(r#"{"method":"m"}"#);
            check!(
                log,
                matches!(&bare, Ok(Inbound::Notification { params: None, .. })),
                "params optional: {bare:?}"
            );
            let array = decode(r#"{"method":"m","params":[1]}"#);
            check!(
                log,
                matches!(
                    &array,
                    Ok(Inbound::Notification {
                        params: Some(Value::Array(_)),
                        ..
                    })
                ),
                "array params"
            );
            let request = decode(r#"{"id":5,"method":"ask","params":{}}"#);
            check!(
                log,
                matches!(&request, Ok(Inbound::Request { id, method, .. }) if *id == json!(5) && method == "ask"),
                "numeric child request id"
            );
            let request = decode(r#"{"id":"c","method":"ask"}"#);
            check!(
                log,
                matches!(&request, Ok(Inbound::Request { .. })),
                "string child request id"
            );
            for (text, expected) in [
                ("not json", ViolationKind::NotJson),
                ("", ViolationKind::NotJson),
                ("[1]", ViolationKind::NotAnObject),
                ("\"s\"", ViolationKind::NotAnObject),
                (
                    r#"{"jsonrpc":"1.0","method":"m"}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"jsonrpc":2,"method":"m"}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (r#"{"method":""}"#, ViolationKind::MalformedEnvelope),
                (
                    r#"{"method":"m","result":1}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"method":"m","error":{}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"method":"m","params":"s"}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"method":"m","params":null}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":null,"method":"m"}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":{},"method":"m"}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (r#"{"id":"1:1"}"#, ViolationKind::MalformedEnvelope),
                (
                    r#"{"id":"1:1","result":1,"error":{"code":1,"message":"m"}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":"1:1","result":1,"params":{}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":"1:1","result":1,"x":1}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":"1:1","error":{"code":"1","message":"m"}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":"1:1","error":{"code":1}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":"1:1","error":{"code":1,"message":2}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (
                    r#"{"id":"1:1","error":{"code":1,"message":"m","extra":1}}"#,
                    ViolationKind::MalformedEnvelope,
                ),
                (r#"{"x":1}"#, ViolationKind::MalformedEnvelope),
            ] {
                let result = decode(text);
                log.line(format!("{text:?} -> {result:?}"));
                check!(
                    log,
                    result == Err(expected),
                    "{text:?} must be {expected:?}: {result:?}"
                );
            }
            check!(
                log,
                decode_line(&[b'{', 0xff, b'}'], 16) == Err(ViolationKind::InvalidUtf8),
                "invalid UTF-8"
            );
            let deep = format!(
                "{{\"method\":\"m\",\"params\":{}{}}}",
                "[".repeat(16),
                "]".repeat(16)
            );
            check!(
                log,
                decode(&deep) == Err(ViolationKind::ExcessiveNesting),
                "nesting checked before parse"
            );
        },
    );
}

/// Violation names surface in typed errors and logs: each renders as a
/// distinct, fixed, payload-free phrase.
#[test]
fn violation_and_fault_names_are_distinct_fixed_phrases() {
    run(
        "violation_and_fault_names_are_distinct_fixed_phrases",
        TEST_BUDGET,
        |log| async move {
            let all = [
                (ViolationKind::OversizedLine, "oversized line"),
                (ViolationKind::InvalidUtf8, "invalid UTF-8"),
                (ViolationKind::ExcessiveNesting, "excessive JSON nesting"),
                (ViolationKind::NotJson, "non-JSON stdout"),
                (ViolationKind::NotAnObject, "JSON value is not an object"),
                (
                    ViolationKind::MalformedEnvelope,
                    "malformed message envelope",
                ),
                (ViolationKind::UnknownResponseId, "unknown response id"),
                (ViolationKind::DuplicateResponseId, "duplicate response id"),
                (
                    ViolationKind::StaleGenerationResponse,
                    "response id from a stale generation",
                ),
            ];
            for (kind, text) in all {
                check!(
                    log,
                    kind.to_string() == text,
                    "{kind:?} renders as {text:?}"
                );
                let fault = ah_plugin_host::FaultKind::ProtocolViolation(kind).to_string();
                check!(
                    log,
                    fault == format!("protocol violation ({text})"),
                    "{fault}"
                );
            }
            let error = ah_plugin_host::RequestError::ChildFailed {
                generation: 4,
                fault: ah_plugin_host::FaultKind::ProtocolViolation(ViolationKind::NotJson),
            };
            check!(
                log,
                error.to_string()
                    == "child generation 4 ended (protocol violation (non-JSON stdout))",
                "{error}"
            );
        },
    );
}

#[test]
fn request_ids_are_canonical_and_generation_scoped() {
    run(
        "request_ids_are_canonical_and_generation_scoped",
        TEST_BUDGET,
        |log| async move {
            let id = RequestId::parse_wire(&json!("12:34")).expect("canonical");
            check!(
                log,
                id.generation() == 12 && id.sequence() == 34 && id.to_string() == "12:34",
                "round trip"
            );
            check!(
                log,
                RequestId::parse_wire(&json!("0:0")).is_some(),
                "zero components are canonical"
            );
            for bad in [
                json!("01:2"),
                json!("1:02"),
                json!("1:"),
                json!(":1"),
                json!("1:2:3"),
                json!("+1:2"),
                json!(" 1:2"),
                json!("1:2 "),
                json!("a:b"),
                json!(12),
                json!(null),
                json!("18446744073709551616:1"),
            ] {
                check!(log, RequestId::parse_wire(&bad).is_none(), "{bad} rejected");
            }
        },
    );
}

#[test]
fn pending_table_classifies_every_response_id() {
    run(
        "pending_table_classifies_every_response_id",
        TEST_BUDGET,
        |log| async move {
            let mut table: PendingTable<&str> = PendingTable::new(3);
            check!(
                log,
                table.generation() == 3 && table.is_empty(),
                "empty table"
            );
            let first = table.issue("first");
            check!(log, !table.is_empty(), "an issued id is pending");
            let second = table.issue("second");
            check!(
                log,
                first.to_string() == "3:1" && second.to_string() == "3:2",
                "sequences start at 1"
            );
            check!(log, table.len() == 2, "two pending");
            check!(
                log,
                table.get_mut(first).map(|v| *v) == Some("first"),
                "lookup"
            );
            check!(
                log,
                table.resolve(&json!("3:2")) == Ok((second, "second")),
                "resolve second"
            );
            check!(
                log,
                table.resolve(&json!("3:2")) == Err(ViolationKind::DuplicateResponseId),
                "duplicate"
            );
            check!(
                log,
                table.resolve(&json!("3:3")) == Err(ViolationKind::UnknownResponseId),
                "never issued"
            );
            check!(
                log,
                table.resolve(&json!("3:0")) == Err(ViolationKind::UnknownResponseId),
                "sequence 0 never issued"
            );
            check!(
                log,
                table.resolve(&json!("2:1")) == Err(ViolationKind::StaleGenerationResponse),
                "earlier generation"
            );
            check!(
                log,
                table.resolve(&json!("4:1")) == Err(ViolationKind::UnknownResponseId),
                "later generation"
            );
            check!(
                log,
                table.resolve(&json!(1)) == Err(ViolationKind::UnknownResponseId),
                "non-string id"
            );
            let stale_handle = RequestId::parse_wire(&json!("2:1")).expect("id");
            check!(
                log,
                table.get_mut(stale_handle).is_none(),
                "lookups are generation-scoped"
            );
            check!(log, table.len() == 1, "only first remains");
            let drained = table.drain();
            check!(
                log,
                drained == vec![(first, "first")],
                "drain returns the rest: {drained:?}"
            );
            check!(log, table.is_empty(), "drained");
            check!(
                log,
                table.resolve(&json!("3:1")) == Err(ViolationKind::DuplicateResponseId),
                "drained ids are answered"
            );
            let third = table.issue("third");
            check!(
                log,
                third.to_string() == "3:3",
                "sequences never reuse after drain"
            );
        },
    );
}

/// A closure is a health sink, and the level-triggered condition is keyed by
/// owner role, owner instance, plugin and isolation scope.
#[test]
fn health_sinks_and_correlation_keys() {
    run(
        "health_sinks_and_correlation_keys",
        TEST_BUDGET,
        |log| async move {
            use ah_plugin_host::{
                HealthEvent, HealthEventKind, HealthGeneration, HealthSubject, PackageId,
                PackageIdentity, PackageVersion, PluginHealthSink, Telemetry,
            };
            let subject = HealthSubject {
                owner: owner("active-proxy", "session-9"),
                child: key("direnv-enforcer", "session:9"),
                package: PackageIdentity {
                    id: PackageId::new("pkg").expect("id"),
                    version: PackageVersion::new("1").expect("version"),
                },
                executable_digest: ah_plugin_host::Digest::of_bytes(b""),
            };
            let correlation = subject.correlation_key();
            log.line(&correlation);
            check!(
                log,
                correlation == "active-proxy/session-9/direnv-enforcer/session:9",
                "{correlation}"
            );
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = {
                let seen = seen.clone();
                move |event: HealthEvent| seen.lock().expect("seen").push(event.kind)
            };
            sink.record(HealthEvent {
                subject,
                generation: HealthGeneration {
                    plan_revision: ah_plugin_host::Digest::of_bytes(b""),
                    crash_episode: 0,
                    process_generation: 1,
                },
                at: std::time::SystemTime::now(),
                kind: HealthEventKind::Telemetry(Telemetry::Stopped),
            });
            check!(
                log,
                *seen.lock().expect("seen") == vec![HealthEventKind::Telemetry(Telemetry::Stopped)],
                "the closure received the event"
            );
        },
    );
}
