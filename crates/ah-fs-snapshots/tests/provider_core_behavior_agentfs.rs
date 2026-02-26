// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS control-plane behaviour exercised through the external harness.
//! This test mirrors the legacy Ruby provider-core checks while ensuring the
//! interpose shim is active by launching the harness driver in a child
//! process.

#[cfg(all(feature = "agentfs", target_os = "macos"))]
use ah_logging::test_utils::strip_ansi_codes;
// FuseHarness is now available on both Linux and macOS
#[cfg(all(feature = "agentfs", any(target_os = "linux", target_os = "macos")))]
use fs_snapshots_test_harness::agentfs;
#[cfg(all(feature = "agentfs", any(target_os = "macos", target_os = "linux")))]
use fs_snapshots_test_harness::assert_driver_exists;
use std::io::{self, Write};

#[cfg(all(feature = "agentfs", target_os = "macos"))]
use {
    fs_snapshots_test_harness::assert_interpose_shim_exists,
    std::env,
    std::path::{Path, PathBuf},
    std::process::Command as StdCommand,
};

#[cfg(all(feature = "agentfs", target_os = "linux"))]
use {std::env, std::process::Command as StdCommand};

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn configure_agentfs_env(command: &mut StdCommand, _driver_path: &Path) -> tempfile::TempDir {
    use ah_fs_snapshots_daemon::client::DaemonClient;
    use tracing::{info, warn};

    // Query the daemon for the interpose socket path BEFORE spawning the subprocess.
    // This is critical: the interpose shim (loaded via DYLD_INSERT_LIBRARIES) needs
    // AGENTFS_INTERPOSE_SOCKET to be set at process startup. If it's not set, the shim
    // falls back to native syscalls (violating the "no fallback" invariant in the spec).
    let client = DaemonClient::new();
    if let Ok(status) = client.status_agentfs_interpose() {
        let socket_path = String::from_utf8_lossy(&status.socket_path);
        if !socket_path.is_empty() {
            info!(
                socket = %socket_path,
                "Setting AGENTFS_INTERPOSE_SOCKET for subprocess from daemon status"
            );
            command.env("AGENTFS_INTERPOSE_SOCKET", socket_path.as_ref());
        }
        // Also set the runtime dir if available
        let runtime_dir = String::from_utf8_lossy(&status.runtime_dir);
        if !runtime_dir.is_empty() {
            command.env("AGENTFS_INTERPOSE_RUNTIME_DIR", runtime_dir.as_ref());
        }
        // Pass the repo root so the driver can create temp directories inside the workspace.
        // This is required because under interpose mode, ALL filesystem operations are
        // intercepted and must be inside the workspace - including temp directories.
        let repo_root = String::from_utf8_lossy(&status.repo_root);
        if !repo_root.is_empty() {
            info!(
                repo_root = %repo_root,
                "Setting AGENTFS_INTERPOSE_REPO_ROOT for subprocess from daemon status"
            );
            command.env("AGENTFS_INTERPOSE_REPO_ROOT", repo_root.as_ref());
        }
    } else {
        warn!(
            "Could not query daemon for interpose status - subprocess may fall back to native syscalls"
        );
    }

    // Return a temp dir for compatibility, but it's not used for socket setup anymore
    tempfile::Builder::new()
        .prefix("agentfs-provider-core-")
        .tempdir()
        .expect("failed to create temporary directory")
}

