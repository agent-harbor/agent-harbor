// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-safe regressions for cgroup enforcement helper ceilings and teardown.
//!
//! The helper-boundary cases rest on `OwnedProcessGroup`, whose containment
//! guarantee comes from the Linux `PR_SET_CHILD_SUBREAPER` mode. That mode has
//! no equivalent on other targets, so those cases -- and the imports they alone
//! need -- are gated to Linux, the way `enforcement_e2e.rs` gates its
//! orchestrator case. The purely path-based negative regression carries no such
//! dependency and keeps running everywhere.

#[cfg(target_os = "linux")]
use cgroup_enforcement_tests::{
    CPU_BURNER_CEILING_ENV, CleanupOutcome, FORK_BOMB_CEILING_ENV, FORK_BOMB_CHILD_LIFETIME_ENV,
    MEMORY_HOG_CEILING_ENV, OwnedProcessGroup, SAFETY_CEILING_EXIT_CODE, TerminationPolicy,
    isolate_irrelevant_instrumentation, process_group_exists, process_group_members,
};
use cgroup_enforcement_tests::{TestLog, validate_ah_child_path};
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

fn logged_regression(name: &str, test: impl FnOnce(&mut TestLog) -> Result<(), String>) {
    let mut log = TestLog::create(name).expect("create unique full-output regression log");
    if let Err(error) = test(&mut log) {
        let _ = log.record(format!("failure: {error}"));
        let summary = log.failure_summary();
        panic!("{summary}");
    }
}

#[cfg(target_os = "linux")]
fn spawn_logged_helper(
    binary: &Path,
    environment: &[(&str, &str)],
    log: &mut TestLog,
) -> Result<OwnedProcessGroup, String> {
    let stdout = log.clone_file().map_err(|error| error.to_string())?;
    let stderr = log.clone_file().map_err(|error| error.to_string())?;
    let mut command = Command::new(binary);
    command
        .env("SANDBOX_TEST_MODE", "1")
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let isolated: Vec<_> = isolate_irrelevant_instrumentation(&mut command)
        .iter()
        .map(|key| key.to_string_lossy().into_owned())
        .collect();
    log.record(format!("isolated_irrelevant_instrumentation={isolated:?}"))
        .map_err(|error| error.to_string())?;
    OwnedProcessGroup::spawn(&mut command)
        .map_err(|error| format!("failed to spawn {}: {error}", binary.display()))
}

#[cfg(target_os = "linux")]
fn wait_for_safety_exit(
    boundary: &mut OwnedProcessGroup,
    timeout: Duration,
) -> Result<std::process::ExitStatus, String> {
    boundary
        .wait_for_leader(Instant::now() + timeout, || false)
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "linux")]
fn finish_boundary(
    boundary: &mut OwnedProcessGroup,
    log: &mut TestLog,
) -> Result<CleanupOutcome, String> {
    let outcome = boundary
        .terminate_and_reap(TerminationPolicy::default())
        .map_err(|error| format!("failed to terminate and reap process boundary: {error}"))?;
    let group_exists = process_group_exists(boundary.process_group())
        .map_err(|error| format!("failed to probe process group: {error}"))?;
    log.record(format!("cleanup={outcome:?}\ngroup_exists={group_exists}"))
        .map_err(|error| error.to_string())?;
    if group_exists {
        return Err("process group still exists after successful cleanup".to_string());
    }
    Ok(outcome)
}

/// Proves memory pressure stops at the independent ceiling when no cgroup is
/// present, without allocating more than four MiB in the regression process.
#[cfg(target_os = "linux")]
#[test]
fn memory_hog_fails_loudly_at_independent_ceiling() {
    logged_regression("memory-hog-independent-safety-ceiling", |log| {
        let mut boundary = spawn_logged_helper(
            Path::new(env!("CARGO_BIN_EXE_memory_hog")),
            &[(MEMORY_HOG_CEILING_ENV, "4194304")],
            log,
        )?;
        let status = wait_for_safety_exit(&mut boundary, Duration::from_secs(2))?;
        let outcome = finish_boundary(&mut boundary, log)?;
        if status.code() != Some(SAFETY_CEILING_EXIT_CODE)
            || outcome.leader_status.code() != Some(SAFETY_CEILING_EXIT_CODE)
        {
            return Err(format!("memory helper returned unexpected status {status}"));
        }
        Ok(())
    });
}

