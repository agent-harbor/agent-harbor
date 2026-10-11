// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Abandoned requests (deadline, owner cancellation) can neither wedge a
//! child nor make it exceed its declared concurrency, and their late answers
//! can never complete another request.
//!
//! Policy under test (`specs/Plugin-Framework.md` §"Isolation, deadlines and
//! backpressure"): a written request that is abandoned keeps its in-flight
//! slot until the child answers it, for at most `abandon-grace-ms`; a child
//! still holding it then is killed (`abandoned-unanswered`). A queued request
//! that expires while every slot is held by such orphans is the child's
//! deadline miss. Both paths restart the child through the ordinary crash
//! accounting.
//!
//! The first three tests are the X10 slice-1 review repros (D1) with real
//! assertions: on the reviewed tree a concurrency-1 child wedged permanently
//! after one ignored or one cancelled-and-unanswered request.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ah_plugin_host::{
    CancellationToken, ChildPhase, FaultKind, HealthTransition, Knob, OutboundCall,
    PersistentReason, RequestError, RequestOptions, Telemetry,
};
use serde_json::{Value, json};
use support::*;

fn max_in_flight(n: u32) -> Vec<String> {
    vec!["--max-in-flight".to_owned(), n.to_string()]
}

/// A deadline for a request that must be written before it expires: a
/// slow-machine allowance for the write, not an asserted bound.
const WRITTEN: Duration = Duration::from_millis(1500);

fn announcing(n: u32) -> Vec<String> {
    [max_in_flight(n), vec!["--announce".to_owned()]].concat()
}

/// Send a `hang` the child will receive, then cancel it as soon as the child
/// announces that it received it (so it is certainly written).
async fn cancel_once_received(
    host: &Arc<ah_plugin_host::PluginHost<FixtureRuntime>>,
    child: &ah_plugin_host::ChildKey,
    inbound: &mut tokio::sync::mpsc::Receiver<ah_plugin_host::InboundMessage>,
    log: &TestLog,
    generation: u64,
) -> Result<Value, RequestError> {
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
    wait_notification(inbound, log, "fixture/received", |g, p| {
        g == generation && p["method"] == json!("hang")
    })
    .await;
    token.cancel();
    request.await.expect("join")
}

/// Review repro D1 (deadline path). A concurrency-1 child ignores one
/// request. Its slot is held by the orphan, so each later request expires in
/// the queue; those expiries are the child's misses, and the third kills it.
/// The replacement serves at once.
#[test]
fn one_ignored_request_does_not_wedge_a_concurrency_one_child() {
    run(
        "one_ignored_request_does_not_wedge_a_concurrency_one_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("wedge", "shared");
            // A long grace isolates the miss path (the grace path is below).
            let host = start(
                plan(
                    owner("active-proxy", "wedge"),
                    policy(&with(FAST, &[(Knob::AbandonGraceMs, 300_000)])),
                    vec![spec(&package, "wedge", "shared", &max_in_flight(1))],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            // The deadline only has to outlast writing the request.
            let ignored = host
                .request(
                    &child,
                    OutboundCall::new("hang", json!({})),
                    within(WRITTEN),
                )
                .await;
            log.line(format!("ignored request: {ignored:?}"));
            check!(
                log,
                ignored == Err(RequestError::DeadlineExceeded { written: true }),
                "{ignored:?}"
            );
            // Two requests starve behind the orphan holding the only slot.
            let mut starved = Vec::new();
            for index in 0..2 {
                let outcome = host
                    .request(
                        &child,
                        OutboundCall::new("echo", json!({"value": index})),
                        within(Duration::from_millis(300)),
                    )
                    .await;
                log.line(format!("starved echo {index}: {outcome:?}"));
                starved.push(outcome);
            }
            ready_after(&host, &child, generation, &log).await;
            let recovered = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "after"})),
                    within(SLOW),
                )
                .await;
            let misses = deadline_misses(&sink, &child);
            log.line(format!(
                "misses {misses:?}; transitions {:?}",
                sink.transitions(&child)
            ));
            check!(
                log,
                recovered.is_ok(),
                "the child never recovered: {recovered:?}"
            );
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::Unresponsive),
                "the wedged generation was killed as unresponsive"
            );
            check!(
                log,
                misses == vec![1, 2, 3],
                "the ignored request and two starved ones were the child's misses: {misses:?}"
            );
            check!(
                log,
                starved
                    .iter()
                    .all(|outcome| *outcome
                        == Err(RequestError::DeadlineExceeded { written: false })),
                "requests behind the orphan were never written to the wedged child: {starved:?}"
            );
            check!(
                log,
                host.status(&child).expect("status").generation > generation,
                "a new generation serves"
            );
            host.shutdown().await;
        },
    );
}

