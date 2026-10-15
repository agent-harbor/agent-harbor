// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-tree containment against descendants that try to leave it, and
//! against an owner that dies abruptly.
//!
//! A *detached* grandchild tries to leave the child's containment the way the
//! platform allows: on unix it calls `setsid()` (new session and process
//! group, so a process-group kill misses it); on Windows it asks for
//! `CREATE_BREAKAWAY_FROM_JOB`. An *orphaned* detached grandchild additionally
//! loses its parent (an intermediate process exits), so no parent link leads
//! back to the child.
//!
//! Liveness is observed through heartbeat files the processes advance every
//! 20 ms — never through PIDs, which can be reused.
//!
//! What each containment guarantees (`specs/Plugin-Framework.md`
//! §"Process-tree cleanup and resources"), and so what these tests assert:
//!
//! | containment                       | detached, parent alive | detached + orphaned / root exited first |
//! | --------------------------------- | ---------------------- | ---------------------------------------- |
//! | Windows Job                       | killed                 | killed                                   |
//! | Linux cgroup                      | killed                 | killed                                   |
//! | Linux subreaper (no cgroup)       | killed                 | killed (adopted by the reaper)           |
//! | macOS process group + walk        | killed                 | **not reachable** (documented limit)     |
//!
//! Each case runs under every containment this platform offers
//! ([`cgroup_choices`]); the containment the host reports is checked against
//! an independent computation of what this environment allows.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_plugin_host::{Knob, LinuxCgroupUse, OutboundCall, RequestError, TreeContainment};
use serde_json::{Value, json};
use support::*;

/// How a generation's tree is torn down.
#[derive(Debug, Clone, Copy)]
enum Teardown {
    /// `stop_child` (graceful shutdown request, then kill).
    StopChild,
    /// Owner cancellation.
    Cancel,
    /// Owner drop.
    Drop,
    /// The host kills a hung child (deadline miss).
    Unresponsive,
    /// The child's root exits on its own first.
    RootExits,
}

/// Whether `containment` reaches a detached descendant in this situation.
fn reaches(containment: TreeContainment, orphaned: bool, teardown: Teardown) -> bool {
    match containment {
        TreeContainment::WindowsJob
        | TreeContainment::LinuxCgroup
        | TreeContainment::LinuxSubreaper => true,
        TreeContainment::ProcessGroupAndDescendants => {
            !orphaned && !matches!(teardown, Teardown::RootExits)
        }
    }
}

