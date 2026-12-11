// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Node.js runtime probe implementation.
//!
//! This module implements a probe for Node.js processes that uses the
//! diagnostic report feature to capture detailed process information.
//!
//! # How It Works
//!
//! Node.js (v12+) supports diagnostic reports that can be triggered by:
//! - Sending SIGUSR2 to the process (default signal)
//! - Calling `process.report.writeReport()` programmatically
//! - Setting environment variables to generate reports on uncaught exceptions
//!
//! When triggered, Node.js writes a JSON report file containing:
//! - JavaScript call stacks for all threads
//! - Native stack traces
//! - Heap statistics
//! - libuv handle information
//! - System information
//!
//! # Report Location
//!
//! By default, reports are written to:
//! - The current working directory of the process
//! - Or a directory specified by `--report-directory` or `process.report.directory`
//!
//! The report filename follows the pattern:
//! `report.YYYYMMDD.HHMMSS.PID.SEQ.json`
//!
//! # Limitations
//!
//! - Only works with Node.js v12.0.0 and later
//! - The process must have write access to the report directory
//! - Signal-based capture only works on Unix systems
//! - Report reading requires access to the process's cwd or report directory
//!
//! # References
//!
//! - https://nodejs.org/api/report.html
//! - https://nodejs.org/api/cli.html#--report-signal

use super::error::ProbeError;
#[cfg(unix)]
use super::probe::DiagnosticType;
use super::probe::{RuntimeDiagnostic, RuntimeProbe};
use ah_proc_inspect::ProcessInfo;
use std::time::Duration;

/// A runtime probe for Node.js processes.
///
/// This probe detects Node.js processes and attempts to capture diagnostic
/// reports by sending SIGUSR2 and reading the generated report file.
///
/// # Detection
///
/// A process is detected as Node.js if its executable path contains "node"
/// (case-insensitive). This matches:
/// - `/usr/bin/node`
/// - `/usr/local/bin/node`
/// - `~/.nvm/versions/node/v20.0.0/bin/node`
/// - etc.
///
/// # Capture
///
/// On Unix systems, capture works by:
/// 1. Sending SIGUSR2 to the target process
/// 2. Waiting for the report file to be generated
/// 3. Reading the report file content
///
/// The report file location is determined by checking common locations:
/// - Process's current working directory (if accessible)
/// - /tmp directory (fallback)
#[derive(Debug, Clone, Default)]
pub struct NodeJsProbe {
    /// Pattern to match in executable path (lowercase).
    /// Default is "node".
    exe_pattern: String,
}

impl NodeJsProbe {
    /// Creates a new Node.js probe with the default detection pattern.
    pub fn new() -> Self {
        Self {
            exe_pattern: "node".to_string(),
        }
    }

    /// Creates a Node.js probe with a custom detection pattern.
    ///
    /// This is useful for testing or for detecting Node.js with
    /// non-standard executable names.
    pub fn with_pattern(pattern: impl Into<String>) -> Self {
        Self {
            exe_pattern: pattern.into(),
        }
    }

    /// Checks if the given executable path matches the Node.js pattern.
    ///
    /// We need to be careful to match "node" but not "nodemon" when checking
    /// just the pattern. The actual matching is done on the full path.
    fn matches_exe(&self, exe: &std::path::Path) -> bool {
        // Convert to lowercase string for case-insensitive matching
        let exe_str = exe.to_string_lossy().to_lowercase();

        // Check if the path contains the pattern followed by end of string,
        // path separator, or version number. This helps avoid false positives
        // like matching "nodemon" when looking for "node".
        if let Some(pos) = exe_str.rfind(&self.exe_pattern) {
            let after = &exe_str[pos + self.exe_pattern.len()..];
            // Valid if pattern is at the end, followed by version, or is the full filename
            after.is_empty()
                || after
                    .starts_with(|c: char| c.is_ascii_digit() || c == 'v' || c == '.' || c == '-')
                || after.starts_with('/')
        } else {
            false
        }
    }
}

impl RuntimeProbe for NodeJsProbe {
    fn name(&self) -> &str {
        "node"
    }

    fn detect(&self, process: &ProcessInfo) -> bool {
        self.matches_exe(&process.exe)
    }

