// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Races between owners and the per-child supervisor.
//!
//! * Status reads never deadlock against status publication (review defect
//!   D2: `PluginHost::request` once held the status `watch`'s read guard while
//!   taking it a second time, so a supervisor `send_replace` queued between
//!   the two reads blocked both — and the slot's state mutex with them).
//! * `start_child` never overlaps a supervisor that is still finishing.

mod support;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use ah_plugin_host::{
    ChildPhase, HealthEvent, HealthEventKind, Knob, OutboundCall, PluginHealthSink, PluginHost,
    RequestError, Telemetry,
};
use serde_json::json;
use support::*;

/// How long the status-race stress runs (each iteration takes microseconds).
const STRESS: Duration = Duration::from_secs(4);

/// Owner threads hammer `request` (and `status`) on a child whose circuit is
/// halted, while another thread keeps resetting the circuit, so the supervisor
/// republishes the status (Starting → Halted) thousands of times. With the
/// D2 pattern this deadlocks within the run (verified by reintroducing it);
/// the fixed host must let every thread finish.
///
/// The halted child never runs: its executable is a one-byte file whose bytes
/// were changed after planning, so every probe fails verification at once.
/// Deadlock detection does not depend on the Tokio runtime under test (whose
/// workers would be the ones blocked): the test thread waits on a std channel.
#[test]
fn status_reads_never_deadlock_against_status_publication() {
    run(
        "status_reads_never_deadlock_against_status_publication",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let tiny = package.dir.path().join("bin").join("tiny");
            std::fs::write(&tiny, b"x").expect("write tiny executable");
            let mut child_spec = spec(&package, "racy", "shared", &[]);
            child_spec.executable = std::path::PathBuf::from("bin").join("tiny");
            child_spec.executable_digest = ah_plugin_host::Digest::of_bytes(b"x");
            let plan = plan(owner("daemon-ui", "racy"), policy(FAST), vec![child_spec]);
            std::fs::write(&tiny, b"y").expect("drift tiny executable");
            let sink = RecordingSink::new(&log);
            let host = Arc::new(start(plan, &sink));
            let child = key("racy", "shared");
            check!(
                log,
                wait_phase(&host, &child, ChildPhase::Halted, SLOW).await,
                "halted on integrity failure: {:?}",
                host.status(&child)
            );
            let handle = tokio::runtime::Handle::current();
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(AtomicU64::new(0));
            let resets = Arc::new(AtomicU64::new(0));
            let (done_tx, done_rx) = mpsc::channel::<&'static str>();
            let unexpected: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
            let mut threads = Vec::new();
            for _ in 0..6 {
                let (host, child, stop, requests, handle, done, unexpected) = (
                    host.clone(),
                    child.clone(),
                    stop.clone(),
                    requests.clone(),
                    handle.clone(),
                    done_tx.clone(),
                    unexpected.clone(),
                );
                threads.push(std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let outcome = handle.block_on(host.request(
                            &child,
                            OutboundCall::new("echo", json!({})),
                            within(Duration::from_millis(50)),
                        ));
                        // Fast refusal while open/halted; a request that slips
                        // into a probe's start-up window queues and either
                        // withdraws on the next refusal or expires.
                        if !matches!(
                            outcome,
                            Err(RequestError::CircuitOpen { .. }
                                | RequestError::DeadlineExceeded { written: false })
                        ) {
                            unexpected
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(format!("{outcome:?}"));
                            break;
                        }
                        let _ = host.status(&child);
                        requests.fetch_add(1, Ordering::Relaxed);
                    }
                    let _ = done.send("requester");
                }));
            }
            {
                let (host, child, stop, resets, done) = (
                    host.clone(),
                    child.clone(),
                    stop.clone(),
                    resets.clone(),
                    done_tx.clone(),
                );
                threads.push(std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        if host.reset_circuit(&child) {
                            resets.fetch_add(1, Ordering::Relaxed);
                        }
                        std::thread::yield_now();
                    }
                    let _ = done.send("resetter");
                }));
            }
            drop(done_tx);
            let expected = threads.len();
            // The waiting happens on a blocking thread so this test's own
            // runtime task cannot be starved by a deadlocked worker.
            let verdict = tokio::task::spawn_blocking(move || {
                std::thread::sleep(STRESS);
                stop.store(true, Ordering::Relaxed);
                let deadline = Instant::now() + Duration::from_secs(60);
                let mut finished = 0;
                while finished < expected {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match done_rx.recv_timeout(left) {
                        Ok(_) => finished += 1,
                        Err(_) => return Err(finished),
                    }
                }
                Ok(finished)
            })
            .await
            .expect("join waiter");
            log.line(format!(
                "verdict {verdict:?}: {} requests, {} resets",
                requests.load(Ordering::Relaxed),
                resets.load(Ordering::Relaxed)
            ));
            check!(
                log,
                verdict.is_ok(),
                "owner threads deadlocked against status publication ({verdict:?} finished)"
            );
            let unexpected = unexpected.lock().expect("unexpected").clone();
            check!(
                log,
                unexpected.is_empty(),
                "unexpected outcomes: {unexpected:?}"
            );
            check!(
                log,
                resets.load(Ordering::Relaxed) > 10 && requests.load(Ordering::Relaxed) > 1000,
                "the race was exercised"
            );
            for thread in threads {
                thread.join().expect("stress thread");
            }
            host.shutdown().await;
        },
    );
}

