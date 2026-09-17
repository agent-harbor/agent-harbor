// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fork bomb program to test PID limit enforcement
//! This program tries to create as many child processes as possible
//! to trigger cgroup PID limits.
//!
//! SAFETY: This program only performs the fork bomb attack when run inside
//! the sandbox with the SANDBOX_TEST_MODE environment variable set.
//!
//! PLATFORM: process pressure is only containable by the cgroup v2 `pids`
//! controller, and the harness's second fence — the session/process-group guard
//! in [`cgroup_enforcement_tests::OwnedProcessGroup`] that reaps reparented
//! descendants — needs `setsid(2)`/`waitpid(2)`. Neither exists off Unix, so the
//! non-Unix arm of `main` refuses rather than spawning a process tree that
//! nothing can contain or reap.

use cgroup_enforcement_tests::HELPER_ERROR_EXIT_CODE;
#[cfg(unix)]
use cgroup_enforcement_tests::{
    FORK_BOMB_CEILING_ENV, FORK_BOMB_CHILD_LIFETIME_ENV, FORK_BOMB_HARD_CEILING_CHILDREN,
    SAFETY_CEILING_EXIT_CODE, downward_only_ceiling,
};
// `eprintln!` is disallowed repo-wide (`specs/Public/Logging-Guidelines.md`),
// and `tracing` is not initialised on the refusal path.
#[cfg(not(unix))]
use std::io::Write as _;
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tracing::{debug, error, info, warn};

#[cfg(unix)]
const SANDBOX_TEST_ENV: &str = "SANDBOX_TEST_MODE";

fn main() {
    #[cfg(unix)]
    apply_bounded_fork_pressure();
    #[cfg(not(unix))]
    {
        // Never exit 0 here: a helper that "passes" without applying any
        // pressure would make an enforcement test prove nothing at all.
        let _ = writeln!(
            std::io::stderr().lock(),
            "fork_bomb (cgroup-enforcement-tests) requires the cgroup v2 pids \
             controller and a setsid(2) process boundary to reap its children, \
             neither of which exists on this target; refusing to spawn an \
             uncontainable process tree"
        );
        std::process::exit(HELPER_ERROR_EXIT_CODE);
    }
}

#[cfg(unix)]
fn apply_bounded_fork_pressure() {
    // Initialize tracing
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = tracing_subscriber::fmt::try_init();
    });

    if std::env::args().any(|argument| argument == "--child") {
        let lifetime = match downward_only_ceiling(FORK_BOMB_CHILD_LIFETIME_ENV, 30_000) {
            Ok(milliseconds) => Duration::from_millis(milliseconds),
            Err(message) => {
                error!(%message, "invalid fork bomb child safety configuration");
                std::process::exit(HELPER_ERROR_EXIT_CODE);
            }
        };
        std::thread::sleep(lifetime);
        return;
    }

    // Safety check: only run the attack if we're in a sandboxed test environment
    if std::env::var(SANDBOX_TEST_ENV).is_err() {
        warn!("safety: fork_bomb should only be run inside the sandbox for testing");
        warn!(
            env = SANDBOX_TEST_ENV,
            "set environment variable to enable the attack"
        );
        warn!("this prevents accidental system crashes during development");
        std::process::exit(1);
    }

    let safety_ceiling =
        match downward_only_ceiling(FORK_BOMB_CEILING_ENV, FORK_BOMB_HARD_CEILING_CHILDREN) {
            Ok(ceiling) => ceiling,
            Err(message) => {
                error!(%message, "invalid fork bomb safety configuration");
                std::process::exit(HELPER_ERROR_EXIT_CODE);
            }
        };

    info!(
        safety_ceiling_children = safety_ceiling,
        "running in sandbox test mode - proceeding with bounded process pressure"
    );

    let mut children: Vec<Child> = Vec::new();
    let mut failures = 0;

    while children.len() < safety_ceiling as usize {
        match Command::new(std::env::current_exe().unwrap())
            .arg("--child")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                children.push(child);
                if children.len().is_multiple_of(10) {
                    debug!(
                        child_count = children.len(),
                        "created child processes so far"
                    );
                }

                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                failures += 1;
                warn!(failures, error = %e, "failed to create child process");

                if failures >= 3 {
                    info!(
                        child_count = children.len(),
                        failures,
                        "process creation repeatedly denied; orchestrator must verify pids.events"
                    );
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    if children.len() >= safety_ceiling as usize {
        error!(
            safety_ceiling_children = safety_ceiling,
            "FORK_BOMB_SAFETY_CEILING_REACHED: configured cgroup did not stop the helper"
        );
        std::process::exit(SAFETY_CEILING_EXIT_CODE);
    }

    info!(
        child_count = children.len(),
        failures, "fork pressure probe completed"
    );
    std::process::exit(0);
}
