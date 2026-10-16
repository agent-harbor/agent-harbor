// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-generation reaper as an owner sees it (Linux / macOS; see
//! `ah_plugin_host::reaper`):
//!
//! * an owner whose executable never installed the reaper hook gets no child
//!   at all — a loud, persistent `containment-unavailable` halt, never a
//!   silent fallback;
//! * when an owner's `PluginHost` drop returns, its trees are already dead;
//! * a reaper killed outright is failed over as far as the OS allows (Linux:
//!   the root always dies with it; with a cgroup, the whole tree does).
//!
//! (`retirement_confirmation.rs` asserts what each of these confirms.)
//!
//! Liveness of long-lived processes is observed through heartbeat files
//! (immune to PID reuse); "dead at once" checks read the process table right
//! after the event, with the start time as identity.

mod support;

use std::sync::Arc;

use ah_plugin_host::{
    ChildPhase, HealthEventKind, HealthTransition, PersistentReason, PluginHost, Telemetry,
};
use support::*;

// The drop test (unix) and the failover / cgroup tests (Linux) need more.
#[cfg(unix)]
use ah_plugin_host::OutboundCall;
#[cfg(target_os = "linux")]
use ah_plugin_host::{Knob, LinuxCgroupUse, TreeContainment};
#[cfg(unix)]
use serde_json::json;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::Duration;

/// A test binary's `main` belongs to `libtest`, so it cannot install the
/// reaper hook: with the default `ReaperExecutable::CurrentExe` its child
/// halts at the first launch with the persistent `ContainmentUnavailable`
/// condition (one crash-loop transition, halted telemetry, nothing spawned)
/// instead of running uncontained or hanging. Windows has no reaper (a Job
/// contains the tree), so there the same host simply runs its child.
#[test]
fn an_owner_without_the_reaper_hook_halts_loudly() {
    run(
        "an_owner_without_the_reaper_hook_halts_loudly",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("unhooked", "shared");
            let host = PluginHost::start(
                plan(
                    owner("daemon-ui", "unhooked"),
                    policy(FAST),
                    vec![spec(&package, "unhooked", "shared", &[])],
                ),
                FixtureRuntime,
                Arc::new(sink.clone()),
            )
            .expect("start host");
            if cfg!(windows) {
                ready(&host, &child, &log).await;
                host.shutdown().await;
                return;
            }
            check!(
                log,
                wait_phase(&host, &child, ChildPhase::Halted, SLOW).await,
                "an owner without the hook was not halted: {:?}",
                host.status(&child)
            );
            let telemetry = sink.telemetry(&child);
            check!(
                log,
                !telemetry.iter().any(|(_, _, t)| matches!(t, Telemetry::Spawned { .. })),
                "a child was spawned without containment: {telemetry:?}"
            );
            let transitions: Vec<HealthTransition> =
                sink.transitions(&child).into_iter().map(|(_, transition)| transition).collect();
            check!(
                log,
                transitions
                    == vec![HealthTransition::CrashLoop {
                        reason: PersistentReason::ContainmentUnavailable,
                        crashes_in_window: 0,
                        restarts_in_episode: 0
                    }],
                "one containment-unavailable transition: {transitions:?}"
            );
            check!(
                log,
                sink.events().iter().any(|e| matches!(
                    e.kind,
                    HealthEventKind::Telemetry(Telemetry::Halted {
                        reason: PersistentReason::ContainmentUnavailable
                    })
                )),
                "halted telemetry"
            );
            host.shutdown().await;
        },
    );
}

/// `(parent, start time, zombie)` of `pid` from the process table.
#[cfg(target_os = "linux")]
fn stat(pid: u32) -> Option<(u32, u64, bool)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = text.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some((
        fields.get(1)?.parse().ok()?,
        fields.get(19)?.parse().ok()?,
        *fields.first()? == "Z",
    ))
}

