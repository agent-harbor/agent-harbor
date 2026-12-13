// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux pidfd-based race-free process signaling.
//!
//! This module provides race-free process signaling using Linux pidfd syscalls,
//! introduced in kernel 5.3. The pidfd (process file descriptor) API eliminates
//! the fundamental race condition in traditional PID-based signaling: between
//! the time you obtain a PID and send a signal, the process could exit and its
//! PID could be reused by a completely different process.
//!
//! # How pidfds Work
//!
//! A pidfd is a file descriptor that refers to a specific process instance.
//! Unlike PIDs which are recycled, a pidfd maintains a stable reference to
//! the exact process that was running when the pidfd was opened. The kernel
//! ensures that:
//!
//! 1. The file descriptor remains valid even after the process exits
//! 2. Signals sent via the pidfd are guaranteed to reach the original process
//!    (or fail with ESRCH if the process has already exited)
//! 3. Polling on the pidfd notifies when the process exits
//!
//! # Kernel Requirements
//!
//! | Feature            | Minimum Kernel |
//! | ------------------ | -------------- |
//! | pidfd_open()       | 5.3            |
//! | pidfd_send_signal()| 5.1            |
//! | PIDFD_NONBLOCK     | 5.10           |
//!
//! # Usage
//!
//! ```ignore
//! use ah_proc_contain::linux::pidfd::{PidFd, pidfd_available};
//! use std::time::Duration;
//!
//! // Check if pidfd is available on this kernel
//! if !pidfd_available() {
//!     println!("pidfd not supported, falling back to traditional kill()");
//!     return;
//! }
//!
//! // Open a pidfd for a process
//! let pidfd = PidFd::open(some_pid)?;
//!
//! // Send SIGTERM (graceful termination)
//! pidfd.terminate()?;
//!
//! // Wait for process to exit with timeout
//! if !pidfd.wait_exit(Duration::from_secs(5))? {
//!     // Process didn't exit gracefully, force kill
//!     pidfd.kill()?;
//! }
//!
//! // Check if process has exited (non-blocking)
//! if pidfd.has_exited()? {
//!     println!("Process {} has exited", pidfd.pid());
//! }
//! ```
//!
//! # Fallback Support
//!
//! The [`kill_process`] function provides automatic fallback to the traditional
//! `kill()` syscall when pidfd is not available:
//!
//! ```ignore
//! use ah_proc_contain::linux::pidfd::kill_process;
//!
//! // This will use pidfd if available, otherwise falls back to kill()
//! kill_process(some_pid, libc::SIGTERM)?;
//! ```
//!
//! # References
//!
//! - [pidfd_open(2) man page](https://man7.org/linux/man-pages/man2/pidfd_open.2.html)
//! - [pidfd_send_signal(2) man page](https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html)
//! - [Linux pidfd overview](https://lwn.net/Articles/794707/)

mod error;
mod fd;
mod signal;
mod wait;

pub use error::PidFdError;
pub use fd::PidFd;
pub(crate) use signal::pidfd_send_signal_raw;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// Cached result of pidfd availability check.
///
/// States:
/// - 0: Not yet checked
/// - 1: Available
/// - 2: Not available
static PIDFD_AVAILABLE: AtomicU8 = AtomicU8::new(0);

/// Flag to force pidfd unavailability for testing fallback behavior.
static FORCE_PIDFD_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Check if pidfd syscalls are available on this kernel.
///
/// This function probes the kernel by attempting to call `pidfd_open()` on
/// the current process. The result is cached for efficiency on subsequent calls.
///
/// # Returns
///
/// Returns `true` if pidfd syscalls are supported (kernel 5.3+), `false` otherwise.
///
/// # Example
///
/// ```ignore
/// use ah_proc_contain::linux::pidfd::pidfd_available;
///
/// if pidfd_available() {
///     println!("Using race-free pidfd signaling");
/// } else {
///     println!("Falling back to traditional kill()");
/// }
/// ```
pub fn pidfd_available() -> bool {
    // Check if availability has been forced off for testing
    if FORCE_PIDFD_UNAVAILABLE.load(Ordering::Relaxed) {
        return false;
    }

    // Check cached result
    match PIDFD_AVAILABLE.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }

    // Probe by trying to open a pidfd for ourselves
    let our_pid = std::process::id();
    let available = match fd::pidfd_open_raw(our_pid, 0) {
        Ok(raw_fd) => {
            // Successfully opened a pidfd - close it and mark as available
            // SAFETY: We just opened this fd and need to close it
            unsafe { libc::close(raw_fd) };
            true
        }
        Err(e) => {
            // ENOSYS means the syscall doesn't exist (old kernel)
            // Other errors might indicate other issues but we'll still use pidfd
            !matches!(e, PidFdError::NotSupported)
        }
    };

    // Cache the result
    PIDFD_AVAILABLE.store(if available { 1 } else { 2 }, Ordering::Relaxed);

    available
}

/// Force pidfd to appear unavailable for testing fallback behavior.
///
/// This is useful for testing the fallback code path without actually running
/// on an old kernel.
///
/// # Safety
///
/// This function affects global state and should only be used in tests.
/// Make sure to reset with [`reset_pidfd_availability`] after testing.
#[cfg(test)]
pub fn force_pidfd_unavailable(unavailable: bool) {
    FORCE_PIDFD_UNAVAILABLE.store(unavailable, Ordering::Relaxed);
}