/// Assert that a heartbeat keeps advancing over a window several times longer
/// than any kill takes, then end that process (test cleanup: it is the
/// documented case the containment cannot reach).
async fn assert_survives_then_clean_up(path: &Path, log: &TestLog) {
    let pid = wait_heartbeat_alive(path, log).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_heartbeat_alive(path, log).await;
    log.line(format!(
        "{} survived as documented; ending it",
        path.display()
    ));
    #[cfg(unix)]
    {
        // SAFETY: plain syscall; the heartbeat just proved `pid` is the
        // (still running) process that wrote it.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = pid;
    assert_heartbeat_stops(path, DEATH, log).await;
}

/// One scenario: a child spawns a plain and a detached (optionally orphaned)
/// grandchild, then its tree is torn down by `teardown`. Returns the reported
/// containment.
async fn scenario(
    log: &Arc<TestLog>,
    choice: LinuxCgroupUse,
    teardown: Teardown,
    orphaned: bool,
) -> TreeContainment {
    let package = package();
    let sink = RecordingSink::new(log);
    let name = "tree";
    let child = key(name, "shared");
    let child_beat = package.scratch("child");
    let plain = package.scratch("plain");
    // Orphaned but still in the child's process group: only the group kill
    // reaches it where containment is a process-tree walk.
    let orphan_in_group = package.scratch("orphan-in-group");
    let detached = package.scratch("detached");
    let host = start_with(
        plan(
            owner("daemon-ui", "containment"),
            policy(&with(
                FAST,
                &[
                    (Knob::DeadlineMissesBeforeKill, 1),
                    // Keep the replacement generation from respawning
                    // grandchildren that could be confused with these.
                    (Knob::RestartBudget, 0),
                ],
            )),
            vec![spec(
                &package,
                name,
                "shared",
                &["--heartbeat".to_owned(), arg(&child_beat)],
            )],
        ),
        &sink,
        options(choice),
    );
    ready(&host, &child, log).await;
    let containment = host
        .status(&child)
        .and_then(|status| status.containment)
        .expect("containment reported");
    let expected = expected_containment(choice);
    log.line(format!(
        "{choice:?}/{teardown:?}/orphaned={orphaned}: {containment:?}"
    ));
    check!(
        log,
        containment == expected,
        "reported {containment:?}, environment allows {expected:?}"
    );
    for (heartbeat, detach, orphan) in [
        (&plain, false, false),
        (&orphan_in_group, false, true),
        (&detached, true, orphaned),
    ] {
        let spawned = host
            .request(
                &child,
                OutboundCall::new(
                    "spawn_grandchild",
                    json!({"heartbeat": arg(heartbeat), "detach": detach, "orphan": orphan}),
                ),
                within(SLOW),
            )
            .await;
        log.line(format!("spawned {}: {spawned:?}", heartbeat.display()));
        let spawned = spawned.expect("grandchild spawned");
        if cfg!(windows) {
            check!(
                log,
                spawned["brokeAway"] == json!(false),
                "the Job refuses breakaway: {spawned}"
            );
        }
        wait_heartbeat_alive(heartbeat, log).await;
    }
    wait_heartbeat_alive(&child_beat, log).await;
    match teardown {
        Teardown::StopChild => {
            check!(log, host.stop_child(&child).await, "stopped");
        }
        Teardown::Cancel => host.cancel().await,
        Teardown::Drop => {
            drop(host);
            // The drop's kill was answered (a Windows Job waited for, or the
            // reaper's proof): nothing was reported unconfirmed.
            let unconfirmed = sink
                .telemetry(&child)
                .into_iter()
                .any(|(_, _, telemetry)| telemetry == ah_plugin_host::Telemetry::KillUnconfirmed);
            check!(
                log,
                unconfirmed != provable_proc(),
                "the kill at the owner's drop reported unconfirmed {unconfirmed} on a host \
                 whose /proc is provable: {}",
                provable_proc()
            );
        }
        Teardown::Unresponsive => {
            let hung = host
                .request(
                    &child,
                    OutboundCall::new("hang", json!({})),
                    within(Duration::from_secs(1)),
                )
                .await;
            check!(
                log,
                matches!(hung, Err(RequestError::DeadlineExceeded { .. })),
                "{hung:?}"
            );
        }
        Teardown::RootExits => {
            let _ = host
                .request(
                    &child,
                    OutboundCall::new("exit", json!({"code": 7})),
                    within(SLOW),
                )
                .await;
        }
    }
    assert_heartbeat_stops(&child_beat, DEATH, log).await;
    assert_heartbeat_stops(&plain, DEATH, log).await;
    assert_heartbeat_stops(&orphan_in_group, DEATH, log).await;
    if reaches(containment, orphaned, teardown) {
        assert_heartbeat_stops(&detached, DEATH, log).await;
    } else {
        assert_survives_then_clean_up(&detached, log).await;
    }
    containment
}

/// Run one host-initiated teardown under every containment the platform
/// offers.
fn every_containment(name: &str, teardown: Teardown) {
    run(name, TEST_BUDGET, move |log| async move {
        for choice in cgroup_choices() {
            scenario(&log, choice, teardown, false).await;
        }
    });
}

// A descendant that tries to leave the tree (unix `setsid()`, Windows job
// breakaway) still dies with it on every teardown the host initiates — under
// every containment the platform offers. One test per teardown, so they run in
// parallel.

/// `stop_child` (graceful shutdown request, then kill).
#[test]
fn detached_descendants_die_on_stop_child() {
    every_containment(
        "detached_descendants_die_on_stop_child",
        Teardown::StopChild,
    );
}

/// Owner cancellation.
#[test]
fn detached_descendants_die_on_owner_cancellation() {
    every_containment(
        "detached_descendants_die_on_owner_cancellation",
        Teardown::Cancel,
    );
}

/// Owner drop.
#[test]
fn detached_descendants_die_on_owner_drop() {
    every_containment("detached_descendants_die_on_owner_drop", Teardown::Drop);
}

/// The host kills a hung child (deadline miss).
#[test]
fn detached_descendants_die_when_a_hung_child_is_killed() {
    every_containment(
        "detached_descendants_die_when_a_hung_child_is_killed",
        Teardown::Unresponsive,
    );
}

/// The child's root exits first, then the tree is torn down: a detached
/// grandchild has lost its parent link to the root. The Windows Job and the
/// Linux cgroup still kill it; the process-tree walk cannot reach it (asserted,
/// as documented).
#[test]
fn a_detached_descendant_of_an_exited_root_dies_where_containment_allows() {
    run(
        "a_detached_descendant_of_an_exited_root_dies_where_containment_allows",
        TEST_BUDGET,
        |log| async move {
            for choice in cgroup_choices() {
                scenario(&log, choice, Teardown::RootExits, false).await;
            }
        },
    );
}

/// A detached grandchild whose parent exited (a double fork) while the root
/// lives on: the Windows Job, the Linux cgroup and the Linux subreaper kill it
/// at teardown; macOS' process-tree walk cannot reach it (asserted, as
/// documented).
#[test]
fn an_orphaned_detached_descendant_dies_where_containment_allows() {
    run(
        "an_orphaned_detached_descendant_dies_where_containment_allows",
        TEST_BUDGET,
        |log| async move {
            for choice in cgroup_choices() {
                scenario(&log, choice, Teardown::StopChild, true).await;
            }
        },
    );
}

/// The owner is a separate process killed abruptly (`SIGKILL` /
/// `TerminateProcess`), so none of its destructors run. The plugin child, a
/// plain grandchild and a detached grandchild all die (Windows: the
/// kill-on-close Job; unix: the reaper); an orphaned detached grandchild dies
/// where the containment reaches it.
#[test]
fn abrupt_owner_death_kills_the_whole_tree() {
    run(
        "abrupt_owner_death_kills_the_whole_tree",
        TEST_BUDGET,
        |log| async move {
            for choice in cgroup_choices() {
                owner_death(&log, choice).await;
            }
        },
    );
}

async fn owner_death(log: &Arc<TestLog>, choice: LinuxCgroupUse) {
    let package = package();
    let beats: Vec<PathBuf> = ["child", "plain", "detached", "orphan"]
        .iter()
        .map(|name| package.scratch(name))
        .collect();
    let ready_path = package.scratch("owner-ready.json");
    let spec_path = package.scratch("owner-spec.json");
    let spec = json!({
        "package_root": arg(package.dir.path()),
        "executable": arg(&package.executable),
        "digest": package.digest.to_hex(),
        "ready": arg(&ready_path),
        "child_heartbeat": arg(&beats[0]),
        "grandchildren": [
            {"heartbeat": arg(&beats[1]), "detach": false},
            {"heartbeat": arg(&beats[2]), "detach": true},
            {"heartbeat": arg(&beats[3]), "detach": true, "orphan": true},
        ],
        "cgroup": if choice == LinuxCgroupUse::Never { "never" } else { "when-writable" },
    });
    std::fs::write(&spec_path, spec.to_string()).expect("write owner spec");
    let owner_log = log.path().with_extension(format!("owner-{choice:?}.log"));
    let output = std::fs::File::create(&owner_log).expect("owner log");
    let mut owner = std::process::Command::new(fixture_exe())
        .arg("--owner")
        .arg(&spec_path)
        .stdin(std::process::Stdio::null())
        .stdout(output.try_clone().expect("clone log"))
        .stderr(output)
        .spawn()
        .expect("spawn owner");
    log.line(format!(
        "owner {} ({choice:?}); its output: {}",
        owner.id(),
        owner_log.display()
    ));
    let deadline = tokio::time::Instant::now() + SLOW;
    let report: Value = loop {
        if let Some(report) = std::fs::read_to_string(&ready_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
        {
            break report;
        }
        if let Ok(Some(status)) = owner.try_wait() {
            panic!("owner exited early ({status}); see {}", owner_log.display());
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "owner never became ready"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.line(format!("owner report: {report}"));
    let expected = expected_containment(choice);
    check!(
        log,
        report["containment"] == json!(format!("{:?}", Some(expected))),
        "owner's child uses {expected:?}: {report}"
    );
    for beat in &beats {
        wait_heartbeat_alive(beat, log).await;
    }
    owner.kill().expect("kill owner abruptly");
    let owner_pid = owner.id();
    let status = owner.wait().expect("reap owner");
    log.line(format!("owner killed: {status}"));
    for beat in &beats[..3] {
        assert_heartbeat_stops(beat, DEATH, log).await;
    }
    if reaches(expected, true, Teardown::StopChild) {
        assert_heartbeat_stops(&beats[3], DEATH, log).await;
    } else {
        assert_survives_then_clean_up(&beats[3], log).await;
    }
    if expected == TreeContainment::LinuxCgroup {
        // The watchdog also removes the emptied cgroup the dead owner left.
        let deadline = tokio::time::Instant::now() + DEATH;
        let mut left = owner_cgroups(owner_pid);
        while !left.is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
            left = owner_cgroups(owner_pid);
        }
        log.line(format!(
            "cgroups of the dead owner {owner_pid} left: {left:?}"
        ));
        check!(
            log,
            left.is_empty(),
            "the watchdog left the dead owner's cgroups behind: {left:?}"
        );
    }
}

/// The per-generation cgroups (`ah-plugin-host.<owner pid>.<n>`) an owner
/// process created below this process's cgroup, which the owner inherited.
fn owner_cgroups(owner_pid: u32) -> Vec<String> {
    let Some(own) = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|text| {
        text.lines().find_map(|line| {
            line.strip_prefix("0::")
                .map(|path| path.trim().trim_start_matches('/').to_owned())
        })
    }) else {
        return Vec::new();
    };
    let prefix = format!("ah-plugin-host.{owner_pid}.");
    std::fs::read_dir(Path::new("/sys/fs/cgroup").join(own))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with(&prefix))
                .collect()
        })
        .unwrap_or_default()
}

