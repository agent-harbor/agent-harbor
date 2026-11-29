// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X10 verification: two owners embedding the same crate share the library,
//! never runtime state.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ah_plugin_host::{
    ChildPhase, CircuitState, HealthEventKind, HealthTransition, InboundKind, Knob, OutboundCall,
    PersistentReason, RequestError, RequestOptions,
};
use serde_json::json;
use support::*;

/// Two generic owners (think: the daemon's UI host and an Active Proxy
/// session) plan the *same* plugin and scope from the same package. Each gets
/// its own plan digest, child process (on Windows a direct child of the owner
/// process; on unix a child of the owner's own per-generation reaper, itself a
/// child of the owner — no intermediate host service), stdio stream, inbound
/// channel, queue,
/// crash circuit, health sink and shutdown. Exhausting owner A's queue,
/// tripping its circuit and shutting it down leave owner B untouched.
#[test]
fn independent_plugin_host_owners_share_library_not_runtime_state() {
    run(
        "independent_plugin_host_owners_share_library_not_runtime_state",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let overrides = with(
                FAST,
                &[
                    (Knob::QueueCapacity, 2),
                    (Knob::MaxInFlight, 1),
                    (Knob::DeadlineMissesBeforeKill, 1),
                    (Knob::AbandonGraceMs, 300_000),
                    (Knob::MaxCrashes, 2),
                    (Knob::RestartMaxDelayMs, 60_000),
                    (Knob::StableRecoveryMs, 600_000),
                ],
            );
            let child = key("shared-plugin", "session:1");
            let sink_a = RecordingSink::new(&log);
            let sink_b = RecordingSink::new(&log);
            let owner_a = owner("owner-a", "instance-1");
            let owner_b = owner("owner-b", "instance-1");
            let heartbeat_a = package.scratch("a-heartbeat");
            let heartbeat_b = package.scratch("b-heartbeat");
            let plan_a = plan(
                owner_a.clone(),
                policy(&overrides),
                vec![spec(&package, "shared-plugin", "session:1", &[])],
            );
            let plan_b = plan(
                owner_b.clone(),
                policy(&overrides),
                vec![spec(&package, "shared-plugin", "session:1", &[])],
            );
            check!(
                log,
                plan_a.digest() != plan_b.digest(),
                "plans are distinct per owner"
            );
            let host_a = Arc::new(start(plan_a, &sink_a));
            let host_b = Arc::new(start(plan_b, &sink_b));
            ready(&host_a, &child, &log).await;
            ready(&host_b, &child, &log).await;

            // Separate processes, each launched inside this (owner) process's
            // own tree: on Windows directly; on unix by its generation's own
            // reaper, which is a fork of the owner (never a separately
            // launched program, and never shared between children).
            let echo = |host: Arc<ah_plugin_host::PluginHost<FixtureRuntime>>,
                        value: &'static str| {
                let child = child.clone();
                async move {
                    host.request(
                        &child,
                        OutboundCall::new("echo", json!({"value": value})),
                        within(SLOW),
                    )
                    .await
                }
            };
            let a = echo(host_a.clone(), "a").await.expect("echo a");
            let b = echo(host_b.clone(), "b").await.expect("echo b");
            let pid_a = u32::try_from(a["pid"].as_u64().expect("pid a")).expect("pid");
            let pid_b = u32::try_from(b["pid"].as_u64().expect("pid b")).expect("pid");
            log.line(format!(
                "owner A child pid {pid_a}, owner B child pid {pid_b}"
            ));
            check!(log, pid_a != pid_b, "owners never share a child");
            check!(
                log,
                a["value"] == json!("a") && b["value"] == json!("b"),
                "each stream answers its own owner"
            );
            {
                let mut system = sysinfo::System::new();
                // Test: scans the whole table for what the host left running (RA-M6).
                #[allow(clippy::disallowed_methods)]
                system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
                let me = sysinfo::Pid::from_u32(std::process::id());
                let my_exe =
                    system.process(me).and_then(|p| p.exe()).map(std::path::Path::to_path_buf);
                let mut launchers = Vec::new();
                for pid in [pid_a, pid_b] {
                    let parent =
                        system.process(sysinfo::Pid::from_u32(pid)).and_then(|p| p.parent());
                    let grandparent =
                        parent.and_then(|parent| system.process(parent)).and_then(|p| p.parent());
                    let parent_exe = parent
                        .and_then(|parent| system.process(parent))
                        .and_then(|p| p.exe())
                        .map(std::path::Path::to_path_buf);
                    log.line(format!(
                        "child {pid} parent {parent:?} (exe {parent_exe:?}), its parent \
                         {grandparent:?} (owner {me:?}, exe {my_exe:?})"
                    ));
                    if cfg!(windows) {
                        check!(
                            log,
                            parent == Some(me),
                            "child {pid} is launched directly by the owner, not by a host service"
                        );
                    } else {
                        // The owner's own per-generation reaper: a child of
                        // the owner running the reaper executable the owner
                        // configured (the fixture here), not a host service.
                        let reaper_exe = std::fs::canonicalize(fixture_exe()).ok();
                        let parent_exe = parent_exe.and_then(|exe| std::fs::canonicalize(exe).ok());
                        check!(
                            log,
                            grandparent == Some(me)
                                && parent_exe.is_some()
                                && parent_exe == reaper_exe,
                            "child {pid}'s launcher is not the owner's own reaper ({reaper_exe:?})"
                        );
                    }
                    launchers.push(parent);
                }
                if cfg!(unix) {
                    check!(
                        log,
                        launchers.first() != launchers.get(1),
                        "the two owners' children share a reaper: {launchers:?}"
                    );
                }
            }

            // Separate inbound channels: a ping to A is answered only on A's.
            let mut inbound_a = host_a.take_inbound(&child).expect("subscribe a");
            let mut inbound_b = host_b.take_inbound(&child).expect("subscribe b");
            host_a
                .notify(&child, OutboundCall::new("ping", json!({"to": "a"})))
                .expect("notify a");
            let pong = tokio::time::timeout(SLOW, inbound_a.recv())
                .await
                .expect("pong on a")
                .expect("inbound a open");
            log.line(format!("owner A inbound: {pong:?}"));
            check!(
                log,
                matches!(&pong.kind, InboundKind::Notification { method, params, .. } if method == "fixture/pong" && params.as_ref().map(|p| p["to"].clone()) == Some(json!("a"))),
                "A's pong arrives on A"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
            check!(
                log,
                inbound_b.try_recv().is_err(),
                "nothing leaks onto B's inbound channel"
            );

            // A grandchild under each owner's child.
            for (host, heartbeat) in [(&host_a, &heartbeat_a), (&host_b, &heartbeat_b)] {
                let spawned = host
                    .request(
                        &child,
                        OutboundCall::new("spawn_grandchild", json!({"heartbeat": arg(heartbeat)})),
                        within(SLOW),
                    )
                    .await;
                check!(log, spawned.is_ok(), "grandchild spawned: {spawned:?}");
                wait_heartbeat_alive(heartbeat, &log).await;
            }

            // Exhaust A's queue: stop reading, then occupy both slots.
            let stopped = host_a
                .request(
                    &child,
                    OutboundCall::new("stop_reading", json!({})),
                    within(SLOW),
                )
                .await;
            check!(log, stopped.is_ok(), "A stopped reading: {stopped:?}");
            let generation_a = host_a.status(&child).expect("a").generation;
            let mut stuck = Vec::new();
            for index in 0..2 {
                let host = host_a.clone();
                let child = child.clone();
                stuck.push(tokio::spawn(async move {
                    // How long A stays stuck: a wait, not an assertion.
                    host.request(
                        &child,
                        OutboundCall::new("hang", json!({"i": index})),
                        within(Duration::from_secs(8)),
                    )
                    .await
                }));
            }
            let fill_deadline = tokio::time::Instant::now() + SLOW;
            while host_a.queue_depth(&child) != Some(2) {
                check!(
                    log,
                    tokio::time::Instant::now() < fill_deadline,
                    "A's stuck requests never filled its queue"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let full =
                host_a.request(&child, OutboundCall::new("echo", json!({})), within(SLOW)).await;
            log.line(format!("A with a full queue: {full:?}"));
            check!(
                log,
                full == Err(RequestError::QueueFull),
                "A's queue is exhausted: {full:?}"
            );
            // Relative, not a latency budget: B answers while A's requests
            // are still stuck.
            let b_ok = echo(host_b.clone(), "b-during-a-full").await;
            let a_still_stuck = stuck.iter().all(|task| !task.is_finished());
            log.line(format!(
                "B while A is full: {b_ok:?}; A still stuck: {a_still_stuck}"
            ));
            check!(
                log,
                b_ok.is_ok() && a_still_stuck,
                "B is unaffected by A's queue"
            );
            for task in stuck {
                let outcome = task.await.expect("join");
                log.line(format!("A stuck request: {outcome:?}"));
            }

            // Trip A's circuit: the unresponsive kill was crash 1; crash 2
            // reaches max-crashes = 2.
            ready_after(&host_a, &child, generation_a, &log).await;
            let _ = host_a
                .request(
                    &child,
                    OutboundCall::new("exit", json!({"code": 4})),
                    within(SLOW),
                )
                .await;
            sink_a
                .wait_until(SLOW, "A crash-loop transition", |events| {
                    events.iter().any(|e| {
                        matches!(
                            e.kind,
                            HealthEventKind::Transition(HealthTransition::CrashLoop { .. })
                        )
                    })
                })
                .await;
            let a_status = host_a.status(&child).expect("a");
            let b_status = host_b.status(&child).expect("b");
            log.line(format!("A status {a_status:?}; B status {b_status:?}"));
            check!(
                log,
                a_status.persistent == Some(PersistentReason::CrashThreshold),
                "A's circuit is open: {a_status:?}"
            );
            check!(
                log,
                b_status.circuit == CircuitState::Closed
                    && b_status.persistent.is_none()
                    && b_status.generation == 1
                    && b_status.phase == ChildPhase::Ready,
                "B's circuit and generation are untouched: {b_status:?}"
            );
            // A's crashed generations took A's grandchild with them; B's
            // grandchild is still running.
            assert_heartbeat_stops(&heartbeat_a, DEATH, &log).await;
            wait_heartbeat_alive(&heartbeat_b, &log).await;
            let a_open = host_a
                .request(
                    &child,
                    OutboundCall::new("echo", json!({})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                matches!(a_open, Err(RequestError::CircuitOpen { .. })),
                "A fails fast: {a_open:?}"
            );
            check!(
                log,
                echo(host_b.clone(), "b-during-a-open").await.is_ok(),
                "B serves while A is open"
            );

            // Health sinks are per owner.
            for event in sink_a.events() {
                check!(
                    log,
                    event.subject.owner == owner_a,
                    "sink A only sees owner A: {event:?}"
                );
            }
            for event in sink_b.events() {
                check!(
                    log,
                    event.subject.owner == owner_b,
                    "sink B only sees owner B: {event:?}"
                );
                check!(
                    log,
                    !matches!(event.kind, HealthEventKind::Transition(_)),
                    "B raised nothing: {event:?}"
                );
            }
            let key_a = sink_a.events()[0].subject.correlation_key();
            let key_b = sink_b.events()[0].subject.correlation_key();
            log.line(format!("correlation keys: {key_a} / {key_b}"));
            check!(
                log,
                key_a != key_b,
                "health correlation keys are owner-scoped"
            );

            // Shutdown is per owner: B's child and grandchild keep running
            // after A shuts down, and die only with B's own shutdown.
            host_a.shutdown().await;
            check!(
                log,
                host_a.status(&child).expect("a").phase == ChildPhase::Stopped,
                "A stopped"
            );
            let after =
                echo(host_b.clone(), "b-after-a-shutdown").await.expect("B after A shutdown");
            check!(
                log,
                after["pid"].as_u64() == Some(u64::from(pid_b)),
                "B's child survived A's shutdown"
            );
            check!(
                log,
                host_b.status(&child).expect("b").generation == 1,
                "B never restarted"
            );
            wait_heartbeat_alive(&heartbeat_b, &log).await;
            host_b.shutdown().await;
            assert_heartbeat_stops(&heartbeat_b, DEATH, &log).await;
        },
    );
}