/// A sink that is slow to record a child's `Stopped` telemetry (a sink may
/// legitimately be slow; it only delays its own child).
#[derive(Clone)]
struct SlowStopSink {
    inner: RecordingSink,
}

impl PluginHealthSink for SlowStopSink {
    fn record(&self, event: HealthEvent) {
        if matches!(event.kind, HealthEventKind::Telemetry(Telemetry::Stopped)) {
            // `block_in_place` hands this worker's queued tasks (including a
            // task this one just woke, which Tokio parks in the worker's
            // unstealable LIFO slot) to another thread, so the owner really
            // runs concurrently with the slow sink.
            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(500)));
        }
        self.inner.record(event);
    }
}

/// An owner that restarts a child the moment it observes `Stopped` must get a
/// clean new supervisor: the old one has already finished all of its cleanup
/// (so its `Stopped` telemetry precedes the new `Spawned`, and it cannot fail
/// requests meant for the new generation), and the new one is the one a later
/// `stop_child` waits for.
#[test]
fn start_child_never_overlaps_a_finishing_supervisor() {
    run(
        "start_child_never_overlaps_a_finishing_supervisor",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let recording = RecordingSink::new(&log);
            let child = key("restartable", "shared");
            let heartbeat = package.scratch("child");
            let host = Arc::new(
                PluginHost::start_with_options(
                    plan(
                        owner("daemon-ui", "restartable"),
                        policy(&with(FAST, &[(Knob::ShutdownGraceMs, 0)])),
                        vec![spec(
                            &package,
                            "restartable",
                            "shared",
                            &["--heartbeat".to_owned(), arg(&heartbeat)],
                        )],
                    ),
                    FixtureRuntime,
                    Arc::new(SlowStopSink {
                        inner: recording.clone(),
                    }),
                    options(ah_plugin_host::LinuxCgroupUse::default()),
                )
                .expect("start host"),
            );
            let first = ready(&host, &child, &log).await;
            let watcher = {
                let host = host.clone();
                let child = child.clone();
                let mut status = host.watch_status(&child).expect("watch");
                tokio::spawn(async move {
                    // Every phase published until `Stopped` (the slow sink holds
                    // the old supervisor in its cleanup, so none is skipped).
                    let mut phases = Vec::new();
                    loop {
                        let phase = status.borrow_and_update().phase;
                        if phases.last() != Some(&phase) {
                            phases.push(phase);
                        }
                        if phase == ChildPhase::Stopped {
                            break;
                        }
                        status.changed().await.expect("status");
                    }
                    let restarted = host.start_child(&child);
                    let served = host
                        .request(
                            &child,
                            OutboundCall::new("echo", json!({"value": 1})),
                            within(SLOW),
                        )
                        .await;
                    (phases, restarted, served)
                })
            };
            check!(log, host.stop_child(&child).await, "stopped");
            let (phases, restarted, served) = watcher.await.expect("watcher");
            log.line(format!(
                "phases {phases:?}; restarted {restarted}; served {served:?}"
            ));
            check!(
                log,
                // The watcher may first look after teardown began.
                phases.ends_with(&[ChildPhase::Terminating, ChildPhase::Stopped])
                    && phases.iter().all(|phase| {
                        matches!(
                            phase,
                            ChildPhase::Ready | ChildPhase::Terminating | ChildPhase::Stopped
                        )
                    }),
                "teardown is reported as Terminating until the cleanup is done: {phases:?}"
            );
            check!(log, restarted, "start_child accepted the stopped child");
            check!(
                log,
                served.as_ref().map(|value| value["value"].clone()) == Ok(json!(1)),
                "the new generation serves (nothing failed it as shutting down): {served:?}"
            );
            let telemetry = recording.telemetry(&child);
            let stopped_at = telemetry
                .iter()
                .position(|(_, g, t)| *g == first && *t == Telemetry::Stopped)
                .expect("old supervisor's Stopped");
            let spawned_at = telemetry
                .iter()
                .position(|(_, g, t)| *g > first && matches!(t, Telemetry::Spawned { .. }))
                .expect("new supervisor's Spawned");
            check!(
                log,
                stopped_at < spawned_at,
                "the old supervisor finished before the new one began: {telemetry:?}"
            );
            // The new supervisor is the tracked one: stopping it waits for it
            // and its process tree — observed alive first — dies.
            wait_heartbeat_alive(&heartbeat, &log).await;
            check!(log, host.stop_child(&child).await, "stopped again");
            check!(
                log,
                host.status(&child).expect("status").phase == ChildPhase::Stopped,
                "stopped"
            );
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
        },
    );
}

/// A sink that holds a child's `Stopped` telemetry — and so the supervisor's
/// final cleanup, after it already failed every queued request — until the
/// test lets it go.
#[derive(Clone)]
struct GateStopSink {
    inner: RecordingSink,
    holding: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
}

