// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Utilities for launching the filesystem snapshots harness driver and locating
//! build artefacts used by snapshot providers.  The goal is to provide thin
//! helpers that tests (from other crates) can call to spawn the external driver
//! binary that loads the AgentFS interpose shim in a production-like manner.

use anyhow::{Context as _, Result};
use std::path::{Path, PathBuf};
use tracing::{debug, error};

pub mod agentfs;
pub mod scenarios;

#[cfg(feature = "zfs")]
pub mod zfs;

#[cfg(feature = "zfs")]
pub use zfs::{TestZfsChildDataset, ZfsHarnessEnvironment, zfs_available};

#[cfg(feature = "zfs")]
pub fn zfs_is_root() -> bool {
    zfs::is_root()
}

#[cfg(feature = "btrfs")]
pub mod btrfs;

#[cfg(feature = "btrfs")]
pub use btrfs::{BtrfsHarnessEnvironment, TestBtrfsChildSubvol, btrfs_available};

#[cfg(feature = "btrfs")]
pub fn btrfs_is_root() -> bool {
    btrfs::is_root()
}

/// Prove that enabled harness provider features also enable the matching
/// provider exports in `ah-fs-snapshots`.
///
/// This is intentionally side-effect free: constructing these providers does
/// not require ZFS/Btrfs tools or privileged filesystems, but it does require
/// the dependency feature graph to expose the concrete provider types.
pub fn assert_enabled_provider_feature_exports() {
    #[cfg(feature = "zfs")]
    {
        let _ = ah_fs_snapshots::ZfsProvider::new();
    }

    #[cfg(feature = "btrfs")]
    {
        let _ = ah_fs_snapshots::BtrfsProvider::new();
    }
}

/// Helpers for locating artefacts produced by the harness build.
pub mod paths {
    use std::env;
    use std::path::PathBuf;

    /// Return the Cargo build profile for the current test run.
    fn cargo_profile() -> String {
        env::var("PROFILE").unwrap_or_else(|_| "debug".to_string())
    }

    /// Path to the workspace `target/<profile>` directory.
    pub fn workspace_target_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(cargo_profile())
    }

    /// Path to the harness driver binary (`fs-snapshots-harness-driver`).
    pub fn harness_driver_binary() -> PathBuf {
        if let Ok(path) = env::var("CARGO_BIN_EXE_fs-snapshots-harness-driver") {
            return PathBuf::from(path);
        }
        let mut path = workspace_target_dir().join("fs-snapshots-harness-driver");
        if cfg!(windows) {
            path.set_extension("exe");
        }
        path
    }
}

/// Convenience function for ensuring the harness driver binary exists before a
/// test attempts to spawn it.
pub fn assert_driver_exists() -> Result<PathBuf> {
    let path = paths::harness_driver_binary();
    if std::env::var("FS_SNAPSHOTS_HARNESS_DEBUG").is_ok() {
        if std::env::var("CARGO_BIN_EXE_fs-snapshots-harness-driver").is_ok() {
            debug!(path = %path.display(), "fs-snapshots harness driver located via CARGO_BIN_EXE");
        } else {
            debug!(path = %path.display(), "fs-snapshots harness driver falling back to workspace target");
        }
    }
    if !Path::new(&path).exists() {
        anyhow::bail!(
            "harness driver not found at {}. Run `just build-rust-test-binaries` before invoking the harness tests.",
            path.display()
        );
    }
    Ok(path)
}

/// Ensure the AgentFS interpose shim library is present (macOS and Linux).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn assert_interpose_shim_exists() -> Result<PathBuf> {
    let path = agentfs_e2e_tests::find_shim_path();
    if !Path::new(&path).exists() {
        anyhow::bail!(
            "AgentFS interpose shim not found at {}. Build the agentfs-interpose-shim crate.",
            path.display()
        );
    }
    Ok(path)
}

/// No-op stub for platforms without the interpose shim.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn assert_interpose_shim_exists() -> Result<PathBuf> {
    anyhow::bail!("AgentFS interpose shim is only available on macOS and Linux");
}

/// Helper function to check provider-matrix success and print output when it fails.
/// This helps with debugging by showing the session IDs and daemon output.
/// Returns true if successful, panics with diagnostic info if failed.
pub fn assert_provider_matrix_success(output: &std::process::Output) -> bool {
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        error!("Provider-matrix program output:");
        error!("Exit status: {:?}", output.status.code());
        error!("STDOUT:\n{}", stdout);
        error!("STDERR:\n{}", stderr);
        panic!("driver exited with status {:?}", output.status.code());
    }
    true
}

