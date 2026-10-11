// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deadlines, cancellation, abandoned requests and unresponsive children.
//! (Abandoned requests that the child never answers are covered in
//! `abandoned_requests.rs`.)

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_plugin_host::{
    CancellationToken, FaultKind, Knob, OutboundCall, RequestError, RequestOptions, Telemetry,
};
use serde_json::{Value, json};
use support::*;

fn options(deadline_ms: u64) -> RequestOptions {
    within(Duration::from_millis(deadline_ms))
}

/// Settings for tests about deadline *misses*: a grace far longer than any
/// test, so no abandoned request is killed for its grace instead.
fn misses_only(extra: &[(Knob, u64)]) -> Vec<(Knob, u64)> {
    with(&with(FAST, &[(Knob::AbandonGraceMs, 300_000)]), extra)
}

#[test]
fn deadline_bounds_a_hung_request_and_notifies_the_child() {
    run(
        "deadline_bounds_a_hung_request_and_notifies_the_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("hang", "shared");
            // The policy's own deadline (120 s in FAST) is far above the
            // per-request one, so returning before it proves the per-request
            // deadline ended the wait.
            let host = start(
                plan(
                    owner("daemon-ui", "deadline"),
                    policy(&misses_only(&[])),
                    vec![spec(&package, "hang", "shared", &["--announce".to_owned()])],
                ),
                &sink,
            );
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            let started = Instant::now();
            let outcome =
                host.request(&child, OutboundCall::new("hang", json!({})), options(1000)).await;
            let elapsed = started.elapsed();
            log.line(format!("{outcome:?} after {elapsed:?}"));
            check!(
                log,
                outcome == Err(RequestError::DeadlineExceeded { written: true }),
                "deadline: {outcome:?}"
            );
            check!(
                log,
                elapsed >= Duration::from_millis(1000) && elapsed < Duration::from_secs(60),
                "the 1 s deadline, not the 120 s policy deadline, ended it: {elapsed:?}"
            );
            let (_, received) =
                wait_notification(&mut inbound, &log, "fixture/received", |g, p| {
                    g == generation && p["method"] == json!("hang")
                })
                .await;
            let (_, cancelled) =
                wait_notification(&mut inbound, &log, "fixture/cancelled", |_, _| true).await;
            check!(
                log,
                received["id"] == cancelled["id"],
                "the child got a cancel for that exact id: {received} / {cancelled}"
            );
            check!(
                log,
                sink.telemetry(&child)
                    .iter()
                    .any(|(_, _, t)| *t == Telemetry::DeadlineMissed { consecutive: 1 }),
                "deadline miss recorded"
            );
            host.shutdown().await;
        },
    );
}

#[test]
fn request_deadline_is_clamped_to_the_policy() {
    run(
        "request_deadline_is_clamped_to_the_policy",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("clamp", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "clamp"),
                    policy(&misses_only(&[(Knob::RequestDeadlineMs, 400)])),
                    vec![spec(&package, "clamp", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &child, &log).await;
            for opts in [options(600_000), RequestOptions::default()] {
                let started = Instant::now();
                let outcome =
                    host.request(&child, OutboundCall::new("hang", json!({})), opts).await;
                let elapsed = started.elapsed();
                log.line(format!("{outcome:?} after {elapsed:?}"));
                // An unclamped request would wait ten minutes.
                check!(
                    log,
                    matches!(outcome, Err(RequestError::DeadlineExceeded { .. }))
                        && elapsed >= Duration::from_millis(400)
                        && elapsed < Duration::from_secs(120),
                    "the policy deadline is both default and ceiling: {elapsed:?}"
                );
            }
            host.shutdown().await;
        },
    );
}