impl PluginHealthSink for GateStopSink {
    fn record(&self, event: HealthEvent) {
        if matches!(event.kind, HealthEventKind::Telemetry(Telemetry::Stopped)) {
            self.holding.store(true, Ordering::Release);
            let deadline = Instant::now() + SLOW;
            tokio::task::block_in_place(|| {
                while !self.release.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
        self.inner.record(event);
    }
}

/// A request admitted while its child is stopping can be queued after the
/// supervisor already failed the queue; it must fail as soon as `Stopped` is
/// published instead of waiting out its (here two-minute) deadline.
#[test]
fn a_request_queued_while_the_child_stops_fails_when_it_stops() {
    run(
        "a_request_queued_while_the_child_stops_fails_when_it_stops",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let recording = RecordingSink::new(&log);
            let holding = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            let child = key("stopping", "shared");
            let host = Arc::new(
                PluginHost::start_with_options(
                    plan(
                        owner("daemon-ui", "stopping"),
                        policy(&with(FAST, &[(Knob::ShutdownGraceMs, 0)])),
                        vec![spec(&package, "stopping", "shared", &[])],
                    ),
                    FixtureRuntime,
                    Arc::new(GateStopSink {
                        inner: recording.clone(),
                        holding: holding.clone(),
                        release: release.clone(),
                    }),
                    options(ah_plugin_host::LinuxCgroupUse::default()),
                )
                .expect("start host"),
            );
            ready(&host, &child, &log).await;
            let stopper = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move { host.stop_child(&child).await })
            };
            let held_by = tokio::time::Instant::now() + SLOW;
            while !holding.load(Ordering::Acquire) {
                check!(
                    log,
                    tokio::time::Instant::now() < held_by,
                    "cleanup never reached"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            check!(
                log,
                host.status(&child).expect("status").phase == ChildPhase::Terminating,
                "still terminating while the cleanup is held"
            );
            let late = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(&child, OutboundCall::new("echo", json!({})), within(SLOW)).await
                })
            };
            // Let the late request reach the queue, then let the cleanup end.
            let queued_by = tokio::time::Instant::now() + SLOW;
            while host.queue_depth(&child) != Some(1) {
                check!(log, tokio::time::Instant::now() < queued_by, "never queued");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let released_at = Instant::now();
            release.store(true, Ordering::Release);
            let outcome = late.await.expect("join");
            log.line(format!(
                "late request: {outcome:?} after {:?}",
                released_at.elapsed()
            ));
            check!(
                log,
                outcome == Err(RequestError::ShuttingDown),
                "the queued request fails when the child stops: {outcome:?}"
            );
            check!(log, stopper.await.expect("join stopper"), "stopped");
            check!(
                log,
                host.queue_depth(&child) == Some(0),
                "the withdrawn request released its queue slot"
            );
        },
    );
}

/// An owner notification still queued when its child stops belongs to that
/// child's life: it is dropped with the stopped supervisor and never reaches
/// the child that `start_child` starts later.
#[test]
fn notifications_queued_while_stopping_never_reach_the_restarted_child() {
    run(
        "notifications_queued_while_stopping_never_reach_the_restarted_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let recording = RecordingSink::new(&log);
            let holding = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            let child = key("pinged", "shared");
            let host = Arc::new(
                PluginHost::start_with_options(
                    plan(
                        owner("daemon-ui", "pinged"),
                        policy(&with(FAST, &[(Knob::ShutdownGraceMs, 0)])),
                        vec![spec(&package, "pinged", "shared", &[])],
                    ),
                    FixtureRuntime,
                    Arc::new(GateStopSink {
                        inner: recording.clone(),
                        holding: holding.clone(),
                        release: release.clone(),
                    }),
                    options(ah_plugin_host::LinuxCgroupUse::default()),
                )
                .expect("start host"),
            );
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let first = ready(&host, &child, &log).await;
            let stopper = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move { host.stop_child(&child).await })
            };
            let held_by = tokio::time::Instant::now() + SLOW;
            while !holding.load(Ordering::Acquire) {
                check!(
                    log,
                    tokio::time::Instant::now() < held_by,
                    "cleanup never reached"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // The child is gone but not yet `Stopped`: the notification is
            // accepted and can only wait in the control queue.
            let queued = host.notify(&child, OutboundCall::new("ping", json!({"tag": "stale"})));
            check!(log, queued.is_ok(), "{queued:?}");
            release.store(true, Ordering::Release);
            check!(log, stopper.await.expect("join"), "stopped");
            check!(log, host.start_child(&child), "restarted");
            let second = ready_after(&host, &child, first, &log).await;
            host.notify(&child, OutboundCall::new("ping", json!({"tag": "fresh"})))
                .expect("fresh ping");
            // Control lines are written in order, so a stale ping delivered to
            // the new child would be answered before the fresh one.
            let (generation, pong) =
                wait_notification(&mut inbound, &log, "fixture/pong", |_, _| true).await;
            check!(
                log,
                generation == second && pong["tag"] == json!("fresh"),
                "the first pong of the new child answers the fresh ping: {generation} {pong}"
            );
            host.shutdown().await;
        },
    );
}
