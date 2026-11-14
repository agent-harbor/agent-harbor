#![cfg(test)]
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use anyhow::Context;
#[cfg(target_os = "linux")]
use ci_skip_tracker::skip_in_ci_result;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use fs_snapshots_test_harness::assert_interpose_shim_exists;
#[cfg(target_os = "linux")]
use fs_snapshots_test_harness::paths;
#[cfg(target_os = "macos")]
use fs_snapshots_test_harness::run_subprocess_with_timeout;
#[cfg(target_os = "linux")]
use fs_snapshots_test_harness::run_subprocess_with_timeout_quiet;
use fs_snapshots_test_harness::{assert_driver_exists, scenarios};
#[cfg(feature = "btrfs")]
use fs_snapshots_test_harness::{btrfs_available, btrfs_is_root};
#[cfg(feature = "zfs")]
use fs_snapshots_test_harness::{zfs_available, zfs_is_root};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::Command as StdCommand;
use tracing::info;
#[cfg(target_os = "macos")]
use tracing::warn;

#[cfg(target_os = "linux")]
use ah_fs_snapshots_daemon::client::{AgentHarborFsFuseState, DaemonClient};
#[cfg(target_os = "linux")]
use fs_snapshots_test_harness::agentharborfs;

#[cfg(target_os = "macos")]
fn configure_agentharborfs_env(
    command: &mut StdCommand,
    driver_path: &std::path::Path,
) -> tempfile::TempDir {
    use ah_fs_snapshots_daemon::client::DaemonClient;

    // Query the daemon for the interpose socket path BEFORE spawning the subprocess.
    // This is critical: the interpose shim (loaded via DYLD_INSERT_LIBRARIES) needs
    // AGENTHARBORFS_INTERPOSE_SOCKET to be set at process startup. If it's not set, the shim
    // falls back to native syscalls (violating the "no fallback" invariant in the spec).
    let client = DaemonClient::new();
    if let Ok(status) = client.status_agentharborfs_interpose() {
        let socket_path = String::from_utf8_lossy(&status.socket_path);
        if !socket_path.is_empty() {
            info!(
                socket = %socket_path,
                "Setting AGENTHARBORFS_INTERPOSE_SOCKET for subprocess from daemon status"
            );
            command.env("AGENTHARBORFS_INTERPOSE_SOCKET", socket_path.as_ref());
        }
        // Also set the runtime dir if available
        let runtime_dir = String::from_utf8_lossy(&status.runtime_dir);
        if !runtime_dir.is_empty() {
            command.env("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", runtime_dir.as_ref());
        }
        // Pass the repo root so the driver can create temp directories inside the workspace.
        // This is required because under interpose mode, ALL filesystem operations are
        // intercepted and must be inside the workspace - including temp directories.
        let repo_root = String::from_utf8_lossy(&status.repo_root);
        if !repo_root.is_empty() {
            info!(
                repo_root = %repo_root,
                "Setting AGENTHARBORFS_INTERPOSE_REPO_ROOT for subprocess from daemon status"
            );
            command.env("AGENTHARBORFS_INTERPOSE_REPO_ROOT", repo_root.as_ref());
        }
    } else {
        warn!(
            "Could not query daemon for interpose status - subprocess may fall back to native syscalls"
        );
    }

    command.env(
        "AGENTHARBORFS_INTERPOSE_EXE",
        driver_path.canonicalize().unwrap_or_else(|_| driver_path.to_path_buf()),
    );
    command.env("AGENTHARBORFS_INTERPOSE_PRELOADED", "1");
    // Return a temp dir for compatibility, but it's not used for socket setup anymore
    tempfile::Builder::new()
        .prefix("agentharborfs-test-")
        .tempdir()
        .expect("failed to create temporary directory")
}

#[cfg(target_os = "macos")]
fn parse_agentharborfs_fskit_mounts(mount_output: &str) -> Vec<String> {
    mount_output
        .lines()
        .filter(|line| line.contains("AgentHarborFS") && line.contains("agentharborfs-fskit"))
        .map(str::to_string)
        .collect()
}

