// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! JVM (Java Virtual Machine) runtime probe implementation.
//!
//! This module implements a probe for JVM processes that uses the `jcmd`
//! utility to capture thread dumps from running Java processes.
//!
//! # How It Works
//!
//! The JVM provides several mechanisms for capturing thread dumps:
//! - `jcmd <pid> Thread.print` - Programmatic thread dump via jcmd utility
//! - `jstack <pid>` - Dedicated thread dump utility
//! - `kill -QUIT <pid>` - Signal-based dump to stdout
//!
//! This probe uses `jcmd` as it's the recommended modern approach and
//! provides clean output that's easy to capture.
//!
//! # Thread Dump Contents
//!
//! A JVM thread dump includes:
//! - All thread names and states
//! - Full stack traces for each thread
//! - Lock ownership information
//! - Deadlock detection (if deadlocks exist)
//!
//! # Requirements
//!
//! - The `jcmd` utility must be available in PATH
//! - The probing process must have appropriate permissions
//! - For best results, use the same JDK version as the target process
//!
//! # Limitations
//!
//! - Requires `jcmd` to be installed (comes with JDK, not JRE)
//! - The user running the probe must be the same user running the JVM,
//!   or must be root
//! - May not work with very old JVM versions
//!
//! # References
//!
//! - https://docs.oracle.com/en/java/javase/17/docs/specs/man/jcmd.html
//! - https://docs.oracle.com/en/java/javase/17/docs/specs/man/jstack.html

use super::error::ProbeError;
use super::probe::{DiagnosticType, RuntimeDiagnostic, RuntimeProbe};
use ah_proc_inspect::ProcessInfo;
use std::process::Command;
use std::time::Duration;

/// A runtime probe for JVM (Java Virtual Machine) processes.
///
/// This probe detects JVM processes and captures thread dumps using the
/// `jcmd` utility that comes with the JDK.
///
/// # Detection
///
/// A process is detected as JVM if its executable path contains "java"
/// (case-insensitive). This matches:
/// - `/usr/bin/java`
/// - `/usr/lib/jvm/java-17-openjdk/bin/java`
/// - `~/.sdkman/candidates/java/17.0.1-tem/bin/java`
/// - etc.
///
/// # Capture
///
/// Capture works by running `jcmd <pid> Thread.print` and capturing
/// the output. This approach works on all platforms where jcmd is available.
#[derive(Debug, Clone, Default)]
pub struct JvmProbe {
    /// Pattern to match in executable path (lowercase).
    /// Default is "java".
    exe_pattern: String,

    /// Path to jcmd executable. If None, uses "jcmd" from PATH.
    jcmd_path: Option<String>,
}

impl JvmProbe {
    /// Creates a new JVM probe with the default detection pattern.
    pub fn new() -> Self {
        Self {
            exe_pattern: "java".to_string(),
            jcmd_path: None,
        }
    }

    /// Creates a JVM probe with a custom detection pattern.
    ///
    /// This is useful for testing or for detecting JVM-based runtimes
    /// with non-standard names (e.g., GraalVM native images).
    pub fn with_pattern(pattern: impl Into<String>) -> Self {
        Self {
            exe_pattern: pattern.into(),
            jcmd_path: None,
        }
    }

    /// Sets a custom path to the jcmd executable.
    ///
    /// This is useful when jcmd is not in PATH or when you need to
    /// use a specific version of jcmd.
    pub fn with_jcmd_path(mut self, path: impl Into<String>) -> Self {
        self.jcmd_path = Some(path.into());
        self
    }

    /// Checks if the given executable path matches the JVM pattern.
    fn matches_exe(&self, exe: &std::path::Path) -> bool {
        // Convert to lowercase string for case-insensitive matching
        let exe_str = exe.to_string_lossy().to_lowercase();

        // Check if the path ends with "java" or "java.exe" or contains
        // "/java" followed by a path separator or end of string.
        if let Some(pos) = exe_str.rfind(&self.exe_pattern) {
            let after = &exe_str[pos + self.exe_pattern.len()..];
            // Valid if pattern is at the end, followed by .exe, or is part of path
            after.is_empty() || after == ".exe" || after.starts_with('/')
        } else {
            false
        }
    }

    /// Gets the jcmd command to use.
    fn jcmd_command(&self) -> &str {
        self.jcmd_path.as_deref().unwrap_or("jcmd")
    }
}

impl RuntimeProbe for JvmProbe {
    fn name(&self) -> &str {
        "jvm"
    }

    fn detect(&self, process: &ProcessInfo) -> bool {
        self.matches_exe(&process.exe)
    }