/// Result from running a subprocess with timeout and output capture.
pub struct SubprocessResult {
    /// Exit status if the process completed within the timeout.
    pub status: Option<std::process::ExitStatus>,
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
    /// Whether the process timed out.
    pub timed_out: bool,
}

/// Run a subprocess with timeout, capturing and streaming output.
///
/// This function runs the given command with an internal timeout that's shorter
/// than nextest's test timeout, ensuring we can capture and print output before
/// the test is killed externally.
///
/// # Arguments
/// * `command` - The command to run (must have stdout/stderr set to piped)
/// * `timeout` - Maximum time to wait for the subprocess
/// * `description` - Human-readable description for logging
///
/// # Returns
/// A `SubprocessResult` containing the captured output and status.
pub fn run_subprocess_with_timeout(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    description: &str,
) -> Result<SubprocessResult> {
    use std::io::{self, BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    // Ensure output is piped
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());

    let start = Instant::now();
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to spawn subprocess: {}", description))?;

    let stdout = child.stdout.take().expect("stdout should be piped");
    let stderr = child.stderr.take().expect("stderr should be piped");

    // Spawn threads to capture output
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();

    let stdout_thread = thread::spawn(move || {
        let reader = BufReader::new(stdout);
        let mut lines = Vec::new();
        // Print to stdout for real-time visibility during test execution.
        // Use map_while to stop on first error (safer than flatten which could loop forever).
        for line in reader.lines().map_while(Result::ok) {
            let _ = writeln!(io::stdout(), "[subprocess stdout] {}", line);
            lines.push(line);
        }
        let _ = stdout_tx.send(lines.join("\n"));
    });

    let stderr_thread = thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut lines = Vec::new();
        // Print to stderr for real-time visibility.
        // Use map_while to stop on first error (safer than flatten which could loop forever).
        for line in reader.lines().map_while(Result::ok) {
            let _ = writeln!(io::stderr(), "[subprocess stderr] {}", line);
            lines.push(line);
        }
        let _ = stderr_tx.send(lines.join("\n"));
    });

    // Poll for process completion with timeout
    let poll_interval = std::time::Duration::from_millis(100);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    // Timeout reached, kill the process
                    let _ = writeln!(
                        io::stderr(),
                        "[{}] subprocess timed out after {:?}, killing...",
                        description,
                        start.elapsed()
                    );
                    let _ = child.kill();
                    timed_out = true;
                    // Wait for process to actually terminate after kill
                    match child.wait() {
                        Ok(status) => break Some(status),
                        Err(_) => break None,
                    }
                }
                thread::sleep(poll_interval);
            }
            Err(e) => {
                let _ = writeln!(
                    io::stderr(),
                    "[{}] error waiting for subprocess: {}",
                    description,
                    e
                );
                break None;
            }
        }
    };

    // Wait for output threads to finish (they should finish once the process is dead)
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    let stdout_content = stdout_rx.recv().unwrap_or_default();
    let stderr_content = stderr_rx.recv().unwrap_or_default();

    let elapsed = start.elapsed();
    if timed_out {
        let _ = writeln!(
            io::stderr(),
            "\n=== {} TIMED OUT after {:?} ===",
            description.to_uppercase(),
            elapsed
        );
    } else {
        let _ = writeln!(
            io::stderr(),
            "\n=== {} completed in {:?} with status {:?} ===",
            description.to_uppercase(),
            elapsed,
            status.map(|s| s.code())
        );
    }

    // Always print captured output summary on completion (useful for debugging)
    if !stdout_content.is_empty() || !stderr_content.is_empty() {
        let _ = writeln!(
            io::stderr(),
            "--- Captured STDOUT ({} bytes) ---",
            stdout_content.len()
        );
        if stdout_content.is_empty() {
            let _ = writeln!(io::stderr(), "(empty)");
        }
        let _ = writeln!(
            io::stderr(),
            "--- Captured STDERR ({} bytes) ---",
            stderr_content.len()
        );
        if stderr_content.is_empty() {
            let _ = writeln!(io::stderr(), "(empty)");
        }
    }

    Ok(SubprocessResult {
        status,
        stdout: stdout_content,
        stderr: stderr_content,
        timed_out,
    })
}