/// Review repro D1 (cancellation path). The owner cancels a request that the
/// child — like an MCP server — drops without answering. Cancellation is not
/// a miss, but the orphan may hold the only slot for `abandon-grace-ms` at
/// most: then the child is killed and a queued request is served by the
/// replacement.
#[test]
fn cancelled_unanswered_request_does_not_wedge_the_child() {
    run(
        "cancelled_unanswered_request_does_not_wedge_the_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("cancelwedge", "shared");
            let host = Arc::new(start(
                plan(
                    owner("active-proxy", "cancelwedge"),
                    policy(&with(
                        FAST,
                        &[
                            (Knob::AbandonGraceMs, 1000),
                            (Knob::DeadlineMissesBeforeKill, 1000),
                        ],
                    )),
                    vec![spec(&package, "cancelwedge", "shared", &announcing(1))],
                ),
                &sink,
            ));
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            let cancelled =
                cancel_once_received(&host, &child, &mut inbound, &log, generation).await;
            log.line(format!("cancelled: {cancelled:?}"));
            check!(
                log,
                cancelled == Err(RequestError::Cancelled),
                "{cancelled:?}"
            );
            // Queued behind the orphan; served once the grace expires and the
            // child is replaced (its deadline is a slow-machine allowance).
            let served = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "after"})),
                    within(SLOW),
                )
                .await;
            log.line(format!("queued echo: {served:?}"));
            check!(
                log,
                served.as_ref().map(|value| value["value"].clone()) == Ok(json!("after")),
                "the queued request was served: {served:?}"
            );
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::AbandonedUnanswered),
                "the child sitting on the cancelled request was killed after its grace"
            );
            check!(
                log,
                deadline_misses(&sink, &child).is_empty(),
                "owner cancellation is never the child's deadline miss"
            );
            let status = host.status(&child).expect("status");
            check!(
                log,
                status.generation > generation && status.phase == ChildPhase::Ready,
                "recovered on a new generation: {status:?}"
            );
            host.shutdown().await;
        },
    );
}

/// The grace path on its own: a written request whose deadline passed is
/// still unanswered when `abandon-grace-ms` ends, with no further traffic (so
/// no other miss): the child is killed and the next request is served by the
/// replacement.
#[test]
fn an_orphan_unanswered_past_its_grace_kills_the_child() {
    run(
        "an_orphan_unanswered_past_its_grace_kills_the_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("grace", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "grace"),
                    policy(&with(
                        FAST,
                        &[
                            (Knob::AbandonGraceMs, 500),
                            (Knob::DeadlineMissesBeforeKill, 1000),
                            (Knob::MaxInFlight, 4),
                        ],
                    )),
                    vec![spec(&package, "grace", "shared", &[])],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            let ignored = host
                .request(
                    &child,
                    OutboundCall::new("hang", json!({})),
                    within(WRITTEN),
                )
                .await;
            check!(
                log,
                ignored == Err(RequestError::DeadlineExceeded { written: true }),
                "{ignored:?}"
            );
            let next = ready_after(&host, &child, generation, &log).await;
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::AbandonedUnanswered),
                "killed for the unanswered orphan: {:?}",
                sink.telemetry(&child)
            );
            check!(
                log,
                deadline_misses(&sink, &child) == vec![1],
                "only the request itself was a miss: {:?}",
                deadline_misses(&sink, &child)
            );
            let echo = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 2})),
                    within(SLOW),
                )
                .await;
            check!(log, echo.is_ok() && next > generation, "{echo:?}");
            host.shutdown().await;
        },
    );
}

