// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fork bomb program to test PID limit enforcement
//! This program tries to create as many child processes as possible
//! to trigger cgroup PID limits.
//!
//! SAFETY: This program only performs the fork bomb attack when run inside
//! the sandbox with the SANDBOX_TEST_MODE environment variable set.

use cgroup_enforcement_tests::{
    FORK_BOMB_CEILING_ENV, FORK_BOMB_CHILD_LIFETIME_ENV, FORK_BOMB_HARD_CEILING_CHILDREN,
    HELPER_ERROR_EXIT_CODE, SAFETY_CEILING_EXIT_CODE, downward_only_ceiling,
};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tracing::{debug, error, info, warn};

const SANDBOX_TEST_ENV: &str = "SANDBOX_TEST_MODE";

fn main() {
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
