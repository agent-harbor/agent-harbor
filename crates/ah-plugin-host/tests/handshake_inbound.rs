// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handshake failures and the child→owner inbound path.

mod support;

use ah_plugin_host::{
    ChildPhase, FaultKind, HandshakeRejection, InboundKind, Knob, OutboundCall, RemoteError,
    RequestOptions, SendError, Telemetry,
};
use serde_json::json;
use support::*;

/// Each handshake failure is a typed fault of the generation that failed it.
#[test]
fn handshake_failures_are_typed_faults() {
    run(
        "handshake_failures_are_typed_faults",
        TEST_BUDGET,
        |log| async move {
            let cases = [
                (
                    "reject",
                    FaultKind::HandshakeRejected(HandshakeRejection::ProtocolMismatch),
                ),
                (
                    "error",
                    FaultKind::HandshakeRejected(HandshakeRejection::Refused),
                ),
                (
                    "zero-concurrency",
                    FaultKind::HandshakeRejected(HandshakeRejection::InvalidConcurrency),
                ),
                (
                    "junk",
                    FaultKind::ProtocolViolation(ah_plugin_host::ViolationKind::NotJson),
                ),
                ("hang", FaultKind::HandshakeTimeout),
                ("exit", FaultKind::UnexpectedExit),
            ];
            for (mode, expected) in cases {
                let package = package();
                let sink = RecordingSink::new(&log);
                let name = format!("hs-{mode}");
                let child = key(&name, "shared");
                let host = start(
                    plan(
                        owner("daemon-ui", &name),
                        // Only the `hang` case is about the timeout; for the
                        // others it is a slow-machine allowance.
                        policy(&with(
                            FAST,
                            &[
                                (Knob::RestartBudget, 0),
                                (
                                    Knob::HandshakeTimeoutMs,
                                    if mode == "hang" { 1000 } else { 120_000 },
                                ),
                            ],
                        )),
                        vec![spec(
                            &package,
                            &name,
                            "shared",
                            &["--handshake".to_owned(), mode.to_owned()],
                        )],
                    ),
                    &sink,
                );
                let halted = wait_phase(&host, &child, ChildPhase::Halted, SLOW).await;
                check!(log, halted, "{mode}: halted ({:?})", host.status(&child));
                let report = sink.telemetry(&child).into_iter().find_map(|(_, _, t)| match t {
                    Telemetry::Exited(report) => Some(report),
                    _ => None,
                });
                let fault = report.as_ref().map(|report| report.fault);
                log.line(format!("{mode}: {report:?}"));
                if mode == "exit" {
                    // The fixture exits with status 5: an exit code, not a signal.
                    let exit = report.as_ref().and_then(|report| report.exit);
                    check!(
                        log,
                        exit == Some(ah_plugin_host::ExitStatusInfo {
                            code: Some(5),
                            signal: None
                        }),
                        "{mode}: exit status {exit:?}"
                    );
                }
                check!(
                    log,
                    fault == Some(expected),
                    "{mode}: expected {expected:?}, got {fault:?}"
                );
                check!(
                    log,
                    !sink
                        .telemetry(&child)
                        .iter()
                        .any(|(_, _, t)| matches!(t, Telemetry::Ready { .. })),
                    "{mode}: never ready"
                );
                host.shutdown().await;
            }
        },
    );
}

#[test]
fn inbound_notifications_requests_and_responses_round_trip() {
    run(
        "inbound_notifications_requests_and_responses_round_trip",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("chat", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "chat"),
                    policy(FAST),
                    vec![spec(&package, "chat", "shared", &["--announce".to_owned()])],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            // Before anyone subscribes, child messages are discarded and counted.
            let _ = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({})),
                    RequestOptions::default(),
                )
                .await;
            // The child announced the handshake and the echo before answering
            // each (one stream, so both were read before the answer).
            let discarded = host.inbound_discarded(&child);
            check!(
                log,
                discarded == Some(2),
                "unsubscribed messages are counted: {discarded:?}"
            );
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            check!(
                log,
                host.take_inbound(&child).is_none(),
                "one subscriber per child"
            );
            let notified = host
                .request(
                    &child,
                    OutboundCall::new(
                        "notify",
                        json!({"method": "panel/web/frame", "params": {"html": "<b>x</b>"}}),
                    ),
                    RequestOptions::default(),
                )
                .await;
            check!(log, notified.is_ok(), "{notified:?}");
            let asked = host
                .request(
                    &child,
                    OutboundCall::new("child_request", json!({"method": "data/query"})),
                    RequestOptions::default(),
                )
                .await;
            check!(log, asked.is_ok(), "{asked:?}");
            let mut frame = None;
            let mut request = None;
            while frame.is_none() || request.is_none() {
                let message = tokio::time::timeout(SLOW, inbound.recv())
                    .await
                    .expect("inbound message")
                    .expect("open");
                check!(
                    log,
                    message.generation == generation,
                    "tagged with its generation"
                );
                match message.kind {
                    InboundKind::Notification { method, params, .. }
                        if method == "panel/web/frame" =>
                    {
                        frame = params
                    }
                    InboundKind::Request { id, method, .. } if method == "data/query" => {
                        request = Some(id)
                    }
                    _ => {}
                }
            }
            check!(
                log,
                frame == Some(json!({"html": "<b>x</b>"})),
                "notification params delivered: {frame:?}"
            );
            let id = request.expect("request id");
            host.notify(&child, OutboundCall::new("ping", json!({"seq": 7})))
                .expect("notify");
            let pong = loop {
                let message =
                    tokio::time::timeout(SLOW, inbound.recv()).await.expect("pong").expect("open");
                if let InboundKind::Notification { method, params, .. } = message.kind {
                    if method == "fixture/pong" {
                        break params;
                    }
                }
            };
            check!(
                log,
                pong == Some(json!({"seq": 7})),
                "owner notification delivered: {pong:?}"
            );
            host.respond(&child, generation, &id, Ok(json!({"rows": 3}))).expect("respond");
            let answered = loop {
                let message = tokio::time::timeout(SLOW, inbound.recv())
                    .await
                    .expect("answer echo")
                    .expect("open");
                if let InboundKind::Notification { method, params, .. } = message.kind {
                    if method == "fixture/answered" {
                        break params.expect("params");
                    }
                }
            };
            log.line(format!("child saw: {answered}"));
            check!(
                log,
                answered["id"] == id && answered["result"] == json!({"rows": 3}),
                "the response reached the child"
            );
            host.respond(
                &child,
                generation,
                &id,
                Err(RemoteError {
                    code: -1,
                    message: "no".to_owned(),
                    data: None,
                }),
            )
            .expect("error response accepted");
            check!(
                log,
                host.respond(&child, generation + 1, &id, Ok(json!(null)))
                    == Err(SendError::StaleGeneration(generation + 1)),
                "responses only target the current generation"
            );
            check!(
                log,
                host.notify(&child, OutboundCall::new("ping", json!("scalar")))
                    == Err(SendError::InvalidParams),
                "notification params must be structured"
            );
            check!(
                log,
                host.notify(&key("nobody", "shared"), OutboundCall::bare("ping"))
                    == Err(SendError::UnknownChild),
                "unknown child"
            );
            host.shutdown().await;
            check!(
                log,
                host.notify(&child, OutboundCall::bare("ping")) == Err(SendError::Stopped),
                "a stopped child takes no notifications"
            );
        },
    );
}
