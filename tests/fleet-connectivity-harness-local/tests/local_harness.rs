// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::{Tag, TransportMethod};
use ah_harness_local::{ExecSpec, FollowerSpec, HarnessEventKind, LocalHarness};
use anyhow::{Context, Result};
use predicates::Predicate;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use std::collections::HashSet;
use std::fs;
use std::thread;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn tag(key: &str, value: &str) -> Tag {
    Tag {
        key: key.to_string(),
        value: value.to_string(),
    }
}

fn unique_log(tmp: &TempDir, name: &str) -> std::path::PathBuf {
    tmp.path().join(format!("{name}.log"))
}

fn log_size(path: &std::path::Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Tests three-follower scenario with simulated failure and aggregate exit propagation.
#[test]
fn scenario_three_followers_with_failure() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "scenario");

    let harness = LocalHarness::new(
        "demo",
        vec![
            FollowerSpec::linux("lin-a", vec![tag("os", "linux")]),
            FollowerSpec::linux("lin-b", vec![tag("os", "linux")]),
            FollowerSpec::linux("lin-c", vec![tag("os", "linux")]),
        ],
    )?;

    let inventory = harness.inventory(&log_path)?;
    assert_eq!(
        inventory.hosts.len(),
        3,
        "inventory should expose followers"
    );

    let enrollments = harness.enroll_followers(&log_path)?;
    assert_eq!(enrollments.len(), 3, "all followers enrolled");

    let mut exec_spec = ExecSpec::new(vec!["echo".into(), "ok".into()]);
    exec_spec.all = true;
    exec_spec.fail_hosts = vec!["lin-b".into()];
    let exec = harness.run_exec(exec_spec, &log_path)?;

    assert_eq!(exec.outcome.results.len(), 3, "all hosts executed");
    assert_eq!(exec.aggregate_exit, 1, "aggregate exit propagates failures");

    let mut stdout_set = HashSet::new();
    for result in &exec.outcome.results {
        stdout_set.insert(result.stdout.as_deref().unwrap_or_default().to_string());
        if result.host.name == "lin-b" {
            assert_eq!(result.exit_code, 1, "simulated failure applied");
        }
    }
    assert_eq!(stdout_set.len(), 3, "mock outputs differ per follower");

    let timeline = harness.timeline();
    let enroll_idx = timeline
        .iter()
        .position(|e| matches!(e.kind, HarnessEventKind::FollowerEnrolled { .. }))
        .context("missing enrollment event")?;
    let exec_idx = timeline
        .iter()
        .position(|e| matches!(e.kind, HarnessEventKind::ExecDispatched { .. }))
        .context("missing exec dispatch event")?;
    assert!(
        enroll_idx < exec_idx,
        "enrollment should occur before exec dispatch"
    );

    Ok(())
}

/// Verifies host/tag selectors filter correctly and empty selectors yield errors.
#[test]
fn selector_filters_and_empty_selector_errors() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "selectors");

    let harness = LocalHarness::new(
        "filters",
        vec![
            FollowerSpec::linux("dev-1", vec![tag("env", "dev")]),
            FollowerSpec::linux("prod-1", vec![tag("env", "prod")]),
        ],
    )?;

    harness.inventory(&log_path)?;
    harness.enroll_followers(&log_path)?;

    let mut host_spec = ExecSpec::new(vec!["echo".into(), "host".into()]);
    host_spec.hosts = vec!["dev-1".into()];
    let host_exec = harness.run_exec(host_spec, &log_path)?;
    assert_eq!(host_exec.outcome.results.len(), 1);
    assert_eq!(host_exec.outcome.results[0].host.name, "dev-1");

    let mut tag_spec = ExecSpec::new(vec!["echo".into(), "tagged".into()]);
    tag_spec.tags = vec![tag("env", "prod")];
    let tag_exec = harness.run_exec(tag_spec, &log_path)?;
    assert_eq!(tag_exec.outcome.results.len(), 1);
    assert_eq!(tag_exec.outcome.results[0].host.name, "prod-1");

    let mut empty_spec = ExecSpec::new(vec!["echo".into(), "none".into()]);
    empty_spec.transports = vec![TransportMethod::Direct];
    let err = harness.run_exec(empty_spec, &log_path).unwrap_err();
    assert!(
        contains("status").or(contains("log")).eval(&err.to_string()),
        "error should mention failing status or log path: {}",
        err
    );

    let log_contents = fs::read_to_string(&log_path)?;
    assert!(
        log_contents.contains("no hosts matched selector"),
        "stderr should capture selector failure; log={}, size={}",
        log_path.display(),
        log_size(&log_path),
    );

    Ok(())
}

