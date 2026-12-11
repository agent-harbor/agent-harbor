// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PidFd struct implementation.
//!
//! This module provides the [`PidFd`] struct, a wrapper around a pidfd file
//! descriptor that provides race-free process signaling capabilities.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

use super::error::PidFdError;

/// System call number for `pidfd_open()` on x86_64 Linux.
///
/// Reference: <https://github.com/torvalds/linux/blob/master/arch/x86/entry/syscalls/syscall_64.tbl>
#[cfg(target_arch = "x86_64")]
const SYS_PIDFD_OPEN: libc::c_long = 434;

/// System call number for `pidfd_open()` on aarch64 Linux.
///
/// Reference: <https://github.com/torvalds/linux/blob/master/include/uapi/asm-generic/unistd.h>
#[cfg(target_arch = "aarch64")]
const SYS_PIDFD_OPEN: libc::c_long = 434;

/// System call number for `pidfd_open()` on other architectures.
///
/// Most architectures use the same syscall number from the generic table.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SYS_PIDFD_OPEN: libc::c_long = 434;

/// Flag for `pidfd_open()` to create a non-blocking file descriptor.
///
/// When set, polling operations on the pidfd will return immediately if
/// the process hasn't exited yet, instead of blocking. Available since
/// kernel 5.10.
///
/// Reference: <https://man7.org/linux/man-pages/man2/pidfd_open.2.html>
#[allow(dead_code)]
pub const PIDFD_NONBLOCK: u32 = libc::O_NONBLOCK as u32;

/// A file descriptor referring to a specific process.
///
/// `PidFd` wraps a pidfd (process file descriptor), which is a stable handle
/// to a process that doesn't suffer from PID reuse problems. The pidfd:
///
/// - Remains valid even after the process exits (becomes a "stale" pidfd)
/// - Can be used to send signals race-free
/// - Can be polled to detect when the process exits
/// - Is automatically closed when dropped
///
/// # Kernel Requirements
///
/// - `pidfd_open()` requires kernel 5.3+
/// - `pidfd_send_signal()` requires kernel 5.1+ (but we open the fd with 5.3)
/// - `PIDFD_NONBLOCK` flag requires kernel 5.10+
///
/// # Thread Safety
///
/// `PidFd` is `Send` and `Sync` because file descriptors are safe to share
/// across threads. Multiple threads can send signals via the same pidfd,
/// though the underlying process state is still racey (e.g., checking if
/// exited then sending a signal).
///
/// # Example
///
/// ```ignore
/// use ah_proc_contain::linux::pidfd::PidFd;
/// use std::time::Duration;
///
/// // Open a pidfd for a process
/// let pidfd = PidFd::open(some_pid)?;
///
/// // The PID is still accessible
/// println!("Managing process {}", pidfd.pid());
///
/// // Send a termination signal
/// pidfd.terminate()?;
///
/// // Wait for the process to exit
/// let exited = pidfd.wait_exit(Duration::from_secs(5))?;
/// if !exited {
///     pidfd.kill()?; // Force kill if graceful shutdown failed
/// }
/// ```
#[derive(Debug)]
pub struct PidFd {
    /// The owned file descriptor for the pidfd.
    fd: OwnedFd,

    /// The PID this pidfd was opened for.
    ///
    /// Note: This is stored for informational purposes only. The actual
    /// process identity is determined by the kernel's internal reference,
    /// which is immune to PID reuse.
    pid: u32,
}

impl PidFd {
    /// Open a pidfd for the specified process.
    ///
    /// This creates a file descriptor that refers to the process with the
    /// given PID. The pidfd provides a stable handle to this specific
    /// process instance, even if the PID is later reused by another process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to open a pidfd for. Must be a positive
    ///   integer referring to an existing process.
    ///
    /// # Returns
    ///
    /// Returns `Ok(PidFd)` if the pidfd was successfully opened, or an
    /// error if:
    /// - The kernel doesn't support pidfd (`NotSupported`)
    /// - The process doesn't exist (`ProcessNotFound`)
    /// - Permission is denied (`PermissionDenied`)
    /// - The PID is invalid (`InvalidPid`)
    ///
    /// # Errors
    ///
    /// | Error             | Cause                                        |
    /// | ----------------- | -------------------------------------------- |
    /// | `NotSupported`    | Kernel < 5.3, pidfd_open returns ENOSYS      |
    /// | `ProcessNotFound` | No process with this PID exists              |
    /// | `PermissionDenied`| Caller cannot access this process            |
    /// | `InvalidPid`      | PID is 0, negative, or otherwise invalid     |
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::PidFd;
    ///
    /// // Open pidfd for current process
    /// let pidfd = PidFd::open(std::process::id())?;
    ///
    /// // Now we can signal ourselves race-free (not very useful, but valid)
    /// pidfd.send_signal(0)?; // Signal 0 = check existence
    /// ```
    pub fn open(pid: u32) -> Result<Self, PidFdError> {
        let raw_fd = pidfd_open_raw(pid, 0)?;

        // SAFETY: pidfd_open_raw returned a valid file descriptor that we now own.
        // OwnedFd will close it when dropped.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        Ok(PidFd { fd, pid })
    }

