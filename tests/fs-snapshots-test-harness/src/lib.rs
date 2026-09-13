// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Utilities for launching the filesystem snapshots harness driver and locating
//! build artefacts used by snapshot providers.  The goal is to provide thin
//! helpers that tests (from other crates) can call to spawn the external driver
//! binary that loads the AgentHarborFS interpose shim in a production-like manner.

use anyhow::{Context as _, Result};
use std::path::{Path, PathBuf};
use tracing::{debug, error};

pub mod agentharborfs;
pub mod scenarios;

#[cfg(feature = "zfs")]
pub mod zfs;

#[cfg(feature = "zfs")]
pub use zfs::{
    TestZfsChildDataset, ZfsCapabilityUnavailable, ZfsHarnessEnvironment,
    ensure_zfs_dataset_mounted, is_zfs_capability_diagnostic, is_zfs_capability_unavailable,
    zfs_available,
};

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
    use std::path::PathBuf;

    /// Path to the workspace build directory for the profile under test.
    ///
    /// Honors `CARGO_TARGET_DIR` (the devshell relocates it out of the
    /// worktree), so this is not necessarily `<workspace>/target/debug`.
    pub fn workspace_target_dir() -> PathBuf {
        ah_test_paths::profile_dir(
            &std::env::var("PROFILE").unwrap_or_else(|_| "debug".to_string()),
        )
    }

    /// Path to the harness driver binary (`fs-snapshots-harness-driver`).
    ///
    /// Returns the *expected* path even when nothing is built there; callers
    /// (`assert_driver_exists`) turn absence into a diagnostic naming the
    /// `just` target that produces it.
    pub fn harness_driver_binary() -> PathBuf {
        ah_test_paths::find_executable("fs-snapshots-harness-driver").unwrap_or_else(|| {
            workspace_target_dir().join(ah_test_paths::executable_file_name(
                "fs-snapshots-harness-driver",
            ))
        })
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

/// Ensure the AgentHarborFS interpose shim library is present (macOS and Linux).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn assert_interpose_shim_exists() -> Result<PathBuf> {
    let path = agentharborfs_e2e_tests::find_shim_path();
    if !Path::new(&path).exists() {
        anyhow::bail!(
            "AgentHarborFS interpose shim not found at {}. Build the agentharborfs-interpose-shim crate.",
            path.display()
        );
    }
    Ok(path)
}

/// No-op stub for platforms without the interpose shim.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn assert_interpose_shim_exists() -> Result<PathBuf> {
    anyhow::bail!("AgentHarborFS interpose shim is only available on macOS and Linux");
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

/// Kill the harness-owned process group, falling back to the direct child when
/// group signaling is unexpectedly unavailable. The fallback keeps the
/// subsequent `wait` bounded; output draining separately handles descendants
/// that may still own a capture pipe.
fn kill_subprocess_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let group_result = unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        if group_result != 0 {
            let _ = child.kill();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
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
    command: std::process::Command,
    timeout: std::time::Duration,
    description: &str,
) -> Result<SubprocessResult> {
    run_subprocess_with_timeout_impl(command, timeout, description, true)
}

/// Run a subprocess with bounded capture without streaming its complete output.
///
/// Tests using this variant must persist the returned stdout/stderr in their
/// unique diagnostic log. It is intended for verbose workloads whose successful
/// output would otherwise flood the test runner and AI context windows.
pub fn run_subprocess_with_timeout_quiet(
    command: std::process::Command,
    timeout: std::time::Duration,
    description: &str,
) -> Result<SubprocessResult> {
    run_subprocess_with_timeout_impl(command, timeout, description, false)
}