/// Proves a missing PID controller cannot create more than the helper's hard,
/// downward-only process ceiling.
#[cfg(target_os = "linux")]
#[test]
fn fork_bomb_fails_loudly_at_independent_ceiling() {
    logged_regression("fork-bomb-independent-safety-ceiling", |log| {
        let mut boundary = spawn_logged_helper(
            Path::new(env!("CARGO_BIN_EXE_fork_bomb")),
            &[
                (FORK_BOMB_CEILING_ENV, "4"),
                (FORK_BOMB_CHILD_LIFETIME_ENV, "5000"),
            ],
            log,
        )?;
        let status = wait_for_safety_exit(&mut boundary, Duration::from_secs(2))?;
        let live_members = process_group_members(boundary.process_group())
            .map_err(|error| format!("failed to enumerate fork helper descendants: {error}"))?;
        log.record(format!("members_before_cleanup={live_members:?}"))
            .map_err(|error| error.to_string())?;
        if live_members.is_empty() {
            return Err("fork helper did not leave a live descendant for cleanup".to_string());
        }

        let outcome = finish_boundary(&mut boundary, log)?;
        if status.code() != Some(SAFETY_CEILING_EXIT_CODE)
            || outcome.leader_status.code() != Some(SAFETY_CEILING_EXIT_CODE)
        {
            return Err(format!("fork helper returned unexpected status {status}"));
        }
        if outcome.reaped_descendants < live_members.len() {
            return Err(format!(
                "cleanup reaped {} descendants after observing {} live group members",
                outcome.reaped_descendants,
                live_members.len()
            ));
        }
        Ok(())
    });
}

/// Regression for the original parent-only `Child::kill()` defect: the leader
/// has already exited, yet cleanup must kill, reap, and prove absence of every
/// still-running descendant in its cached process-group boundary.
#[cfg(target_os = "linux")]
#[test]
fn cleanup_reaps_descendants_after_leader_exit() {
    logged_regression("cleanup-reaps-descendants-after-leader-exit", |log| {
        let mut boundary = spawn_logged_helper(
            Path::new(env!("CARGO_BIN_EXE_fork_bomb")),
            &[
                (FORK_BOMB_CEILING_ENV, "1"),
                (FORK_BOMB_CHILD_LIFETIME_ENV, "5000"),
            ],
            log,
        )?;
        let leader_status = wait_for_safety_exit(&mut boundary, Duration::from_secs(2))?;
        let descendants = process_group_members(boundary.process_group())
            .map_err(|error| format!("failed to enumerate descendant: {error}"))?;
        log.record(format!(
            "leader_status={leader_status}\ndescendants_before_cleanup={descendants:?}"
        ))
        .map_err(|error| error.to_string())?;
        if leader_status.code() != Some(SAFETY_CEILING_EXIT_CODE) || descendants.len() != 1 {
            return Err(
                "fixture did not produce one live descendant after leader exit".to_string(),
            );
        }

        let outcome = finish_boundary(&mut boundary, log)?;
        if outcome.reaped_descendants != 1 {
            return Err(format!(
                "expected to reap exactly one orphaned descendant, reaped {}",
                outcome.reaped_descendants
            ));
        }
        Ok(())
    });
}

/// Proves CPU pressure has its own short wall-time ceiling when controller
/// setup is absent.
#[cfg(target_os = "linux")]
#[test]
fn cpu_burner_fails_loudly_at_independent_ceiling() {
    logged_regression("cpu-burner-independent-safety-ceiling", |log| {
        let mut boundary = spawn_logged_helper(
            Path::new(env!("CARGO_BIN_EXE_cpu_burner")),
            &[(CPU_BURNER_CEILING_ENV, "50")],
            log,
        )?;
        let status = wait_for_safety_exit(&mut boundary, Duration::from_secs(2))?;
        let outcome = finish_boundary(&mut boundary, log)?;
        if status.code() != Some(SAFETY_CEILING_EXIT_CODE)
            || outcome.leader_status.code() != Some(SAFETY_CEILING_EXIT_CODE)
        {
            return Err(format!("CPU helper returned unexpected status {status}"));
        }
        Ok(())
    });
}

/// Proves plausible limits and counters on the systemd safety envelope cannot
/// be mistaken for evidence from a distinct AH-created cgroup.
#[test]
fn outer_scope_evidence_without_valid_ah_child_is_rejected() {
    logged_regression("outer-scope-evidence-requires-ah-child", |log| {
        let fixture = tempfile::Builder::new()
            .prefix("ah-cgroup-negative-")
            .tempdir()
            .map_err(|error| error.to_string())?;
        let outer = fixture.path().join("outer.scope");
        fs::create_dir(&outer).map_err(|error| error.to_string())?;
        for (name, contents) in [
            ("pids.max", "32\n"),
            ("pids.events", "max 9\n"),
            ("memory.max", "134217728\n"),
            ("memory.swap.max", "0\n"),
            ("memory.events", "oom_kill 3\n"),
            ("cpu.max", "20000 100000\n"),
            ("cpu.stat", "nr_throttled 7\nthrottled_usec 11\n"),
        ] {
            fs::write(outer.join(name), contents).map_err(|error| error.to_string())?;
        }

        let outer_only = validate_ah_child_path(&outer, &outer);
        let missing = validate_ah_child_path(&outer, &outer.join("sbx-missing"));
        log.record(format!("outer_only={outer_only:?}\nmissing={missing:?}"))
            .map_err(|error| error.to_string())?;
        if outer_only.is_ok() || missing.is_ok() {
            return Err("outer-scope evidence passed without a valid AH child".to_string());
        }
        Ok(())
    });
}
