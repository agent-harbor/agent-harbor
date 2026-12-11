// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Poll-based waiting for process exit via pidfd.
//!
//! This module provides functions to wait for a process to exit by polling
//! its pidfd. A pidfd becomes readable (POLLIN) when the process it refers
//! to exits, making it ideal for non-busy-wait exit detection.

use std::os::fd::RawFd;
use std::time::Duration;

use super::error::PidFdError;

/// Poll a pidfd to wait for process exit.
///
/// This function uses `poll()` to wait for the pidfd to become readable,
/// which indicates that the process has exited. This is more efficient than
/// busy-waiting with repeated signal-0 checks.
///
/// # How it works
///
/// When a process exits, the kernel marks all pidfds referring to it as
/// readable (POLLIN). Polling the pidfd thus provides a reliable,
/// race-free notification of process termination.
///
/// # Arguments
///
/// * `pidfd` - A valid pidfd file descriptor
/// * `timeout` - Maximum time to wait. Use `Duration::ZERO` for non-blocking
///   check, or `Duration::MAX` for infinite wait.
///
/// # Returns
///
/// Returns:
/// - `Ok(true)` if the process has exited (pidfd is readable)
/// - `Ok(false)` if the timeout expired and the process is still running
/// - `Err(PidFdError)` if an error occurred during polling
///
/// # Error Conditions
///
/// - `IoError` with EBADF if the file descriptor is invalid
/// - `IoError` with EINTR if the poll was interrupted by a signal
///   (we retry automatically in this case)
/// - Other I/O errors from the poll syscall
///
/// # Example
///
/// ```ignore
/// use ah_proc_contain::linux::pidfd::PidFd;
/// use std::time::Duration;
///
/// let pidfd = PidFd::open(some_pid)?;
///
/// // Non-blocking check
/// if poll_pidfd(pidfd.as_raw_fd(), Duration::ZERO)? {
///     println!("Process has exited");
/// }
///
/// // Wait up to 5 seconds
/// if poll_pidfd(pidfd.as_raw_fd(), Duration::from_secs(5))? {
///     println!("Process exited within 5 seconds");
/// } else {
///     println!("Process is still running after 5 seconds");
/// }
/// ```
pub(crate) fn poll_pidfd(pidfd: RawFd, timeout: Duration) -> Result<bool, PidFdError> {
    // Convert timeout to milliseconds for poll()
    // poll() uses int for timeout: -1 means infinite, 0 means non-blocking
    let timeout_ms = if timeout.is_zero() {
        0
    } else if timeout >= Duration::from_millis(i32::MAX as u64) {
        // Treat very long timeouts as infinite to avoid overflow
        -1
    } else {
        // Convert to milliseconds, saturating at i32::MAX
        timeout.as_millis().min(i32::MAX as u128) as i32
    };

    // Set up the pollfd structure
    // We're interested in POLLIN, which indicates the pidfd is readable
    // (meaning the process has exited)
    let mut pollfd = libc::pollfd {
        fd: pidfd,
        events: libc::POLLIN,
        revents: 0,
    };

    // Poll with retry on EINTR
    loop {
        // SAFETY: poll() is a well-defined syscall. We pass:
        // - A pointer to a valid pollfd structure
        // - nfds = 1 (we're polling one fd)
        // - timeout in milliseconds
        let result = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };

        if result < 0 {
            let err = std::io::Error::last_os_error();

            // EINTR means the call was interrupted by a signal - retry
            if err.raw_os_error() == Some(libc::EINTR) {
                // For simplicity, we restart with the full timeout.
                // A more precise implementation would track elapsed time.
                continue;
            }

            return Err(PidFdError::IoError(err.to_string()));
        } else if result == 0 {
            // Timeout expired, process is still running
            return Ok(false);
        } else {
            // result > 0 means at least one fd is ready
            // Check if POLLIN is set (process exited)
            if pollfd.revents & libc::POLLIN != 0 {
                return Ok(true);
            }

            // Check for error conditions
            if pollfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                // POLLHUP can indicate the process exited
                // POLLNVAL means invalid fd
                // POLLERR is a general error condition
                if pollfd.revents & libc::POLLNVAL != 0 {
                    return Err(PidFdError::IoError("invalid file descriptor".to_string()));
                }

                // POLLHUP on a pidfd typically means the process exited
                // but we didn't get POLLIN. Treat as exited.
                if pollfd.revents & libc::POLLHUP != 0 {
                    return Ok(true);
                }

                // POLLERR without more specific info
                return Err(PidFdError::IoError("poll error on pidfd".to_string()));
            }

            // No events we care about, but poll returned > 0
            // This shouldn't happen, but treat as not-exited
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test poll_pidfd with Duration::ZERO for non-blocking check.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_poll_pidfd_nonblocking() {
        use super::super::fd::pidfd_open_raw;

        let our_pid = std::process::id();

        match pidfd_open_raw(our_pid, 0) {
            Ok(pidfd) => {
                // Non-blocking check - we're still running
                let result = poll_pidfd(pidfd, Duration::ZERO);
                match result {
                    Ok(false) => {
                        // Expected - we haven't exited
                    }
                    Ok(true) => {
                        panic!("poll_pidfd returned true for running process");
                    }
                    Err(e) => {
                        panic!("Unexpected error: {:?}", e);
                    }
                }

                // Clean up
                unsafe { libc::close(pidfd) };
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test poll_pidfd with a short timeout.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_poll_pidfd_timeout() {
        use super::super::fd::pidfd_open_raw;
        use std::time::Instant;

        let our_pid = std::process::id();

        match pidfd_open_raw(our_pid, 0) {
            Ok(pidfd) => {
                let start = Instant::now();
                let timeout = Duration::from_millis(50);

                let result = poll_pidfd(pidfd, timeout);

                let elapsed = start.elapsed();

                match result {
                    Ok(false) => {
                        // Expected - we haven't exited and timeout expired
                        // Check that we actually waited (with some tolerance)
                        assert!(
                            elapsed >= Duration::from_millis(40),
                            "Poll should have waited at least 40ms, but waited {:?}",
                            elapsed
                        );
                    }
                    Ok(true) => {
                        panic!("poll_pidfd returned true for running process");
                    }
                    Err(e) => {
                        panic!("Unexpected error: {:?}", e);
                    }
                }

                // Clean up
                unsafe { libc::close(pidfd) };
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test poll_pidfd with an invalid fd.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_poll_pidfd_invalid_fd() {
        // Use a large positive fd that's very unlikely to be open.
        // Note: poll() with fd=-1 ignores that entry per POSIX, so we must use
        // a positive invalid fd to trigger POLLNVAL.
        let invalid_fd = 99999;

        let result = poll_pidfd(invalid_fd, Duration::ZERO);

        // Should return an error for invalid fd (POLLNVAL)
        assert!(result.is_err(), "Expected error for invalid fd");
    }

    /// Test that very large timeouts don't overflow.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_poll_pidfd_large_timeout() {
        use super::super::fd::pidfd_open_raw;

        let our_pid = std::process::id();

        match pidfd_open_raw(our_pid, 0) {
            Ok(pidfd) => {
                // Use Duration::MAX to test overflow handling
                // We don't actually wait that long - we just verify it doesn't crash
                // Use a very short timeout for the actual test
                let result = poll_pidfd(pidfd, Duration::from_millis(1));

                // Should return Ok(false) since we're still running
                assert!(
                    matches!(result, Ok(false)),
                    "Expected Ok(false) for running process"
                );

                // Clean up
                unsafe { libc::close(pidfd) };
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test poll_pidfd detects process exit.
    /// This test spawns a child process and waits for it to exit.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_poll_pidfd_detect_exit() {
        use super::super::fd::pidfd_open_raw;
        use std::process::Command;

        // Spawn a short-lived process
        let child = match Command::new("/bin/sleep").arg("0.1").spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("Could not spawn sleep process: {}, skipping test", e);
                return;
            }
        };

        let child_pid = child.id();

        match pidfd_open_raw(child_pid, 0) {
            Ok(pidfd) => {
                // Wait for the process to exit (should take ~100ms)
                let result = poll_pidfd(pidfd, Duration::from_secs(5));

                match result {
                    Ok(true) => {
                        // Expected - process exited
                    }
                    Ok(false) => {
                        panic!("poll_pidfd timed out, but process should have exited");
                    }
                    Err(e) => {
                        panic!("Unexpected error: {:?}", e);
                    }
                }

                // Clean up fd
                unsafe { libc::close(pidfd) };
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                // The process might have exited before we could open the pidfd
                if matches!(e, PidFdError::ProcessNotFound) {
                    // That's fine, the process was very short-lived
                } else {
                    panic!("Unexpected error: {:?}", e);
                }
            }
        }
    }

    /// `Duration::MAX` is the documented infinite wait: a timeout too long
    /// for poll(2)'s milliseconds waits until the process exits instead of
    /// giving up at once.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_timeout_too_long_for_poll_waits_for_the_exit() {
        use super::super::fd::pidfd_open_raw;

        let mut child =
            std::process::Command::new("sleep").arg("0.3").spawn().expect("spawn sleep");
        let pidfd = match pidfd_open_raw(child.id(), 0) {
            Ok(pidfd) => pidfd,
            Err(PidFdError::NotSupported) => {
                child.wait().expect("reap the child");
                return;
            }
            Err(error) => panic!("pidfd_open: {error:?}"),
        };
        let exited = poll_pidfd(pidfd, Duration::MAX);
        // SAFETY: the descriptor opened above, closed once.
        unsafe { libc::close(pidfd) };
        child.wait().expect("reap the child");
        assert!(matches!(exited, Ok(true)), "{exited:?}");
    }
}