/// A child that honours the contract — it answers a request it was told to
/// cancel — releases the slot at once and keeps its generation: the grace
/// only removes children that sit on abandoned work.
#[test]
fn a_child_that_answers_cancelled_requests_keeps_its_generation() {
    run(
        "a_child_that_answers_cancelled_requests_keeps_its_generation",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("polite", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "polite"),
                    policy(&with(FAST, &[(Knob::AbandonGraceMs, 1000)])),
                    vec![spec(
                        &package,
                        "polite",
                        "shared",
                        &[announcing(1), vec!["--answer-cancelled".to_owned()]].concat(),
                    )],
                ),
                &sink,
            );
            let host = Arc::new(host);
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            for round in 0..3 {
                let cancelled =
                    cancel_once_received(&host, &child, &mut inbound, &log, generation).await;
                check!(
                    log,
                    cancelled == Err(RequestError::Cancelled),
                    "{cancelled:?}"
                );
                let echo = host
                    .request(
                        &child,
                        OutboundCall::new("echo", json!({"value": round})),
                        within(SLOW),
                    )
                    .await;
                check!(
                    log,
                    echo.as_ref().map(|value| value["value"].clone()) == Ok(json!(round)),
                    "the slot was released by the child's answer: {echo:?}"
                );
            }
            // Outlive the grace: a resolved orphan is not killed later.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let status = host.status(&child).expect("status");
            log.line(format!("status {status:?}"));
            check!(
                log,
                status.generation == generation && status.phase == ChildPhase::Ready,
                "never restarted: {status:?}"
            );
            check!(
                log,
                !sink.telemetry(&child).iter().any(|(_, _, t)| matches!(t, Telemetry::Exited(_))),
                "no exit recorded"
            );
            host.shutdown().await;
        },
    );
}

/// Concurrency 2, cancellation path. Two cancelled orphans hold both slots:
/// the queued requests are never written to that generation (the child never
/// sees more than two requests at once), and after the grace they are served
/// by the replacement — which again never sees more than two.
#[test]
fn cancelled_orphans_never_exceed_negotiated_concurrency() {
    run(
        "cancelled_orphans_never_exceed_negotiated_concurrency",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("pair", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "pair"),
                    policy(&with(
                        FAST,
                        &[
                            (Knob::AbandonGraceMs, 1500),
                            (Knob::DeadlineMissesBeforeKill, 1000),
                        ],
                    )),
                    vec![spec(
                        &package,
                        "pair",
                        "shared",
                        &[
                            "--max-in-flight".to_owned(),
                            "2".to_owned(),
                            "--announce".to_owned(),
                        ],
                    )],
                ),
                &sink,
            ));
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let generation = ready(&host, &child, &log).await;
            check!(
                log,
                host.status(&child).and_then(|s| s.max_in_flight) == Some(2),
                "negotiated 2"
            );
            let token = CancellationToken::new();
            let mut hangs = Vec::new();
            for index in 0..2 {
                let host = host.clone();
                let child = child.clone();
                let token = token.clone();
                hangs.push(tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("hang", json!({"i": index})),
                        RequestOptions {
                            deadline: None,
                            cancel: Some(token),
                        },
                    )
                    .await
                }));
            }
            for _ in 0..2 {
                wait_notification(&mut inbound, &log, "fixture/received", |g, p| {
                    g == generation && p["method"] == json!("hang")
                })
                .await;
            }
            token.cancel();
            for hang in hangs {
                let outcome = hang.await.expect("join");
                check!(log, outcome == Err(RequestError::Cancelled), "{outcome:?}");
            }
            let mut echoes = Vec::new();
            for index in 0..3 {
                let host = host.clone();
                let child = child.clone();
                echoes.push(tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("echo", json!({"value": index})),
                        within(SLOW),
                    )
                    .await
                }));
            }
            for (index, echo) in echoes.into_iter().enumerate() {
                let outcome = echo.await.expect("join");
                check!(
                    log,
                    outcome.as_ref().map(|value| value["value"].clone()) == Ok(json!(index)),
                    "{outcome:?}"
                );
            }
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::AbandonedUnanswered),
                "the generation holding two orphans was replaced"
            );
            let received: Vec<(u64, Value)> = drain_inbound(&mut inbound, &log)
                .into_iter()
                .filter(|(_, method, _)| method == "fixture/received")
                .map(|(g, _, p)| (g, p["method"].clone()))
                .collect();
            check!(
                log,
                !received.iter().any(|(g, method)| *g == generation && *method == json!("echo")),
                "nothing beyond the two orphans reached the saturated generation: {received:?}"
            );
            let stats = fixture_stats(&host, &child).await;
            log.line(format!("replacement stats {stats}"));
            check!(
                log,
                stats["max_outstanding"].as_i64().is_some_and(|max| max <= 2),
                "the replacement never held more than its declared concurrency: {stats}"
            );
            host.shutdown().await;
        },
    );
}