#[test]
fn cancellation_token_cancels_an_in_flight_request() {
    run(
        "cancellation_token_cancels_an_in_flight_request",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("cancel", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "cancel"),
                    policy(&misses_only(&[])),
                    vec![spec(
                        &package,
                        "cancel",
                        "shared",
                        &["--announce".to_owned()],
                    )],
                ),
                &sink,
            ));
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            let token = CancellationToken::new();
            let request = {
                let host = host.clone();
                let child = child.clone();
                let token = token.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("hang", json!({})),
                        RequestOptions {
                            deadline: None,
                            cancel: Some(token),
                        },
                    )
                    .await
                })
            };
            wait_notification(&mut inbound, &log, "fixture/received", |g, p| {
                g == generation && p["method"] == json!("hang")
            })
            .await;
            token.cancel();
            let outcome = request.await.expect("join");
            log.line(format!("{outcome:?}"));
            // The 120 s policy deadline cannot have ended it: the type says
            // the token did.
            check!(
                log,
                outcome == Err(RequestError::Cancelled),
                "cancelled: {outcome:?}"
            );
            wait_notification(&mut inbound, &log, "fixture/cancelled", |_, _| true).await;
            check!(
                log,
                deadline_misses(&sink, &child).is_empty(),
                "owner cancellation is not a deadline miss"
            );
            host.shutdown().await;
        },
    );
}

/// A request that was still queued when its caller gave up is never written
/// to the child, and the abandoned slot does not take an in-flight permit.
#[test]
fn abandoned_queued_requests_are_never_written() {
    run(
        "abandoned_queued_requests_are_never_written",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("queued", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "queued"),
                    policy(&misses_only(&[
                        (Knob::MaxInFlight, 1),
                        (Knob::QueueCapacity, 4),
                    ])),
                    vec![spec(
                        &package,
                        "queued",
                        "shared",
                        &["--announce".to_owned()],
                    )],
                ),
                &sink,
            ));
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            // The blocker holds the only slot for longer than anything below
            // can take, even on a slow machine.
            let blocker = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("sleep", json!({"ms": 5000, "value": "first"})),
                        within(SLOW),
                    )
                    .await
                })
            };
            wait_notification(&mut inbound, &log, "fixture/received", |g, p| {
                g == generation && p["method"] == json!("sleep")
            })
            .await;
            let token = CancellationToken::new();
            token.cancel();
            let cancelled = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "cancelled"})),
                    RequestOptions {
                        deadline: None,
                        cancel: Some(token),
                    },
                )
                .await;
            check!(
                log,
                cancelled == Err(RequestError::Cancelled),
                "{cancelled:?}"
            );
            let timed_out = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "late"})),
                    options(100),
                )
                .await;
            check!(
                log,
                timed_out == Err(RequestError::DeadlineExceeded { written: false }),
                "{timed_out:?}"
            );
            // Dropping a request future abandons it too.
            let dropped = tokio::time::timeout(
                Duration::from_millis(100),
                host.request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "dropped"})),
                    RequestOptions::default(),
                ),
            )
            .await;
            check!(log, dropped.is_err(), "future dropped while queued");
            let first = blocker.await.expect("join");
            check!(
                log,
                first.as_ref().map(|v| v["value"].clone()) == Ok(json!("first")),
                "blocker completes: {first:?}"
            );
            let after = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "after"})),
                    within(SLOW),
                )
                .await;
            check!(
                log,
                after.as_ref().map(|v| v["value"].clone()) == Ok(json!("after")),
                "the next request uses the freed permit: {after:?}"
            );
            // The final echo was answered, so its announcement (written
            // before the answer on the same stream) has been delivered.
            let received: Vec<(Value, Value)> = drain_inbound(&mut inbound, &log)
                .into_iter()
                .filter(|(_, method, _)| method == "fixture/received")
                .map(|(_, _, p)| (p["method"].clone(), p["id"].clone()))
                .collect();
            // The handshake (1:1) and the blocker (1:2) were consumed above;
            // the abandoned requests never consumed an id.
            check!(
                log,
                received == vec![(json!("echo"), json!("1:3"))],
                "only the blocker and the final echo were written: {received:?}"
            );
            check!(
                log,
                deadline_misses(&sink, &child).is_empty(),
                "an unwritten request is not a child deadline miss"
            );
            host.shutdown().await;
        },
    );
}