fn run_subprocess_with_timeout_impl(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    description: &str,
    stream_output: bool,
) -> Result<SubprocessResult> {
    use std::io::{self, BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    // Ensure output is piped
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own the whole workload tree. Killing only the direct child can leave
        // a shell/tool descendant holding the capture pipes open forever.
        command.process_group(0);
    }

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
            if stream_output {
                let _ = writeln!(io::stdout(), "[subprocess stdout] {}", line);
            }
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
            if stream_output {
                let _ = writeln!(io::stderr(), "[subprocess stderr] {}", line);
            }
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
                    // Timeout reached, kill the complete workload group before
                    // waiting for output readers to observe EOF.
                    let _ = writeln!(
                        io::stderr(),
                        "[{}] subprocess timed out after {:?}, killing...",
                        description,
                        start.elapsed()
                    );
                    kill_subprocess_tree(&mut child);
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
                kill_subprocess_tree(&mut child);
                let _ = child.wait();
                break None;
            }
        }
    };

    // Bound output draining as well as process execution. If a descendant
    // escaped or outlived the direct process while retaining a pipe, terminate
    // the owned process group and return a diagnostic instead of joining the
    // reader threads forever.
    let drain_deadline = Instant::now() + std::time::Duration::from_secs(3);
    let mut stdout_content = None;
    let mut stderr_content = None;
    while Instant::now() < drain_deadline && (stdout_content.is_none() || stderr_content.is_none())
    {
        if stdout_content.is_none() {
            stdout_content = stdout_rx.try_recv().ok();
        }
        if stderr_content.is_none() {
            stderr_content = stderr_rx.try_recv().ok();
        }
        if stdout_content.is_none() || stderr_content.is_none() {
            thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    let drain_timed_out = stdout_content.is_none() || stderr_content.is_none();
    if drain_timed_out {
        // A successful direct child is not a successful workload when one of
        // its descendants keeps the capture pipes alive past the drain bound.
        // Surface the forced process-tree cleanup through the existing timeout
        // signal so callers cannot accidentally accept the child's exit code.
        timed_out = true;
        kill_subprocess_tree(&mut child);
        let final_deadline = Instant::now() + std::time::Duration::from_secs(2);
        while Instant::now() < final_deadline
            && (stdout_content.is_none() || stderr_content.is_none())
        {
            if stdout_content.is_none() {
                stdout_content = stdout_rx.try_recv().ok();
            }
            if stderr_content.is_none() {
                stderr_content = stderr_rx.try_recv().ok();
            }
            if stdout_content.is_none() || stderr_content.is_none() {
                thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    let stdout_content = stdout_content
        .unwrap_or_else(|| "[stdout capture did not close within drain timeout]".to_string());
    let mut stderr_content = stderr_content
        .unwrap_or_else(|| "[stderr capture did not close within drain timeout]".to_string());
    if drain_timed_out {
        if !stderr_content.is_empty() {
            stderr_content.push('\n');
        }
        stderr_content
            .push_str("[a workload descendant held an output pipe open past the drain timeout]");
    }
    if stdout_thread.is_finished() {
        let _ = stdout_thread.join();
    }
    if stderr_thread.is_finished() {
        let _ = stderr_thread.join();
    }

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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn process_is_live(pid: libc::pid_t) -> bool {
        #[cfg(target_os = "linux")]
        {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return false;
            };
            // The command name is parenthesized and may contain spaces. The
            // process state is the first field after its final `) ` delimiter.
            stat.rsplit_once(") ")
                .and_then(|(_, fields)| fields.chars().next())
                .is_some_and(|state| state != 'Z')
        }
        #[cfg(not(target_os = "linux"))]
        {
            unsafe { libc::kill(pid, 0) == 0 }
        }
    }

    fn write_subprocess_test_log(test_name: &str, contents: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("test harness must be nested below the workspace root");
        let log_dir = workspace.join("target/test-logs/fs-snapshots-test-harness");
        std::fs::create_dir_all(&log_dir).expect("create subprocess test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = log_dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write subprocess test log");
        path
    }

    #[test]
    fn subprocess_timeout_kills_pipe_holding_descendants() {
        let started = std::time::Instant::now();
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 30 & child=$!; printf 'child=%s\\n' \"$child\"; wait");
        let result = run_subprocess_with_timeout_quiet(
            command,
            std::time::Duration::from_secs(1),
            "pipe-holding descendant regression",
        )
        .expect("timeout helper must return");
        let elapsed = started.elapsed();
        let child_pid = result
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("child="))
            .and_then(|pid| pid.parse::<libc::pid_t>().ok());
        if let Some(pid) = child_pid {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while process_is_live(pid) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        let child_alive = child_pid.is_some_and(process_is_live);
        let transcript = format!(
            "timed_out={}\nelapsed={elapsed:?}\nstatus={:?}\nchild_pid={child_pid:?}\n\
             child_alive={child_alive}\nstdout:\n{}\nstderr:\n{}\n",
            result.timed_out, result.status, result.stdout, result.stderr
        );
        let log = write_subprocess_test_log("subprocess-timeout-kills-descendants", &transcript);
        let size = std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0);
        let hint = format!("test log available at {} ({size} bytes)", log.display());

        assert!(result.timed_out, "subprocess did not time out; {hint}");
        assert!(
            elapsed < std::time::Duration::from_secs(8),
            "pipe drain exceeded its bounded timeout: {elapsed:?}; {hint}"
        );
        assert!(child_pid.is_some(), "child PID was not captured; {hint}");
        assert!(
            !child_alive,
            "pipe-holding descendant survived timeout; {hint}"
        );
    }
}