/// Concurrency 2, deadline path. Two ignored requests miss their deadlines
/// and, as orphans, hold both slots; a request queued behind them expires as
/// the third miss and kills the child; the replacement serves.
#[test]
fn deadline_orphans_saturating_concurrency_two_kill_the_child() {
    run(
        "deadline_orphans_saturating_concurrency_two_kill_the_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("pair-deadline", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "pair-deadline"),
                    policy(&with(
                        FAST,
                        &[
                            (Knob::AbandonGraceMs, 300_000),
                            (Knob::DeadlineMissesBeforeKill, 3),
                        ],
                    )),
                    vec![spec(&package, "pair-deadline", "shared", &max_in_flight(2))],
                ),
                &sink,
            ));
            let generation = ready(&host, &child, &log).await;
            let mut hangs = Vec::new();
            for index in 0..2 {
                let host = host.clone();
                let child = child.clone();
                hangs.push(tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("hang", json!({"i": index})),
                        within(WRITTEN),
                    )
                    .await
                }));
            }
            for hang in hangs {
                let outcome = hang.await.expect("join");
                check!(
                    log,
                    outcome == Err(RequestError::DeadlineExceeded { written: true }),
                    "{outcome:?}"
                );
            }
            let starved = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({})),
                    within(Duration::from_millis(300)),
                )
                .await;
            log.line(format!("starved: {starved:?}"));
            let next = ready_after(&host, &child, generation, &log).await;
            check!(
                log,
                starved == Err(RequestError::DeadlineExceeded { written: false }),
                "{starved:?}"
            );
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::Unresponsive),
                "killed by the third miss"
            );
            // The two orphans expire together, so their misses may be
            // recorded in either order.
            let mut misses = deadline_misses(&sink, &child);
            misses.sort_unstable();
            check!(log, misses == vec![1, 2, 3], "{misses:?}");
            let echo = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 1})),
                    within(SLOW),
                )
                .await;
            check!(log, echo.is_ok() && next == generation + 1, "{echo:?}");
            host.shutdown().await;
        },
    );
}