/// A late answer to a timed-out request is discarded (the id is still known)
/// without a protocol violation, and the queue slot it held is released only
/// then — the child's declared concurrency is never exceeded.
#[test]
fn late_answers_are_discarded_and_release_their_slot() {
    run(
        "late_answers_are_discarded_and_release_their_slot",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("late", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "late"),
                    policy(&misses_only(&[
                        (Knob::MaxInFlight, 1),
                        (Knob::QueueCapacity, 1),
                        (Knob::DeadlineMissesBeforeKill, 5),
                    ])),
                    vec![spec(&package, "late", "shared", &["--announce".to_owned()])],
                ),
                &sink,
            );
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            let outcome = host
                .request(
                    &child,
                    OutboundCall::new("sleep", json!({"ms": 3000, "value": "late"})),
                    options(1000),
                )
                .await;
            check!(
                log,
                outcome == Err(RequestError::DeadlineExceeded { written: true }),
                "{outcome:?}"
            );
            let full =
                host.request(&child, OutboundCall::new("echo", json!({})), options(100)).await;
            log.line(format!("while the late answer is pending: {full:?}"));
            check!(
                log,
                full == Err(RequestError::QueueFull),
                "the slot stays held until the child answers: {full:?}"
            );
            // Wait for the late answer by its observable side effect: the
            // slot frees. Every probe until then is refused at once.
            let deadline = tokio::time::Instant::now() + SLOW;
            let next = loop {
                let attempt = host
                    .request(
                        &child,
                        OutboundCall::new("echo", json!({"value": 1})),
                        within(SLOW),
                    )
                    .await;
                if attempt != Err(RequestError::QueueFull) {
                    break attempt;
                }
                check!(
                    log,
                    tokio::time::Instant::now() < deadline,
                    "slot never freed"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            check!(
                log,
                next.as_ref().map(|v| v["value"].clone()) == Ok(json!(1)),
                "slot released after the late answer: {next:?}"
            );
            let echoes: Vec<u64> = drain_inbound(&mut inbound, &log)
                .into_iter()
                .filter(|(_, method, p)| {
                    method == "fixture/received" && p["method"] == json!("echo")
                })
                .map(|(g, _, _)| g)
                .collect();
            check!(
                log,
                echoes == vec![generation],
                "no echo reached the child before the late answer freed the slot: {echoes:?}"
            );
            check!(
                log,
                host.status(&child).expect("status").generation == generation,
                "a late answer is not a violation"
            );
            host.shutdown().await;
        },
    );
}

#[test]
fn consecutive_deadline_misses_kill_an_unresponsive_child() {
    run(
        "consecutive_deadline_misses_kill_an_unresponsive_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("unresponsive", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "unresponsive"),
                    policy(&misses_only(&[
                        (Knob::DeadlineMissesBeforeKill, 2),
                        (Knob::MaxInFlight, 4),
                    ])),
                    vec![spec(&package, "unresponsive", "shared", &[])],
                ),
                &sink,
            ));
            let generation = ready(&host, &child, &log).await;
            let first =
                host.request(&child, OutboundCall::new("hang", json!({})), options(1000)).await;
            check!(
                log,
                matches!(first, Err(RequestError::DeadlineExceeded { written: true })),
                "{first:?}"
            );
            // An on-time answer resets the consecutive count.
            let ok = host.request(&child, OutboundCall::new("echo", json!({})), within(SLOW)).await;
            check!(log, ok.is_ok(), "{ok:?}");
            let second =
                host.request(&child, OutboundCall::new("hang", json!({})), options(1000)).await;
            check!(
                log,
                matches!(second, Err(RequestError::DeadlineExceeded { .. })),
                "{second:?}"
            );
            check!(
                log,
                host.status(&child).expect("status").generation == generation,
                "one miss after a reset is tolerated"
            );
            let third =
                host.request(&child, OutboundCall::new("hang", json!({})), options(1000)).await;
            check!(
                log,
                matches!(third, Err(RequestError::DeadlineExceeded { .. })),
                "{third:?}"
            );
            let next = ready_after(&host, &child, generation, &log).await;
            check!(
                log,
                next == generation + 1,
                "the hung generation was replaced"
            );
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::Unresponsive),
                "killed as unresponsive"
            );
            let misses = deadline_misses(&sink, &child);
            check!(
                log,
                misses == vec![1, 1, 2],
                "consecutive counter: {misses:?}"
            );
            host.shutdown().await;
        },
    );
}