    /// Open a pidfd with specific flags.
    ///
    /// This is similar to [`open`](Self::open) but allows specifying flags
    /// like [`PIDFD_NONBLOCK`] for non-blocking poll operations.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to open a pidfd for
    /// * `flags` - Flags to pass to `pidfd_open()`. Currently only
    ///   `PIDFD_NONBLOCK` (kernel 5.10+) is defined.
    ///
    /// # Returns
    ///
    /// Returns `Ok(PidFd)` if successful, or an error otherwise.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::{PidFd, PIDFD_NONBLOCK};
    ///
    /// // Open a non-blocking pidfd (useful for polling)
    /// let pidfd = PidFd::open_with_flags(some_pid, PIDFD_NONBLOCK)?;
    /// ```
    pub fn open_with_flags(pid: u32, flags: u32) -> Result<Self, PidFdError> {
        let raw_fd = pidfd_open_raw(pid, flags)?;

        // SAFETY: pidfd_open_raw returned a valid file descriptor that we now own.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        Ok(PidFd { fd, pid })
    }

    /// Get the PID this pidfd was opened for.
    ///
    /// Note that this PID may have been reused by another process since
    /// the pidfd was opened. The pidfd itself maintains the correct
    /// reference to the original process, so use `send_signal` and other
    /// pidfd operations rather than using this PID with `kill()`.
    ///
    /// # Returns
    ///
    /// The process ID that was passed to [`open`](Self::open).
    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.pid
    }

    /// Get the raw file descriptor.
    ///
    /// This is useful for integrating with other APIs that need a raw fd,
    /// such as `poll()` or `epoll()`. The returned fd is valid for the
    /// lifetime of this `PidFd`.
    ///
    /// # Returns
    ///
    /// The raw file descriptor number.
    #[must_use]
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Send a signal to the process via pidfd.
    ///
    /// This is a race-free alternative to `kill(pid, signal)`. The signal
    /// is guaranteed to be sent to the process that was referenced when
    /// the pidfd was opened, or to fail with `ProcessNotFound` if that
    /// process has exited.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal number to send. Use constants from `libc`
    ///   such as `libc::SIGTERM`, `libc::SIGKILL`, etc. Signal 0 can be
    ///   used to check if the process still exists without sending a signal.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if the signal was sent, or an error if:
    /// - The process has exited (`ProcessNotFound`)
    /// - Permission is denied (`PermissionDenied`)
    /// - The signal number is invalid (`IoError`)
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::PidFd;
    ///
    /// let pidfd = PidFd::open(some_pid)?;
    ///
    /// // Send SIGTERM for graceful shutdown
    /// pidfd.send_signal(libc::SIGTERM)?;
    ///
    /// // Check if process exists without sending a signal
    /// match pidfd.send_signal(0) {
    ///     Ok(()) => println!("Process still exists"),
    ///     Err(_) => println!("Process has exited"),
    /// }
    /// ```
    pub fn send_signal(&self, signal: i32) -> Result<(), PidFdError> {
        super::signal::pidfd_send_signal_raw(self.fd.as_raw_fd(), signal)
    }

    /// Send SIGKILL to the process.
    ///
    /// This is a convenience method equivalent to `send_signal(libc::SIGKILL)`.
    /// SIGKILL cannot be caught or ignored, so the process will be terminated
    /// immediately (unless it's in an uninterruptible state like disk I/O).
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if SIGKILL was sent, or an error if the process
    /// has already exited or permission is denied.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::PidFd;
    ///
    /// let pidfd = PidFd::open(some_pid)?;
    /// pidfd.kill()?; // Process will be terminated
    /// ```
    pub fn kill(&self) -> Result<(), PidFdError> {
        self.send_signal(libc::SIGKILL)
    }

    /// Send SIGTERM to the process.
    ///
    /// This is a convenience method equivalent to `send_signal(libc::SIGTERM)`.
    /// SIGTERM is the standard signal for requesting graceful termination,
    /// allowing the process to clean up before exiting.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if SIGTERM was sent, or an error if the process
    /// has already exited or permission is denied.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::PidFd;
    /// use std::time::Duration;
    ///
    /// let pidfd = PidFd::open(some_pid)?;
    ///
    /// // Request graceful termination
    /// pidfd.terminate()?;
    ///
    /// // Wait for graceful exit, force kill if needed
    /// if !pidfd.wait_exit(Duration::from_secs(5))? {
    ///     pidfd.kill()?;
    /// }
    /// ```
    pub fn terminate(&self) -> Result<(), PidFdError> {
        self.send_signal(libc::SIGTERM)
    }

    /// Wait for the process to exit with a timeout.
    ///
    /// This polls the pidfd to detect when the process exits. A pidfd
    /// becomes readable when the process it refers to exits.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time to wait for the process to exit.
    ///
    /// # Returns
    ///
    /// Returns:
    /// - `Ok(true)` if the process exited within the timeout
    /// - `Ok(false)` if the timeout expired and the process is still running
    /// - `Err(...)` if an error occurred during polling
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::PidFd;
    /// use std::time::Duration;
    ///
    /// let pidfd = PidFd::open(some_pid)?;
    ///
    /// // Send SIGTERM and wait
    /// pidfd.terminate()?;
    ///
    /// if pidfd.wait_exit(Duration::from_secs(10))? {
    ///     println!("Process exited gracefully");
    /// } else {
    ///     println!("Process did not exit in time, force killing");
    ///     pidfd.kill()?;
    /// }
    /// ```
    pub fn wait_exit(&self, timeout: Duration) -> Result<bool, PidFdError> {
        super::wait::poll_pidfd(self.fd.as_raw_fd(), timeout)
    }

    /// Check if the process has exited (non-blocking).
    ///
    /// This is equivalent to `wait_exit(Duration::ZERO)` - it polls the
    /// pidfd without waiting and returns immediately.
    ///
    /// # Returns
    ///
    /// Returns:
    /// - `Ok(true)` if the process has exited
    /// - `Ok(false)` if the process is still running
    /// - `Err(...)` if an error occurred during polling
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_proc_contain::linux::pidfd::PidFd;
    ///
    /// let pidfd = PidFd::open(some_pid)?;
    ///
    /// if pidfd.has_exited()? {
    ///     println!("Process {} has exited", pidfd.pid());
    /// } else {
    ///     println!("Process {} is still running", pidfd.pid());
    /// }
    /// ```
    pub fn has_exited(&self) -> Result<bool, PidFdError> {
        super::wait::poll_pidfd(self.fd.as_raw_fd(), Duration::ZERO)
    }
}

