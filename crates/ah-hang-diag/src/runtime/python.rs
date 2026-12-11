// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Python runtime probe implementation.
//!
//! This module implements a probe for Python processes that uses the
//! faulthandler module to capture stack traces from running processes.
//!
//! # How It Works
//!
//! Python's faulthandler module can be configured to dump tracebacks on
//! receipt of certain signals. By default, SIGUSR1 triggers a traceback
//! dump to stderr when faulthandler is enabled.
//!
//! To enable faulthandler in a Python process:
//! - Set the `PYTHONFAULTHANDLER` environment variable
//! - Call `faulthandler.enable()` in code
//! - Use `python -X faulthandler`
//!
//! # Limitations
//!
//! - Only works if the target Python process has faulthandler enabled
//! - The traceback is written to stderr, which may not be accessible
//! - Signal-based capture only works on Unix systems
//!
//! # References
//!
//! - https://docs.python.org/3/library/faulthandler.html

use super::error::ProbeError;
#[cfg(unix)]
use super::probe::DiagnosticType;
use super::probe::{RuntimeDiagnostic, RuntimeProbe};
use ah_proc_inspect::ProcessInfo;
use std::time::Duration;

/// A runtime probe for Python processes.
///
/// This probe detects Python processes and attempts to capture stack traces
/// using Python's faulthandler mechanism. When SIGUSR1 is sent to a Python
/// process with faulthandler enabled, it dumps the stack trace of all threads
/// to stderr.
///
/// # Detection
///
/// A process is detected as Python if its executable path contains "python"
/// (case-insensitive). This matches:
/// - `/usr/bin/python`
/// - `/usr/bin/python3`
/// - `/usr/bin/python3.11`
/// - `~/.pyenv/versions/3.10.0/bin/python`
/// - etc.
///
/// # Capture
///
/// On Unix systems, capture works by:
/// 1. Sending SIGUSR1 to the target process
/// 2. Waiting for the process to write the traceback to stderr
///
/// Note: The actual stderr content is not captured by this probe because
/// we don't have direct access to the process's stderr. The signal is sent
/// to trigger the dump, but the output goes to wherever the process's stderr
/// is connected (file, terminal, etc.).
///
/// In practice, this probe returns a confirmation that the signal was sent,
/// rather than the actual traceback content. For full capture, integration
/// with process I/O monitoring or log aggregation is needed.
#[derive(Debug, Clone, Default)]
pub struct PythonProbe {
    /// Pattern to match in executable path (lowercase).
    /// Default is "python".
    exe_pattern: String,
}

impl PythonProbe {
    /// Creates a new Python probe with the default detection pattern.
    pub fn new() -> Self {
        Self {
            exe_pattern: "python".to_string(),
        }
    }

    /// Creates a Python probe with a custom detection pattern.
    ///
    /// This is useful for testing or for detecting Python interpreters
    /// with non-standard names.
    pub fn with_pattern(pattern: impl Into<String>) -> Self {
        Self {
            exe_pattern: pattern.into(),
        }
    }

    /// Checks if the given executable path matches the Python pattern.
    fn matches_exe(&self, exe: &std::path::Path) -> bool {
        // Convert to lowercase string for case-insensitive matching
        let exe_str = exe.to_string_lossy().to_lowercase();
        exe_str.contains(&self.exe_pattern)
    }
}

impl RuntimeProbe for PythonProbe {
    fn name(&self) -> &str {
        "python"
    }

    fn detect(&self, process: &ProcessInfo) -> bool {
        self.matches_exe(&process.exe)
    }