/// A child that stops reading its stdin blocks only its own writer; requests
/// that expire behind that blocked write count as the child's deadline misses,
/// so it is killed as unresponsive even though they were never written.
#[test]
fn a_child_that_stops_reading_is_killed_as_unresponsive() {
    run(
        "a_child_that_stops_reading_is_killed_as_unresponsive",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("deaf", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "deaf"),
                    policy(&misses_only(&[
                        (Knob::DeadlineMissesBeforeKill, 3),
                        (Knob::MaxInFlight, 4),
                    ])),
                    vec![spec(&package, "deaf", "shared", &[])],
                ),
                &sink,
            ));
            let generation = ready(&host, &child, &log).await;
            let stopped = host
                .request(
                    &child,
                    OutboundCall::new("stop_reading", json!({})),
                    within(SLOW),
                )
                .await;
            check!(log, stopped.is_ok(), "{stopped:?}");
            // Each request is larger than any pipe buffer: whichever the
            // writer takes first blocks it for good, the others stay queued.
            let padding = "p".repeat(900 * 1024);
            let mut tasks = Vec::new();
            for index in 0..3 {
                let host = host.clone();
                let child = child.clone();
                let params = json!({"i": index, "pad": padding});
                tasks.push(tokio::spawn(async move {
                    host.request(&child, OutboundCall::new("hang", params), options(2000)).await
                }));
            }
            let mut written = Vec::new();
            for task in tasks {
                let outcome = task.await.expect("join");
                log.line(format!("{outcome:?}"));
                match outcome {
                    Err(RequestError::DeadlineExceeded { written: w }) => written.push(w),
                    other => panic!("unexpected outcome {other:?}"),
                }
            }
            written.sort_unstable();
            check!(
                log,
                written == vec![false, false, true],
                "only one request reached the blocked writer: {written:?}"
            );
            let next = ready_after(&host, &child, generation, &log).await;
            check!(log, next == generation + 1, "replaced");
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::Unresponsive),
                "killed as unresponsive"
            );
            host.shutdown().await;
        },
    );
}

/// A request that expires while the child is still handshaking was never the
/// child's to answer: it is not a deadline miss (the handshake timeout governs
/// a slow start), even with `deadline-misses-before-kill = 1`.
#[test]
fn a_request_expiring_during_the_handshake_is_not_a_miss() {
    run(
        "a_request_expiring_during_the_handshake_is_not_a_miss",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("slowstart", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "slowstart"),
                    policy(&misses_only(&[
                        (Knob::DeadlineMissesBeforeKill, 1),
                        (Knob::HandshakeTimeoutMs, 3000),
                        (Knob::RestartBudget, 0),
                    ])),
                    vec![spec(
                        &package,
                        "slowstart",
                        "shared",
                        &["--handshake".to_owned(), "hang".to_owned()],
                    )],
                ),
                &sink,
            );
            // Wait until the generation exists (spawned) but is not ready.
            sink.wait_until(SLOW, "spawned", |events| {
                events.iter().any(|event| {
                    matches!(
                        event.kind,
                        ah_plugin_host::HealthEventKind::Telemetry(Telemetry::Spawned { .. })
                    )
                })
            })
            .await;
            let expired =
                host.request(&child, OutboundCall::new("echo", json!({})), options(200)).await;
            log.line(format!("{expired:?}"));
            check!(
                log,
                expired == Err(RequestError::DeadlineExceeded { written: false }),
                "{expired:?}"
            );
            check!(
                log,
                wait_phase(&host, &child, ah_plugin_host::ChildPhase::Halted, SLOW).await,
                "halted after the handshake timeout"
            );
            check!(
                log,
                deadline_misses(&sink, &child).is_empty(),
                "no miss charged before the handshake"
            );
            check!(
                log,
                exit_fault(&sink, &child, 1) == Some(FaultKind::HandshakeTimeout),
                "the slow start ended by its own timeout: {:?}",
                exit_fault(&sink, &child, 1)
            );
            host.shutdown().await;
        },
    );
}

