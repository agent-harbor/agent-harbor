// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests that exercise filesystem snapshot providers via the external
//! harness driver. These tests mirror the legacy in-process checks while ensuring
//! providers are validated through the same launch path the CLI will use.

use ah_process_output::ReliableOutput;
use fs_snapshots_test_harness::assert_driver_exists;
#[cfg(target_os = "macos")]
use fs_snapshots_test_harness::assert_interpose_shim_exists;
use std::io::{self, Write};
use std::process::Command as StdCommand;

#[cfg(all(feature = "btrfs", target_os = "linux"))]
use fs_snapshots_test_harness::{btrfs_available, btrfs_is_root};
#[cfg(all(feature = "zfs", any(target_os = "linux", target_os = "macos")))]
use fs_snapshots_test_harness::{zfs_available, zfs_is_root};

#[cfg(target_os = "macos")]
fn configure_agentharborfs_env(
    command: &mut StdCommand,
    driver_path: &std::path::Path,
) -> tempfile::TempDir {
    use ah_fs_snapshots_daemon::client::DaemonClient;
    use tracing::{info, warn};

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
        .prefix("agentharborfs-driver-")
        .tempdir()
        .expect("failed to create temporary directory")
}

/// Integration test for ZFS snapshot providers executed via the harness driver.
#[cfg(all(feature = "zfs", any(target_os = "linux", target_os = "macos")))]
#[test]
fn test_zfs_snapshot_integration() {
    if !zfs_is_root() {
        let _ = writeln!(
            io::stdout(),
            "Skipping ZFS integration test: requires root privileges"
        );
        return;
    }

    if !zfs_available() {
        let _ = writeln!(
            io::stdout(),
            "Skipping ZFS integration test: ZFS tooling not available"
        );
        return;
    }

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let output = StdCommand::new(driver)
        .arg("zfs-snapshot")
        .reliable_output()
        .expect("failed to execute fs-snapshots harness zfs-snapshot scenario");

    assert!(
        output.status.success(),
        "zfs-snapshot scenario exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("ZFS snapshot scenario completed successfully"),
        "expected ZFS success message in stdout, got:\n{}",
        stdout
    );
}

/// Stubbed variant used when the ZFS feature is disabled for this crate.
#[cfg(not(all(feature = "zfs", any(target_os = "linux", target_os = "macos"))))]
#[test]
fn test_zfs_snapshot_integration() {
    let _ = writeln!(
        io::stdout(),
        "Skipping ZFS integration test: zfs feature disabled or unsupported platform"
    );
}

/// Integration test for Git snapshot providers via the harness driver.
#[test]
fn test_git_snapshot_integration() {
    assert!(
        git_available(),
        "git command is required for this test but was not found in PATH"
    );

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let output = StdCommand::new(driver)
        .arg("git-snapshot")
        .reliable_output()
        .expect("failed to execute fs-snapshots harness git-snapshot scenario");

    assert!(
        output.status.success(),
        "git-snapshot scenario exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("Provider: Git"),
        "expected provider information in stdout, got:\n{}",
        stdout
    );
    assert!(
        stdout.contains("Readonly mount:"),
        "expected readonly mount output, got:\n{}",
        stdout
    );
    assert!(
        stdout.contains("Git snapshot scenario completed successfully"),
        "expected success message in stdout, got:\n{}",
        stdout
    );
}

/// Tests Btrfs snapshot integration via harness driver.
#[cfg(all(feature = "btrfs", target_os = "linux"))]
#[test]
fn test_btrfs_snapshot_integration() {
    if !btrfs_is_root() {
        let _ = writeln!(
            io::stdout(),
            "Skipping Btrfs integration test: requires root privileges"
        );
        return;
    }

    if !btrfs_available() {
        let _ = writeln!(
            io::stdout(),
            "Skipping Btrfs integration test: Btrfs tooling not available"
        );
        return;
    }

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let output = StdCommand::new(driver)
        .arg("btrfs-snapshot")
        .reliable_output()
        .expect("failed to execute fs-snapshots harness btrfs-snapshot scenario");

    assert!(
        output.status.success(),
        "btrfs-snapshot scenario exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("Btrfs snapshot scenario completed successfully"),
        "expected Btrfs success message in stdout, got:\n{}",
        stdout
    );
}

/// Stub for Btrfs integration test when feature is disabled.
#[cfg(not(all(feature = "btrfs", target_os = "linux")))]
#[test]
fn test_btrfs_snapshot_integration() {
    let _ = writeln!(
        io::stdout(),
        "Skipping Btrfs integration test: btrfs feature disabled or unsupported platform"
    );
}

/// Tests Git provider matrix via harness driver.
#[test]
fn test_git_provider_matrix() {
    assert!(
        git_available(),
        "git command is required for this test but was not found in PATH"
    );

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("git")
        .reliable_output()
        .expect("failed to execute fs-snapshots harness provider-matrix git scenario");

    assert!(
        output.status.success(),
        "provider-matrix git scenario exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("Git provider matrix completed successfully"),
        "expected git matrix success message in stdout, got:\n{}",
        stdout
    );
}

/// Tests ZFS provider matrix via harness driver.
#[cfg(all(feature = "zfs", any(target_os = "linux", target_os = "macos")))]
#[test]
fn test_zfs_provider_matrix() {
    if !zfs_is_root() {
        let _ = writeln!(
            io::stdout(),
            "Skipping ZFS provider matrix: requires root privileges"
        );
        return;
    }

    if !zfs_available() {
        let _ = writeln!(
            io::stdout(),
            "Skipping ZFS provider matrix: ZFS tooling not available"
        );
        return;
    }

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("zfs")
        .reliable_output()
        .expect("failed to execute fs-snapshots harness provider-matrix zfs scenario");

    assert!(
        output.status.success(),
        "provider-matrix zfs scenario exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("ZFS provider matrix completed successfully"),
        "expected zfs matrix success message in stdout, got:\n{}",
        stdout
    );
}