#[cfg(target_os = "macos")]
fn agentharborfs_fskit_mounts() -> anyhow::Result<Vec<String>> {
    use ah_process_output::ReliableOutput;
    let output = StdCommand::new("mount")
        .reliable_output()
        .context("failed to enumerate mounted filesystems")?;
    anyhow::ensure!(
        output.status.success(),
        "mount command exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_agentharborfs_fskit_mounts(&stdout))
}

#[cfg(target_os = "macos")]
fn assert_no_new_agentharborfs_fskit_mounts(
    context: &str,
    baseline: &[String],
) -> anyhow::Result<()> {
    let baseline: std::collections::HashSet<&str> = baseline.iter().map(String::as_str).collect();
    let new_mounts: Vec<_> = agentharborfs_fskit_mounts()?
        .into_iter()
        .filter(|mount| !baseline.contains(mount.as_str()))
        .collect();

    anyhow::ensure!(
        new_mounts.is_empty(),
        "{context}: found {} new mounted agentharborfs-fskit filesystems:\n{}",
        new_mounts.len(),
        new_mounts.join("\n")
    );
    Ok(())
}

/// Verifies interpose shim is located and preload env var is set.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test(flavor = "multi_thread")]
async fn harness_driver_sets_preload_env() -> anyhow::Result<()> {
    use ah_logging::test_utils::strip_ansi_codes;

    let driver = assert_driver_exists()?;
    let output = tokio::process::Command::new(driver)
        .arg("shim-smoke")
        .env("RUST_LOG", "info")
        .output()
        .await
        .context("failed to run harness driver shim-smoke scenario")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout)?;

    // Find the line containing "shim located" in the tracing output
    let shim_line = stdout
        .lines()
        .find(|line| line.contains("shim located"))
        .unwrap_or_default()
        .trim();

    assert!(
        shim_line.contains("shim located"),
        "shim location not found in output: {}",
        stdout
    );

    // Strip ANSI color codes from the line
    let clean_line = strip_ansi_codes(shim_line);

    // Extract the path from the structured logging output format
    // The format is: timestamp LEVEL target: shim located path=/path/to/shim
    // Split by "path=" and take the second part
    let path_parts: Vec<&str> = clean_line.split("path=").collect();
    let shim_path = path_parts
        .get(1)
        .unwrap_or_else(|| {
            panic!("Could not find 'path=' in cleaned line: {}", clean_line);
        })
        .trim();
    assert!(
        std::path::Path::new(shim_path).exists(),
        "reported shim path does not exist: {}",
        shim_path
    );

    Ok(())
}

/// Verifies driver gracefully reports unsupported shim-smoke on unsupported platforms.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[test]
fn harness_driver_reports_unsupported() -> anyhow::Result<()> {
    let driver = assert_driver_exists()?;
    let status = StdCommand::new(driver)
        .arg("shim-smoke")
        .status()
        .context("failed to run harness driver shim-smoke scenario")?;

    assert!(
        status.success(),
        "driver exited with status {:?}",
        status.code()
    );

    Ok(())
}

/// Verifies Git snapshot creation and readonly mount work correctly.
#[test]
fn git_snapshot_scenario_runs_successfully() -> anyhow::Result<()> {
    // The earlier `skip_in_ci_result!("git snapshot provider not
    // available in CI")` was over-cautious — git is available on every
    // standard CI runner and the body already has a `git_available()`
    // probe below as a final safety net. Lifted in M14 follow-up.

    if !ah_repo::test_helpers::git_available() {
        info!("Skipping Git snapshot scenario: git command not available");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("git-snapshot")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .reliable_output()
        .context("failed to run harness driver git-snapshot scenario")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("Provider: Git"),
        "expected provider information in stdout, got:\n{}",
        stdout
    );
    assert!(
        stdout.contains("Readonly mount:")
            && stdout.contains("Git snapshot scenario completed successfully"),
        "expected success details in stdout, got:\n{}",
        stdout
    );

    Ok(())
}

/// Tests Git provider against the full provider-matrix test suite.
#[test]
fn git_provider_matrix_runs_successfully() -> anyhow::Result<()> {
    // CI guard lifted in M14 follow-up — git works on standard CI
    // runners and the `git_available()` probe below is the genuine
    // safety net.

    if !ah_repo::test_helpers::git_available() {
        info!("Skipping Git provider matrix: git command not available");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("git")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .reliable_output()
        .context("failed to run harness driver provider-matrix git")?;

    fs_snapshots_test_harness::assert_provider_matrix_success(&output);

    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("Git provider matrix completed successfully"),
        "expected matrix success message in stdout, got:\n{}",
        stdout
    );

    Ok(())
}

/// Verifies Git snapshot scenario passes legacy snapshot validation checks.
#[test]
fn git_snapshot_scenario_matches_legacy_checks() -> anyhow::Result<()> {
    // CI guard lifted in M14 follow-up — git works on standard CI
    // runners and the `git_available()` probe below is the genuine
    // safety net.

    if !ah_repo::test_helpers::git_available() {
        info!("Skipping Git snapshot scenario: git command not available");
        return Ok(());
    }

    std::env::set_var("GIT_AUTHOR_NAME", "test");
    std::env::set_var("GIT_AUTHOR_EMAIL", "test@example.com");
    std::env::set_var("GIT_COMMITTER_NAME", "test");
    std::env::set_var("GIT_COMMITTER_EMAIL", "test@example.com");

    scenarios::git_snapshot_scenario()
}