/// A late answer to an orphan is matched to the orphan's own id and dropped;
/// it never completes the request written after it, and it is not a protocol
/// violation.
#[test]
fn a_late_orphan_answer_never_completes_another_request() {
    run(
        "a_late_orphan_answer_never_completes_another_request",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("late-orphan", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "late-orphan"),
                    policy(&with(FAST, &[(Knob::AbandonGraceMs, 300_000)])),
                    vec![spec(&package, "late-orphan", "shared", &max_in_flight(2))],
                ),
                &sink,
            ));
            let generation = ready(&host, &child, &log).await;
            let late = host
                .request(
                    &child,
                    OutboundCall::new("sleep", json!({"ms": 4000, "value": "late"})),
                    within(WRITTEN),
                )
                .await;
            check!(
                log,
                late == Err(RequestError::DeadlineExceeded { written: true }),
                "{late:?}"
            );
            // Written while the orphan is pending; answered well after it.
            let own = host
                .request(
                    &child,
                    OutboundCall::new("sleep", json!({"ms": 6000, "value": "own"})),
                    within(SLOW),
                )
                .await;
            log.line(format!("own: {own:?}"));
            check!(
                log,
                own.as_ref().map(|value| value["value"].clone()) == Ok(json!("own")),
                "the second request received its own answer: {own:?}"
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

/// The Active Proxy configuration of "a deadline breach opens the circuit":
/// `deadline-misses-before-kill = 1` and `max-crashes = 1`. One hung request
/// kills the child, the crash opens the circuit with one persistent
/// transition, and the next request fails fast instead of paying the timeout
/// again.
#[test]
fn one_deadline_breach_can_open_the_circuit() {
    run(
        "one_deadline_breach_can_open_the_circuit",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("breach", "shared");
            let host = start(
                plan(
                    owner("active-proxy", "breach"),
                    policy(&with(
                        FAST,
                        &[
                            (Knob::DeadlineMissesBeforeKill, 1),
                            (Knob::MaxCrashes, 1),
                            (Knob::RestartMaxDelayMs, 600_000),
                            (Knob::StableRecoveryMs, 600_000),
                        ],
                    )),
                    vec![spec(&package, "breach", "shared", &[])],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            let breach = host
                .request(
                    &child,
                    OutboundCall::new("hang", json!({})),
                    within(WRITTEN),
                )
                .await;
            check!(
                log,
                breach == Err(RequestError::DeadlineExceeded { written: true }),
                "{breach:?}"
            );
            check!(
                log,
                wait_phase(&host, &child, ChildPhase::Open, SLOW).await,
                "circuit opened: {:?}",
                host.status(&child)
            );
            // A long deadline the request must not pay.
            let refused =
                host.request(&child, OutboundCall::new("echo", json!({})), within(SLOW)).await;
            check!(
                log,
                refused
                    == Err(RequestError::CircuitOpen {
                        reason: PersistentReason::CrashThreshold
                    }),
                "{refused:?}"
            );
            check!(
                log,
                exit_fault(&sink, &child, generation) == Some(FaultKind::Unresponsive),
                "the breach killed the child"
            );
            let transitions: Vec<HealthTransition> =
                sink.transitions(&child).into_iter().map(|(_, t)| t).collect();
            check!(
                log,
                matches!(
                    transitions.as_slice(),
                    [HealthTransition::CrashLoop {
                        reason: PersistentReason::CrashThreshold,
                        ..
                    }]
                ),
                "one persistent transition: {transitions:?}"
            );
            host.shutdown().await;
        },
    );
}

/// Owner cancellation is never the child's deadline miss — not even for a
/// request starved behind an orphan that holds the child's only slot.
#[test]
fn cancelling_a_starved_request_is_not_a_miss() {
    run(
        "cancelling_a_starved_request_is_not_a_miss",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("starved-cancel", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "starved-cancel"),
                    policy(&with(
                        FAST,
                        &[
                            (Knob::AbandonGraceMs, 300_000),
                            (Knob::DeadlineMissesBeforeKill, 1000),
                        ],
                    )),
                    vec![spec(
                        &package,
                        "starved-cancel",
                        "shared",
                        &max_in_flight(1),
                    )],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            let ignored = host
                .request(
                    &child,
                    OutboundCall::new("hang", json!({})),
                    within(WRITTEN),
                )
                .await;
            check!(
                log,
                ignored == Err(RequestError::DeadlineExceeded { written: true }),
                "{ignored:?}"
            );
            for _ in 0..3 {
                let token = CancellationToken::new();
                token.cancel();
                let cancelled = host
                    .request(
                        &child,
                        OutboundCall::new("echo", json!({})),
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
            }
            let misses = deadline_misses(&sink, &child);
            check!(
                log,
                misses == vec![1],
                "only the ignored request was a miss: {misses:?}"
            );
            check!(
                log,
                host.status(&child).expect("status").generation == generation,
                "nothing killed the child"
            );
            host.shutdown().await;
        },
    );
}

/// R5: `queue-capacity` bounds what a child's queue retains. A flood of
/// requests that are admitted and then abandoned while queued — behind one
/// slow but on-time request holding the only slot — leaves nothing behind:
/// each withdrawn request leaves the queue with its payload at once, so
/// neither the queue nor this process's memory grows with the flood (on the
/// reviewed tree 1000 × 256 KiB abandoned with `queue-capacity = 2` grew the
/// resident set by ~255 MiB). Such expiries are not the child's deadline
/// misses: a slow child that answers on time is never killed for them, so they
/// never open its circuit.
#[test]
fn a_flood_of_abandoned_queued_requests_keeps_the_queue_and_memory_bounded() {
    run(
        "a_flood_of_abandoned_queued_requests_keeps_the_queue_and_memory_bounded",
        TEST_BUDGET,
        |log| async move {
            const FLOOD: u32 = 1000;
            const PAD: usize = 256 * 1024;
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("membound", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "membound"),
                    policy(&with(
                        FAST,
                        &[(Knob::MaxInFlight, 1), (Knob::QueueCapacity, 2)],
                    )),
                    vec![spec(&package, "membound", "shared", &[])],
                ),
                &sink,
            ));
            let generation = ready(&host, &child, &log).await;
            // One legitimate, slow, on-time request holds the only slot.
            let blocker = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("sleep", json!({"ms": 60_000, "value": "slow"})),
                        within(SLOW),
                    )
                    .await
                })
            };
            let deadline = tokio::time::Instant::now() + SLOW;
            while host.queued(&child) != Some((0, 0)) || host.queue_depth(&child) != Some(1) {
                check!(
                    log,
                    tokio::time::Instant::now() < deadline,
                    "the blocker was never written"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let pad = "x".repeat(PAD);
            let before = resident_kib();
            let (mut admitted, mut full, mut retained) = (0u32, 0u32, (0usize, 0usize));
            for _ in 0..FLOOD {
                match host
                    .request(
                        &child,
                        OutboundCall::new("echo", json!({"pad": pad})),
                        within(Duration::from_millis(1)),
                    )
                    .await
                {
                    Err(RequestError::DeadlineExceeded { written: false }) => admitted += 1,
                    Err(RequestError::QueueFull) => full += 1,
                    other => log.line(format!("unexpected: {other:?}")),
                }
                let now = host.queued(&child).unwrap_or_default();
                retained = (retained.0.max(now.0), retained.1.max(now.1));
            }
            let after = resident_kib();
            let grown_mib = after.saturating_sub(before) / 1024;
            let status = host.status(&child).expect("status");
            log.line(format!(
                "queue-capacity 2: {admitted} admitted then abandoned, {full} QueueFull; \
                 most retained after an abandonment {retained:?}; resident {before} KiB -> \
                 {after} KiB (+{grown_mib} MiB); depth {:?}; generation {generation} -> {}",
                host.queue_depth(&child),
                status.generation
            ));
            host.cancel().await;
            let _ = blocker.await;
            check!(
                log,
                admitted == FLOOD,
                "every request was admitted and abandoned ({admitted}, {full} QueueFull)"
            );
            check!(
                log,
                retained == (0, 0),
                "abandoned requests stayed queued: {retained:?}"
            );
            check!(
                log,
                grown_mib < 64,
                "{admitted} abandoned queued requests grew the resident set by ~{grown_mib} MiB \
                 with queue-capacity 2"
            );
            let misses = deadline_misses(&sink, &child);
            check!(
                log,
                status.generation == generation && misses.is_empty(),
                "expiries behind an on-time child were charged: generation {generation} -> {}, \
                 misses {misses:?}",
                status.generation
            );
        },
    );
}

