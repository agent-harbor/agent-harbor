// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `sbx-helper --seccomp`, end to end through the binary: the seccomp filter
//! is in force or the sandbox is not started.
//!
//! The sandbox launch `sbx-helper` performs installs no seccomp filter (only
//! `sandbox_core::Sandbox::start` installs one, and `sbx-helper` does not
//! call it), so today the filter `--seccomp` requests is never in force.
//! Before the fix `sbx-helper` logged "Seccomp dynamic filesystem access
//! control enabled" as soon as the filter was requested and ran the
//! workload unfiltered. These tests pin the fixed contract:
//!
//! - without `--allow-unfiltered` the helper exits non-zero, names the
//!   opt-out, and the workload never runs;
//! - with `--allow-unfiltered` the workload runs, with a warning;
//! - "enabled" is never logged for a filter that is not installed;
//! - the helper's log carries the audited state (`refused` or `unfiltered`).
//!
//! Every path touched is inside a directory the test created.

#![cfg(target_os = "linux")]

mod support;

use std::path::Path;
use std::process::Command;
use support::{Workspace, log_hint, run};

/// What the sandbox logs once, and only once, the filter is installed.
const ENABLED: &str = "Seccomp dynamic filesystem access control enabled";

/// `sbx-helper --static-mode [flags] -- …`, the posture an agent runs in.
fn sbx_helper(workspace: &Path, flags: &[&str], marker: &str) -> Command {
    let flags: Vec<&str> = std::iter::once("--static-mode").chain(flags.iter().copied()).collect();
    support::sbx_helper(workspace, &flags, marker)
}

/// The control every test starts with: this host can run the sandbox at
/// all, so a refusal below is the seccomp filter's and nothing else's.
fn assert_the_sandbox_runs_here(test: &str, workspace: &Path) {
    support::assert_the_sandbox_runs_here(test, workspace, &["--static-mode"]);
}

/// `--seccomp` alone, with a filter that is not in force: the helper exits
/// non-zero before the workload runs, names `--allow-unfiltered`, logs no
/// "enabled" line, and its log carries the audited state `refused`.
#[test]
fn seccomp_not_in_force_refuses_to_start_the_sandbox() {
    let test = "seccomp_not_in_force_refuses";
    let workspace = Workspace::new("sbx-seccomp-refuse-");
    assert_the_sandbox_runs_here(test, &workspace.root);

    let (output, stderr, log) = run(
        test,
        &mut sbx_helper(&workspace.root, &["--seccomp"], "ran"),
    );

    assert!(
        !workspace.root.join("ran").exists(),
        "the workload ran without the seccomp filter --seccomp requested; {}",
        log_hint(&log)
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "the helper must refuse with a non-zero exit; {}",
        log_hint(&log)
    );
    assert!(
        stderr.contains("--allow-unfiltered"),
        "the refusal must name the opt-out; {}",
        log_hint(&log)
    );
    assert!(
        !stderr.contains(ENABLED),
        "'enabled' logged for a filter that is not installed; {}",
        log_hint(&log)
    );
    assert!(
        stderr.contains(r#""state":"refused""#),
        "the audited state is missing from the log; {}",
        log_hint(&log)
    );
}

/// `--seccomp --allow-unfiltered`: the workload runs, the helper warns that
/// it runs unfiltered, logs no "enabled" line, and its log carries the
/// audited state `unfiltered`.
#[test]
fn allow_unfiltered_runs_the_workload_with_a_warning() {
    let test = "allow_unfiltered_runs_with_a_warning";
    let workspace = Workspace::new("sbx-seccomp-unfiltered-");
    assert_the_sandbox_runs_here(test, &workspace.root);

    let (output, stderr, log) = run(
        test,
        &mut sbx_helper(&workspace.root, &["--seccomp", "--allow-unfiltered"], "ran"),
    );

    assert!(
        output.status.success(),
        "sbx-helper failed; {}",
        log_hint(&log)
    );
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("ran")).ok().as_deref(),
        Some("ran\n"),
        "the workload did not run; {}",
        log_hint(&log)
    );
    let warning = stderr
        .lines()
        .find(|line| line.contains("the sandbox runs its workload UNFILTERED"));
    assert!(
        warning.is_some_and(|line| line.contains("WARN")),
        "no warning that the workload runs unfiltered; {}",
        log_hint(&log)
    );
    assert!(
        !stderr.contains(ENABLED),
        "'enabled' logged for a filter that is not installed; {}",
        log_hint(&log)
    );
    assert!(
        stderr.contains(r#""state":"unfiltered""#),
        "the audited state is missing from the log; {}",
        log_hint(&log)
    );
}

/// `--allow-unfiltered` relaxes `--seccomp` and means nothing without it:
/// given alone it is a usage error naming `--seccomp`, and nothing runs.
#[test]
fn allow_unfiltered_requires_seccomp() {
    let test = "allow_unfiltered_requires_seccomp";
    let workspace = Workspace::new("sbx-seccomp-usage-");

    let (output, stderr, log) = run(
        test,
        &mut sbx_helper(&workspace.root, &["--allow-unfiltered"], "ran"),
    );

    assert_eq!(output.status.code(), Some(2), "{}", log_hint(&log));
    assert!(
        stderr.contains("--seccomp") && !stderr.contains("unexpected argument"),
        "the usage error must name the missing --seccomp; {}",
        log_hint(&log)
    );
    assert!(!workspace.root.join("ran").exists(), "{}", log_hint(&log));
}