    fn capture(&self, pid: u32, timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError> {
        capture_jvm_diagnostic(pid, timeout, self.jcmd_command())
    }

    /// `jcmd <pid> Thread.print` asks the JVM's attach listener for a thread
    /// dump; the JVM keeps running.
    fn capture_is_safe(&self, process: &ProcessInfo) -> bool {
        self.detect(process)
    }
}

/// Captures a JVM thread dump using jcmd.
///
/// This function runs `jcmd <pid> Thread.print` and captures the output.
fn capture_jvm_diagnostic(
    pid: u32,
    timeout: Duration,
    jcmd_path: &str,
) -> Result<RuntimeDiagnostic, ProbeError> {
    // Build the jcmd command
    let mut cmd = Command::new(jcmd_path);
    cmd.arg(pid.to_string()).arg("Thread.print");

    // Execute with timeout
    // Note: std::process::Command doesn't have built-in timeout support,
    // so we use spawn + wait_with_timeout pattern
    let output = execute_with_timeout(&mut cmd, timeout)?;

    // Check if the command succeeded
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);

        // Check for common error conditions
        if stderr.contains("No such process")
            || stderr.contains("not running")
            || stderr.contains("Unable to open socket file")
        {
            return Err(ProbeError::ProcessNotFound);
        }

        if stderr.contains("permission denied")
            || stderr.contains("Operation not permitted")
            || stderr.contains("not the owner")
        {
            return Err(ProbeError::PermissionDenied);
        }

        // Check if jcmd itself was not found
        if let Some(code) = output.status.code() {
            if code == 127 {
                return Err(ProbeError::command_failed(format!(
                    "jcmd not found. Ensure JDK is installed and {} is in PATH.",
                    jcmd_path
                )));
            }
        }

        return Err(ProbeError::command_failed(format!(
            "jcmd failed with exit code {:?}: {}{}",
            output.status.code(),
            stderr.trim(),
            if stdout.is_empty() {
                String::new()
            } else {
                format!(" (stdout: {})", stdout.trim())
            }
        )));
    }

    // Parse the output
    let content = String::from_utf8_lossy(&output.stdout).to_string();

    if content.is_empty() {
        return Err(ProbeError::parse_error("jcmd returned empty output"));
    }

    Ok(RuntimeDiagnostic::new(
        "jvm",
        pid,
        DiagnosticType::ThreadDump,
        content,
    ))
}