/// Verifies AgentHarborFS FUSE daemon is running and control file exists.
#[cfg(target_os = "linux")]
#[test]
fn agentharborfs_fuse_daemon_readiness_check() -> anyhow::Result<()> {
    let harness = match agentharborfs::FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            info!("Skipping AgentHarborFS readiness check: {err}");
            return Ok(());
        }
    };

    if !harness.socket_path().exists() {
        info!(
            socket = %harness.socket_path().display(),
            "Skipping AgentHarborFS readiness check: daemon socket missing"
        );
        return Ok(());
    }

    let client = DaemonClient::with_socket_path(harness.socket_path());
    let harness_mount_bytes = harness.mount_point().to_string_lossy().into_owned().into_bytes();
    let status = match client.status_agentharborfs_fuse(&harness_mount_bytes) {
        Ok(status) => status,
        Err(err) => {
            info!("Skipping AgentHarborFS readiness check: {err}");
            return Ok(());
        }
    };

    if AgentHarborFsFuseState::from_code(status.state) != AgentHarborFsFuseState::Running {
        info!(
            state = status.state,
            "AgentHarborFS daemon not running; readiness check skipped"
        );
        return Ok(());
    }

    let mount_point = PathBuf::from(String::from_utf8_lossy(&status.mount_point).to_string());
    let control = mount_point.join(".agentharborfs").join("control");
    // The daemon reports Running before the kernel namespace has finished
    // exposing the FUSE control file, and a concurrent test may have just
    // remounted between our status query above and this existence check.
    // Poll briefly: if the daemon is still Running and the control file
    // remains absent after the deadline, that is the real failure.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut last_state = status.state;
    while std::time::Instant::now() < deadline {
        match client.status_agentharborfs_fuse(&harness_mount_bytes) {
            Ok(s) => {
                last_state = s.state;
                if AgentHarborFsFuseState::from_code(s.state) != AgentHarborFsFuseState::Running {
                    info!(
                        state = s.state,
                        "AgentHarborFS daemon transitioned out of Running during readiness check; treating as skip"
                    );
                    return Ok(());
                }
            }
            Err(err) => {
                info!(
                    "Skipping AgentHarborFS readiness check: status query failed mid-check: {err}"
                );
                return Ok(());
            }
        }
        if control.exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(anyhow::anyhow!(
        "AgentHarborFS control file missing at {} after 10s while daemon state remained {}",
        control.display(),
        last_state
    ))
}

/// Verifies ZFS snapshot creation and cleanup work correctly.
#[cfg(feature = "zfs")]
#[test]
fn zfs_snapshot_scenario_runs_successfully() -> anyhow::Result<()> {
    if !zfs_is_root() {
        info!("Skipping ZFS snapshot scenario: requires root privileges");
        return Ok(());
    }

    if !zfs_available() {
        info!("Skipping ZFS snapshot scenario: ZFS tooling not available");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("zfs-snapshot")
        .reliable_output()
        .context("failed to run harness driver zfs-snapshot scenario")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("ZFS snapshot scenario completed successfully"),
        "expected ZFS success message in stdout, got:\n{}",
        stdout
    );

    Ok(())
}

/// Tests ZFS provider against the full provider-matrix test suite.
#[cfg(feature = "zfs")]
#[test]
fn zfs_provider_matrix_runs_successfully() -> anyhow::Result<()> {
    if !zfs_is_root() {
        info!("Skipping ZFS provider matrix: requires root privileges");
        return Ok(());
    }

    if !zfs_available() {
        info!("Skipping ZFS provider matrix: ZFS tooling not available");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("zfs")
        .reliable_output()
        .context("failed to run harness driver provider-matrix zfs")?;

    fs_snapshots_test_harness::assert_provider_matrix_success(&output);

    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("ZFS provider matrix completed successfully"),
        "expected matrix success message in stdout, got:\n{}",
        stdout
    );

    Ok(())
}

/// Verifies ZFS snapshot scenario passes legacy snapshot validation checks.
#[cfg(feature = "zfs")]
#[test]
fn zfs_snapshot_scenario_matches_legacy_checks() -> anyhow::Result<()> {
    if !zfs_is_root() {
        info!("Skipping ZFS snapshot scenario: requires root privileges");
        return Ok(());
    }

    if !zfs_available() {
        info!("Skipping ZFS snapshot scenario: ZFS tooling not available");
        return Ok(());
    }

    scenarios::zfs_snapshot_scenario()
}

/// Verifies Btrfs snapshot creation and cleanup work correctly.
#[cfg(feature = "btrfs")]
#[test]
fn btrfs_snapshot_scenario_runs_successfully() -> anyhow::Result<()> {
    if !btrfs_is_root() {
        info!("Skipping Btrfs snapshot scenario: requires root privileges");
        return Ok(());
    }

    if !btrfs_available() {
        info!("Skipping Btrfs snapshot scenario: Btrfs tooling not available");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("btrfs-snapshot")
        .reliable_output()
        .context("failed to run harness driver btrfs-snapshot scenario")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("Btrfs snapshot scenario completed successfully"),
        "expected Btrfs success message in stdout, got:\n{}",
        stdout
    );

    Ok(())
}

/// Tests Btrfs provider against the full provider-matrix test suite.
#[cfg(feature = "btrfs")]
#[test]
fn btrfs_provider_matrix_runs_successfully() -> anyhow::Result<()> {
    if !btrfs_is_root() {
        info!("Skipping Btrfs provider matrix: requires root privileges");
        return Ok(());
    }

    if !btrfs_available() {
        info!("Skipping Btrfs provider matrix: Btrfs tooling not available");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("btrfs")
        .reliable_output()
        .context("failed to run harness driver provider-matrix btrfs")?;

    fs_snapshots_test_harness::assert_provider_matrix_success(&output);

    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("Btrfs provider matrix completed successfully"),
        "expected matrix success message in stdout, got:\n{}",
        stdout
    );

    Ok(())
}

