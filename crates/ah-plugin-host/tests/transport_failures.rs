// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Strict correlated transport against a real child: every malformed or
//! uncorrelatable stdout line ends that child's generation with a typed,
//! payload-free violation and never completes a request with foreign data.

mod support;

use ah_plugin_host::{
    FaultKind, Knob, OutboundCall, RequestError, RequestOptions, Telemetry, ViolationKind,
};
use serde_json::{Value, json};
use support::*;

/// Start a fresh child, send `call`, and return the request outcome plus the
/// fault recorded for the generation that received it.
async fn provoke(
    log: &std::sync::Arc<TestLog>,
    name: &str,
    extra: &[(Knob, u64)],
    call: OutboundCall,
) -> (Result<Value, RequestError>, Option<FaultKind>) {
    let package = package();
    let sink = RecordingSink::new(log);
    let child = key(name, "shared");
    let host = start(
        plan(
            owner("daemon-ui", name),
            policy(&with(FAST, extra)),
            vec![spec(&package, name, "shared", &[])],
        ),
        &sink,
    );
    let generation = ready(&host, &child, log).await;
    let outcome = host.request(&child, call, RequestOptions::default()).await;
    sink.wait_until(SLOW, "exit telemetry", |events| {
        events.iter().any(|e| {
            matches!(
                e.kind,
                ah_plugin_host::HealthEventKind::Telemetry(Telemetry::Exited(_))
            )
        })
    })
    .await;
    let fault = sink.telemetry(&child).into_iter().find_map(|(_, g, t)| match t {
        Telemetry::Exited(report) if g == generation => Some(report.fault),
        _ => None,
    });
    log.line(format!("{name}: outcome {outcome:?}, fault {fault:?}"));
    // The replacement generation is healthy: the violation was contained.
    ready_after(&host, &child, generation, log).await;
    host.shutdown().await;
    (outcome, fault)
}

fn raw(text: &str) -> OutboundCall {
    OutboundCall::new("raw", json!({"text": text}))
}

fn violation(kind: ViolationKind) -> FaultKind {
    FaultKind::ProtocolViolation(kind)
}

#[test]
fn junk_stdout_is_a_protocol_violation() {
    run(
        "junk_stdout_is_a_protocol_violation",
        TEST_BUDGET,
        |log| async move {
            for (name, text, kind) in [
                ("junk", "hello, I am a log line\n", ViolationKind::NotJson),
                ("blank", "\n", ViolationKind::NotJson),
                ("array", "[1,2,3]\n", ViolationKind::NotAnObject),
                ("number", "42\n", ViolationKind::NotAnObject),
            ] {
                let (outcome, fault) = provoke(&log, name, &[], raw(text)).await;
                check!(
                    log,
                    outcome
                        == Err(RequestError::ChildFailed {
                            generation: 1,
                            fault: violation(kind)
                        })
                        && fault == Some(violation(kind)),
                    "{name}: {outcome:?} / {fault:?}"
                );
            }
        },
    );
}

#[test]
fn unknown_and_duplicate_response_ids_are_violations() {
    run(
        "unknown_and_duplicate_response_ids_are_violations",
        TEST_BUDGET,
        |log| async move {
            for (name, text, kind) in [
                (
                    "unknown",
                    "{\"jsonrpc\":\"2.0\",\"id\":\"1:999\",\"result\":1}\n",
                    ViolationKind::UnknownResponseId,
                ),
                (
                    "future-gen",
                    "{\"id\":\"7:1\",\"result\":1}\n",
                    ViolationKind::UnknownResponseId,
                ),
                (
                    "stale-gen",
                    "{\"id\":\"0:1\",\"result\":1}\n",
                    ViolationKind::StaleGenerationResponse,
                ),
                (
                    "numeric-id",
                    "{\"id\":2,\"result\":1}\n",
                    ViolationKind::UnknownResponseId,
                ),
                (
                    "null-id",
                    "{\"id\":null,\"error\":{\"code\":-32700,\"message\":\"parse\"}}\n",
                    ViolationKind::UnknownResponseId,
                ),
                (
                    "handshake-again",
                    "{\"id\":\"1:1\",\"result\":{}}\n",
                    ViolationKind::DuplicateResponseId,
                ),
            ] {
                let (outcome, fault) = provoke(&log, name, &[], raw(text)).await;
                check!(
                    log,
                    outcome
                        == Err(RequestError::ChildFailed {
                            generation: 1,
                            fault: violation(kind)
                        })
                        && fault == Some(violation(kind)),
                    "{name}: {outcome:?} / {fault:?}"
                );
            }
            // A request answered twice: the first answer completes it, the second
            // is a duplicate that ends the generation.
            let (outcome, fault) = provoke(
                &log,
                "twice",
                &[],
                OutboundCall::new("respond_twice", json!({"value": "v"})),
            )
            .await;
            check!(
                log,
                outcome.as_ref().map(|v| v["value"].clone()) == Ok(json!("v"))
                    && fault == Some(violation(ViolationKind::DuplicateResponseId)),
                "duplicate: {outcome:?} / {fault:?}"
            );
        },
    );
}