    fn capture(&self, pid: u32, timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError> {
        // Use the platform-specific capture implementation
        capture_nodejs_diagnostic(pid, timeout)
    }

    /// `SIGUSR2` terminates a Node.js process unless it was started with
    /// `--report-on-signal` and no other `--report-signal`
    /// (<https://nodejs.org/api/report.html>). Only the command line is
    /// visible to the engine (it never reads a process's environment), so a
    /// `NODE_OPTIONS`-enabled report does not count.
    fn capture_is_safe(&self, process: &ProcessInfo) -> bool {
        self.detect(process)
            && process.cmdline.iter().any(|arg| arg == "--report-on-signal")
            && process
                .cmdline
                .iter()
                .all(|arg| !arg.starts_with("--report-signal") || arg == "--report-signal=SIGUSR2")
    }
}

/// Platform-specific capture implementation for Unix systems.
#[cfg(unix)]
fn capture_nodejs_diagnostic(pid: u32, timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError> {
    use libc::{ESRCH, SIGUSR2, kill};
    use std::fs;
    use std::io::Error as IoError;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Instant;

    // Attempt to send SIGUSR2 to the target process.
    // This triggers Node.js to generate a diagnostic report.
    //
    // Safety: kill() is safe to call with any PID. It returns an error
    // if the process doesn't exist or we don't have permission.
    let result = unsafe { kill(pid as i32, SIGUSR2) };

    if result != 0 {
        let err = IoError::last_os_error();
        let raw_errno = err.raw_os_error().unwrap_or(0);

        if raw_errno == ESRCH {
            return Err(ProbeError::ProcessNotFound);
        }

        if raw_errno == libc::EPERM {
            return Err(ProbeError::PermissionDenied);
        }

        return Err(ProbeError::signal_failed(format!(
            "kill({}, SIGUSR2) failed: {}",
            pid, err
        )));
    }

    // Wait for the report file to appear.
    // Node.js writes reports to cwd or report-directory.
    // We try to find it by looking for recently created report files.
    let start = Instant::now();
    let check_interval = Duration::from_millis(100);

    // Directories to check for the report file
    let search_dirs: Vec<PathBuf> = vec![
        // Try /proc/pid/cwd first (Linux-specific)
        PathBuf::from(format!("/proc/{}/cwd", pid)),
        // Fallback to /tmp
        PathBuf::from("/tmp"),
    ];

    // Keep track of reports that existed before we sent the signal
    let mut existing_reports: Vec<PathBuf> = Vec::new();
    for dir in &search_dirs {
        if let Ok(canonical) = fs::canonicalize(dir) {
            if let Ok(entries) = fs::read_dir(&canonical) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if name.starts_with("report.") && name.contains(&format!(".{pid}.")) {
                            existing_reports.push(path);
                        }
                    }
                }
            }
        }
    }

    // Poll for new report file
    while start.elapsed() < timeout {
        for dir in &search_dirs {
            if let Ok(canonical) = fs::canonicalize(dir) {
                if let Ok(entries) = fs::read_dir(&canonical) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            // Check if this looks like a Node.js report for our PID
                            if name.starts_with("report.")
                                && name.contains(&format!(".{pid}."))
                                && name.ends_with(".json")
                                && !existing_reports.contains(&path)
                            {
                                // Found a new report file! Try to read it.
                                match fs::read_to_string(&path) {
                                    Ok(content) => {
                                        return Ok(RuntimeDiagnostic::new(
                                            "node",
                                            pid,
                                            DiagnosticType::DiagReport,
                                            content,
                                        ));
                                    }
                                    Err(e) => {
                                        // Report exists but we can't read it
                                        return Err(ProbeError::io_error(format!(
                                            "Failed to read report file {}: {}",
                                            path.display(),
                                            e
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        thread::sleep(check_interval);
    }

    // Timed out waiting for the report file.
    // The signal was sent, but either:
    // - Node.js hasn't written the report yet
    // - The report was written to a location we didn't check
    // - Diagnostic reports are disabled for this process
    Ok(RuntimeDiagnostic::timed_out(
        "node",
        pid,
        DiagnosticType::DiagReport,
    ))
}

/// Platform-specific capture implementation for non-Unix systems.
#[cfg(not(unix))]
fn capture_nodejs_diagnostic(
    pid: u32,
    _timeout: Duration,
) -> Result<RuntimeDiagnostic, ProbeError> {
    // On non-Unix systems, we cannot send signals to processes.
    Err(ProbeError::command_failed(format!(
        "Signal-based Node.js diagnostics are not supported on this platform (pid: {})",
        pid
    )))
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
    fn test_detect_node_various_paths() {
        let probe = NodeJsProbe::new();

        // Should detect
        assert!(probe.detect(&mock_process(1, "/usr/bin/node")));
        assert!(probe.detect(&mock_process(2, "/usr/local/bin/node")));
        assert!(probe.detect(&mock_process(
            3,
            "/home/user/.nvm/versions/node/v20.0.0/bin/node"
        )));
        assert!(probe.detect(&mock_process(4, "/opt/nodejs/bin/node")));
        assert!(probe.detect(&mock_process(5, "/usr/bin/node18")));
        assert!(probe.detect(&mock_process(6, "/usr/bin/node-v18.0.0")));

        // Case insensitive
        assert!(probe.detect(&mock_process(7, "/usr/bin/Node")));
        assert!(probe.detect(&mock_process(8, "/usr/bin/NODE")));

        // Should not detect (avoid false positives)
        assert!(!probe.detect(&mock_process(10, "/usr/bin/python")));
        assert!(!probe.detect(&mock_process(11, "/usr/bin/java")));
        assert!(!probe.detect(&mock_process(12, "/usr/bin/ruby")));
        assert!(!probe.detect(&mock_process(13, "/usr/bin/bash")));

        // nodemon should not be detected as it's a wrapper, not node itself
        // But actually, for our purposes, nodemon does run node code...
        // The current implementation might match it. Let's verify:
        // "nodemon" contains "node" at position 0, and after "node" is "mon"
        // which doesn't start with a digit, 'v', '.', or '/'.
        // So it should NOT match.
        assert!(!probe.detect(&mock_process(14, "/usr/bin/nodemon")));
    }

    #[test]
    fn test_detect_with_custom_pattern() {
        // Could be used to specifically match electron or other node-based runtimes
        let probe = NodeJsProbe::with_pattern("electron");

        assert!(probe.detect(&mock_process(1, "/usr/bin/electron")));
        assert!(!probe.detect(&mock_process(2, "/usr/bin/node")));
    }

    #[test]
    fn test_probe_name() {
        let probe = NodeJsProbe::new();
        assert_eq!(probe.name(), "node");
    }

    #[test]
    fn test_probe_default() {
        let probe = NodeJsProbe::default();
        assert_eq!(probe.name(), "node");
        assert!(probe.detect(&mock_process(1, "/usr/bin/node")));
    }

    /// A process ID no process can have, yet a positive `pid_t`: it is above
    /// Linux's `PID_MAX_LIMIT` (2^22) and macOS's `PID_MAX` (99,999), so
    /// `kill(2)` fails on it with `ESRCH`.
    #[cfg(unix)]
    const NO_SUCH_PID: u32 = 99_999_999;

    /// `capture_is_safe`: "`SIGUSR2` terminates a Node.js process unless it
    /// was started with `--report-on-signal` and no other `--report-signal`",
    /// and `specs/Agent-Anti-Halting.md` takes "Node.js reports only with
    /// `--report-on-signal` on the command line". A process that is not
    /// Node.js is no safe target for this probe, whatever its flags.
    #[test]
    fn test_capture_is_safe_only_with_report_on_signal() {
        let probe = NodeJsProbe::new();
        let launched = |exe: &str, args: &[&str]| {
            let mut process = mock_process(1, exe);
            process.cmdline.extend(args.iter().map(|arg| arg.to_string()));
            process
        };

        let safe: [&[&str]; 2] = [
            &["--report-on-signal", "app.js"],
            &["--report-on-signal", "--report-signal=SIGUSR2", "app.js"],
        ];
        for args in safe {
            let process = launched("/usr/bin/node", args);
            assert!(probe.capture_is_safe(&process), "{:?}", process.cmdline);
        }

        let not_safe: [&[&str]; 2] = [
            &["app.js"],
            &["--report-on-signal", "--report-signal=SIGUSR1", "app.js"],
        ];
        for args in not_safe {
            let process = launched("/usr/bin/node", args);
            assert!(!probe.capture_is_safe(&process), "{:?}", process.cmdline);
        }

        let python = launched("/usr/bin/python3", &["--report-on-signal"]);
        assert!(!probe.capture_is_safe(&python), "{:?}", python.cmdline);
    }

    /// Capturing from a process that does not exist reports
    /// `ProbeError::ProcessNotFound` ("the process with the given PID has
    /// already terminated or never existed") at once, instead of waiting out
    /// the timeout for a report that cannot come.
    #[cfg(unix)]
    #[test]
    fn test_capture_of_a_missing_process_is_process_not_found() {
        let result = NodeJsProbe::new().capture(NO_SUCH_PID, Duration::ZERO);
        assert!(
            matches!(result, Err(ProbeError::ProcessNotFound)),
            "{result:?}"
        );
    }
}