/// Verifies Btrfs snapshot scenario passes legacy snapshot validation checks.
#[cfg(feature = "btrfs")]
#[test]
fn btrfs_snapshot_scenario_matches_legacy_checks() -> anyhow::Result<()> {
    if !btrfs_is_root() {
        info!("Skipping Btrfs snapshot scenario: requires root privileges");
        return Ok(());
    }

    if !btrfs_available() {
        info!("Skipping Btrfs snapshot scenario: Btrfs tooling not available");
        return Ok(());
    }

    scenarios::btrfs_snapshot_scenario()
}

/// Shared validation logic for AgentHarborFS provider-matrix subprocess results.
#[cfg(target_os = "macos")]
fn validate_agentharborfs_matrix_result(
    result: fs_snapshots_test_harness::SubprocessResult,
    label: &str,
) -> anyhow::Result<()> {
    if result.timed_out {
        anyhow::bail!(
            "AgentHarborFS {label} provider-matrix subprocess timed out.\n\
             This may indicate the daemon is not responding or the test is hanging.\n\
             STDOUT:\n{}\n\
             STDERR:\n{}",
            result.stdout,
            result.stderr
        );
    }

    let status = result.status.ok_or_else(|| {
        anyhow::anyhow!(
            "AgentHarborFS {label} provider-matrix subprocess did not produce an exit status.\n\
                 STDOUT:\n{}\n\
                 STDERR:\n{}",
            result.stdout,
            result.stderr
        )
    })?;

    if !status.success() {
        if label.eq_ignore_ascii_case("FSKit") && agentharborfs_fskit_module_disabled(&result) {
            info!(
                "Skipping AgentHarborFS FSKit provider matrix: AgentHarborFS module is registered but disabled"
            );
            return Ok(());
        }

        anyhow::bail!(
            "AgentHarborFS {label} provider-matrix failed with status {status} (code {:?}).\n\
             STDOUT:\n{}\n\
             STDERR:\n{}",
            status.code(),
            result.stdout,
            result.stderr
        );
    }

    let completed_successfully = result.stdout.contains("provider matrix completed successfully");
    if completed_successfully {
        return Ok(());
    }

    anyhow::bail!(
        "expected matrix success message in {label} stdout, got:\n{}",
        result.stdout
    )
}

#[cfg(target_os = "macos")]
fn agentharborfs_fskit_module_disabled(
    result: &fs_snapshots_test_harness::SubprocessResult,
) -> bool {
    const DISABLED_MODULE: &str = "Module com.agentharbor.AgentHarbor.AgentHarborFS is disabled!";
    result.stdout.contains(DISABLED_MODULE) || result.stderr.contains(DISABLED_MODULE)
}