// R3: without a writable cgroup — the common case of a foreground owner in a
// login session's root-owned `session-N.scope` — a double-forked `setsid()`
// escapee is still killed, because the generation's reaper is a child
// subreaper. Linux only: the subreaper is a Linux mechanism (macOS has none,
// and the matrix above asserts its documented gap; Windows' Job covers it).

/// At teardown, with cgroups turned off.
#[cfg(target_os = "linux")]
#[test]
fn a_double_forked_setsid_escapee_dies_at_teardown_without_a_cgroup() {
    run(
        "a_double_forked_setsid_escapee_dies_at_teardown_without_a_cgroup",
        TEST_BUDGET,
        |log| async move {
            let containment =
                scenario(&log, LinuxCgroupUse::Never, Teardown::StopChild, true).await;
            check!(
                log,
                containment == TreeContainment::LinuxSubreaper,
                "contained by {containment:?}"
            );
            // And when the root exits first, orphaning the escapee's parent
            // chain entirely.
            let containment =
                scenario(&log, LinuxCgroupUse::Never, Teardown::RootExits, true).await;
            check!(
                log,
                containment == TreeContainment::LinuxSubreaper,
                "contained by {containment:?}"
            );
        },
    );
}

/// On abrupt owner death (`SIGKILL`), with cgroups turned off.
#[cfg(target_os = "linux")]
#[test]
fn a_double_forked_setsid_escapee_dies_on_abrupt_owner_death_without_a_cgroup() {
    run(
        "a_double_forked_setsid_escapee_dies_on_abrupt_owner_death_without_a_cgroup",
        TEST_BUDGET,
        |log| async move {
            check!(
                log,
                expected_containment(LinuxCgroupUse::Never) == TreeContainment::LinuxSubreaper,
                "the environment does not offer the subreaper"
            );
            owner_death(&log, LinuxCgroupUse::Never).await;
        },
    );
}