/// Requests still queued when their child stops are released — capacity
/// slot, payload and all — by the stop itself, not only when their callers
/// next poll: here the callers' futures are left unpolled during the stop,
/// and the queue is empty when it returns. Polled afterwards they report the
/// shutdown.
#[test]
fn a_stop_releases_queued_requests_whose_callers_are_not_polled() {
    run(
        "a_stop_releases_queued_requests_whose_callers_are_not_polled",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("unpolled", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "unpolled"),
                    policy(&with(
                        FAST,
                        &[(Knob::MaxInFlight, 1), (Knob::QueueCapacity, 4)],
                    )),
                    vec![spec(&package, "unpolled", "shared", &[])],
                ),
                &sink,
            ));
            ready(&host, &child, &log).await;
            let blocker = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("sleep", json!({"ms": 60_000, "value": "slow"})),
                        within(SLOW),
                    )
                    .await
                })
            };
            let deadline = tokio::time::Instant::now() + SLOW;
            while host.queue_depth(&child) != Some(1) || host.queued(&child) != Some((0, 0)) {
                check!(
                    log,
                    tokio::time::Instant::now() < deadline,
                    "the blocker was never written"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // Two requests, each polled just far enough to be queued.
            let mut first = Box::pin(host.request(
                &child,
                OutboundCall::new("echo", json!({"value": 1})),
                within(SLOW),
            ));
            let mut second = Box::pin(host.request(
                &child,
                OutboundCall::new("echo", json!({"value": 2})),
                within(SLOW),
            ));
            for future in [&mut first, &mut second] {
                let pending =
                    tokio::time::timeout(Duration::from_millis(100), future.as_mut()).await;
                check!(
                    log,
                    pending.is_err(),
                    "a queued request completed: {pending:?}"
                );
            }
            let before = host.queued(&child);
            check!(
                log,
                before.map(|(count, _)| count) == Some(2),
                "queued {before:?}"
            );
            check!(log, host.stop_child(&child).await, "stopped");
            let after = host.queued(&child);
            let depth = host.queue_depth(&child);
            log.line(format!(
                "queued before the stop {before:?}, after {after:?}, depth {depth:?}"
            ));
            check!(
                log,
                after == Some((0, 0)) && depth == Some(0),
                "the stop left queued requests behind: {after:?}, depth {depth:?}"
            );
            let (first, second) = (first.await, second.await);
            log.line(format!("callers: {first:?}, {second:?}"));
            check!(
                log,
                first == Err(RequestError::ShuttingDown)
                    && second == Err(RequestError::ShuttingDown),
                "callers: {first:?}, {second:?}"
            );
            let _ = blocker.await;
        },
    );
}