/// Tests that real execution actually runs commands and captures output.
///
/// This test verifies M4.2: Local Process E2E with Real Execution.
/// When `real_exec` is enabled, commands should be executed on the local host
/// and produce actual output (not mock output).
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scenario_real_exec_captures_actual_output() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "real-exec");

    let harness = LocalHarness::new(
        "real-exec-fleet",
        vec![FollowerSpec::linux("worker-1", vec![tag("env", "test")])],
    )?;

    harness.inventory(&log_path)?;
    harness.enroll_followers(&log_path)?;

    // Use real execution to run `echo real-test-output`
    let exec_spec = ExecSpec::with_real_exec(vec!["echo".into(), "real-test-output".into()])
        .with_targets(ah_domain_types::TargetSelector {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: true,
        });

    let exec = harness.run_exec(exec_spec, &log_path)?;

    assert_eq!(exec.outcome.results.len(), 1, "should have one result");
    let result = &exec.outcome.results[0];
    assert_eq!(result.exit_code, 0, "command should succeed");

    // Verify real output (not mock output)
    let stdout = result.stdout.as_deref().unwrap_or("");
    assert!(
        stdout.contains("real-test-output"),
        "real execution should capture actual output; got: {}",
        stdout
    );
    assert!(
        !stdout.contains("mock exec"),
        "real execution should not contain mock text; got: {}",
        stdout
    );

    Ok(())
}

/// Tests that real execution propagates exit codes correctly.
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scenario_real_exec_propagates_exit_code() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "real-exec-exit");

    let harness = LocalHarness::new(
        "exit-code-fleet",
        vec![FollowerSpec::linux("worker-1", vec![])],
    )?;

    harness.inventory(&log_path)?;
    harness.enroll_followers(&log_path)?;

    // Run a command that exits with code 42
    let exec_spec = ExecSpec::with_real_exec(vec!["exit".into(), "42".into()]).with_targets(
        ah_domain_types::TargetSelector {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: true,
        },
    );

    let exec = harness.run_exec(exec_spec, &log_path)?;

    assert_eq!(exec.outcome.results.len(), 1, "should have one result");
    let result = &exec.outcome.results[0];
    assert_eq!(result.exit_code, 42, "exit code should be propagated");
    assert_eq!(
        exec.aggregate_exit, 1,
        "aggregate exit should be non-zero on failure"
    );

    Ok(())
}

/// Tests that real execution fans out to matched hosts instead of running
/// them serially. This keeps fleet verification commands from racing the
/// higher-level loop driver in unified E2E scenarios.
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scenario_real_exec_runs_matched_hosts_concurrently() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "real-exec-concurrent");

    let harness = LocalHarness::new(
        "real-exec-concurrent-fleet",
        vec![
            FollowerSpec::linux("worker-1", vec![tag("env", "test")]),
            FollowerSpec::linux("worker-2", vec![tag("env", "test")]),
            FollowerSpec::linux("worker-3", vec![tag("env", "test")]),
        ],
    )?;

    harness.inventory(&log_path)?;
    harness.enroll_followers(&log_path)?;

    let exec_spec = ExecSpec::with_real_exec(vec!["sleep".into(), "2".into()]).with_targets(
        ah_domain_types::TargetSelector {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: true,
        },
    );

    let started = Instant::now();
    let exec = harness.run_exec(exec_spec, &log_path)?;
    let elapsed = started.elapsed();

    assert_eq!(exec.outcome.results.len(), 3, "all hosts should execute");
    assert!(
        exec.outcome.results.iter().all(|r| r.exit_code == 0),
        "all host commands should succeed"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "real exec should fan out matched hosts concurrently; elapsed={elapsed:?}, \
         log={}, size={}",
        log_path.display(),
        log_size(&log_path)
    );

    Ok(())
}

/// Tests concurrent execs maintain session reuse without losing timeline events.
#[test]
fn concurrent_execs_reuse_session_without_event_loss() -> Result<()> {
    let tmp = TempDir::new()?;
    let base_log = unique_log(&tmp, "concurrency");

    let harness = LocalHarness::new(
        "conc",
        vec![
            FollowerSpec::linux("conc-a", vec![tag("role", "worker")]),
            FollowerSpec::linux("conc-b", vec![tag("role", "worker")]),
        ],
    )?;

    harness.inventory(&base_log)?;
    harness.enroll_followers(&base_log)?;

    let shared = harness.clone();
    let results: Vec<_> = thread::scope(|scope| {
        let mut handles = Vec::new();
        for idx in 0..3 {
            let harness = shared.clone();
            let log = unique_log(&tmp, &format!("exec-{idx}"));
            handles.push(scope.spawn(move || {
                let mut spec = ExecSpec::new(vec!["echo".into(), format!("run-{idx}")]);
                spec.all = true;
                harness.run_exec(spec, &log)
            }));
        }
        handles.into_iter().map(|h| h.join().expect("thread panicked")).collect()
    });

    for result in &results {
        let exec = result.as_ref().map_err(|e| anyhow::anyhow!("{e} ({})", base_log.display()))?;
        assert_eq!(exec.aggregate_exit, 0);
        assert!(
            exec.outcome.results.iter().all(|r| r.exit_code == 0),
            "unexpected non-zero exit in concurrent exec"
        );
        assert!(
            exec.outcome.results.iter().all(|r| r.host.name.starts_with("conc-")),
            "unexpected host in results"
        );
        assert!(
            exec.outcome.session.id.starts_with("fleetctl-session"),
            "session id should remain stable"
        );
    }

    let timeline = shared.timeline();
    let completed = timeline
        .iter()
        .filter(|e| matches!(e.kind, HarnessEventKind::ExecResult { .. }))
        .count();
    assert_eq!(
        completed,
        3 * 2,
        "should record result per host per exec (timeline length {})",
        timeline.len()
    );

    Ok(())
}