/// Tests AgentFS provider core behavior via subprocess harness on macOS.
#[cfg(all(feature = "agentfs", target_os = "macos"))]
#[serial_test::file_serial(agentfs)]
#[test]
fn provider_core_behavior_agentfs() {
    use fs_snapshots_test_harness::run_subprocess_with_timeout;
    use std::time::Duration;

    // Check if daemon socket exists before running test
    use ah_fs_snapshots_daemon::client::DaemonClient;
    let client = DaemonClient::new();
    if !client.socket_exists() {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentFS provider core test: daemon socket not available. Start daemon with: just start-ah-fs-snapshots-daemon"
        );
        return;
    }

    // Check if interpose mode is fully functional (not just daemon running)
    match client.status_agentfs_interpose() {
        Ok(status) => {
            let socket_path = String::from_utf8_lossy(&status.socket_path);
            if socket_path.is_empty() {
                let _ = writeln!(
                    io::stdout(),
                    "Skipping AgentFS provider core test: interpose socket path not configured. The daemon may not have an active branch bound."
                );
                return;
            }
            // Verify the socket file exists AND is actually accepting connections.
            // Just checking file existence isn't enough - the daemon might have died and
            // left a stale socket file, or the socket might be from a previous session.
            let socket_file = std::path::Path::new(socket_path.as_ref());
            if !socket_file.exists() {
                let _ = writeln!(
                    io::stdout(),
                    "Skipping AgentFS provider core test: interpose socket file does not exist at {}. The interpose daemon may have crashed or been cleaned up.",
                    socket_path
                );
                return;
            }

            // Try to connect to the socket to verify it's actually listening
            match std::os::unix::net::UnixStream::connect(&socket_file) {
                Ok(_) => {
                    // Socket is accepting connections, proceed with test
                }
                Err(e) => {
                    let _ = writeln!(
                        io::stdout(),
                        "Skipping AgentFS provider core test: interpose socket at {} exists but cannot connect: {}. The interpose daemon may have crashed or been cleaned up.",
                        socket_path,
                        e
                    );
                    return;
                }
            }
        }
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping AgentFS provider core test: could not query interpose status: {}",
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
        .arg("agentfs")
        .env("DYLD_INSERT_LIBRARIES", &shim_path);
    if let Ok(socket_path) = env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        command.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket_path);
    }
    if let Ok(runtime_dir) = env::var("AGENTFS_INTERPOSE_RUNTIME_DIR") {
        command.env("AGENTFS_INTERPOSE_RUNTIME_DIR", runtime_dir);
    }
    let _socket_dir = configure_agentfs_env(&mut command, driver.as_path());

    // Use internal timeout shorter than nextest's per-test timeout (240s via slow-timeout override)
    // to ensure we capture and print output before being killed externally.
    // AgentFS interpose mode has significant IPC overhead so needs a longer timeout.
    let result = run_subprocess_with_timeout(
        command,
        Duration::from_secs(180),
        "AgentFS provider-matrix (provider_core_behavior)",
    )
    .expect("failed to execute subprocess");

    // Check for timeout
    if result.timed_out {
        panic!(
            "AgentFS provider-matrix subprocess timed out.\n\
             This may indicate the daemon is not responding or the test is hanging.\n\
             STDOUT:\n{}\n\
             STDERR:\n{}",
            result.stdout, result.stderr
        );
    }

    // Check exit status
    let status = result.status.expect("subprocess did not produce an exit status");

    assert!(
        status.success(),
        "provider-matrix agentfs scenario exited with status {:?}\nstdout:\n{}\nstderr:\n{}",
        status.code(),
        result.stdout,
        result.stderr
    );

    let stdout = result.stdout;
    if env::var_os("FS_SNAPSHOTS_HARNESS_DEBUG").is_some() {
        let _ = writeln!(io::stdout(), "AgentFS provider matrix stdout:\n{}", stdout);
    }

    // Strip ANSI color codes from the output for parsing
    let clean_stdout = strip_ansi_codes(&stdout);
    assert!(
        clean_stdout.contains("AgentFS provider matrix completed successfully"),
        "expected agentfs matrix success message in stdout, got:\n{}",
        clean_stdout
    );
    assert!(
        clean_stdout.contains("AgentFS matrix branch workspace:"),
        "expected branch workspace output in stdout, got:\n{}",
        clean_stdout
    );

    let readonly_line = clean_stdout
        .lines()
        .find(|line| line.contains("AgentFS matrix readonly mount:"))
        .expect("readonly mount output missing from AgentFS matrix run");
    let readonly_path = extract_path_from_line(readonly_line);

    let cleanup_line = clean_stdout
        .lines()
        .find(|line| {
            line.contains("AgentFS matrix readonly export cleaned:")
                || line.contains("AgentFS matrix readonly export removed:")
        })
        .expect("cleanup confirmation for readonly export missing from AgentFS matrix run");

    let _ = writeln!(
        io::stdout(),
        "AgentFS readonly export cleanup confirmation: {}",
        cleanup_line
    );

    if readonly_path.exists() {
        assert!(
            is_directory_empty(&readonly_path),
            "readonly export directory should be empty after cleanup: {}",
            readonly_path.display()
        );
    }
}

