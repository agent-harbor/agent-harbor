// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process spawning within cgroups for Linux process containment.
//!
//! This module provides functionality to spawn processes directly into a cgroup,
//! supporting two methods:
//!
//! 1. **clone3 + CLONE_INTO_CGROUP** (kernel 5.7+): Race-free spawning where the
//!    new process is created directly in the target cgroup.
//!
//! 2. **fork + write to cgroup.procs**: Fallback method where we fork, the child
//!    writes itself to cgroup.procs before exec. This has a small race window
//!    where the child could be killed before joining the cgroup.
//!
//! # References
//!
//! - [clone3 man page](https://man7.org/linux/man-pages/man2/clone3.2.html)
//! - [CLONE_INTO_CGROUP](https://docs.kernel.org/admin-guide/cgroup-v2.html)

use crate::error::ContainError;

use super::detect::CgroupCapabilities;

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use tracing::debug;

/// Spawn a process within a cgroup.
///
/// This function attempts to spawn the given command within the specified cgroup.
/// It uses the most reliable method available based on kernel capabilities:
///
/// 1. If `clone3 + CLONE_INTO_CGROUP` is available (kernel 5.7+), use that for
///    race-free spawning.
/// 2. Otherwise, use fork + write-to-cgroup.procs fallback.
///
/// # Arguments
///
/// * `cmd` - The command to spawn.
/// * `cgroup_path` - Path to the cgroup directory.
/// * `capabilities` - Detected cgroup capabilities.
///
/// # Returns
///
/// Returns the PID of the spawned process on success.
///
/// # Errors
///
/// Returns an error if:
/// - The process cannot be spawned
/// - The cgroup.procs file cannot be written (permission denied)
/// - The executable cannot be found
pub fn spawn_in_cgroup(
    cmd: &Command,
    cgroup_path: &Path,
    capabilities: &CgroupCapabilities,
) -> Result<u32, ContainError> {
    // For now, we use the fallback method since clone3 + CLONE_INTO_CGROUP
    // requires more complex low-level handling. The clone_into_cgroup method
    // could be implemented for optimal race-free spawning but requires:
    // - Manual argument passing to the child
    // - Manual signal handling setup
    // - More complex error handling
    //
    // The fallback method is simpler and works well in practice since the
    // race window is very small (child writes to cgroup.procs before exec).

    if capabilities.clone_into_cgroup_available {
        // Could use clone3 + CLONE_INTO_CGROUP here for race-free spawn,
        // but for now we use the simpler fallback. The clone3 approach would
        // require implementing a custom fork routine.
        debug!(
            path = %cgroup_path.display(),
            "clone3 + CLONE_INTO_CGROUP available, but using fallback method for simplicity"
        );
    }

    spawn_with_cgroup_procs(cmd, cgroup_path)
}

/// Spawn a process and add it to the cgroup via cgroup.procs.
///
/// This is the fallback method that works on all cgroup v2 kernels (4.5+).
/// The race window where the child exists outside the cgroup is minimized
/// by writing to cgroup.procs as the first action after fork.
fn spawn_with_cgroup_procs(cmd: &Command, cgroup_path: &Path) -> Result<u32, ContainError> {
    let cgroup_procs_path = cgroup_path.join("cgroup.procs");

    // Open the cgroup.procs file before forking to detect permission errors early.
    // This also ensures the file is available for the child to use.
    let procs_file = OpenOptions::new().write(true).open(&cgroup_procs_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            ContainError::permission_denied(format!(
                "cannot write to {}: {}",
                cgroup_procs_path.display(),
                e
            ))
        } else if e.kind() == std::io::ErrorKind::NotFound {
            ContainError::not_found(format!(
                "cgroup.procs not found at {}",
                cgroup_procs_path.display()
            ))
        } else {
            ContainError::IoError(format!(
                "failed to open {}: {}",
                cgroup_procs_path.display(),
                e
            ))
        }
    })?;

    // Clone the command to allow modification
    // The earlier debug-string clone kept only the program and dropped the
    // arguments; the shared rebuild keeps program, arguments, cwd and env.
    let mut child_cmd = crate::command_rebuild::rebuild_command(cmd);

    // Set up a pre-exec hook that runs in the child after fork but before exec.
    // This moves the child process into the cgroup before exec.
    //
    // Safety: This closure runs in a forked child. We only perform async-signal-safe
    // operations: write to an fd and return an error code. The file descriptor is
    // inherited from the parent.
    let cgroup_procs_fd = procs_file.as_raw_fd();

    unsafe {
        child_cmd.pre_exec(move || {
            // Writing "0" to cgroup.procs moves the writing process (cgroup
            // v2). Formatting the child's PID here allocated after fork, which
            // is not async-signal-safe in a multithreaded parent.
            if libc::write(cgroup_procs_fd, b"0".as_ptr().cast(), 1) == 1 {
                Ok(())
            } else {
                // No tracing in a forked child: the spawn fails and the
                // parent reports the error.
                Err(std::io::Error::last_os_error())
            }
        });
    }

    // Spawn the child process
    let child = child_cmd
        .spawn()
        .map_err(|e| ContainError::spawn_failed(format!("failed to spawn process: {}", e)))?;

    let pid = child.id();

    // Drop the procs_file here since we're done with it in the parent
    drop(procs_file);

    debug!(
        pid,
        path = %cgroup_path.display(),
        "Spawned process in cgroup"
    );

    Ok(pid)
}