/// Reset the cached pidfd availability state for testing.
///
/// This clears both the cached availability result and the force-unavailable flag.
#[cfg(test)]
pub fn reset_pidfd_availability() {
    PIDFD_AVAILABLE.store(0, Ordering::Relaxed);
    FORCE_PIDFD_UNAVAILABLE.store(false, Ordering::Relaxed);
}

/// Kill a process by PID, using pidfd if available with fallback to kill().
///
/// This function provides the best available method for sending signals to
/// a process:
///
/// 1. If pidfd is supported (kernel 5.3+), it uses `pidfd_send_signal()` for
///    race-free signaling
/// 2. Otherwise, it falls back to the traditional `kill()` syscall
///
/// The advantage of pidfd is that it eliminates the PID reuse race condition:
/// if the target process exits and its PID is reused by another process,
/// the pidfd-based signal will correctly fail with ESRCH instead of
/// potentially killing an unrelated process.
///
/// # Arguments
///
/// * `pid` - The process ID to signal
/// * `signal` - The signal number to send (e.g., `libc::SIGTERM`, `libc::SIGKILL`)
///
/// # Returns
///
/// Returns `Ok(())` if the signal was successfully sent, or an error if:
/// - The process doesn't exist (`ProcessNotFound`)
/// - Permission is denied (`PermissionDenied`)
/// - The PID is invalid (`InvalidPid`)
///
/// # Example
///
/// ```ignore
/// use ah_proc_contain::linux::pidfd::kill_process;
///
/// // Send SIGTERM to gracefully terminate
/// kill_process(1234, libc::SIGTERM)?;
///
/// // Or send SIGKILL to force kill
/// kill_process(1234, libc::SIGKILL)?;
/// ```
pub fn kill_process(pid: u32, signal: i32) -> Result<(), PidFdError> {
    if pidfd_available() {
        // Use pidfd for race-free signaling
        let pidfd = PidFd::open(pid)?;
        pidfd.send_signal(signal)
    } else {
        // Fall back to traditional kill()
        signal::kill_fallback(pid, signal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that pidfd_available() returns a consistent result and is cached.
    #[test]
    // Changes the process-wide pidfd availability every pidfd user reads.
    #[serial_test::serial(process_state)]
    fn test_pidfd_availability() {
        // Reset any cached state
        reset_pidfd_availability();

        // First call should probe the kernel
        let available1 = pidfd_available();

        // Second call should return cached result
        let available2 = pidfd_available();

        // Results should be consistent
        assert_eq!(
            available1, available2,
            "pidfd_available() should return consistent results"
        );

        // The result depends on the kernel version, but we can at least
        // verify it returns a boolean without panicking

        // Reset for other tests
        reset_pidfd_availability();
    }

    /// Test that force_pidfd_unavailable works for testing fallback paths.
    #[test]
    // Changes the process-wide pidfd availability every pidfd user reads.
    #[serial_test::serial(process_state)]
    fn test_force_pidfd_unavailable() {
        // Reset any cached state
        reset_pidfd_availability();

        // Force unavailable
        force_pidfd_unavailable(true);

        // Should return false regardless of kernel support
        assert!(
            !pidfd_available(),
            "pidfd_available() should return false when forced"
        );

        // Reset
        reset_pidfd_availability();

        // Should now probe the kernel again
        let _ = pidfd_available();
    }

    /// Test kill_process with fallback behavior.
    #[test]
    // Changes the process-wide pidfd availability every pidfd user reads.
    #[serial_test::serial(process_state)]
    fn test_pidfd_fallback() {
        // Reset any cached state
        reset_pidfd_availability();

        // Force pidfd unavailable to test fallback
        force_pidfd_unavailable(true);

        // Try to kill a non-existent PID - should use fallback and return
        // ProcessNotFound
        let result = kill_process(999_999_999, libc::SIGTERM);
        assert!(
            matches!(result, Err(PidFdError::ProcessNotFound)),
            "Expected ProcessNotFound for non-existent PID, got: {:?}",
            result
        );

        // Reset for other tests
        reset_pidfd_availability();
    }

    /// Test kill_process sends a signal to self (signal 0 = check existence).
    #[test]
    // Resets the process-wide pidfd availability every pidfd user reads.
    #[serial_test::serial(process_state)]
    fn test_kill_process_self() {
        reset_pidfd_availability();

        let our_pid = std::process::id();

        // Signal 0 just checks if we can send to the process
        let result = kill_process(our_pid, 0);
        assert!(
            result.is_ok(),
            "Should be able to send signal 0 to self: {:?}",
            result
        );

        reset_pidfd_availability();
    }

    /// Test that invalid PID (0) is rejected.
    #[test]
    // Resets the process-wide pidfd availability every pidfd user reads.
    #[serial_test::serial(process_state)]
    fn test_invalid_pid() {
        reset_pidfd_availability();

        // PID 0 is special (process group) and should be rejected by pidfd_open
        // or return an error from kill()
        let result = kill_process(0, libc::SIGTERM);

        // The exact error depends on whether pidfd is available, but it should
        // fail in some way
        assert!(result.is_err(), "PID 0 should result in an error");

        reset_pidfd_availability();
    }
}