#[test]
fn invalid_utf8_is_a_protocol_violation() {
    run(
        "invalid_utf8_is_a_protocol_violation",
        TEST_BUDGET,
        |log| async move {
            // {"method":"x","params":{"s":"<0xff 0xfe>"}}\n
            let mut bytes = b"{\"method\":\"x\",\"params\":{\"s\":\"".to_vec();
            bytes.extend_from_slice(&[0xff, 0xfe]);
            bytes.extend_from_slice(b"\"}}\n");
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let (outcome, fault) = provoke(
                &log,
                "utf8",
                &[],
                OutboundCall::new("raw", json!({"hex": hex})),
            )
            .await;
            let expected = violation(ViolationKind::InvalidUtf8);
            check!(
                log,
                outcome
                    == Err(RequestError::ChildFailed {
                        generation: 1,
                        fault: expected
                    })
                    && fault == Some(expected),
                "{outcome:?} / {fault:?}"
            );
        },
    );
}

#[test]
fn excessive_nesting_is_a_protocol_violation() {
    run(
        "excessive_nesting_is_a_protocol_violation",
        TEST_BUDGET,
        |log| async move {
            let limits = [(Knob::MaxJsonDepth, 32)];
            // The response object itself is depth 1, so 31 nested arrays fit.
            let (fits, _) = {
                let package = package();
                let sink = RecordingSink::new(&log);
                let child = key("nest-ok", "shared");
                let host = start(
                    plan(
                        owner("daemon-ui", "nest-ok"),
                        policy(&with(FAST, &limits)),
                        vec![spec(&package, "nest-ok", "shared", &[])],
                    ),
                    &sink,
                );
                ready(&host, &child, &log).await;
                let outcome = host
                    .request(
                        &child,
                        OutboundCall::new("deep", json!({"depth": 31})),
                        RequestOptions::default(),
                    )
                    .await;
                host.shutdown().await;
                (outcome, ())
            };
            log.line(format!("depth 32 total: {fits:?}"));
            check!(
                log,
                fits.is_ok(),
                "depth at the limit is accepted: {fits:?}"
            );
            let (outcome, fault) = provoke(
                &log,
                "nest",
                &limits,
                OutboundCall::new("deep", json!({"depth": 32})),
            )
            .await;
            let expected = violation(ViolationKind::ExcessiveNesting);
            check!(
                log,
                outcome
                    == Err(RequestError::ChildFailed {
                        generation: 1,
                        fault: expected
                    })
                    && fault == Some(expected),
                "{outcome:?} / {fault:?}"
            );
        },
    );
}