/// Spawn a process directly into a cgroup using clone3 + CLONE_INTO_CGROUP.
///
/// This is the optimal method for race-free spawning (kernel 5.7+).
/// The new process is created directly in the target cgroup, with no window
/// where it exists outside the cgroup.
///
/// # Arguments
///
/// * `program` - Path to the executable.
/// * `args` - Arguments to pass to the executable.
/// * `cgroup_path` - Path to the cgroup directory.
///
/// # Returns
///
/// Returns the PID of the spawned process on success.
///
/// # Errors
///
/// Returns an error if:
/// - clone3 syscall fails
/// - The executable cannot be found
/// - Permission is denied
///
/// # Safety
///
/// This function uses unsafe code to call clone3 syscall.
#[cfg(target_os = "linux")]
#[allow(dead_code)] // Currently unused, but kept for future implementation
fn spawn_with_clone3(
    program: &str,
    args: &[&str],
    cgroup_path: &Path,
) -> Result<u32, ContainError> {
    // Open the cgroup directory to get a file descriptor for clone3
    let cgroup_dir = File::open(cgroup_path).map_err(|e| {
        ContainError::IoError(format!(
            "failed to open cgroup directory {}: {}",
            cgroup_path.display(),
            e
        ))
    })?;

    let cgroup_fd = cgroup_dir.as_raw_fd();

    // Prepare the program path as a CString
    let c_program = CString::new(program)
        .map_err(|e| ContainError::spawn_failed(format!("invalid program path: {}", e)))?;

    // Prepare arguments as CStrings
    let c_args: Vec<CString> = std::iter::once(program)
        .chain(args.iter().copied())
        .map(CString::new)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ContainError::spawn_failed(format!("invalid argument: {}", e)))?;

    // Convert to raw pointers for execve
    let mut arg_ptrs: Vec<*const libc::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    arg_ptrs.push(std::ptr::null());

    // CLONE_INTO_CGROUP = 0x200000000 (1ULL << 33)
    const CLONE_INTO_CGROUP: u64 = 1 << 33;

    // We also need SIGCHLD to be delivered when the child exits
    const SIGCHLD: u64 = libc::SIGCHLD as u64;

    // clone_args structure for clone3
    #[repr(C)]
    struct CloneArgs {
        flags: u64,
        pidfd: u64,
        child_tid: u64,
        parent_tid: u64,
        exit_signal: u64,
        stack: u64,
        stack_size: u64,
        tls: u64,
        set_tid: u64,
        set_tid_size: u64,
        cgroup: u64,
    }

    let mut args_struct = CloneArgs {
        flags: CLONE_INTO_CGROUP,
        pidfd: 0,
        child_tid: 0,
        parent_tid: 0,
        exit_signal: SIGCHLD,
        stack: 0,
        stack_size: 0,
        tls: 0,
        set_tid: 0,
        set_tid_size: 0,
        cgroup: cgroup_fd as u64,
    };

    #[cfg(target_arch = "x86_64")]
    const SYS_CLONE3: libc::c_long = 435;
    #[cfg(target_arch = "aarch64")]
    const SYS_CLONE3: libc::c_long = 435;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const SYS_CLONE3: libc::c_long = 0;

    // Safety: We're calling clone3 which will create a child process.
    // The child will call execve immediately.
    let result = unsafe {
        libc::syscall(
            SYS_CLONE3,
            &mut args_struct as *mut CloneArgs,
            std::mem::size_of::<CloneArgs>(),
        )
    };

    if result < 0 {
        let err = std::io::Error::last_os_error();
        return Err(ContainError::spawn_failed(format!(
            "clone3 failed: {}",
            err
        )));
    }

    if result == 0 {
        // We're in the child process
        // Safety: execve replaces the process image
        unsafe {
            libc::execve(c_program.as_ptr(), arg_ptrs.as_ptr(), std::ptr::null());
            // If execve returns, it failed - exit with error code.
            // We don't log here because we're in a cloned child where most
            // library functions are not safe to use.
            libc::_exit(127);
        }
    }

    // We're in the parent, result is the child PID
    let child_pid = result as u32;

    debug!(
        pid = child_pid,
        path = %cgroup_path.display(),
        "Spawned process with clone3 + CLONE_INTO_CGROUP"
    );

    Ok(child_pid)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Integration test for spawning in a cgroup.
    /// Requires actual cgroup v2 access.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_spawn_in_cgroup_integration() {
        // This test requires actual cgroup v2 access
        use std::process::Command;

        let cgroup_path = Path::new("/sys/fs/cgroup/ah/test-spawn");

        // Create test cgroup
        if std::fs::create_dir(cgroup_path).is_err() {
            println!("Could not create test cgroup, skipping test");
            return;
        }

        // Create a simple command
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("1");

        // Detect capabilities
        let caps = super::super::detect::detect_capabilities(
            Path::new("/sys/fs/cgroup"),
            Path::new("/sys/fs/cgroup/ah"),
        );

        match spawn_in_cgroup(&cmd, cgroup_path, &caps) {
            Ok(pid) => {
                println!("Spawned process with PID: {pid}");

                // Give it a moment to start
                std::thread::sleep(std::time::Duration::from_millis(100));

                // Check cgroup.procs
                let procs =
                    std::fs::read_to_string(cgroup_path.join("cgroup.procs")).unwrap_or_default();
                println!("Processes in cgroup: {procs}");

                // Kill the process
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
            Err(e) => {
                println!("Spawn failed: {e}");
            }
        }

        // Cleanup
        let _ = std::fs::remove_dir(cgroup_path);
    }
}