/// `(parent, start time, zombie)` of `pid` from the process table.
#[cfg(target_os = "macos")]
fn stat(pid: u32) -> Option<(u32, u64, bool)> {
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: plain data, filled by the kernel.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is valid for `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (written == size).then(|| {
        (
            info.pbi_ppid,
            info.pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
            info.pbi_status == libc::SZOMB,
        )
    })
}

/// Whether the process `pid` that started at `start` still runs.
#[cfg(unix)]
fn running(pid: u32, start: u64) -> bool {
    stat(pid).is_some_and(|(_, now, zombie)| now == start && !zombie)
}

/// When an owner's `PluginHost` drop returns, every tree is dead already:
/// the root and its grandchild are checked the moment `drop` returns, with
/// no wait (the drop kills synchronously, and the reaper confirms a kill only
/// once it has proven the tree dead; a kill it cannot prove is reported as
/// `KillUnconfirmed`, which must not happen here). Three rounds, so a kill
/// left to happen asynchronously cannot pass by luck. Unix only: the reaper's
/// proof is what is tested; Windows' drop path (a Job terminated and waited
/// for) is covered by `detached_descendants_die_on_owner_drop`.
#[cfg(unix)]
#[test]
fn dropping_the_host_kills_its_trees_before_drop_returns() {
    run(
        "dropping_the_host_kills_its_trees_before_drop_returns",
        TEST_BUDGET,
        |log| async move {
            for round in 0..3 {
                let package = package();
                let sink = RecordingSink::new(&log);
                let child = key("dropped", "shared");
                let beat = package.scratch("grandchild");
                let host = start(
                    plan(
                        owner("daemon-ui", "dropped"),
                        policy(FAST),
                        vec![spec(&package, "dropped", "shared", &[])],
                    ),
                    &sink,
                );
                ready(&host, &child, &log).await;
                let root = host.status(&child).and_then(|status| status.pid).expect("root pid");
                let spawned = host
                    .request(
                        &child,
                        OutboundCall::new(
                            "spawn_grandchild",
                            json!({"heartbeat": arg(&beat), "detach": false}),
                        ),
                        within(SLOW),
                    )
                    .await
                    .expect("grandchild spawned");
                let grandchild =
                    u32::try_from(spawned["pid"].as_u64().expect("grandchild pid")).expect("pid");
                wait_heartbeat_alive(&beat, &log).await;
                let identities: Vec<(u32, u64)> = [root, grandchild]
                    .into_iter()
                    .map(|pid| (pid, stat(pid).expect("alive").1))
                    .collect();
                drop(host);
                let survivors: Vec<u32> = identities
                    .iter()
                    .filter(|(pid, start)| running(*pid, *start))
                    .map(|(pid, _)| *pid)
                    .collect();
                log.line(format!(
                    "round {round}: root {root}, grandchild {grandchild}; running right after \
                     drop: {survivors:?}"
                ));
                check!(
                    log,
                    survivors.is_empty(),
                    "round {round}: {survivors:?} still ran when drop returned"
                );
                // Diagnostic, not an assertion. A kill is reported
                // unconfirmed whenever the walk's listing is not complete,
                // and on Linux the listing is partial whenever `/proc`
                // carries a `hidepid` option (`walk::proc_restricted`). When
                // this check fails on a runner, the first question is whether
                // its `/proc` hides processes from the reaper or whether some
                // individual member could not be read; the mount options
                // answer the first, and the console cannot show them.
                #[cfg(target_os = "linux")]
                log.line(format!(
                    "/proc mount options: {:?}",
                    std::fs::read_to_string("/proc/self/mountinfo")
                        .unwrap_or_default()
                        .lines()
                        .find(|line| line.contains(" /proc "))
                        .unwrap_or("(no /proc mount line)")
                ));
                // The kill at drop was proven, so nothing was reported as
                // unconfirmed.
                let unconfirmed = sink
                    .telemetry(&child)
                    .into_iter()
                    .any(|(_, _, telemetry)| telemetry == Telemetry::KillUnconfirmed);
                check!(
                    log,
                    unconfirmed != provable_proc(),
                    "round {round}: the kill at drop reported unconfirmed {unconfirmed} on a \
                     host whose /proc is provable: {}",
                    provable_proc()
                );
                assert_heartbeat_stops(&beat, DEATH, &log).await;
            }
        },
    );
}

/// The plugin cgroup a root runs in (`/sys/fs/cgroup/…`).
#[cfg(target_os = "linux")]
fn cgroup_of(pid: u32) -> Option<PathBuf> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(Path::new("/sys/fs/cgroup").join(relative.trim().trim_start_matches('/')))
}

/// The reaper is killed outright — as the OOM killer, a crash or a same-user
/// process would — while the plugin runs a plain, a `setsid()` and an
/// orphaned `setsid()` grandchild. The owner notices at once and fails over
/// as far as the OS allows:
///
/// * the root dies with its reaper under every containment
///   (`PR_SET_PDEATHSIG(SIGKILL)`);
/// * with a cgroup, the owner writes `cgroup.kill`: every grandchild dies too
///   and the emptied cgroup is removed;
/// * without one, the grandchildren survive (the documented gap: nothing can
///   prove them part of the tree once the reaper is gone); the test asserts
///   that and ends them.
///
/// Linux only: Windows has no reaper (the Job covers the tree), and macOS has
/// neither the parent-death signal nor cgroups (its gap is documented).
#[cfg(target_os = "linux")]
#[test]
fn a_killed_reaper_fails_over_as_far_as_the_os_allows() {
    run(
        "a_killed_reaper_fails_over_as_far_as_the_os_allows",
        TEST_BUDGET,
        |log| async move {
            for choice in cgroup_choices() {
                reaper_death(&log, choice).await;
            }
        },
    );
}

#[cfg(target_os = "linux")]
async fn reaper_death(log: &Arc<TestLog>, choice: LinuxCgroupUse) {
    let package = package();
    let sink = RecordingSink::new(log);
    let child = key("orphaned", "shared");
    let root_beat = package.scratch("root");
    let host = start_with(
        plan(
            owner("daemon-ui", "reaper-death"),
            policy(&with(FAST, &[(Knob::RestartBudget, 0)])),
            vec![spec(
                &package,
                "orphaned",
                "shared",
                &["--heartbeat".to_owned(), arg(&root_beat)],
            )],
        ),
        &sink,
        options(choice),
    );
    ready(&host, &child, log).await;
    let status = host.status(&child).expect("status");
    let containment = status.containment.expect("containment");
    let expected = expected_containment(choice);
    check!(
        log,
        containment == expected,
        "reported {containment:?}, environment allows {expected:?}"
    );
    let beats: Vec<PathBuf> = ["plain", "detached", "orphan"]
        .iter()
        .map(|name| package.scratch(name))
        .collect();
    for (beat, detach, orphan) in [
        (&beats[0], false, false),
        (&beats[1], true, false),
        (&beats[2], true, true),
    ] {
        host.request(
            &child,
            OutboundCall::new(
                "spawn_grandchild",
                json!({"heartbeat": arg(beat), "detach": detach, "orphan": orphan}),
            ),
            within(SLOW),
        )
        .await
        .expect("grandchild spawned");
        wait_heartbeat_alive(beat, log).await;
    }
    wait_heartbeat_alive(&root_beat, log).await;
    let root = status.pid.expect("root pid");
    let cgroup = cgroup_of(root);
    let reaper = stat(root).expect("root alive").0;
    // Safety of the test itself: only ever kill this process's own child.
    check!(
        log,
        stat(reaper).is_some_and(|(parent, _, _)| parent == std::process::id()),
        "the root's parent {reaper} is not this owner's reaper"
    );
    log.line(format!(
        "{choice:?}/{containment:?}: killing reaper {reaper} of root {root} (cgroup {cgroup:?})"
    ));
    // SAFETY: plain syscall on this process's own (unreaped) child.
    unsafe { libc::kill(libc::pid_t::try_from(reaper).expect("pid"), libc::SIGKILL) };
    assert_heartbeat_stops(&root_beat, DEATH, log).await;
    if containment == TreeContainment::LinuxCgroup {
        for beat in &beats {
            assert_heartbeat_stops(beat, DEATH, log).await;
        }
        let cgroup = cgroup.expect("the root's cgroup");
        let deadline = tokio::time::Instant::now() + DEATH;
        while cgroup.exists() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check!(
            log,
            !cgroup.exists(),
            "the failover left {} behind",
            cgroup.display()
        );
    } else {
        for beat in &beats {
            survives_then_end(beat, log).await;
        }
    }
    check!(
        log,
        wait_phase(&host, &child, ChildPhase::Halted, SLOW).await,
        "the generation did not end: {:?}",
        host.status(&child)
    );
    host.shutdown().await;
}

/// The documented gap: assert the process behind `path` keeps running well
/// past any failover, then end it (test cleanup; identity from its own
/// heartbeat).
#[cfg(target_os = "linux")]
async fn survives_then_end(path: &Path, log: &TestLog) {
    let pid = wait_heartbeat_alive(path, log).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_heartbeat_alive(path, log).await;
    log.line(format!(
        "{} survived its reaper, as documented; ending it",
        path.display()
    ));
    // SAFETY: plain syscall; the heartbeat just proved `pid` is the process
    // that writes it.
    unsafe { libc::kill(libc::pid_t::try_from(pid).expect("pid"), libc::SIGKILL) };
    assert_heartbeat_stops(path, DEATH, log).await;
}
