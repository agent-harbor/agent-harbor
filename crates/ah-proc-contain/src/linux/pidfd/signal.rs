// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signal sending via pidfd.
//!
//! This module provides the `pidfd_send_signal()` syscall wrapper and a
//! fallback implementation using the traditional `kill()` syscall.

use std::os::fd::RawFd;

use super::error::PidFdError;

/// System call number for `pidfd_send_signal()` on x86_64 Linux.
///
/// Reference: <https://github.com/torvalds/linux/blob/master/arch/x86/entry/syscalls/syscall_64.tbl>
#[cfg(target_arch = "x86_64")]
const SYS_PIDFD_SEND_SIGNAL: libc::c_long = 424;

/// System call number for `pidfd_send_signal()` on aarch64 Linux.
///
/// Reference: <https://github.com/torvalds/linux/blob/master/include/uapi/asm-generic/unistd.h>
#[cfg(target_arch = "aarch64")]
const SYS_PIDFD_SEND_SIGNAL: libc::c_long = 424;

/// System call number for `pidfd_send_signal()` on other architectures.
///
/// Most architectures use the same syscall number from the generic table.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SYS_PIDFD_SEND_SIGNAL: libc::c_long = 424;

/// Send a signal to a process via its pidfd.
///
/// This is the raw syscall wrapper for `pidfd_send_signal()`. It sends the
/// specified signal to the process referenced by the pidfd.
///
/// The key advantage over `kill()` is that the signal is guaranteed to be
/// sent to the exact process that was referenced when the pidfd was opened,
/// or to fail with ESRCH if that process has exited. There's no risk of
/// sending the signal to a different process that reused the same PID.
///
/// # Arguments
///
/// * `pidfd` - A valid pidfd file descriptor
/// * `signal` - The signal number to send (e.g., `libc::SIGTERM`)
///
/// # Returns
///
/// Returns `Ok(())` if the signal was successfully sent, or an error:
/// - `ProcessNotFound` if the process has exited
/// - `PermissionDenied` if the caller cannot signal this process
/// - `IoError` for other syscall failures
///
/// # Syscall Signature
///
/// ```c
/// int pidfd_send_signal(int pidfd, int sig, siginfo_t *info, unsigned int flags);
/// ```
///
/// We always pass `NULL` for `info` (no siginfo) and `0` for `flags` (no flags
/// are currently defined by the kernel).
///
/// # References
///
/// - [pidfd_send_signal(2)](https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html)
pub(crate) fn pidfd_send_signal_raw(pidfd: RawFd, signal: i32) -> Result<(), PidFdError> {
    // SAFETY: pidfd_send_signal is a well-defined syscall. We pass:
    // - pidfd: A valid file descriptor (caller's responsibility)
    // - signal: The signal number to send
    // - info: NULL (we don't provide siginfo_t)
    // - flags: 0 (no flags are currently defined)
    //
    // The syscall returns 0 on success or -1 on error with errno set.
    let result = unsafe {
        libc::syscall(
            SYS_PIDFD_SEND_SIGNAL,
            pidfd,
            signal as libc::c_int,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    };

    if result < 0 {
        Err(PidFdError::from_last_os_error())
    } else {
        Ok(())
    }
}

/// Fallback signal sending using traditional `kill()` syscall.
///
/// This is used when pidfd syscalls are not available on the kernel.
/// Unlike pidfd-based signaling, this has the inherent PID reuse race
/// condition: between checking the PID and sending the signal, the process
/// could exit and its PID could be reused by another process.
///
/// # Arguments
///
/// * `pid` - The process ID to signal
/// * `signal` - The signal number to send
///
/// # Returns
///
/// Returns `Ok(())` if the signal was sent, or an error if:
/// - The process doesn't exist (`ProcessNotFound`)
/// - Permission is denied (`PermissionDenied`)
/// - The PID or signal is invalid (`InvalidPid` or `IoError`)
///
/// # Warning
///
/// This function is susceptible to PID reuse attacks. If security is
/// critical, prefer using pidfd-based signaling when available.
pub(crate) fn kill_fallback(pid: u32, signal: i32) -> Result<(), PidFdError> {
    // Validate PID - 0 means "process group" which is not what we want
    if pid == 0 {
        return Err(PidFdError::InvalidPid);
    }

    // Convert to signed pid_t, checking for overflow
    // On most systems pid_t is i32, so u32 can overflow
    let pid_t = if pid > i32::MAX as u32 {
        return Err(PidFdError::InvalidPid);
    } else {
        pid as libc::pid_t
    };

    // SAFETY: kill() is a well-defined syscall that sends a signal to a process.
    // We've validated that pid is a positive integer that fits in pid_t.
    let result = unsafe { libc::kill(pid_t, signal as libc::c_int) };

    if result < 0 {
        Err(PidFdError::from_last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test kill_fallback with signal 0 (existence check).
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_kill_fallback_self() {
        let our_pid = std::process::id();

        // Signal 0 just checks if we can send to the process
        let result = kill_fallback(our_pid, 0);
        assert!(result.is_ok(), "Should be able to send signal 0 to self");
    }

    /// Test kill_fallback with non-existent process.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_kill_fallback_nonexistent() {
        let nonexistent_pid = 999_999_999_u32;

        let result = kill_fallback(nonexistent_pid, 0);
        assert!(
            matches!(result, Err(PidFdError::ProcessNotFound)),
            "Expected ProcessNotFound for non-existent PID, got: {:?}",
            result
        );
    }

    /// Test kill_fallback rejects PID 0.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_kill_fallback_pid_zero() {
        let result = kill_fallback(0, libc::SIGTERM);
        assert!(
            matches!(result, Err(PidFdError::InvalidPid)),
            "Expected InvalidPid for PID 0, got: {:?}",
            result
        );
    }

    /// Test kill_fallback with overflow PID.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_kill_fallback_overflow_pid() {
        // A PID larger than i32::MAX should be rejected
        let overflow_pid = (i32::MAX as u32) + 1;

        let result = kill_fallback(overflow_pid, libc::SIGTERM);
        assert!(
            matches!(result, Err(PidFdError::InvalidPid)),
            "Expected InvalidPid for overflow PID, got: {:?}",
            result
        );
    }

    /// Test pidfd_send_signal_raw with a valid pidfd (if supported).
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_send_signal_self() {
        use super::super::fd::pidfd_open_raw;

        let our_pid = std::process::id();

        // Try to open a pidfd
        match pidfd_open_raw(our_pid, 0) {
            Ok(pidfd) => {
                // Signal 0 just checks existence
                let result = pidfd_send_signal_raw(pidfd, 0);
                assert!(result.is_ok(), "Should be able to send signal 0 via pidfd");

                // Clean up
                unsafe { libc::close(pidfd) };
            }
            Err(PidFdError::NotSupported) => {}
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test pidfd_send_signal_raw with an invalid fd.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_pidfd_send_signal_invalid_fd() {
        // Use a definitely-invalid fd
        let invalid_fd = -1;

        let result = pidfd_send_signal_raw(invalid_fd, 0);
        assert!(
            result.is_err(),
            "Should fail with invalid fd, got: {:?}",
            result
        );
    }
}