#[cfg(target_os = "macos")]
#[cfg(test)]
mod agentharborfs_matrix_result_validation_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn subprocess_result(
        status: Option<std::process::ExitStatus>,
    ) -> fs_snapshots_test_harness::SubprocessResult {
        fs_snapshots_test_harness::SubprocessResult {
            status,
            stdout: "AgentHarborFS provider matrix completed successfully".to_string(),
            stderr: String::new(),
            timed_out: false,
        }
    }

    #[test]
    fn validate_agentharborfs_matrix_result_accepts_clean_success_with_marker() {
        validate_agentharborfs_matrix_result(
            subprocess_result(Some(std::process::ExitStatus::from_raw(0))),
            "interpose",
        )
        .expect("clean exit with success marker should pass");
    }

    #[test]
    fn validate_agentharborfs_matrix_result_rejects_success_marker_without_exit_status() {
        let err = validate_agentharborfs_matrix_result(subprocess_result(None), "interpose")
            .expect_err("missing exit status must fail even when stdout contains success marker");

        assert!(
            err.to_string().contains("did not produce an exit status"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn validate_agentharborfs_matrix_result_rejects_success_marker_after_nonzero_exit() {
        let err = validate_agentharborfs_matrix_result(
            subprocess_result(Some(std::process::ExitStatus::from_raw(1 << 8))),
            "interpose",
        )
        .expect_err("non-zero exit must fail even when stdout contains success marker");

        assert!(
            err.to_string().contains("failed with status"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn validate_agentharborfs_matrix_result_skips_disabled_fskit_module() {
        let mut result = subprocess_result(Some(std::process::ExitStatus::from_raw(1 << 8)));
        result.stdout.clear();
        result.stderr =
            "mount failed: Module com.agentharbor.AgentHarbor.AgentHarborFS is disabled!\n"
                .to_string();

        validate_agentharborfs_matrix_result(result, "FSKit")
            .expect("disabled AgentHarborFS module should be treated as host-unavailable");
    }

    #[test]
    fn validate_agentharborfs_matrix_result_does_not_skip_disabled_fskit_for_interpose() {
        let mut result = subprocess_result(Some(std::process::ExitStatus::from_raw(1 << 8)));
        result.stdout.clear();
        result.stderr =
            "mount failed: Module com.agentharbor.AgentHarbor.AgentHarborFS is disabled!\n"
                .to_string();

        let err = validate_agentharborfs_matrix_result(result, "interpose")
            .expect_err("disabled FSKit module should not mask interpose failures");
        assert!(
            err.to_string().contains("failed with status"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn validate_agentharborfs_matrix_result_rejects_success_marker_after_signal_exit() {
        let err = validate_agentharborfs_matrix_result(
            subprocess_result(Some(std::process::ExitStatus::from_raw(11))),
            "interpose",
        )
        .expect_err("signal exit must fail even when stdout contains success marker");

        assert!(
            err.to_string().contains("code None"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parse_agentharborfs_fskit_mounts_selects_temp_fskit_mounts() {
        let output = "\
/dev/disk1 on /System/Volumes/Data type apfs (local)\n\
/dev/disk9 on /private/var/folders/t/agentharborfs-fskit-abcd/mount type AgentHarborFS (local, fskit)\n\
/dev/disk10 on /Volumes/Other type AgentHarborFS (local, fskit)\n";

        let mounts = parse_agentharborfs_fskit_mounts(output);

        assert_eq!(mounts.len(), 1);
        assert!(mounts[0].contains("agentharborfs-fskit-abcd"));
    }
}

/// Tests AgentHarborFS interpose provider against the full provider-matrix suite on macOS.
///
/// The interpose shim is injected via `DYLD_INSERT_LIBRARIES` **only** in this
/// subprocess.  The FSKit transport gets its own test
/// (`agentharborfs_fskit_provider_matrix_runs_successfully`) which launches a separate
/// subprocess **without** the shim so that FSKit syscalls are not intercepted.
#[cfg(target_os = "macos")]
#[serial_test::file_serial(agentharborfs)]
#[test]
fn agentharborfs_provider_matrix_runs_successfully() -> anyhow::Result<()> {
    use std::time::Duration;

    // Check if daemon socket exists before running test
    use ah_fs_snapshots_daemon::client::DaemonClient;
    let client = DaemonClient::new();
    if !client.socket_exists() {
        info!(
            "Skipping AgentHarborFS provider matrix smoke test: daemon socket not available. Start daemon with: just start-ah-fs-snapshots-daemon"
        );
        return Ok(());
    }

    // Check if interpose mode is fully functional (not just daemon running)
    match client.status_agentharborfs_interpose() {
        Ok(status) => {
            let socket_path = String::from_utf8_lossy(&status.socket_path);
            if socket_path.is_empty() {
                info!(
                    "Skipping AgentHarborFS provider matrix smoke test: interpose socket path not configured. The daemon may not have an active branch bound."
                );
                return Ok(());
            }
            // Also verify the socket file actually exists
            let socket_file = std::path::Path::new(socket_path.as_ref());
            if !socket_file.exists() {
                info!(
                    "Skipping AgentHarborFS provider matrix smoke test: interpose socket file does not exist at {}. The interpose daemon may have crashed or been cleaned up.",
                    socket_path
                );
                return Ok(());
            }
        }
        Err(e) => {
            info!(
                "Skipping AgentHarborFS provider matrix smoke test: could not query interpose status: {}",
                e
            );
            return Ok(());
        }
    }

    let shim_path = assert_interpose_shim_exists()?;

    let driver = assert_driver_exists()?;
    let mut command = StdCommand::new(&driver);
    command
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        // Force interpose transport so the driver doesn't auto-select FSKit on
        // macOS 15.4+.  FSKit gets its own test without the shim.
        .env("AGENTHARBORFS_TRANSPORT", "interpose")
        .env("DYLD_INSERT_LIBRARIES", &shim_path);
    let _socket_dir = configure_agentharborfs_env(&mut command, driver.as_path());

    // Use internal timeout shorter than nextest's per-test timeout (240s via slow-timeout override)
    // to ensure we capture and print output before being killed externally.
    // AgentHarborFS interpose mode has significant IPC overhead so needs a longer timeout.
    let result = run_subprocess_with_timeout(
        command,
        Duration::from_secs(180),
        "AgentHarborFS interpose provider-matrix",
    )?;

    validate_agentharborfs_matrix_result(result, "interpose")
}

/// Tests AgentHarborFS FSKit provider against the full provider-matrix suite on macOS.
///
/// This test spawns the driver binary **without** `DYLD_INSERT_LIBRARIES` so
/// that FSKit setup syscalls are not intercepted by the interpose shim.
#[cfg(target_os = "macos")]
#[serial_test::file_serial(agentharborfs)]
#[test]
fn agentharborfs_fskit_provider_matrix_runs_successfully() -> anyhow::Result<()> {
    use fs_snapshots_test_harness::agentharborfs;
    use std::time::Duration;

    if !agentharborfs::is_fskit_extension_active() {
        info!("Skipping AgentHarborFS FSKit provider matrix: FSKit extension not active");
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let mut command = StdCommand::new(&driver);
    command
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        .env("AGENTHARBORFS_TRANSPORT", "fskit")
        .env("AH_ENABLE_AGENTHARBORFS_PROVIDER", "1");
    // Explicitly remove DYLD_INSERT_LIBRARIES to ensure the interpose shim is
    // NOT loaded — FSKit must operate with native syscalls.
    command.env_remove("DYLD_INSERT_LIBRARIES");

    let baseline_mounts = agentharborfs_fskit_mounts()?;
    let result = run_subprocess_with_timeout(
        command,
        Duration::from_secs(180),
        "AgentHarborFS FSKit provider-matrix",
    )?;
    let validation = validate_agentharborfs_matrix_result(result, "FSKit");
    assert_no_new_agentharborfs_fskit_mounts(
        "after AgentHarborFS FSKit provider matrix",
        &baseline_mounts,
    )?;

    validation
}

/// Verifies AgentHarborFS FUSE provider matrix exits successfully on Linux.
/// On Linux this may still skip internally when the FUSE daemon is unavailable.
#[cfg(target_os = "linux")]
#[test]
fn agentharborfs_fuse_provider_matrix_linux() -> anyhow::Result<()> {
    skip_in_ci_result!("AgentHarborFS FUSE daemon not available in CI");

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        .env("AGENTHARBORFS_TRANSPORT", "fuse")
        .reliable_output()
        .context("failed to run harness driver provider-matrix agentharborfs (fuse)")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}",
        output.status.code()
    );

    Ok(())
}

/// Regression test for bench-nim's `--fs-snapshots agentharborfs-interpose` cell.
///
/// Reproduces a SIGSEGV that surfaces when any common Unix tool (`git
/// init`, `tar`, `find`, …) walks a directory through the interpose
/// shim. The shim's `opendir()` hook returns the AgentHarborFS FsCore handle
/// directly cast as `*mut libc::DIR` (a small integer like `0xb`). The
/// `readdir()` hook is not enough — programs reach into the `DIR`
/// struct via:
///
///   - `dirfd(DIR*)`  (not hooked)
///   - `readdir64(DIR*)` / glibc `readdir_r` (not hooked)
///   - libc's own internal pointer arithmetic on the `DIR` struct
///     during dirstream teardown when `closedir` is bypassed
///
/// any of which dereferences the small integer and crashes with
/// `SIGSEGV` at `si_addr=0xc` (offset into address `0xb`). The existing
/// `agentharborfs_provider_matrix` codepath works around this by calling
/// `TempDir::keep()` to skip the recursive removal pass — but real
/// workloads (git, build systems, language toolchains) can't avoid
/// directory traversal.
///
/// This test runs the smallest reproducer: `git init -q` inside a
/// fresh interpose-managed workspace. It MUST pass without the
/// `temp_dir.keep()` workaround in scenarios.rs. When the underlying
/// shim bug is fixed, this test stays green; if it regresses, this
/// test fails loudly.
#[cfg(target_os = "linux")]
#[test]
fn agentharborfs_interpose_handles_git_init_without_segfault() -> anyhow::Result<()> {
    use std::time::Duration;

    let target_dir = paths::workspace_target_dir();
    let log_dir = target_dir
        .parent()
        .context("workspace target profile directory has no parent")?
        .join("test-logs/fs-snapshots-test-harness");
    std::fs::create_dir_all(&log_dir).context("failed to create interpose test log directory")?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock before UNIX_EPOCH")?
        .as_nanos();
    let test_log = log_dir.join(format!(
        "agentharborfs-interpose-git-init-{}-{unique}.log",
        std::process::id()
    ));
    let mut transcript = String::new();

    let outcome = (|| -> anyhow::Result<()> {
        // Fail loudly if build artifacts are missing; this regression must not
        // disappear behind a graceful environment skip.
        let ah_binary = target_dir.join("ah");
        anyhow::ensure!(
            ah_binary.exists(),
            "ah binary not found at {} (run `just build-rust-test-binaries`)",
            ah_binary.display()
        );

        // Interpose is entirely user mode. Own a unique daemon and socket so
        // the test neither depends on nor mutates a developer's ambient daemon.
        let harness = agentharborfs::FuseHarness::new_isolated()?;
        let tmp = tempfile::Builder::new()
            .prefix("ah-interpose-git-init-")
            .tempdir()
            .context("failed to create interpose workspace tempdir")?;
        let workspace = tmp.path().to_path_buf();
        transcript.push_str(&format!(
            "ah={}\nsocket={}\nworkspace={}\n",
            ah_binary.display(),
            harness.socket_path().display(),
            workspace.display()
        ));
        let mut daemon_guard = harness.ensure_interpose_daemon_running()?;
        transcript.push_str(&format!(
            "daemon_log={}\n",
            daemon_guard.log_path().display()
        ));

        // Let `ah sandbox` auto-mount the workspace, matching bench-nim's
        // first-use path. `git init` traverses the system template directory and
        // therefore exercises the historical DIR*/readdir crash boundary.
        let result = run_subprocess_with_timeout_quiet(
            {
                let mut cmd = StdCommand::new(&ah_binary);
                cmd.current_dir(&workspace)
                    .arg("sandbox")
                    .arg("--fs-snapshots")
                    .arg("agentharborfs-interpose")
                    .arg("--allow-network")
                    .arg("yes")
                    .arg("--")
                    .arg("bash")
                    .arg("-c")
                    .arg("set -e; mkdir testrepo; cd testrepo; git init -q; ls .git >/dev/null")
                    // The provider must discover only the test-owned control
                    // socket and use the mount response it receives from it.
                    // Clear every ambient transport/runtime hint that could
                    // silently route this regression through a developer daemon.
                    .env_remove("AGENTHARBORFS_INTERPOSE_SOCKET")
                    .env_remove("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR")
                    .env_remove("AGENTHARBORFS_INTERPOSE_SOCKET_HINT")
                    .env_remove("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT")
                    .env_remove("AGENTHARBORFS_INTERPOSE_EXE")
                    .env_remove("AGENTHARBORFS_BRANCH_ID")
                    .env_remove("AGENTHARBORFS_INTERPOSE_REPO_ROOT")
                    .env_remove("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT")
                    .env_remove("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT")
                    .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", harness.socket_path());
                cmd
            },
            Duration::from_secs(90),
            "ah sandbox --fs-snapshots agentharborfs-interpose -- bash -c 'git init -q'",
        );

        match &result {
            Ok(result) => transcript.push_str(&format!(
                "status={:?}\nstdout:\n{}\nstderr:\n{}\n",
                result.status, result.stdout, result.stderr
            )),
            Err(error) => transcript.push_str(&format!("subprocess_error={error:#}\n")),
        }
        let cleanup_error = match daemon_guard.shutdown() {
            Ok(()) => {
                transcript.push_str("daemon_shutdown=ok\n");
                None
            }
            Err(error) => {
                transcript.push_str(&format!("daemon_shutdown_error={error:#}\n"));
                Some(error)
            }
        };
        match std::fs::read_to_string(daemon_guard.log_path()) {
            Ok(daemon_log) => {
                transcript.push_str("daemon_output:\n");
                transcript.push_str(&daemon_log);
            }
            Err(error) => transcript.push_str(&format!("daemon_log_error={error:#}\n")),
        }
        drop(daemon_guard);

        // Workload behavior remains the primary failure if teardown also
        // failed. The transcript retains both complete diagnostics.
        let result = result?;
        let exit_code = result.status.as_ref().and_then(|s| s.code()).unwrap_or(-1);
        if !result.status.as_ref().is_some_and(|status| status.success()) {
            let label = if exit_code == 139 {
                "SIGSEGV"
            } else {
                "non-zero exit"
            };
            anyhow::bail!(
                "git init under interpose failed with {label} (status {:?}, code {exit_code})",
                result.status
            );
        }
        if let Some(error) = cleanup_error {
            return Err(error).context("failed to clean up isolated AgentHarborFS daemon");
        }
        Ok(())
    })();

    if let Err(error) = &outcome {
        transcript.push_str(&format!("outcome_error={error:#}\n"));
    }
    std::fs::write(&test_log, &transcript)
        .with_context(|| format!("failed to write test log {}", test_log.display()))?;
    if let Err(error) = outcome {
        let size = std::fs::metadata(&test_log).map(|meta| meta.len()).unwrap_or(0);
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!(
                "test log available at {} ({} bytes)",
                test_log.display(),
                size
            );
        }
        return Err(error);
    }

    Ok(())
}

/// Verifies AgentHarborFS interpose provider matrix exits successfully on Linux.
/// Skips if the interpose shim library is not built.
#[cfg(target_os = "linux")]
#[test]
fn agentharborfs_interpose_provider_matrix_linux() -> anyhow::Result<()> {
    skip_in_ci_result!("AgentHarborFS interpose shim not available in CI");

    let shim_path = match assert_interpose_shim_exists() {
        Ok(path) => path,
        Err(e) => {
            info!(
                "Skipping AgentHarborFS interpose provider matrix on Linux: {}",
                e
            );
            return Ok(());
        }
    };

    // The interpose shim is loaded via LD_PRELOAD and connects to the daemon
    // in its constructor. An external daemon must be running and the socket
    // configured via AGENTHARBORFS_INTERPOSE_SOCKET before the driver process
    // starts — otherwise the shim's ctor cannot connect and all interposed
    // syscalls fail in the driver process itself.
    if std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET").is_err() {
        info!(
            "AGENTHARBORFS_INTERPOSE_SOCKET not set; skipping interpose provider matrix \
             (requires a running agentharborfs daemon)"
        );
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        .env("AGENTHARBORFS_TRANSPORT", "interpose")
        .env("LD_PRELOAD", &shim_path)
        .reliable_output()
        .context("failed to run harness driver provider-matrix agentharborfs (interpose)")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    Ok(())
}

/// Verifies AgentHarborFS provider matrix on Windows through a WinFSP control path.
#[cfg(target_os = "windows")]
#[test]
fn agentharborfs_provider_matrix_windows() -> anyhow::Result<()> {
    use ah_process_output::ReliableOutput;
    use std::path::PathBuf;

    let cwd = std::env::current_dir().context("failed to resolve current directory")?;
    let control_path = std::env::var("AGENTHARBORFS_CONTROL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| cwd.join(".agentharborfs").join("control"));

    if !control_path.exists() {
        info!(
            "Skipping AgentHarborFS provider matrix on Windows: missing control file at {}",
            control_path.display()
        );
        return Ok(());
    }

    let driver = assert_driver_exists()?;
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        .env("AGENTHARBORFS_TRANSPORT", "fuse")
        .env("AGENTHARBORFS_CONTROL_PATH", control_path.as_os_str())
        .reliable_output()
        .context("failed to run harness driver provider-matrix agentharborfs (windows)")?;

    assert!(
        output.status.success(),
        "driver exited with status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(())
}

/// Issue E (Workspace Isolation contract): an isolated Git-provider workspace
/// prepared at HEAD must match the snapshot commit's tree exactly. The parent
/// repo's uncommitted edits MUST NOT leak through into the prepared worktree.
///
/// See `docs/contributors/Designing-Automated-Tests.md` §"Workspace Isolation
/// Tests": "A prepared isolated workspace at `HEAD` has a clean `git status`
/// (no spillover from the parent's uncommitted edits — see Issue E)."
///
/// The reproduction is exactly what the platform-security campaign hit on
/// 2026-05-29: dirty tracked edits in the parent repo would otherwise show up
/// as `M` in `git status --porcelain` inside every reviewer worktree, making
/// it impossible to attribute reviewer-authored diffs without subtracting the
/// parent's pending edits.
#[test]
fn git_isolated_workspace_does_not_inherit_parent_dirty_state() -> anyhow::Result<()> {
    use ah_fs_snapshots::{FsSnapshotProvider, GitProvider, WorkingCopyMode};

    if !ah_repo::test_helpers::git_available() {
        info!("Skipping Issue E isolation test: git command not available");
        return Ok(());
    }

    let temp = tempfile::tempdir().context("create temp dir for parent repo")?;
    let repo = temp.path().join("parent");
    std::fs::create_dir(&repo).context("create parent repo dir")?;

    let run_git = |args: &[&str]| -> anyhow::Result<()> {
        let output = StdCommand::new("git")
            .args(args)
            .current_dir(&repo)
            .reliable_output()
            .with_context(|| format!("failed to run git {args:?}"))?;
        anyhow::ensure!(
            output.status.success(),
            "git {:?} failed\nstdout:\n{}\nstderr:\n{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };

    run_git(&["init", "-q"])?;
    run_git(&["config", "user.email", "issue-e@example.invalid"])?;
    run_git(&["config", "user.name", "Issue E Test"])?;

    std::fs::write(repo.join("tracked.txt"), "committed\n")
        .context("seed tracked.txt with committed contents")?;
    run_git(&["add", "tracked.txt"])?;
    run_git(&["commit", "-qm", "initial"])?;

    // Introduce a dirty edit in the parent's working tree. This mirrors the
    // platform-security reproduction: a developer has uncommitted local edits
    // and then launches `ah review codebase --working-copy isolated
    // --fs-snapshots git ...`. Every reviewer worktree must start from a clean
    // checkout of HEAD, NOT inherit this pending edit.
    std::fs::write(repo.join("tracked.txt"), "dirty\n")
        .context("introduce uncommitted edit in parent working tree")?;

    // Use isolated shadow/worktree directories so this test does not pollute
    // the user's `~/.cache/ah/git-*` caches and so concurrent harness tests
    // cannot interfere with each other.
    let shadow_root = temp.path().join("shadow");
    let worktree_root = temp.path().join("worktrees");
    let provider = GitProvider::with_config(
        shadow_root,
        worktree_root,
        /* include_untracked */ false,
    );

    let prepared = provider
        .prepare_writable_workspace(&repo, WorkingCopyMode::Isolated)
        .context("prepare isolated workspace via GitProvider")?;

    let status = StdCommand::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&prepared.exec_path)
        .reliable_output()
        .context("git status in prepared worktree")?;
    anyhow::ensure!(
        status.status.success(),
        "git status failed in prepared worktree\nstderr:\n{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_text = String::from_utf8_lossy(&status.stdout);
    assert!(
        status_text.trim().is_empty(),
        "Issue E: prepared isolated worktree at {} must have a clean `git status`, but saw:\n{}",
        prepared.exec_path.display(),
        status_text
    );

    let diff = StdCommand::new("git")
        .args(["diff", "HEAD"])
        .current_dir(&prepared.exec_path)
        .reliable_output()
        .context("git diff HEAD in prepared worktree")?;
    anyhow::ensure!(
        diff.status.success(),
        "git diff HEAD failed in prepared worktree\nstderr:\n{}",
        String::from_utf8_lossy(&diff.stderr)
    );
    let diff_text = String::from_utf8_lossy(&diff.stdout);
    assert!(
        diff_text.is_empty(),
        "Issue E: `git diff HEAD` must be empty in a freshly-prepared isolated worktree, but saw:\n{}",
        diff_text
    );

    // Also confirm the committed contents are what got checked out (not the
    // dirty version). This guards against a future regression where someone
    // accidentally syncs the parent's working-tree state into the snapshot.
    let contents = std::fs::read_to_string(prepared.exec_path.join("tracked.txt"))
        .context("read tracked.txt from prepared worktree")?;
    assert_eq!(
        contents, "committed\n",
        "Issue E: prepared worktree's tracked.txt should match the committed HEAD tree, not the parent's uncommitted edit"
    );

    // Best-effort cleanup of the worktree this test created.
    let _ = provider.cleanup(&prepared.cleanup_token);

    Ok(())
}
