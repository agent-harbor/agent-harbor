// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Owning test entry point for the strict cgroup enforcement E2E.
//!
//! Cgroup v2 delegation exists only on Linux, so the whole target -- imports
//! included -- is gated rather than just the two items. Gating the items alone
//! left the `use` statements live and made this test target fail the repo-wide
//! clippy hook (`-D unused-imports`) on every non-Linux host.

#![cfg(target_os = "linux")]

use cgroup_enforcement_tests::{TestLog, isolate_irrelevant_instrumentation};
use std::path::Path;
use std::process::{Command, Stdio};

/// Runs the purpose-built orchestrator after its bounded safety regressions.
/// Missing binaries or unavailable delegation are infrastructure failures.
#[test]
fn ah_child_cgroup_enforcement_e2e() {
    let mut log = TestLog::create("ah-child-cgroup-enforcement-e2e")
        .expect("create unique full-output cgroup E2E log");
    if let Err(error) = run(&mut log) {
        let _ = log.record(format!("failure: {error}"));
        let summary = log.failure_summary();
        panic!("{summary}");
    }
}

fn run(log: &mut TestLog) -> Result<(), String> {
    let orchestrator = Path::new(env!("CARGO_BIN_EXE_test_orchestrator"));
    let metadata = orchestrator.metadata().map_err(|error| {
        format!(
            "required test_orchestrator binary {} is unavailable: {error}",
            orchestrator.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "required test_orchestrator binary {} is not a file",
            orchestrator.display()
        ));
    }

    let stdout = log.clone_file().map_err(|error| error.to_string())?;
    let stderr = log.clone_file().map_err(|error| error.to_string())?;
    let mut command = Command::new(orchestrator);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let removed: Vec<_> = isolate_irrelevant_instrumentation(&mut command)
        .iter()
        .map(|key| key.to_string_lossy().into_owned())
        .collect();
    log.record(format!(
        "orchestrator={}\nisolated_irrelevant_instrumentation={removed:?}",
        orchestrator.display()
    ))
    .map_err(|error| error.to_string())?;

    let status = command
        .status()
        .map_err(|error| format!("failed to run {}: {error}", orchestrator.display()))?;
    log.record(format!("orchestrator_status={status}"))
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!(
            "cgroup enforcement orchestrator exited with {status}"
        ));
    }
    Ok(())
}
