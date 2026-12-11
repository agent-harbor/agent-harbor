// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X10 verification: one OS process per `(plugin, isolation scope)` with
//! independent stdin, stdout, stderr, queue, deadline and restart circuit.

mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_plugin_host::{
    ChildKey, ChildPhase, CircuitState, FaultKind, Knob, OutboundCall, RequestError, Telemetry,
};
use serde_json::json;
use support::*;

/// How long the noisy child's stuck requests stall it. A wait, not an
/// assertion: the test proves the quiet child is served *during* the stall.
const STALL: Duration = Duration::from_secs(8);

/// One child stops reading, floods stdout (notifications) and stderr, fills
/// its queue, hangs and crashes, while a second child of the same owner keeps
/// answering every request. The decisive check is relative, not a latency
/// budget: while the noisy child's queue is full and its writer blocked, quiet
/// requests issued after that stall began complete before it ends — so no
/// write lock, queue or restart circuit couples them.
#[test]
fn rust_plugin_host_process_isolation_prevents_head_of_line_blocking() {
    run(
        "rust_plugin_host_process_isolation_prevents_head_of_line_blocking",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let overrides = with(
                FAST,
                &[
                    (Knob::QueueCapacity, 4),
                    (Knob::MaxInFlight, 2),
                    (Knob::DeadlineMissesBeforeKill, 2),
                    (Knob::AbandonGraceMs, 300_000),
                    (Knob::StderrMaxBytes, 64 * 1024),
                    (Knob::InboundQueueCapacity, 16),
                    (Knob::StableRecoveryMs, 600_000),
                ],
            );
            let noisy = key("noisy", "shared");
            let quiet = key("quiet", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "isolation"),
                    policy(&overrides),
                    vec![
                        spec(&package, "noisy", "shared", &[]),
                        spec(&package, "quiet", "shared", &[]),
                    ],
                ),
                &sink,
            ));
            ready(&host, &noisy, &log).await;
            let quiet_generation = ready(&host, &quiet, &log).await;
            let quiet_pid = host.status(&quiet).and_then(|s| s.pid);
            let noisy_pid = host.status(&noisy).and_then(|s| s.pid);
            check!(
                log,
                quiet_pid != noisy_pid,
                "children must be distinct processes"
            );

            // The quiet child is exercised continuously for as long as the
            // noisy child misbehaves; every request's interval is recorded.
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let served: Arc<Mutex<Vec<(Instant, Instant)>>> = Arc::new(Mutex::new(Vec::new()));
            let quiet_task = {
                let host = host.clone();
                let quiet = quiet.clone();
                let stop = stop.clone();
                let served = served.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut completed = 0u32;
                    while !stop.load(std::sync::atomic::Ordering::Acquire) {
                        let started = Instant::now();
                        let result = host
                            .request(
                                &quiet,
                                OutboundCall::new("echo", json!({"value": completed})),
                                within(SLOW),
                            )
                            .await;
                        match result {
                            Ok(value) if value["value"] == json!(completed) => {
                                served.lock().expect("served").push((started, Instant::now()));
                                completed += 1;
                            }
                            other => {
                                log.line(format!(
                                    "quiet request {completed} failed after {:?}: {other:?}",
                                    started.elapsed()
                                ));
                                panic!("quiet child was disturbed by the noisy child");
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    completed
                })
            };

            // 1. Flood stderr (8 MiB): drained and bounded, the request completes.
            let flooded = host
                .request(
                    &noisy,
                    OutboundCall::new("flood_stderr", json!({"bytes": 8 * 1024 * 1024})),
                    within(SLOW),
                )
                .await;
            log.line(format!("noisy flood_stderr: {flooded:?}"));
            check!(
                log,
                flooded.is_ok(),
                "stderr flood must not block the child"
            );
            let tail = stderr_tail_after(&host, &noisy, 8 * 1024 * 1024).await;
            check!(
                log,
                tail.stats.retained_bytes <= 64 * 1024 && tail.stats.total_bytes >= 8 * 1024 * 1024,
                "stderr must be drained and bounded: {:?}",
                tail.stats
            );

            // 2. Flood stdout with notifications nobody drains: only the noisy
            // child overflows its inbound queue and is killed.
            let _noisy_inbound = host.take_inbound(&noisy).expect("subscribe noisy");
            let generation = host.status(&noisy).expect("noisy").generation;
            let overflow = host
                .request(
                    &noisy,
                    OutboundCall::new("flood_notifications", json!({"count": 500, "size": 256})),
                    within(SLOW),
                )
                .await;
            log.line(format!("noisy flood_notifications: {overflow:?}"));
            check!(
                log,
                matches!(
                    overflow,
                    Err(RequestError::ChildFailed {
                        fault: FaultKind::InboundOverflow,
                        ..
                    })
                ),
                "inbound flood must fault the noisy child: {overflow:?}"
            );
            let generation = ready_after(&host, &noisy, generation, &log).await;

            // 3. Stop reading stdin, then fill the queue with requests larger
            // than any pipe buffer: the writer blocks on the first, the queue
            // fills, further requests are refused at once, and the stuck ones
            // miss their deadlines and get the child killed as unresponsive.
            let stopped = host
                .request(
                    &noisy,
                    OutboundCall::new("stop_reading", json!({})),
                    within(SLOW),
                )
                .await;
            check!(
                log,
                stopped.is_ok(),
                "stop_reading acknowledged: {stopped:?}"
            );
            let padding = "p".repeat(256 * 1024);
            let mut stuck = Vec::new();
            for index in 0..4 {
                let host = host.clone();
                let noisy = noisy.clone();
                let padding = padding.clone();
                stuck.push(tokio::spawn(async move {
                    host.request(
                        &noisy,
                        OutboundCall::new("hang", json!({"i": index, "pad": padding})),
                        within(STALL),
                    )
                    .await
                }));
            }
            let fill_deadline = tokio::time::Instant::now() + SLOW;
            while host.queue_depth(&noisy) != Some(4) {
                check!(
                    log,
                    tokio::time::Instant::now() < fill_deadline,
                    "the stuck requests never filled the queue"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let stall_began = Instant::now();
            // Refused while every stuck request is still pending: the refusal
            // did not wait for queue space.
            let refused =
                host.request(&noisy, OutboundCall::new("echo", json!({})), within(SLOW)).await;
            check!(
                log,
                refused == Err(RequestError::QueueFull),
                "a full queue must fail fast: {refused:?}"
            );
            check!(
                log,
                stuck.iter().all(|task| !task.is_finished()),
                "the refusal came while the queue was still stuck"
            );
            let mut stall_ended = None;
            for task in stuck {
                let outcome = task.await.expect("join stuck request");
                stall_ended.get_or_insert_with(Instant::now);
                log.line(format!("stuck noisy request: {outcome:?}"));
                check!(
                    log,
                    matches!(
                        outcome,
                        Err(RequestError::DeadlineExceeded { .. }
                            | RequestError::ChildFailed { .. })
                    ),
                    "stuck requests end by deadline or generation end: {outcome:?}"
                );
            }
            let stall_ended = stall_ended.expect("stall end");
            let during_stall = served
                .lock()
                .expect("served")
                .iter()
                .filter(|(started, finished)| *started >= stall_began && *finished <= stall_ended)
                .count();
            log.line(format!(
                "stall of {:?}: {during_stall} quiet requests began and finished inside it",
                stall_ended - stall_began
            ));
            check!(
                log,
                during_stall >= 1,
                "the quiet child was served while the noisy child was stalled"
            );
            let generation = ready_after(&host, &noisy, generation, &log).await;

            // 4. Crash outright.
            let crashed = host
                .request(
                    &noisy,
                    OutboundCall::new("exit", json!({"code": 9})),
                    within(SLOW),
                )
                .await;
            log.line(format!("noisy exit: {crashed:?}"));
            check!(
                log,
                matches!(
                    crashed,
                    Err(RequestError::ChildFailed {
                        fault: FaultKind::UnexpectedExit,
                        ..
                    })
                ),
                "crash surfaces as a typed child failure: {crashed:?}"
            );
            ready_after(&host, &noisy, generation, &log).await;

            stop.store(true, std::sync::atomic::Ordering::Release);
            let completed = quiet_task.await.expect("quiet task");
            log.line(format!("quiet completed {completed} requests"));
            check!(
                log,
                completed >= 3,
                "quiet child served throughout ({completed})"
            );

            // The quiet child never restarted, never faulted and kept its
            // closed circuit and empty stderr.
            let quiet_status = host.status(&quiet).expect("quiet");
            log.line(format!("quiet status: {quiet_status:?}"));
            check!(
                log,
                quiet_status.generation == quiet_generation
                    && quiet_status.phase == ChildPhase::Ready
                    && quiet_status.circuit == CircuitState::Closed
                    && quiet_status.pid == quiet_pid,
                "quiet child state must be untouched: {quiet_status:?}"
            );
            let quiet_exits = sink
                .telemetry(&quiet)
                .into_iter()
                .filter(|(_, _, t)| {
                    matches!(t, Telemetry::Exited(_) | Telemetry::DeadlineMissed { .. })
                })
                .count();
            check!(log, quiet_exits == 0, "quiet child recorded no faults");
            check!(
                log,
                host.stderr_tail(&quiet).expect("quiet stderr").stats.total_bytes == 0,
                "noisy stderr never reaches the quiet child"
            );

            // The noisy child's own record shows each failure mode.
            let faults: Vec<FaultKind> = sink
                .telemetry(&noisy)
                .into_iter()
                .filter_map(|(_, _, t)| match t {
                    Telemetry::Exited(report) => Some(report.fault),
                    _ => None,
                })
                .collect();
            log.line(format!("noisy faults: {faults:?}"));
            check!(
                log,
                faults
                    == vec![
                        FaultKind::InboundOverflow,
                        FaultKind::Unresponsive,
                        FaultKind::UnexpectedExit
                    ],
                "noisy faults recorded in order: {faults:?}"
            );
            check!(
                log,
                sink.transitions(&noisy).is_empty() && sink.transitions(&quiet).is_empty(),
                "transient crashes are telemetry only"
            );
            host.shutdown().await;
        },
    );
}

