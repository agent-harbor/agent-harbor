// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A filesystem protection asked for on `sbx-helper`'s command line is
//! applied, or nothing runs. Before the fix each of these ran the workload
//! with the protection silently absent:
//!
//! - `--blacklist` and `--overlay` without `--static-mode`: only the static
//!   posture applies them, so the path stayed visible, or the workload wrote
//!   the host path itself;
//! - `--static-mode` with `--no-mount-ns --no-pid-ns`: without a mount
//!   namespace the setup skipped the static seal altogether.
//!
//! Every path touched is inside a directory the test created.

#![cfg(target_os = "linux")]

mod support;

use support::{Workspace, assert_the_sandbox_runs_here, log_hint, run, sbx_helper};

/// `--blacklist` and `--overlay` mean something only in static mode: given
/// without `--static-mode`, each is a usage error naming it, and nothing runs.
#[test]
fn blacklist_and_overlay_need_static_mode() {
    let workspace = Workspace::new("sbx-unapplied-usage-");
    let elsewhere = Workspace::new("sbx-unapplied-path-");
    let path = elsewhere.root.to_string_lossy().into_owned();

    for (flag, marker) in [("--blacklist", "blacklisted"), ("--overlay", "overlaid")] {
        let test = format!("{}_needs_static_mode", flag.trim_start_matches('-'));
        let (output, stderr, log) = run(
            &test,
            &mut sbx_helper(&workspace.root, &[flag, &path], marker),
        );

        assert!(
            !workspace.root.join(marker).exists(),
            "the workload ran with {flag} not applied; {}",
            log_hint(&log)
        );
        assert_eq!(output.status.code(), Some(2), "{flag}; {}", log_hint(&log));
        assert!(
            stderr.contains("--static-mode"),
            "the usage error for {flag} must name --static-mode; {}",
            log_hint(&log)
        );
    }
}

/// The static seal needs a mount namespace of the sandbox's own. Without one
/// (and without a PID namespace) the setup used to skip it and run the
/// workload anyway; now the launch is refused before the workload runs,
/// naming what could not be applied.
#[test]
fn static_mode_without_a_mount_namespace_is_refused() {
    let test = "static_mode_without_a_mount_namespace";
    let workspace = Workspace::new("sbx-unapplied-seal-");
    assert_the_sandbox_runs_here(test, &workspace.root, &["--static-mode"]);

    let (output, stderr, log) = run(
        test,
        &mut sbx_helper(
            &workspace.root,
            &["--static-mode", "--no-mount-ns", "--no-pid-ns"],
            "ran",
        ),
    );

    assert!(
        !workspace.root.join("ran").exists(),
        "the workload ran without the static seal --static-mode asked for; {}",
        log_hint(&log)
    );
    assert_eq!(output.status.code(), Some(1), "{}", log_hint(&log));
    assert!(
        stderr.contains("static_mode") && stderr.contains("mount namespace"),
        "the refusal must name the static seal and the missing mount namespace; {}",
        log_hint(&log)
    );
}
