// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The sole test below is gated to non-macOS (reset-fskitd is macOS-only, so the
// platform-boundary assertion only applies off-macOS); gate its imports the same
// way so macOS builds don't trip `-D warnings` on now-unused imports.
#[cfg(not(target_os = "macos"))]
use ah_process_output::ReliableOutput;
#[cfg(not(target_os = "macos"))]
use std::fs;
#[cfg(not(target_os = "macos"))]
use std::process::Command;
#[cfg(not(target_os = "macos"))]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(target_os = "macos"))]
#[test]
fn reset_fskitd_reports_platform_boundary_without_daemon_client() {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(["system", "reset-fskitd"])
        .reliable_output()
        .expect("run ah system reset-fskitd");

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_nanos();
    let log_dir = std::path::Path::new("target")
        .join("test-logs")
        .join("ah-cli")
        .join("system_fskit_commands");
    fs::create_dir_all(&log_dir).expect("create test log dir");
    let log_path = log_dir.join(format!(
        "reset_fskitd_reports_platform_boundary_without_daemon_client-{}-{timestamp}.log",
        std::process::id()
    ));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let log = format!(
        "status={}\n\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
        output.status, stdout, stderr
    );
    fs::write(&log_path, log).expect("write test output log");

    assert!(
        !output.status.success(),
        "reset-fskitd unexpectedly succeeded; log={} size={} bytes",
        log_path.display(),
        fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );
    assert!(
        stderr.contains("ah system reset-fskitd is only supported on macOS"),
        "missing platform-boundary error; log={} size={} bytes",
        log_path.display(),
        fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );
}