/// The host supervises exactly the children its plan names, one per
/// `(plugin, isolation scope)` — so one plugin serving two scopes is two
/// processes — and `children` lists their keys once each, in key order,
/// whatever order the plan gave them in.
///
/// This is the direct check of `PluginHost::children` ("every child key,
/// ordered"). Its only other caller is the fixture's owner mode, which takes
/// the first key of a one-child plan (`tree_containment`'s abrupt-owner-death
/// tests), so neither the completeness nor the order of the list was checked.
#[test]
fn the_host_lists_every_planned_child_once_in_key_order() {
    run(
        "the_host_lists_every_planned_child_once_in_key_order",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            // Planned out of key order on purpose.
            let host = start(
                plan(
                    owner("daemon-ui", "listing"),
                    policy(FAST),
                    vec![
                        spec(&package, "zeta", "shared", &[]),
                        spec(&package, "alpha", "tenant:t2", &[]),
                        spec(&package, "alpha", "tenant:t1", &[]),
                    ],
                ),
                &sink,
            );
            let expected = [
                key("alpha", "tenant:t1"),
                key("alpha", "tenant:t2"),
                key("zeta", "shared"),
            ];
            let listed: Vec<ChildKey> = host.children().cloned().collect();
            log.line(format!("children: {listed:?}"));
            check!(
                log,
                listed == expected,
                "every planned child is listed once, in key order: {listed:?}"
            );

            let mut pids = BTreeSet::new();
            for child in &listed {
                ready(&host, child, &log).await;
                let pid = host.status(child).and_then(|status| status.pid);
                log.line(format!("{child:?}: pid {pid:?}"));
                check!(
                    log,
                    pid.is_some(),
                    "a ready child runs a process: {child:?}"
                );
                pids.insert(pid);
            }
            check!(
                log,
                pids.len() == expected.len(),
                "one OS process per (plugin, isolation scope): {pids:?}"
            );
            check!(
                log,
                host.status(&key("alpha", "tenant:t3")).is_none(),
                "a key the plan does not name has no child"
            );
            host.shutdown().await;
        },
    );
}