/// Tests Btrfs provider matrix via harness driver.
#[cfg(all(feature = "btrfs", target_os = "linux"))]
#[test]
fn test_btrfs_provider_matrix() {
    if !btrfs_is_root() {
        let _ = writeln!(
            io::stdout(),
            "Skipping Btrfs provider matrix: requires root privileges"
        );
        return;
    }

    if !btrfs_available() {
        let _ = writeln!(
            io::stdout(),
            "Skipping Btrfs provider matrix: Btrfs tooling not available"
        );
        return;
    }

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("btrfs")
        .reliable_output()
        .expect("failed to execute fs-snapshots harness provider-matrix btrfs scenario");

    assert!(
        output.status.success(),
        "provider-matrix btrfs scenario exited with status {:?}",
        output.status.code()
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("Btrfs provider matrix completed successfully"),
        "expected btrfs matrix success message in stdout, got:\n{}",
        stdout
    );
}

/// Tests AgentHarborFS provider matrix via harness driver on macOS.
#[cfg(target_os = "macos")]
#[serial_test::file_serial(agentharborfs)]
#[test]
fn test_agentharborfs_provider_matrix() {
    use ah_process_output::ReliableOutput;
    // Check if daemon socket exists before running test
    use ah_fs_snapshots_daemon::client::DaemonClient;
    let client = DaemonClient::new();
    if !client.socket_exists() {
        tracing::info!(
            "Skipping AgentHarborFS provider matrix test: daemon socket not available. Start daemon with: just start-ah-fs-snapshots-daemon"
        );
        return;
    }

    // Check if interpose mode is fully functional (not just daemon running)
    match client.status_agentharborfs_interpose() {
        Ok(status) => {
            let socket_path = String::from_utf8_lossy(&status.socket_path);
            if socket_path.is_empty() {
                tracing::info!(
                    "Skipping AgentHarborFS provider matrix test: interpose socket path not configured. The daemon may not have an active branch bound."
                );
                return;
            }
            // Verify the socket file exists AND is actually accepting connections.
            // Just checking file existence isn't enough - the daemon might have died and
            // left a stale socket file, or the socket might be from a previous session.
            let socket_file = std::path::Path::new(socket_path.as_ref());
            if !socket_file.exists() {
                tracing::info!(
                    "Skipping AgentHarborFS provider matrix test: interpose socket file does not exist at {}. The interpose daemon may have crashed or been cleaned up.",
                    socket_path
                );
                return;
            }

            // Try to connect to the socket to verify it's actually listening
            match std::os::unix::net::UnixStream::connect(socket_file) {
                Ok(_) => {
                    // Socket is accepting connections, proceed with test
                }
                Err(e) => {
                    tracing::info!(
                        "Skipping AgentHarborFS provider matrix test: interpose socket at {} exists but cannot connect: {}. The interpose daemon may have crashed or been cleaned up.",
                        socket_path,
                        e
                    );
                    return;
                }
            }
        }
        Err(e) => {
            tracing::info!(
                "Skipping AgentHarborFS provider matrix test: could not query interpose status: {}",
                e
            );
            return;
        }
    }

    let shim_path = assert_interpose_shim_exists().expect("interpose shim not found");

    let driver = assert_driver_exists().expect("harness driver binary not found");
    let mut command = StdCommand::new(&driver);
    command
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        .env("DYLD_INSERT_LIBRARIES", shim_path);
    let _socket_dir = configure_agentharborfs_env(&mut command, driver.as_path());
    let output = command
        .reliable_output()
        .expect("failed to execute fs-snapshots harness provider-matrix agentharborfs scenario");

    assert!(
        output.status.success(),
        "provider-matrix agentharborfs scenario exited with status {:?}\nSTDOUT:\n{}\nSTDERR:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("AgentHarborFS provider matrix completed successfully"),
        "expected agentharborfs matrix success message in stdout, got:\n{}",
        stdout
    );
}

/// Tests AgentHarborFS provider matrix via harness driver on Windows through WinFSP control path.
#[cfg(target_os = "windows")]
#[test]
fn test_agentharborfs_provider_matrix_windows() {
    use ah_process_output::ReliableOutput;
    use std::path::PathBuf;

    let cwd = std::env::current_dir().expect("current_dir");
    let control_path = std::env::var("AGENTHARBORFS_CONTROL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| cwd.join(".agentharborfs").join("control"));

    if !control_path.exists() {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentHarborFS provider matrix test on Windows: control file missing at {}. \
Set AGENTHARBORFS_CONTROL_PATH to a WinFSP mount control path.",
            control_path.display()
        );
        return;
    }

    let driver = match assert_driver_exists() {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping AgentHarborFS provider matrix test on Windows: {}",
                err
            );
            return;
        }
    };
    let output = StdCommand::new(driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentharborfs")
        .env("AGENTHARBORFS_TRANSPORT", "fuse")
        .env("AGENTHARBORFS_CONTROL_PATH", control_path.as_os_str())
        .reliable_output()
        .expect("failed to execute fs-snapshots harness provider-matrix agentharborfs scenario");

    assert!(
        output.status.success(),
        "provider-matrix agentharborfs scenario on Windows exited with status {:?}\nSTDOUT:\n{}\nSTDERR:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    assert!(
        stdout.contains("AgentHarborFS provider matrix completed successfully"),
        "expected agentharborfs matrix success message in stdout, got:\n{}",
        stdout
    );
}

// Use git helpers from ah-repo
use ah_repo::test_helpers::git_available;
