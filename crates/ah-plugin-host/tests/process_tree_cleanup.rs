// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-tree cleanup: every way a child generation ends takes its
//! grandchildren with it. A grandchild proves it is alive by advancing a
//! heartbeat file every 20 ms; "dead" means the heartbeat stopped (immune to
//! PID reuse).

mod support;

use std::sync::Arc;

use ah_plugin_host::{ChildPhase, Knob, OutboundCall, PluginHost, RequestOptions};
use serde_json::json;
use support::*;

async fn host_with_grandchild(
    log: &Arc<TestLog>,
    name: &str,
    extra: &[(Knob, u64)],
) -> (Package, std::path::PathBuf, PluginHost<FixtureRuntime>) {
    let package = package();
    let heartbeat = package.scratch("heartbeat");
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
    ready(&host, &child, log).await;
    let spawned = host
        .request(
            &child,
            OutboundCall::new("spawn_grandchild", json!({"heartbeat": arg(&heartbeat)})),
            RequestOptions::default(),
        )
        .await;
    log.line(format!("spawned: {spawned:?}"));
    assert!(spawned.is_ok(), "grandchild spawn failed");
    wait_heartbeat_alive(&heartbeat, log).await;
    (package, heartbeat, host)
}

#[test]
fn grandchildren_die_on_graceful_shutdown() {
    run(
        "grandchildren_die_on_graceful_shutdown",
        TEST_BUDGET,
        |log| async move {
            let (_package, heartbeat, host) = host_with_grandchild(&log, "shutdown", &[]).await;
            // The fixture answers the adapter's shutdown request and exits; its
            // grandchild would survive that exit if the host did not kill the tree.
            host.shutdown().await;
            check!(
                log,
                host.status(&key("shutdown", "shared")).expect("status").phase
                    == ChildPhase::Stopped,
                "stopped"
            );
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
        },
    );
}

#[test]
fn grandchildren_die_on_owner_cancellation() {
    run(
        "grandchildren_die_on_owner_cancellation",
        TEST_BUDGET,
        |log| async move {
            let (_package, heartbeat, host) = host_with_grandchild(&log, "cancel", &[]).await;
            host.cancel().await;
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
            check!(
                log,
                !host.start_child(&key("cancel", "shared")),
                "a cancelled owner cannot restart children"
            );
        },
    );
}

#[test]
fn grandchildren_die_on_owner_drop() {
    run(
        "grandchildren_die_on_owner_drop",
        TEST_BUDGET,
        |log| async move {
            let (_package, heartbeat, host) = host_with_grandchild(&log, "drop", &[]).await;
            let whoami = host
                .request(
                    &key("drop", "shared"),
                    OutboundCall::new("whoami", json!({})),
                    RequestOptions::default(),
                )
                .await
                .expect("whoami");
            log.line(format!("child: {whoami}"));
            drop(host);
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
            #[cfg(unix)]
            {
                // The generation's reaper (the child's parent) retires and
                // exits once its owner's handle is gone; it does not linger.
                let reaper =
                    libc::pid_t::try_from(whoami["ppid"].as_i64().expect("ppid")).expect("pid");
                let deadline = tokio::time::Instant::now() + DEATH;
                let mut gone = false;
                while tokio::time::Instant::now() < deadline {
                    // SAFETY: signal 0 only probes; the reaper is this
                    // process's own child, unreaped until it exits.
                    let exists = unsafe { libc::kill(reaper, 0) } == 0;
                    let zombie = std::fs::read_to_string(format!("/proc/{reaper}/stat"))
                        .ok()
                        .and_then(|stat| {
                            stat.rsplit_once(')')
                                .map(|(_, rest)| rest.trim_start().starts_with('Z'))
                        })
                        .unwrap_or(false);
                    if !exists || zombie {
                        gone = true;
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                log.line(format!("reaper {reaper} gone after the drop: {gone}"));
                check!(log, gone, "the reaper outlived its dropped owner handle");
            }
        },
    );
}

#[test]
fn grandchildren_die_when_a_child_crashes() {
    run(
        "grandchildren_die_when_a_child_crashes",
        TEST_BUDGET,
        |log| async move {
            let (_package, heartbeat, host) = host_with_grandchild(&log, "crash", &[]).await;
            let child = key("crash", "shared");
            let generation = host.status(&child).expect("status").generation;
            let _ = host
                .request(
                    &child,
                    OutboundCall::new("exit", json!({"code": 7})),
                    RequestOptions::default(),
                )
                .await;
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
            ready_after(&host, &child, generation, &log).await;
            host.shutdown().await;
        },
    );
}

#[test]
fn grandchildren_die_on_stop_child_and_the_child_can_restart() {
    run(
        "grandchildren_die_on_stop_child_and_the_child_can_restart",
        TEST_BUDGET,
        |log| async move {
            let (_package, heartbeat, host) = host_with_grandchild(&log, "idle", &[]).await;
            let child = key("idle", "shared");
            let root = host
                .request(
                    &child,
                    OutboundCall::new("whoami", json!({})),
                    RequestOptions::default(),
                )
                .await
                .expect("whoami")["pid"]
                .as_i64()
                .expect("pid");
            let reported = host.status(&child).and_then(|status| status.pid);
            check!(
                log,
                reported.map(i64::from) == Some(root),
                "status reports pid {reported:?}, the child is {root}"
            );
            check!(log, host.stop_child(&child).await, "stopped");
            #[cfg(unix)]
            {
                // Retirement is confirmed before the stop returns: the root
                // has been reaped by then, not merely signalled.
                let root = libc::pid_t::try_from(root).expect("pid");
                // SAFETY: signal 0 only probes for existence.
                let probe = unsafe { libc::kill(root, 0) };
                let error = std::io::Error::last_os_error().raw_os_error();
                log.line(format!(
                    "root {root} after the stop: kill(0) = {probe} ({error:?})"
                ));
                check!(
                    log,
                    probe == -1 && error == Some(libc::ESRCH),
                    "the stop returned before the root {root} was reaped"
                );
            }
            #[cfg(not(unix))]
            let _ = root;
            check!(
                log,
                host.status(&child).expect("status").phase == ChildPhase::Stopped,
                "phase stopped"
            );
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
            let refused = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                refused == Err(ah_plugin_host::RequestError::ShuttingDown),
                "{refused:?}"
            );
            check!(log, host.start_child(&child), "restart accepted");
            ready(&host, &child, &log).await;
            let echo = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 2})),
                    RequestOptions::default(),
                )
                .await;
            check!(log, echo.is_ok(), "{echo:?}");
            host.shutdown().await;
        },
    );
}