/// Tests AgentFS provider core behavior via FUSE harness on Linux.
#[cfg(all(feature = "agentfs", target_os = "linux"))]
#[serial_test::file_serial(agentfs)]
#[test]
fn provider_core_behavior_agentfs() {
    let harness = match agentfs::FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            let _ = writeln!(io::stdout(), "Skipping AgentFS provider core test: {err}");
            return;
        }
    };

    if !harness.socket_path().exists() {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentFS provider core test: daemon socket missing at {}",
            harness.socket_path().display()
        );
        return;
    }

    if let Err(err) = harness.prepare_repo("agentfs-provider-core") {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentFS provider core test: unable to create repo root ({err})"
        );
        return;
    }

    let driver = match assert_driver_exists() {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(io::stdout(), "Skipping AgentFS provider core test: {err}");
            return;
        }
    };

    env::set_var(agentfs::ENV_TRANSPORT, "fuse");
    env::set_var(
        "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
        harness.socket_path().to_string_lossy().to_string(),
    );
    env::set_var(
        "AGENTFS_FUSE_MOUNT_POINT",
        harness.mount_point().to_string_lossy().to_string(),
    );
    env::set_var(
        "AGENTFS_FUSE_REPO_ROOT",
        harness.repo_root().to_string_lossy().to_string(),
    );
    env::set_var("AGENTFS_BACKSTORE_MATRIX", "inmemory");

    let output = StdCommand::new(&driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentfs")
        .env(agentfs::ENV_TRANSPORT, "fuse")
        .output()
        .expect("failed to execute fs-snapshots harness provider-matrix agentfs scenario");

    assert!(
        output.status.success(),
        "provider-matrix agentfs scenario exited with status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout not valid utf-8");
    if env::var_os("FS_SNAPSHOTS_HARNESS_DEBUG").is_some() {
        let _ = writeln!(io::stdout(), "AgentFS provider matrix stdout:\n{}", stdout);
    }

    assert!(
        stdout.contains("AgentFS provider matrix completed successfully"),
        "expected agentfs matrix success message in stdout, got:\n{}",
        stdout
    );
}

