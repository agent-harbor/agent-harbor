// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An owner that runs out of file descriptors while starting a child does not
//! halt it for good: the failed launch is an ordinary spawn failure, the host
//! schedules a restart, and once descriptors are available again the child
//! becomes ready — with no `reset_circuit`, no `Halted` telemetry and no
//! persistent crash-loop condition. (Re-review 3 found the opposite: an
//! `EMFILE` anywhere in the launch halted the child with
//! `containment-unavailable` or `integrity-failure` until an operator reset
//! it.)
//!
//! The test lowers this process's `RLIMIT_NOFILE` and fills every free
//! descriptor, so it is the only test in this binary. Unix only: the
//! descriptor limit is a unix resource, and the shortage hits the reaper's
//! launch (pipes, sockets, `/proc`); Windows has per-process handle quotas in
//! the millions and no reaper.

#![cfg(unix)]

mod support;

use std::os::fd::{AsRawFd, OwnedFd};

use ah_plugin_host::{FaultKind, HealthEventKind, HealthTransition, Telemetry};
use support::*;

/// Lower the soft descriptor limit to 256 and fill every free descriptor
/// below it. Returns the held descriptors and the previous limit.
fn exhaust() -> (Vec<OwnedFd>, libc::rlimit) {
    // SAFETY: plain data and syscalls.
    let previous = unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit),
            0,
            "getrlimit"
        );
        let lowered = libc::rlimit {
            rlim_cur: 256,
            rlim_max: limit.rlim_max,
        };
        assert_eq!(
            libc::setrlimit(libc::RLIMIT_NOFILE, &lowered),
            0,
            "setrlimit"
        );
        limit
    };
    let mut held = Vec::new();
    while let Ok(file) = std::fs::File::open("/dev/null") {
        held.push(OwnedFd::from(file));
        assert!(held.len() <= 4096, "no descriptor limit");
    }
    held.sort_by_key(AsRawFd::as_raw_fd);
    (held, previous)
}

#[test]
fn a_child_started_without_free_descriptors_recovers_by_itself() {
    run(
        "a_child_started_without_free_descriptors_recovers_by_itself",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("starved", "shared");
            let plan = plan(
                owner("daemon-ui", "starved"),
                policy(FAST),
                vec![spec(&package, "starved", "shared", &[])],
            );
            let (held, previous) = exhaust();
            log.line(format!("holding {} descriptors; none free", held.len()));
            let host = start(plan, &sink);
            // The first launch fails for want of a descriptor; what the host
            // decides next is the point: a restart, or a halt.
            sink.wait_until(SLOW, "a decision after the starved launch", |events| {
                events.iter().any(|event| {
                    matches!(
                        event.kind,
                        HealthEventKind::Telemetry(
                            Telemetry::RestartScheduled { .. } | Telemetry::Halted { .. }
                        )
                    )
                })
            })
            .await;
            drop(held);
            // SAFETY: plain syscall restoring this process's own limit.
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &previous) };
            log.line("descriptors available again");
            let telemetry = sink.telemetry(&child);
            let halted = telemetry
                .iter()
                .any(|(_, _, telemetry)| matches!(telemetry, Telemetry::Halted { .. }));
            let starved = telemetry.iter().any(|(_, _, telemetry)| {
                matches!(telemetry, Telemetry::Exited(report) if report.fault == FaultKind::SpawnFailed)
            });
            check!(
                log,
                !halted,
                "a passing shortage of descriptors halted the child: {telemetry:?}"
            );
            check!(
                log,
                starved,
                "the starved launch was not reported as a spawn failure: {telemetry:?}"
            );
            ready(&host, &child, &log).await;
            let persistent: Vec<HealthTransition> =
                sink.transitions(&child).into_iter().map(|(_, transition)| transition).collect();
            check!(
                log,
                persistent.is_empty(),
                "a passing shortage raised a persistent condition: {persistent:?}"
            );
            host.shutdown().await;
        },
    );
}