/// A child whose executable cannot be executed fails to spawn (a typed,
/// restartable fault) — and that failure does not degrade the containment of
/// the owner's other children: a later child still gets the strongest
/// containment this environment allows (on Linux, a failed `execve` must not
/// be mistaken for a refused cgroup join).
#[test]
fn a_spawn_failure_does_not_weaken_containment_for_later_children() {
    run(
        "a_spawn_failure_does_not_weaken_containment_for_later_children",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            // A script whose interpreter does not exist: `execve` fails with
            // `ENOENT` on unix (an unrecognised image would instead be handed
            // to `/bin/sh` by the C library's `execvp` fallback and "run"),
            // and it is not a PE image, so `CreateProcess` fails on Windows.
            const BOGUS: &[u8] = b"#!/nonexistent/ah-plugin-host-test-interpreter\n";
            let bogus = package.dir.path().join("bin").join("not-a-program");
            std::fs::write(&bogus, BOGUS).expect("write");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&bogus, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
            let mut broken = spec(&package, "broken", "shared", &[]);
            broken.executable = PathBuf::from("bin").join("not-a-program");
            broken.executable_digest = ah_plugin_host::Digest::of_bytes(BOGUS);
            let sink = RecordingSink::new(&log);
            let broken_host = start(
                plan(
                    owner("daemon-ui", "broken"),
                    policy(&with(FAST, &[(Knob::RestartBudget, 0)])),
                    vec![broken],
                ),
                &sink,
            );
            let broken_key = key("broken", "shared");
            check!(
                log,
                wait_phase(
                    &broken_host,
                    &broken_key,
                    ah_plugin_host::ChildPhase::Halted,
                    SLOW
                )
                .await,
                "halted: {:?}",
                broken_host.status(&broken_key)
            );
            check!(
                log,
                exit_fault(&sink, &broken_key, 1) == Some(ah_plugin_host::FaultKind::SpawnFailed),
                "spawn failure: {:?}",
                sink.telemetry(&broken_key)
            );
            broken_host.shutdown().await;
            let healthy = key("healthy", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "healthy"),
                    policy(FAST),
                    vec![spec(&package, "healthy", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &healthy, &log).await;
            let containment = host.status(&healthy).and_then(|status| status.containment);
            let expected = expected_containment(LinuxCgroupUse::WhenWritable);
            log.line(format!(
                "later child: {containment:?} (expected {expected:?})"
            ));
            check!(
                log,
                containment == Some(expected),
                "containment after a spawn failure: {containment:?}, expected {expected:?}"
            );
            host.shutdown().await;
        },
    );
}