/// Executes a command with a timeout.
///
/// This is a simple implementation that spawns the process and waits
/// with a timeout. More sophisticated implementations could use
/// async/await or platform-specific timeout mechanisms.
fn execute_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<std::process::Output, ProbeError> {
    use std::thread;
    use std::time::Instant;

    // Spawn the process
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ProbeError::command_failed("jcmd not found. Ensure JDK is installed.")
            } else {
                ProbeError::io_error(format!("Failed to spawn jcmd: {}", e))
            }
        })?;

    let start = Instant::now();
    let check_interval = Duration::from_millis(50);

    // Poll for completion
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // Process has exited, collect output
                let stdout = child
                    .stdout
                    .take()
                    .map(|mut s| {
                        let mut buf = Vec::new();
                        std::io::Read::read_to_end(&mut s, &mut buf).ok();
                        buf
                    })
                    .unwrap_or_default();

                let stderr = child
                    .stderr
                    .take()
                    .map(|mut s| {
                        let mut buf = Vec::new();
                        std::io::Read::read_to_end(&mut s, &mut buf).ok();
                        buf
                    })
                    .unwrap_or_default();

                return Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                // Process still running
                if start.elapsed() > timeout {
                    // Kill the process
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProbeError::Timeout);
                }
                thread::sleep(check_interval);
            }
            Err(e) => {
                return Err(ProbeError::io_error(format!(
                    "Failed to wait for jcmd: {}",
                    e
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Creates a mock ProcessInfo for testing.
    fn mock_process(pid: u32, exe: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid: 1,
            exe: PathBuf::from(exe),
            cmdline: vec![exe.to_string()],
            state: ah_proc_inspect::ProcessState::Running,
            cpu_percent: 0.0,
            rss_bytes: 0,
            start_time: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn test_detect_jvm_various_paths() {
        let probe = JvmProbe::new();

        // Should detect
        assert!(probe.detect(&mock_process(1, "/usr/bin/java")));
        assert!(probe.detect(&mock_process(2, "/usr/lib/jvm/java-17-openjdk/bin/java")));
        assert!(probe.detect(&mock_process(
            3,
            "/home/user/.sdkman/candidates/java/17.0.1-tem/bin/java"
        )));
        assert!(probe.detect(&mock_process(4, "/opt/java/jdk-17/bin/java")));

        // Windows style (case insensitive)
        assert!(probe.detect(&mock_process(
            5,
            "C:\\Program Files\\Java\\jdk-17\\bin\\java.exe"
        )));
        assert!(probe.detect(&mock_process(6, "/usr/bin/Java")));
        assert!(probe.detect(&mock_process(7, "/usr/bin/JAVA")));

        // Should not detect
        assert!(!probe.detect(&mock_process(10, "/usr/bin/python")));
        assert!(!probe.detect(&mock_process(11, "/usr/bin/node")));
        assert!(!probe.detect(&mock_process(12, "/usr/bin/ruby")));
        assert!(!probe.detect(&mock_process(13, "/usr/bin/bash")));

        // Should not match "javascript" as java
        assert!(!probe.detect(&mock_process(14, "/usr/bin/javascript")));
    }

    #[test]
    fn test_detect_with_custom_pattern() {
        // Could be used to detect GraalVM native images
        let probe = JvmProbe::with_pattern("graalvm");

        assert!(probe.detect(&mock_process(1, "/opt/graalvm/bin/graalvm")));
        assert!(!probe.detect(&mock_process(2, "/usr/bin/java")));
    }

    #[test]
    fn test_probe_name() {
        let probe = JvmProbe::new();
        assert_eq!(probe.name(), "jvm");
    }

    #[test]
    fn test_probe_default() {
        let probe = JvmProbe::default();
        assert_eq!(probe.name(), "jvm");
        assert!(probe.detect(&mock_process(1, "/usr/bin/java")));
    }

    #[test]
    fn test_with_jcmd_path() {
        let probe = JvmProbe::new().with_jcmd_path("/opt/jdk/bin/jcmd");
        assert_eq!(probe.jcmd_command(), "/opt/jdk/bin/jcmd");

        let probe = JvmProbe::new();
        assert_eq!(probe.jcmd_command(), "jcmd");
    }

    /// A process ID no process can have, yet a positive `pid_t`: it is above
    /// Linux's `PID_MAX_LIMIT` (2^22) and macOS's `PID_MAX` (99,999).
    #[cfg(unix)]
    const NO_SUCH_PID: u32 = 99_999_999;

    /// A stand-in for `jcmd` that prints `stderr` on its standard error and
    /// exits with `code`, as `jcmd` does when it cannot attach to its target.
    /// Returns the directory that holds it, which the caller keeps alive, and
    /// its path.
    #[cfg(unix)]
    fn jcmd_stand_in(stderr: &str, code: i32) -> (tempfile::TempDir, String) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("create a directory for the jcmd stand-in");
        let path = dir.path().join("jcmd");
        let script = format!("#!/bin/sh\necho '{stderr}' >&2\nexit {code}\n");
        std::fs::write(&path, script).expect("write the jcmd stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make the jcmd stand-in executable");
        (dir, path.to_string_lossy().into_owned())
    }

    /// `probe.capture(NO_SUCH_PID, timeout)`, retried while spawning a freshly
    /// written stand-in fails with `ETXTBSY`. A child that another test thread
    /// forks while the script is still open for writing keeps it open until
    /// that child calls `execve(2)`, and executing the script meanwhile fails
    /// (<https://github.com/golang/go/issues/22315>; the module docs of
    /// `ah-test-process-tree`'s `executable`). Like that crate's
    /// `retry_while_text_file_busy`, it pauses 10 ms between attempts, for
    /// about ten seconds at most; the pause is a backoff, and no assertion
    /// depends on it.
    #[cfg(unix)]
    fn capture_retrying_while_text_file_busy(
        probe: &JvmProbe,
        timeout: Duration,
    ) -> Result<RuntimeDiagnostic, ProbeError> {
        let busy = std::io::Error::from_raw_os_error(libc::ETXTBSY).to_string();
        let mut attempts = 0;
        loop {
            let result = probe.capture(NO_SUCH_PID, timeout);
            attempts += 1;
            let text_file_busy = match &result {
                Err(ProbeError::IoError(message)) => message.contains(&busy),
                _ => false,
            };
            if !text_file_busy || attempts >= 1000 {
                return result;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `jcmd` reports a target JVM that is gone in more than one way, and
    /// each report on its own makes the capture `ProbeError::ProcessNotFound`
    /// ("the process with the given PID has already terminated or never
    /// existed"; "The target process has exited; no further action needed"),
    /// not a failed command.
    #[cfg(unix)]
    #[test]
    fn test_jcmd_reporting_a_missing_jvm_is_process_not_found() {
        for report in [
            "java.io.IOException: No such process",
            "Attach failed: target process 99999999 is not running",
            "AttachNotSupportedException: Unable to open socket file /tmp/.java_pid99999999",
        ] {
            let (_dir, jcmd) = jcmd_stand_in(report, 1);
            let probe = JvmProbe::new().with_jcmd_path(jcmd);
            let result = capture_retrying_while_text_file_busy(&probe, Duration::from_secs(60));
            assert!(
                matches!(result, Err(ProbeError::ProcessNotFound)),
                "jcmd said {report:?}: {result:?}"
            );
        }
    }

    /// `capture` "must respect its timeout parameter. If capturing
    /// diagnostics takes longer than the timeout, the method should return a
    /// `RuntimeDiagnostic` with `timed_out: true` or a `ProbeError::Timeout`"
    /// (`RuntimeProbe`). The stand-in `jcmd` is `yes`, which never exits by
    /// itself, so the outcome does not depend on how fast anything runs.
    #[cfg(unix)]
    #[test]
    fn test_capture_gives_up_on_a_jcmd_that_never_finishes() {
        let probe = JvmProbe::new().with_jcmd_path("yes");
        let result = probe.capture(NO_SUCH_PID, Duration::ZERO);
        let timed_out = match &result {
            Err(error) => matches!(error, ProbeError::Timeout),
            Ok(diagnostic) => diagnostic.timed_out,
        };
        assert!(timed_out, "{result:?}");
    }
}