    fn capture(&self, pid: u32, timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError> {
        // Use the platform-specific capture implementation
        capture_python_diagnostic(pid, timeout)
    }

    /// Never automatically: `SIGUSR1` terminates a Python process unless it
    /// called `faulthandler.register(signal.SIGUSR1)`, which cannot be seen
    /// from outside (`-X faulthandler` only covers fatal signals). Explicit
    /// callers that installed the handler themselves may still `capture`.
    fn capture_is_safe(&self, _process: &ProcessInfo) -> bool {
        false
    }
}

/// Platform-specific capture implementation for Unix systems.
#[cfg(unix)]
fn capture_python_diagnostic(
    pid: u32,
    _timeout: Duration,
) -> Result<RuntimeDiagnostic, ProbeError> {
    use libc::{ESRCH, SIGUSR1, kill};
    use std::io::Error as IoError;

    // Attempt to send SIGUSR1 to the target process.
    // This triggers faulthandler to dump a traceback to stderr.
    //
    // Safety: kill() is safe to call with any PID. It returns an error
    // if the process doesn't exist or we don't have permission.
    let result = unsafe { kill(pid as i32, SIGUSR1) };

    if result != 0 {
        let err = IoError::last_os_error();
        let raw_errno = err.raw_os_error().unwrap_or(0);

        if raw_errno == ESRCH {
            return Err(ProbeError::ProcessNotFound);
        }

        // EPERM indicates permission denied
        if raw_errno == libc::EPERM {
            return Err(ProbeError::PermissionDenied);
        }

        return Err(ProbeError::signal_failed(format!(
            "kill({}, SIGUSR1) failed: {}",
            pid, err
        )));
    }

    // The signal was sent successfully. The traceback will be written
    // to the process's stderr. We cannot capture it directly here.
    //
    // Return a diagnostic indicating the signal was sent. In a full
    // implementation, we would integrate with process I/O monitoring
    // to capture the actual output.
    Ok(RuntimeDiagnostic::new(
        "python",
        pid,
        DiagnosticType::Traceback,
        format!(
            "SIGUSR1 sent to Python process {}. If faulthandler is enabled, \
             the traceback will be written to stderr.",
            pid
        ),
    ))
}

/// Platform-specific capture implementation for non-Unix systems.
#[cfg(not(unix))]
fn capture_python_diagnostic(
    pid: u32,
    _timeout: Duration,
) -> Result<RuntimeDiagnostic, ProbeError> {
    // On non-Unix systems, we cannot send signals to processes.
    Err(ProbeError::command_failed(format!(
        "Signal-based Python diagnostics are not supported on this platform (pid: {})",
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
    fn test_detect_python_various_paths() {
        let probe = PythonProbe::new();

        // Should detect
        assert!(probe.detect(&mock_process(1, "/usr/bin/python")));
        assert!(probe.detect(&mock_process(2, "/usr/bin/python3")));
        assert!(probe.detect(&mock_process(3, "/usr/bin/python3.11")));
        assert!(probe.detect(&mock_process(
            4,
            "/home/user/.pyenv/versions/3.10.0/bin/python"
        )));
        assert!(probe.detect(&mock_process(5, "/opt/conda/bin/python")));

        // Case insensitive
        assert!(probe.detect(&mock_process(6, "/usr/bin/Python3")));
        assert!(probe.detect(&mock_process(7, "/usr/bin/PYTHON")));

        // Should not detect
        assert!(!probe.detect(&mock_process(10, "/usr/bin/ruby")));
        assert!(!probe.detect(&mock_process(11, "/usr/bin/node")));
        assert!(!probe.detect(&mock_process(12, "/usr/bin/java")));
        assert!(!probe.detect(&mock_process(13, "/usr/bin/bash")));
    }

    #[test]
    fn test_detect_with_custom_pattern() {
        let probe = PythonProbe::with_pattern("pypy");

        assert!(probe.detect(&mock_process(1, "/usr/bin/pypy")));
        assert!(probe.detect(&mock_process(2, "/usr/bin/pypy3")));
        assert!(!probe.detect(&mock_process(3, "/usr/bin/python3")));
    }

    #[test]
    fn test_probe_name() {
        let probe = PythonProbe::new();
        assert_eq!(probe.name(), "python");
    }

    #[test]
    fn test_probe_default() {
        let probe = PythonProbe::default();
        assert_eq!(probe.name(), "python");
        assert!(probe.detect(&mock_process(1, "/usr/bin/python3")));
    }

    /// The Python probe never runs unattended. `capture_is_safe` says "Never
    /// automatically: `SIGUSR1` terminates a Python process unless it called
    /// `faulthandler.register(signal.SIGUSR1)`, which cannot be seen from
    /// outside (`-X faulthandler` only covers fatal signals)", and
    /// `specs/Agent-Anti-Halting.md` runs "the Python `faulthandler` probe
    /// never unattended". So the default registry offers no safe probe for a
    /// Python process, not even for one started with `-X faulthandler`.
    #[test]
    fn test_capture_is_never_safe_unattended() {
        let probe = PythonProbe::new();
        let registry = crate::runtime::RuntimeProbeRegistry::with_defaults();
        let plain = mock_process(1, "/usr/bin/python3");
        let mut faulthandler = mock_process(2, "/usr/bin/python3");
        for arg in ["-X", "faulthandler", "app.py"] {
            faulthandler.cmdline.push(arg.to_string());
        }
        for process in [&plain, &faulthandler] {
            assert!(probe.detect(process), "{:?}", process.cmdline);
            assert!(!probe.capture_is_safe(process), "{:?}", process.cmdline);
            assert_eq!(
                registry.safe_probes_for(process).count(),
                0,
                "{:?}",
                process.cmdline
            );
        }
    }
}