/// Test AgentFS FUSE mode on macOS using the provider-matrix harness driver.
/// This test exercises the FUSE transport (via macFUSE) instead of interpose mode.
/// Requires macFUSE to be installed and the ah-fs-snapshots-daemon to be running with FUSE mounted.
///
/// **NOTE**: Currently skipped on macOS because macFUSE does not support ioctl operations.
/// The AgentFS control plane relies on ioctl to send commands to the FUSE host process,
/// which works on Linux (via libfuse) but not on macOS (via macFUSE).
///
/// TODO: Implement an alternative control mechanism for macOS, such as:
/// - xattr-based control (set/get special extended attributes on the control file)
/// - Unix socket for control operations (parallel to the FUSE mount)
/// - File read/write on the control file to pass framed messages
///
/// Until an alternative is implemented, use interpose mode on macOS instead.
#[cfg(all(feature = "agentfs", target_os = "macos"))]
#[serial_test::file_serial(agentfs_fuse)]
#[test]
fn provider_core_behavior_agentfs_fuse() {
    // macFUSE does not support ioctl for FUSE filesystems, which is required for
    // the AgentFS control plane. Skip this test until an alternative mechanism
    // (xattr-based or socket-based control) is implemented.
    let _ = writeln!(
        io::stdout(),
        "Skipping AgentFS FUSE provider core test on macOS: macFUSE does not support ioctl operations.\n\
         The control plane requires ioctl to communicate with the FUSE host, which only works on Linux.\n\
         Use interpose mode on macOS instead (provider_core_behavior_agentfs test).\n\
         See TODO in this test for planned alternative control mechanisms."
    );
    return;

    // The code below is kept for when an alternative control mechanism is implemented.
    #[allow(unreachable_code)]
    let harness = match agentfs::FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping AgentFS FUSE provider core test on macOS: {err}"
            );
            return;
        }
    };

    if !harness.socket_path().exists() {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentFS FUSE provider core test on macOS: daemon socket missing at {}. \
             Start daemon with: just start-ah-fs-snapshots-daemon",
            harness.socket_path().display()
        );
        return;
    }

    // Try to prepare a repo to verify FUSE mount is available
    if let Err(err) = harness.prepare_repo("agentfs-provider-core-fuse-macos") {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentFS FUSE provider core test on macOS: unable to create repo root ({}). \
             Ensure macFUSE is installed and FUSE mount is active at {}.",
            err,
            harness.mount_point().display()
        );
        return;
    }

    let driver = match assert_driver_exists() {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping AgentFS FUSE provider core test on macOS: {err}"
            );
            return;
        }
    };

    // Configure environment for FUSE mode
    env::set_var(agentfs::ENV_TRANSPORT, "fuse");
    env::set_var(
        "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
        harness.socket_path().to_string_lossy().to_string(),
    );
    env::set_var(
        "AGENTFS_FUSE_MOUNT_POINT",
        harness.mount_point().to_string_lossy().to_string(),
    );
    env::set_var(
        "AGENTFS_FUSE_REPO_ROOT",
        harness.repo_root().to_string_lossy().to_string(),
    );
    env::set_var("AGENTFS_BACKSTORE_MATRIX", "inmemory");

    let output = StdCommand::new(&driver)
        .arg("provider-matrix")
        .arg("--provider")
        .arg("agentfs")
        .env(agentfs::ENV_TRANSPORT, "fuse")
        .env("AH_ENABLE_AGENTFS_PROVIDER", "1")
        .output()
        .expect("failed to execute fs-snapshots harness provider-matrix agentfs (FUSE) scenario");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // On failure, provide detailed diagnostic output
    if !output.status.success() {
        let _ = writeln!(
            io::stdout(),
            "\n=== AgentFS FUSE Test Failure Diagnostics ===\n\
             Exit status: {:?}\n\
             \n--- Test Configuration ---\n\
             Socket path: {}\n\
             Mount point: {}\n\
             Repo root: {}\n\
             Backstore matrix: inmemory\n\
             \n--- Driver stdout ---\n{}\n\
             --- Driver stderr ---\n{}\n\
             === End Diagnostics ===\n",
            output.status.code(),
            harness.socket_path().display(),
            harness.mount_point().display(),
            harness.repo_root().display(),
            stdout,
            stderr
        );

        // Check for failure log files and print their locations
        let log_dir = std::path::Path::new("target/tests/agentfs-fuse-failures");
        if log_dir.exists() {
            if let Ok(entries) = std::fs::read_dir(log_dir) {
                let logs: Vec<_> = entries.filter_map(|e| e.ok()).collect();
                if !logs.is_empty() {
                    let _ = writeln!(io::stdout(), "Failure log files available:");
                    for entry in logs {
                        let _ = writeln!(io::stdout(), "  {}", entry.path().display());
                    }
                }
            }
        }
    }

    assert!(
        output.status.success(),
        "provider-matrix agentfs (FUSE) scenario on macOS exited with status {:?}. \
         See diagnostic output above for details.",
        output.status.code()
    );

    let stdout_str = stdout.to_string();
    if env::var_os("FS_SNAPSHOTS_HARNESS_DEBUG").is_some() {
        let _ = writeln!(
            io::stdout(),
            "AgentFS FUSE provider matrix stdout (macOS):\n{}",
            stdout_str
        );
    }

    // Strip ANSI color codes from the output for parsing
    let clean_stdout = strip_ansi_codes(&stdout_str);

    // Check for mount failure patterns and provide specific guidance
    if clean_stdout.contains("mount failure") || clean_stdout.contains("failed to mount") {
        let _ = writeln!(
            io::stdout(),
            "\n=== Mount Failure Detected ===\n\
             The test detected AgentFS FUSE mount failures.\n\
             Common causes:\n\
             1. macFUSE is not installed (install with: brew install macfuse)\n\
             2. The ah-fs-snapshots-daemon is not running (start with: just start-ah-fs-snapshots-daemon)\n\
             3. The daemon doesn't have FUSE support enabled\n\
             4. Permission issues with the mount point\n\
             \n\
             Check the failure log files listed above for detailed error information.\n\
             =================================\n"
        );
    }

    assert!(
        clean_stdout.contains("AgentFS provider matrix completed successfully"),
        "expected agentfs (FUSE) matrix success message in stdout.\n\
         \n--- Full stdout ---\n{}\n--- End stdout ---\n\
         \nHint: If you see 'Skipping' messages above, the daemon may not be \
         properly configured for FUSE mode. Check daemon logs for details.",
        clean_stdout
    );
}