/// A child whose handshake fails is killed together with anything it
/// already spawned, before the handshake ever succeeded.
#[test]
fn grandchildren_die_on_failed_handshake() {
    run(
        "grandchildren_die_on_failed_handshake",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let heartbeat = package.scratch("heartbeat");
            let sink = RecordingSink::new(&log);
            let child = key("badshake", "shared");
            let args = vec![
                "--grandchild-on-start".to_owned(),
                arg(&heartbeat),
                "--handshake".to_owned(),
                "junk".to_owned(),
            ];
            let host = start(
                plan(
                    owner("daemon-ui", "badshake"),
                    // No restarts: the first failure halts, so no new grandchild
                    // replaces the one we watch.
                    policy(&with(FAST, &[(Knob::RestartBudget, 0)])),
                    vec![spec(&package, "badshake", "shared", &args)],
                ),
                &sink,
            );
            let halted = wait_phase(&host, &child, ChildPhase::Halted, SLOW).await;
            check!(
                log,
                halted,
                "failed handshake halts: {:?}",
                host.status(&child)
            );
            // The grandchild was started before the failed handshake; it must not
            // outlive the generation.
            check!(log, heartbeat.exists(), "the grandchild had started");
            assert_heartbeat_stops(&heartbeat, DEATH, &log).await;
            host.shutdown().await;
        },
    );
}

/// A graceful stop (`shutdown`, `stop_child`) first sends the adapter's
/// shutdown request; owner cancellation kills at once without it.
#[test]
fn graceful_stops_send_the_shutdown_request_and_cancellation_does_not() {
    run(
        "graceful_stops_send_the_shutdown_request_and_cancellation_does_not",
        TEST_BUDGET,
        |log| async move {
            for how in ["shutdown", "stop_child", "cancel"] {
                let package = package();
                let sink = RecordingSink::new(&log);
                let child = key("polite-stop", "shared");
                let host = start(
                    plan(
                        owner("daemon-ui", "polite-stop"),
                        policy(FAST),
                        vec![spec(
                            &package,
                            "polite-stop",
                            "shared",
                            &["--announce".to_owned()],
                        )],
                    ),
                    &sink,
                );
                let mut inbound = host.take_inbound(&child).expect("subscribe");
                ready(&host, &child, &log).await;
                match how {
                    "shutdown" => host.shutdown().await,
                    "stop_child" => {
                        check!(log, host.stop_child(&child).await, "stopped");
                    }
                    _ => host.cancel().await,
                }
                let asked = drain_inbound(&mut inbound, &log).iter().any(|(_, method, params)| {
                    method == "fixture/received" && params["method"] == json!("shutdown")
                });
                log.line(format!("{how}: shutdown request seen = {asked}"));
                check!(
                    log,
                    asked == (how != "cancel"),
                    "{how}: shutdown request sent = {asked}"
                );
            }
        },
    );
}