/// Only an on-time answer proves a child responsive again: a late answer to
/// a request that already missed its deadline does not reset the count, so
/// the next miss is the second consecutive one and kills the child.
#[test]
fn a_late_answer_does_not_reset_the_miss_count() {
    run(
        "a_late_answer_does_not_reset_the_miss_count",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("late-reset", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "late-reset"),
                    policy(&misses_only(&[
                        (Knob::DeadlineMissesBeforeKill, 2),
                        (Knob::MaxInFlight, 4),
                    ])),
                    vec![spec(
                        &package,
                        "late-reset",
                        "shared",
                        &["--announce".to_owned()],
                    )],
                ),
                &sink,
            );
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            let late = host
                .request(
                    &child,
                    OutboundCall::new("sleep", json!({"ms": 2500, "value": "late"})),
                    options(1000),
                )
                .await;
            check!(
                log,
                late == Err(RequestError::DeadlineExceeded { written: true }),
                "{late:?}"
            );
            // The orphan holds its queue slot until its late answer arrives.
            let answered_by = tokio::time::Instant::now() + SLOW;
            while host.queue_depth(&child) != Some(0) {
                check!(
                    log,
                    tokio::time::Instant::now() < answered_by,
                    "no late answer"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let _ = drain_inbound(&mut inbound, &log);
            check!(
                log,
                host.status(&child).expect("status").generation == generation,
                "still the same child"
            );
            let hung =
                host.request(&child, OutboundCall::new("hang", json!({})), options(1000)).await;
            check!(
                log,
                matches!(hung, Err(RequestError::DeadlineExceeded { .. })),
                "{hung:?}"
            );
            ready_after(&host, &child, generation, &log).await;
            check!(
                log,
                deadline_misses(&sink, &child) == vec![1, 2]
                    && exit_fault(&sink, &child, generation) == Some(FaultKind::Unresponsive),
                "the late answer did not reset the count: {:?}",
                deadline_misses(&sink, &child)
            );
            host.shutdown().await;
        },
    );
}

/// A cancel notification queued for a generation that ends before it is
/// written is dropped with that generation: it never reaches the replacement
/// (whose request ids it could otherwise confuse).
#[test]
fn control_lines_for_an_ended_generation_are_never_written_to_its_successor() {
    run(
        "control_lines_for_an_ended_generation_are_never_written_to_its_successor",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("stale-cancel", "shared");
            let host = std::sync::Arc::new(start(
                plan(
                    owner("daemon-ui", "stale-cancel"),
                    policy(&misses_only(&[
                        (Knob::DeadlineMissesBeforeKill, 1),
                        (Knob::MaxInFlight, 4),
                    ])),
                    vec![spec(
                        &package,
                        "stale-cancel",
                        "shared",
                        &["--announce".to_owned()],
                    )],
                ),
                &sink,
            ));
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            let stopped = host
                .request(
                    &child,
                    OutboundCall::new("stop_reading", json!({})),
                    within(SLOW),
                )
                .await;
            check!(log, stopped.is_ok(), "{stopped:?}");
            // Larger than any pipe buffer: the writer blocks inside it, so the
            // request's cancel notification can only wait in the control
            // queue until the generation is killed for the miss.
            let stuck = host
                .request(
                    &child,
                    OutboundCall::new("hang", json!({"pad": "p".repeat(900 * 1024)})),
                    options(1000),
                )
                .await;
            check!(
                log,
                stuck == Err(RequestError::DeadlineExceeded { written: true }),
                "{stuck:?}"
            );
            let next = ready_after(&host, &child, generation, &log).await;
            let echo = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 1})),
                    within(SLOW),
                )
                .await;
            check!(log, echo.is_ok(), "{echo:?}");
            // The echo's announcement and answer came after anything the
            // writer sent first (control lines take priority).
            let stale: Vec<(u64, String, Value)> = drain_inbound(&mut inbound, &log)
                .into_iter()
                .filter(|(g, method, _)| *g == next && method == "fixture/cancelled")
                .collect();
            check!(
                log,
                stale.is_empty(),
                "the new generation received a cancel for the old one: {stale:?}"
            );
            host.shutdown().await;
        },
    );
}