#[test]
fn oversized_lines_are_rejected_in_both_directions() {
    run(
        "oversized_lines_are_rejected_in_both_directions",
        TEST_BUDGET,
        |log| async move {
            let limits = [(Knob::MaxLineBytes, 64 * 1024)];
            let (outcome, fault) = provoke(
                &log,
                "big",
                &limits,
                OutboundCall::new("big_response", json!({"bytes": 200 * 1024})),
            )
            .await;
            let expected = violation(ViolationKind::OversizedLine);
            check!(
                log,
                outcome
                    == Err(RequestError::ChildFailed {
                        generation: 1,
                        fault: expected
                    })
                    && fault == Some(expected),
                "inbound: {outcome:?} / {fault:?}"
            );
            // Outbound: an oversized request is refused before it is queued.
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("big-out", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "big-out"),
                    policy(&with(FAST, &limits)),
                    vec![spec(&package, "big-out", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &child, &log).await;
            let refused = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "x".repeat(70 * 1024)})),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("outbound oversized: {refused:?}"));
            check!(
                log,
                matches!(refused, Err(RequestError::Oversized { limit: 65_536, .. })),
                "outbound oversized refused: {refused:?}"
            );
            let invalid = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!("scalar params")),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                invalid == Err(RequestError::InvalidParams),
                "scalar params refused: {invalid:?}"
            );
            let fine = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "x".repeat(60 * 1024)})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                fine.is_ok(),
                "a request under the limit still works: {:?}",
                fine.as_ref().err()
            );
            // The exact boundary: a request whose size bound (encoded method
            // and params plus the envelope allowance) equals the limit is
            // accepted; one byte more is refused.
            let encoded = |pad: usize| {
                let params = json!({"value": "x".repeat(pad)});
                format!("\"method\":{},\"params\":{params}}}", json!("echo")).len() + 64
            };
            let at_limit = (60 * 1024..65_536)
                .find(|pad| encoded(*pad) == 65_536)
                .expect("a pad that meets the limit exactly");
            let exact = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "x".repeat(at_limit)})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                exact.is_ok(),
                "a request exactly at the limit is accepted: {:?}",
                exact.as_ref().err()
            );
            let over = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "x".repeat(at_limit + 1)})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                over == Err(RequestError::Oversized {
                    bytes: 65_537,
                    limit: 65_536
                }),
                "one byte over is refused: {over:?}"
            );
            // Owner notifications obey the same limit on their exact line:
            // `{"jsonrpc":"2.0",` + method and params + `}` + newline.
            let notification = |pad: usize| {
                let params = json!({"value": "x".repeat(pad)});
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"method\":{},\"params\":{params}}}
",
                    json!("ping")
                )
                .len()
            };
            let at_limit = (60 * 1024..65_536)
                .find(|pad| notification(*pad) == 65_536)
                .expect("a pad that meets the limit exactly");
            let exact = host.notify(
                &child,
                OutboundCall::new("ping", json!({"value": "x".repeat(at_limit)})),
            );
            let over = host.notify(
                &child,
                OutboundCall::new("ping", json!({"value": "x".repeat(at_limit + 1)})),
            );
            log.line(format!(
                "notification at the limit: {exact:?}; one over: {over:?}"
            ));
            check!(
                log,
                exact.is_ok() && over == Err(ah_plugin_host::SendError::Oversized),
                "notification limit is exact: {exact:?} / {over:?}"
            );
            check!(
                log,
                host.status(&child).expect("status").generation == 1,
                "refusals do not touch the child"
            );
            host.shutdown().await;
        },
    );
}

#[test]
fn malformed_envelopes_are_protocol_violations() {
    run(
        "malformed_envelopes_are_protocol_violations",
        TEST_BUDGET,
        |log| async move {
            for (name, text) in [
                (
                    "both",
                    "{\"id\":\"1:2\",\"result\":1,\"error\":{\"code\":1,\"message\":\"m\"}}\n",
                ),
                ("neither", "{\"id\":\"1:2\"}\n"),
                ("bad-error", "{\"id\":\"1:2\",\"error\":\"oops\"}\n"),
                ("version", "{\"jsonrpc\":\"1.0\",\"method\":\"x\"}\n"),
                ("method-type", "{\"method\":7}\n"),
                ("scalar-params", "{\"method\":\"x\",\"params\":3}\n"),
                (
                    "extra-member",
                    "{\"id\":\"1:2\",\"result\":1,\"junk\":true}\n",
                ),
            ] {
                let (outcome, fault) = provoke(&log, name, &[], raw(text)).await;
                let expected = violation(ViolationKind::MalformedEnvelope);
                check!(
                    log,
                    outcome
                        == Err(RequestError::ChildFailed {
                            generation: 1,
                            fault: expected
                        })
                        && fault == Some(expected),
                    "{name}: {outcome:?} / {fault:?}"
                );
            }
        },
    );
}

/// A child's JSON-RPC error answers only its own request, typed as remote.
#[test]
fn remote_errors_complete_only_their_request() {
    run(
        "remote_errors_complete_only_their_request",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("remote", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "remote"),
                    policy(FAST),
                    vec![spec(&package, "remote", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &child, &log).await;
            let outcome = host
                .request(
                    &child,
                    OutboundCall::new("no_such_method", json!({})),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("{outcome:?}"));
            check!(
                log,
                matches!(&outcome, Err(RequestError::Remote(error)) if error.code == -32601),
                "remote error surfaced: {outcome:?}"
            );
            check!(
                log,
                host.status(&child).expect("status").generation == 1,
                "a remote error is not a fault"
            );
            host.shutdown().await;
        },
    );
}