impl AsRawFd for PidFd {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

/// Raw wrapper for the `pidfd_open()` system call.
///
/// This function performs the syscall directly and returns the raw file
/// descriptor on success. The caller is responsible for closing the fd.
///
/// # Arguments
///
/// * `pid` - The process ID to open a pidfd for
/// * `flags` - Flags for the syscall (e.g., `PIDFD_NONBLOCK`)
///
/// # Returns
///
/// Returns the raw file descriptor on success, or an error on failure.
pub(crate) fn pidfd_open_raw(pid: u32, flags: u32) -> Result<RawFd, PidFdError> {
    // SAFETY: pidfd_open is a well-defined syscall that takes a pid_t and flags.
    // It returns a file descriptor on success or -1 on error with errno set.
    let result =
        unsafe { libc::syscall(SYS_PIDFD_OPEN, pid as libc::pid_t, flags as libc::c_uint) };

    if result < 0 {
        Err(PidFdError::from_last_os_error())
    } else {
        // The syscall returns a valid file descriptor
        Ok(result as RawFd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test opening a pidfd for the current process.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_open() {
        let our_pid = std::process::id();

        match PidFd::open(our_pid) {
            Ok(pidfd) => {
                assert_eq!(pidfd.pid(), our_pid);
                assert!(pidfd.as_raw_fd() >= 0);
            }
            Err(PidFdError::NotSupported) => {
                // Kernel doesn't support pidfd, that's okay
            }
            Err(e) => {
                panic!("Unexpected error opening pidfd for self: {:?}", e);
            }
        }
    }

    /// Test opening a pidfd for a non-existent process.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_open_nonexistent() {
        // Use a very high PID that's unlikely to exist
        let nonexistent_pid = 999_999_999;

        match PidFd::open(nonexistent_pid) {
            Err(PidFdError::ProcessNotFound) => {
                // Expected
            }
            Err(PidFdError::NotSupported) => {
                // Kernel doesn't support pidfd
            }
            Ok(_) => {
                panic!("Expected ProcessNotFound for non-existent PID");
            }
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test send_signal with signal 0 (existence check).
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_send_signal_zero() {
        let our_pid = std::process::id();

        match PidFd::open(our_pid) {
            Ok(pidfd) => {
                // Signal 0 just checks if we can send to the process
                let result = pidfd.send_signal(0);
                assert!(result.is_ok(), "Should be able to send signal 0 to self");
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test that has_exited returns false for a running process.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_has_exited_running() {
        let our_pid = std::process::id();

        match PidFd::open(our_pid) {
            Ok(pidfd) => {
                // We're definitely still running
                match pidfd.has_exited() {
                    Ok(false) => {
                        // Expected - we haven't exited
                    }
                    Ok(true) => {
                        panic!("has_exited returned true for our own process!");
                    }
                    Err(e) => {
                        panic!("Unexpected error from has_exited: {:?}", e);
                    }
                }
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test that AsRawFd is implemented correctly.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_as_raw_fd_trait() {
        let our_pid = std::process::id();

        match PidFd::open(our_pid) {
            Ok(pidfd) => {
                let raw_fd: RawFd = pidfd.as_raw_fd();
                assert!(raw_fd >= 0, "Raw fd should be non-negative");

                // Verify the trait and method return the same value
                assert_eq!(raw_fd, AsRawFd::as_raw_fd(&pidfd));
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test Debug formatting.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_debug() {
        let our_pid = std::process::id();

        match PidFd::open(our_pid) {
            Ok(pidfd) => {
                let debug_str = format!("{:?}", pidfd);
                assert!(debug_str.contains("PidFd"));
                assert!(debug_str.contains(&our_pid.to_string()));
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test that pidfd provides race-free signaling.
    ///
    /// This test verifies that sending a signal via pidfd to an exited process
    /// returns ProcessNotFound rather than potentially signaling a different
    /// process that reused the PID.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_no_race() {
        use std::process::Command;

        // Spawn a short-lived process
        let child = Command::new("true").spawn();

        let Ok(mut child) = child else {
            return;
        };

        let child_pid = child.id();

        // Open pidfd while process is still alive
        match PidFd::open(child_pid) {
            Ok(pidfd) => {
                // Wait for the process to exit
                let _ = child.wait();

                // Now the process has exited. The PID could potentially be
                // reused by another process, but the pidfd still refers to
                // the original (now-dead) process.

                // Sending a signal should return ProcessNotFound, NOT success
                // (which would indicate we signaled some other process).
                let result = pidfd.send_signal(0);

                match result {
                    Err(PidFdError::ProcessNotFound) => {
                        // This is the expected behavior - the process is gone
                        // and pidfd correctly identifies this
                    }
                    Ok(()) => {
                        // This would be wrong - pidfd is somehow signaling
                        // a different process (or the kernel has a bug)
                        panic!(
                            "send_signal succeeded on dead process - \
                             possible PID reuse race condition!"
                        );
                    }
                    Err(_e) => {
                        // Any other error is also acceptable (process gone)
                    }
                }
            }
            Err(PidFdError::NotSupported) => {
                // Clean up the child process
                let _ = child.wait();
            }
            Err(e) => {
                let _ = child.wait();
                panic!("Unexpected error opening pidfd: {:?}", e);
            }
        }
    }

    /// `kill` sends `SIGKILL`: the process ends, killed by that signal, and
    /// its pidfd then polls as exited.
    #[test]
    #[serial_test::parallel(process_state)]
    fn kill_ends_the_process_with_sigkill() {
        use std::os::unix::process::ExitStatusExt as _;

        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let pidfd = match PidFd::open(child.id()) {
            Ok(pidfd) => pidfd,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                if matches!(error, PidFdError::NotSupported) {
                    return;
                }
                panic!("pidfd_open: {error:?}");
            }
        };
        let sent = pidfd.kill();
        let exited = super::super::wait::poll_pidfd(pidfd.as_raw_fd(), Duration::from_secs(10));
        // Whatever happened, the child does not outlive the test.
        let _ = child.kill();
        let status = child.wait().expect("reap the child");
        assert!(matches!(sent, Ok(())), "{sent:?}");
        assert!(
            matches!(exited, Ok(true)),
            "SIGKILL did not end it: {exited:?}"
        );
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
    }
}