/// Stub for AgentFS provider core test on unsupported platforms.
#[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
#[test]
fn provider_core_behavior_agentfs() {
    let _ = writeln!(
        io::stdout(),
        "Skipping AgentFS provider core behaviour test: agentfs feature disabled or unsupported platform"
    );
}

/// Tests AgentFS provider core behavior on Windows through the WinFSP control file.
///
/// This requires an existing AgentFS WinFSP mount exposing `.agentfs\\control`.
/// The control path is resolved from:
/// 1. `AGENTFS_CONTROL_PATH` env var
/// 2. `<cwd>\\.agentfs\\control`
#[cfg(all(feature = "agentfs", target_os = "windows"))]
#[test]
fn provider_core_behavior_agentfs_windows() {
    use ah_fs_snapshots::{AgentFsProvider, FsSnapshotProvider};
    use ah_fs_snapshots_traits::WorkingCopyMode;
    use std::path::PathBuf;

    let repo = std::env::current_dir().expect("current_dir");
    let control_path = std::env::var("AGENTFS_CONTROL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| repo.join(".agentfs").join("control"));

    if !control_path.exists() {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentFS Windows provider core test: control file missing at {}. \
Set AGENTFS_CONTROL_PATH or run inside a WinFSP AgentFS mount.",
            control_path.display()
        );
        return;
    }

    let provider = AgentFsProvider::new();
    let ws = match provider.prepare_writable_workspace_with_socket(
        &repo,
        WorkingCopyMode::CowOverlay,
        &control_path,
    ) {
        Ok(ws) => ws,
        Err(err) => {
            panic!(
                "failed to prepare AgentFS workspace via Windows control path {}: {}",
                control_path.display(),
                err
            );
        }
    };

    let snap = provider
        .snapshot_now(&ws, Some("windows-provider-core"))
        .expect("snapshot_now should succeed on Windows control path");
    assert!(
        !snap.id.is_empty(),
        "snapshot id should be non-empty after snapshot_now"
    );

    let snapshots = provider
        .list_snapshots(&repo)
        .expect("list_snapshots should succeed on Windows control path");
    assert!(
        snapshots.iter().any(|info| info.snapshot.id == snap.id),
        "snapshot list should include the created snapshot {}",
        snap.id
    );

    let branch = provider
        .branch_from_snapshot(&snap, WorkingCopyMode::CowOverlay)
        .expect("branch_from_snapshot should succeed on Windows control path");
    assert!(
        branch.exec_path.exists(),
        "branched workspace path should exist: {}",
        branch.exec_path.display()
    );

    provider
        .cleanup(&branch.cleanup_token)
        .expect("cleanup should succeed for branched workspace");
    provider
        .cleanup(&ws.cleanup_token)
        .expect("cleanup should succeed for initial workspace");
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn extract_path_from_line(line: &str) -> PathBuf {
    let path_str = line
        .split_once(':')
        .map(|x| x.1)
        .expect("expected path after colon in output line")
        .trim();
    PathBuf::from(path_str)
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn is_directory_empty(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => panic!(
            "failed to inspect readonly export directory {}: {}",
            path.display(),
            err
        ),
    }
}