/// Once a generation is ending — here a graceful stop whose shutdown request
/// cannot even be written, because the child stopped reading and the writer
/// is blocked mid-write — a queued request that expires during the teardown is
/// not charged as a deadline miss (no spurious `DeadlineMissed` telemetry):
/// the generation is torn down anyway.
#[test]
fn a_queued_expiry_while_the_generation_ends_is_not_a_deadline_miss() {
    run(
        "a_queued_expiry_while_the_generation_ends_is_not_a_deadline_miss",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("ending", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "ending"),
                    policy(&misses_only(&[
                        (Knob::ShutdownGraceMs, 4_000),
                        (Knob::DeadlineMissesBeforeKill, 100),
                    ])),
                    vec![spec(&package, "ending", "shared", &[])],
                ),
                &sink,
            ));
            ready(&host, &child, &log).await;
            let stopped = host
                .request(
                    &child,
                    OutboundCall::new("stop_reading", json!({})),
                    within(SLOW),
                )
                .await;
            check!(log, stopped.is_ok(), "{stopped:?}");
            // Larger than any pipe buffer: the writer blocks inside the write.
            let big = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("echo", json!({"pad": "x".repeat(512 * 1024)})),
                        within(SLOW),
                    )
                    .await
                })
            };
            tokio::time::sleep(Duration::from_millis(500)).await;
            let queued = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("echo", json!({"value": "queued"})),
                        options(1_500),
                    )
                    .await
                })
            };
            tokio::time::sleep(Duration::from_millis(100)).await;
            let started = Instant::now();
            // Graceful: waits out the 4 s grace (the child never reads the
            // shutdown request), during which the queued request expires.
            check!(log, host.stop_child(&child).await, "stopped");
            let stopping = started.elapsed();
            let queued = queued.await.expect("join");
            let big = big.await.expect("join");
            let misses = deadline_misses(&sink, &child);
            log.line(format!(
                "stop took {stopping:?}; queued {queued:?}; big {big:?}; misses {misses:?}"
            ));
            check!(
                log,
                queued == Err(RequestError::DeadlineExceeded { written: false }),
                "the queued request: {queued:?}"
            );
            check!(
                log,
                stopping >= Duration::from_millis(1_500),
                "the stop ended before the queued request expired ({stopping:?})"
            );
            check!(
                log,
                misses.is_empty(),
                "deadline misses charged while the generation was ending: {misses:?}"
            );
        },
    );
}

/// Once a write to the child's stdin fails (the child closed it), the writer
/// stops: the request whose write failed is the child's to answer, but no
/// later request is taken from the queue and reported as written — it stays
/// queued (for a next generation) and expires as never written.
// Unix only: the fixture closes its stdin with `close(0)`; the writer logic
// under test is the same on every platform.
#[cfg(unix)]
#[test]
fn after_a_failed_stdin_write_no_later_request_is_taken_as_written() {
    run(
        "after_a_failed_stdin_write_no_later_request_is_taken_as_written",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("closed-stdin", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "closed-stdin"),
                    policy(&misses_only(&[(Knob::DeadlineMissesBeforeKill, 100)])),
                    vec![spec(&package, "closed-stdin", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &child, &log).await;
            let closed = host
                .request(
                    &child,
                    OutboundCall::new("close_stdin", json!({})),
                    within(SLOW),
                )
                .await;
            check!(log, closed.is_ok(), "{closed:?}");
            // The child closes its stdin right after answering; give it time,
            // so the next write fails rather than landing in the pipe first.
            tokio::time::sleep(Duration::from_millis(500)).await;
            // This write fails: the request was handed to the writer.
            let first = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 1})),
                    options(1_500),
                )
                .await;
            // The writer has stopped: this one is never taken from the queue.
            let second = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 2})),
                    options(1_500),
                )
                .await;
            log.line(format!("first {first:?}; second {second:?}"));
            host.cancel().await;
            check!(
                log,
                first == Err(RequestError::DeadlineExceeded { written: true }),
                "the request whose write failed: {first:?}"
            );
            check!(
                log,
                second == Err(RequestError::DeadlineExceeded { written: false }),
                "a request queued after the failed write was taken as written: {second:?}"
            );
        },
    );
}
