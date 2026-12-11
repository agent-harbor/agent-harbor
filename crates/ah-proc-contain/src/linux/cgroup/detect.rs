// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cgroup v2 feature detection for Linux process containment.
//!
//! This module provides functions to detect available cgroup v2 features on
//! the current system. Different kernel versions provide different capabilities:
//!
//! | Feature                    | Minimum Kernel |
//! | -------------------------- | -------------- |
//! | cgroup v2 basic            | 4.5            |
//! | cgroup.freeze              | 5.2            |
//! | clone3 + CLONE_INTO_CGROUP | 5.7            |
//! | cgroup.kill                | 5.14           |
//!
//! # References
//!
//! - [cgroup v2 Documentation](https://docs.kernel.org/admin-guide/cgroup-v2.html)
//! - [cgroup.freeze](https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files)
//! - [cgroup.kill](https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files)

use std::fs;
use std::path::Path;
use tracing::trace;

/// Default cgroup v2 mount point on Linux systems.
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Result of cgroup v2 capability detection.
///
/// This struct captures what cgroup v2 features are available on the current
/// system, which determines the containment tier that can be provided.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CgroupCapabilities {
    /// Whether cgroup v2 is mounted and available.
    pub cgroup_v2_available: bool,
    /// Whether we can write to the cgroup filesystem (have permission to create cgroups).
    pub cgroup_v2_writable: bool,
    /// Whether cgroup.freeze is available (kernel 5.2+).
    pub freeze_available: bool,
    /// Whether cgroup.kill is available (kernel 5.14+).
    pub kill_available: bool,
    /// Whether clone3 with CLONE_INTO_CGROUP is available (kernel 5.7+).
    /// Note: This is detected separately as it requires a syscall probe.
    pub clone_into_cgroup_available: bool,
}

impl CgroupCapabilities {
    /// Returns true if we have full containment capability (atomic freeze and kill).
    #[must_use]
    pub fn has_full_containment(&self) -> bool {
        self.cgroup_v2_available && self.cgroup_v2_writable && self.freeze_available
    }

    /// Returns true if we have at least partial containment capability.
    #[must_use]
    pub fn has_partial_containment(&self) -> bool {
        self.cgroup_v2_available && self.cgroup_v2_writable
    }
}

/// Check if cgroup v2 is mounted at the given root path.
///
/// Cgroup v2 (unified hierarchy) is detected by looking for the presence of
/// `cgroup.controllers` file at the root, which only exists in cgroup v2.
/// Cgroup v1 has separate controller directories instead.
///
/// # Arguments
///
/// * `root` - The path to check (typically `/sys/fs/cgroup`).
///
/// # Returns
///
/// Returns `true` if cgroup v2 is mounted at the given path.
pub fn cgroup_v2_available(root: &Path) -> bool {
    // The cgroup.controllers file only exists in cgroup v2 unified hierarchy.
    // In cgroup v1, you would have separate controller directories like
    // /sys/fs/cgroup/memory, /sys/fs/cgroup/cpu, etc.
    let controllers_path = root.join("cgroup.controllers");
    let available = controllers_path.exists();
    trace!(
        path = %controllers_path.display(),
        available,
        "Checking cgroup v2 availability"
    );
    available
}

/// Check if the cgroup filesystem is writable at the given root path.
///
/// Writability is checked by attempting to create a temporary test directory.
/// Even if cgroup v2 is available, we need write permission to create
/// new cgroups for process containment.
///
/// # Arguments
///
/// * `root` - The cgroup root path to check.
/// * `test_path` - A path within root to use for the write test.
///
/// # Returns
///
/// Returns `true` if we can create directories under the given path.
pub fn cgroup_v2_writable(root: &Path, test_path: &Path) -> bool {
    // First check if we can access the root at all
    if !root.exists() {
        trace!(path = %root.display(), "Cgroup root does not exist");
        return false;
    }

    // Try to create a test directory to verify write access.
    // We use a unique name to avoid conflicts with other processes.
    let pid = std::process::id();
    let test_dir = test_path.join(format!(".ah-probe-{pid}"));

    match fs::create_dir(&test_dir) {
        Ok(()) => {
            // Successfully created the directory, now clean it up.
            // Ignore cleanup errors since we verified writability.
            let _ = fs::remove_dir(&test_dir);
            trace!(path = %test_path.display(), "Cgroup filesystem is writable");
            true
        }
        Err(err) => {
            trace!(
                path = %test_path.display(),
                error = %err,
                "Cgroup filesystem is not writable"
            );
            false
        }
    }
}

/// Check if the cgroup.freeze interface is available (kernel 5.2+).
///
/// The cgroup.freeze file was introduced in Linux 5.2 and allows atomically
/// freezing all processes in a cgroup. When a process is frozen, it is
/// put into an uninterruptible sleep state and stops executing.
///
/// # Arguments
///
/// * `cgroup_path` - Path to a cgroup directory to check.
///
/// # Returns
///
/// Returns `true` if cgroup.freeze is available at the given path.
///
/// # Notes
///
/// This function checks for the existence of cgroup.freeze in an existing
/// cgroup. For detection at the root level, you should check in a test
/// cgroup or the root cgroup itself.
pub fn cgroup_freeze_available(cgroup_path: &Path) -> bool {
    // The cgroup.freeze file was added in kernel 5.2.
    // See: https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files
    let freeze_path = cgroup_path.join("cgroup.freeze");
    let available = freeze_path.exists();
    trace!(
        path = %freeze_path.display(),
        available,
        "Checking cgroup.freeze availability"
    );
    available
}

/// Check if the cgroup.kill interface is available (kernel 5.14+).
///
/// The cgroup.kill file was introduced in Linux 5.14 and allows atomically
/// killing all processes in a cgroup by writing "1" to it. This is more
/// reliable than iterating through cgroup.procs and sending signals.
///
/// # Arguments
///
/// * `cgroup_path` - Path to a cgroup directory to check.
///
/// # Returns
///
/// Returns `true` if cgroup.kill is available at the given path.
pub fn cgroup_kill_available(cgroup_path: &Path) -> bool {
    // The cgroup.kill file was added in kernel 5.14.
    // See: https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files
    let kill_path = cgroup_path.join("cgroup.kill");
    let available = kill_path.exists();
    trace!(
        path = %kill_path.display(),
        available,
        "Checking cgroup.kill availability"
    );
    available
}

/// Check if clone3 with CLONE_INTO_CGROUP is available (kernel 5.7+).
///
/// The CLONE_INTO_CGROUP flag for clone3() was introduced in Linux 5.7 and
/// allows creating a new process directly in a specified cgroup, avoiding
/// the race condition that exists when moving a process to a cgroup after
/// it has been spawned.
///
/// # Arguments
///
/// * `cgroup_path` - Path to a cgroup directory to use for the probe.
///
/// # Returns
///
/// Returns `true` if clone3 + CLONE_INTO_CGROUP is available.
///
/// # Notes
///
/// This function actually attempts a clone3 syscall with CLONE_INTO_CGROUP
/// to detect availability, as there's no filesystem interface to check.
/// The probe is done with CLONE_PIDFD flag set to make the syscall fail
/// early without actually creating a child process.
#[cfg(target_os = "linux")]
pub fn clone_into_cgroup_available(cgroup_path: &Path) -> bool {
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;

    // Open the cgroup directory to get a file descriptor.
    // clone3 requires the cgroup fd, not a path.
    let cgroup_fd = match OpenOptions::new().read(true).open(cgroup_path) {
        Ok(f) => f,
        Err(err) => {
            trace!(
                path = %cgroup_path.display(),
                error = %err,
                "Failed to open cgroup for clone3 probe"
            );
            return false;
        }
    };

    // CLONE_INTO_CGROUP requires the cgroup_fd to be a directory file descriptor.
    //
    // NOTE, and it is the whole reason the child branch below exists: a null
    // stack with a size of 0 does NOT make this syscall fail. clone3(2)
    // documents `stack == NULL` with `stack_size == 0` as the fork-like form,
    // and the kernel honours it, so this probe really does create a child —
    // which returns *here*, inside a capability probe, in the middle of
    // whatever program called it.
    //
    // The goal is to distinguish between:
    // - ENOSYS: clone3 not available at all
    // - EOPNOTSUPP/EINVAL with cgroup: CLONE_INTO_CGROUP not supported
    // - Other errors: clone3 + CLONE_INTO_CGROUP is available

    // CLONE_INTO_CGROUP = 0x200000000 (1ULL << 33)
    const CLONE_INTO_CGROUP: u64 = 1 << 33;

    // Define clone_args struct for clone3 syscall.
    // See: https://man7.org/linux/man-pages/man2/clone3.2.html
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

    let args = CloneArgs {
        flags: CLONE_INTO_CGROUP,
        pidfd: 0,
        child_tid: 0,
        parent_tid: 0,
        exit_signal: 0,
        stack: 0,      // Invalid stack - should cause failure before clone
        stack_size: 0, // Invalid stack size
        tls: 0,
        set_tid: 0,
        set_tid_size: 0,
        cgroup: cgroup_fd.as_raw_fd() as u64,
    };

    // SYS_clone3 = 435 on x86_64, 435 on aarch64
    #[cfg(target_arch = "x86_64")]
    const SYS_CLONE3: libc::c_long = 435;
    #[cfg(target_arch = "aarch64")]
    const SYS_CLONE3: libc::c_long = 435;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const SYS_CLONE3: libc::c_long = 0; // Unsupported architecture

    // Safety: a clone3 probe. On success this really does fork, and both
    // branches are handled immediately below.
    #[allow(unused_unsafe)]
    let result = unsafe {
        libc::syscall(
            SYS_CLONE3,
            &args as *const CloneArgs,
            std::mem::size_of::<CloneArgs>(),
        )
    };

    // The child branch. A capability probe must never let a duplicate of the
    // process it is probing run on: measured on Linux 6.18, this probe forked
    // the calling test process, and the duplicate then ran the rest of that
    // test and removed the temporary directory the original was still using.
    // `_exit` rather than `exit` or a `return`, so none of the probed
    // process's destructors, `atexit` handlers or buffered streams run a
    // second time.
    if result == 0 {
        // SAFETY: `_exit` is async-signal-safe and is the only correct thing
        // this surprise child can do.
        unsafe { libc::_exit(0) };
    }
    // The parent branch of a probe that did fork: reap the child, so a
    // capability probe never leaves a zombie behind either.
    if result > 0 {
        let mut status: libc::c_int = 0;
        // SAFETY: `result` is the pid the call above created, and nothing
        // else in this function waits.
        unsafe { libc::waitpid(libc::pid_t::try_from(result).unwrap_or(-1), &mut status, 0) };
    }

    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);

    // Interpret the result:
    // - ENOSYS (38): clone3 syscall not available at all
    // - EOPNOTSUPP (95): clone3 available but CLONE_INTO_CGROUP not supported
    // - EINVAL (22) with our probe: likely clone3 + CLONE_INTO_CGROUP available
    //   but we gave it invalid arguments (which is intentional)
    // - EPERM (1): permission denied but feature exists

    let available = if result >= 0 {
        // It succeeded, which is the normal outcome: the kernel accepted
        // CLONE_INTO_CGROUP with this cgroup, so the feature is available.
        true
    } else {
        match errno {
            libc::ENOSYS => {
                trace!("clone3 syscall not available");
                false
            }
            libc::EOPNOTSUPP => {
                trace!("CLONE_INTO_CGROUP not supported");
                false
            }
            libc::EINVAL | libc::EPERM | libc::EBADF => {
                // EINVAL with our probe args means the syscall exists and
                // recognized CLONE_INTO_CGROUP but rejected our invalid stack.
                // EPERM means permission denied but feature exists.
                // EBADF means our fd handling was wrong but syscall exists.
                trace!(errno, "clone3 + CLONE_INTO_CGROUP appears available");
                true
            }
            _ => {
                // Other errors - assume feature is available but something else
                // went wrong with our probe
                trace!(
                    errno,
                    "clone3 probe returned unexpected error, assuming available"
                );
                true
            }
        }
    };

    trace!(
        path = %cgroup_path.display(),
        result,
        errno,
        available,
        "Probed clone3 + CLONE_INTO_CGROUP availability"
    );

    available
}

/// Detect all cgroup v2 capabilities at the given root path.
///
/// This function performs comprehensive detection of cgroup v2 features
/// available on the current system. It checks:
///
/// 1. Whether cgroup v2 is mounted
/// 2. Whether we have write permission to create cgroups
/// 3. Whether cgroup.freeze is available (kernel 5.2+)
/// 4. Whether cgroup.kill is available (kernel 5.14+)
/// 5. Whether clone3 + CLONE_INTO_CGROUP is available (kernel 5.7+)
///
/// # Arguments
///
/// * `root` - The cgroup root path (typically `/sys/fs/cgroup`).
/// * `test_path` - A path under root where we can create test cgroups.
///
/// # Returns
///
/// A [`CgroupCapabilities`] struct describing available features.
pub fn detect_capabilities(root: &Path, test_path: &Path) -> CgroupCapabilities {
    // Check if cgroup v2 is available
    let v2_available = cgroup_v2_available(root);
    if !v2_available {
        return CgroupCapabilities {
            cgroup_v2_available: v2_available,
            ..Default::default()
        };
    }

    // Check if we can write to the cgroup filesystem
    let v2_writable = cgroup_v2_writable(root, test_path);
    if !v2_writable {
        return CgroupCapabilities {
            cgroup_v2_available: v2_available,
            cgroup_v2_writable: v2_writable,
            ..Default::default()
        };
    }

    // For freeze and kill detection, we need to check in an actual cgroup.
    // We'll create a temporary probe cgroup for this.
    let pid = std::process::id();
    let probe_dir = test_path.join(format!(".ah-cap-probe-{pid}"));

    if let Err(err) = fs::create_dir(&probe_dir) {
        trace!(
            path = %probe_dir.display(),
            error = %err,
            "Failed to create probe cgroup for capability detection"
        );
        return CgroupCapabilities {
            cgroup_v2_available: v2_available,
            cgroup_v2_writable: v2_writable,
            ..Default::default()
        };
    }

    // Check all feature availability
    let freeze_avail = cgroup_freeze_available(&probe_dir);
    let kill_avail = cgroup_kill_available(&probe_dir);
    let clone_into_avail = clone_into_cgroup_available(&probe_dir);

    // Clean up the probe cgroup
    if let Err(err) = fs::remove_dir(&probe_dir) {
        trace!(
            path = %probe_dir.display(),
            error = %err,
            "Failed to remove probe cgroup (may already be removed)"
        );
    }

    CgroupCapabilities {
        cgroup_v2_available: v2_available,
        cgroup_v2_writable: v2_writable,
        freeze_available: freeze_avail,
        kill_available: kill_avail,
        clone_into_cgroup_available: clone_into_avail,
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Test that CgroupCapabilities default is all false.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_capabilities_default() {
        let caps = CgroupCapabilities::default();
        assert!(!caps.cgroup_v2_available);
        assert!(!caps.cgroup_v2_writable);
        assert!(!caps.freeze_available);
        assert!(!caps.kill_available);
        assert!(!caps.clone_into_cgroup_available);
        assert!(!caps.has_full_containment());
        assert!(!caps.has_partial_containment());
    }

    /// Test has_full_containment requires all critical features.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_capabilities_full_containment() {
        let caps = CgroupCapabilities {
            cgroup_v2_available: true,
            cgroup_v2_writable: true,
            freeze_available: true,
            kill_available: true,
            clone_into_cgroup_available: true,
        };
        assert!(caps.has_full_containment());
        assert!(caps.has_partial_containment());

        // Without freeze, no full containment
        let caps_no_freeze = CgroupCapabilities {
            cgroup_v2_available: true,
            cgroup_v2_writable: true,
            freeze_available: false,
            kill_available: true,
            clone_into_cgroup_available: true,
        };
        assert!(!caps_no_freeze.has_full_containment());
        assert!(caps_no_freeze.has_partial_containment());
    }

    /// Test has_partial_containment requirements.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_capabilities_partial_containment() {
        let caps = CgroupCapabilities {
            cgroup_v2_available: true,
            cgroup_v2_writable: true,
            freeze_available: false,
            kill_available: false,
            clone_into_cgroup_available: false,
        };
        assert!(!caps.has_full_containment());
        assert!(caps.has_partial_containment());

        // Without writability, no containment at all
        let caps_readonly = CgroupCapabilities {
            cgroup_v2_available: true,
            cgroup_v2_writable: false,
            freeze_available: false,
            kill_available: false,
            clone_into_cgroup_available: false,
        };
        assert!(!caps_readonly.has_full_containment());
        assert!(!caps_readonly.has_partial_containment());
    }

    /// Test cgroup_v2_available with non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_v2_available_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        assert!(!cgroup_v2_available(path));
    }

    /// Test cgroup_v2_writable with non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_v2_writable_nonexistent() {
        let root = Path::new("/nonexistent/cgroup/path");
        let test = Path::new("/nonexistent/cgroup/path/test");
        assert!(!cgroup_v2_writable(root, test));
    }

    /// Test freeze detection on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_freeze_available_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        assert!(!cgroup_freeze_available(path));
    }

    /// Test kill detection on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_cgroup_kill_available_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        assert!(!cgroup_kill_available(path));
    }

    /// Integration test for cgroup v2 detection.
    /// This test is ignored by default as it requires actual cgroup v2 support.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_cgroup_v2_detection_integration() {
        let root = Path::new(CGROUP_ROOT);
        let available = cgroup_v2_available(root);
        println!("cgroup v2 available: {available}");

        if available {
            // Try to detect writability in a standard location
            // This may fail without root/sudo
            let test_path = root.join("ah-test");
            let writable = cgroup_v2_writable(root, &test_path);
            println!("cgroup v2 writable: {writable}");
        }
    }

    /// Integration test for full capability detection.
    /// This test is ignored by default as it requires actual cgroup v2 support
    /// and typically root privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_detect_capabilities_integration() {
        let root = Path::new(CGROUP_ROOT);
        let test_path = root.join("ah-test");
        let caps = detect_capabilities(root, &test_path);
        println!("Detected capabilities: {caps:?}");
        println!("  Full containment: {}", caps.has_full_containment());
        println!("  Partial containment: {}", caps.has_partial_containment());
    }

    /// A capability probe must not fork the process it is probing.
    ///
    /// `clone_into_cgroup_available` asks the kernel whether it accepts
    /// `CLONE_INTO_CGROUP` by issuing the syscall, and `clone3` with
    /// `stack == NULL` and `stack_size == 0` is the documented *fork-like*
    /// form — so the probe really does create a child, and that child returns
    /// inside the probe. It must leave before any of the caller's code runs a
    /// second time.
    ///
    /// This test is shaped like the failure that found the defect: the line is
    /// appended **after** the probe returns, so a duplicate process that ran
    /// on would append a second one. (Measured on Linux 6.18: the probe forked
    /// a test process, and the duplicate then ran the rest of that test and
    /// removed the temporary directory the original was still using.)
    #[test]
    #[serial_test::parallel(process_state)]
    fn the_clone3_probe_does_not_fork_its_caller() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().expect("a temporary directory");
        let marker = dir.path().join("ran-once");

        // The probe must be given a cgroup the kernel will actually accept,
        // or it fails before cloning and this test proves nothing. That means
        // an empty LEAF cgroup: `CLONE_INTO_CGROUP` is refused for the root
        // of the hierarchy, which is why pointing the probe at
        // `/sys/fs/cgroup` passes whatever the probe does.
        let own = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|body| {
            body.lines()
                .find_map(|line| line.strip_prefix("0::"))
                .map(|p| Path::new(CGROUP_ROOT).join(p.trim().trim_start_matches('/')))
        });
        let leaf = own.map(|own| own.join(format!(".ah-clone3-probe-{}", std::process::id())));
        let leaf = match &leaf {
            Some(leaf) if std::fs::create_dir_all(leaf).is_ok() => leaf.as_path(),
            _ => {
                // No delegated cgroup here, so no leaf to clone into. Assert
                // the two statements agree rather than passing silently.
                assert!(
                    !cgroup_v2_writable(Path::new(CGROUP_ROOT), Path::new(CGROUP_ROOT)),
                    "a writable cgroup v2 hierarchy but no leaf could be created"
                );
                return;
            }
        };
        struct Leaf<'a>(&'a Path);
        impl Drop for Leaf<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir(self.0);
            }
        }
        let _leaf = Leaf(leaf);

        let available = clone_into_cgroup_available(leaf);
        assert!(
            available,
            "the probe could not use the leaf cgroup {}, so this test would prove nothing",
            leaf.display()
        );
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&marker)
            .expect("marker");
        writeln!(file, "{}", std::process::id()).expect("write the marker");
        drop(file);
        // A forked duplicate reaches the line above a moment later.
        std::thread::sleep(std::time::Duration::from_millis(300));

        let body = std::fs::read_to_string(&marker).expect("read the marker");
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(
            lines.len(),
            1,
            "the clone3 capability probe forked its caller: {lines:?}"
        );
        assert_eq!(lines[0], std::process::id().to_string());

        // And it left no child behind, zombie or otherwise.
        let mut status: libc::c_int = 0;
        // SAFETY: a non-blocking wait for any child of this process.
        let waited = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        assert!(
            waited <= 0,
            "the clone3 capability probe left child {waited} behind"
        );
    }

    /// Each check looks for its interface file: a directory that has
    /// `cgroup.controllers`, `cgroup.freeze` or `cgroup.kill` is reported as
    /// having that interface, and only that one.
    #[test]
    #[serial_test::parallel(process_state)]
    fn each_interface_is_reported_where_its_file_exists() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let dir = dir.path();
        let reported = || {
            [
                cgroup_v2_available(dir),
                cgroup_freeze_available(dir),
                cgroup_kill_available(dir),
            ]
        };
        assert_eq!(reported(), [false, false, false]);
        std::fs::write(dir.join("cgroup.kill"), b"").expect("cgroup.kill");
        assert_eq!(reported(), [false, false, true]);
        std::fs::write(dir.join("cgroup.freeze"), b"0\n").expect("cgroup.freeze");
        assert_eq!(reported(), [false, true, true]);
        std::fs::write(dir.join("cgroup.controllers"), b"").expect("cgroup.controllers");
        assert_eq!(reported(), [true, true, true]);
    }

    /// Detection reports what it found before it stopped: a v2 hierarchy it
    /// cannot make test cgroups in is still reported as available, and one
    /// in which its probe cgroup cannot be made is still reported as
    /// available and writable.
    #[test]
    #[serial_test::parallel(process_state)]
    fn detection_reports_what_it_found_before_it_stopped() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let root = root.path();
        std::fs::write(root.join("cgroup.controllers"), b"").expect("cgroup.controllers");

        // No directory to make test cgroups in.
        assert_eq!(
            detect_capabilities(root, &root.join("missing")),
            CgroupCapabilities {
                cgroup_v2_available: true,
                ..Default::default()
            }
        );

        // Test cgroups can be made, but the probe cgroup's name is taken.
        let probe = root.join(format!(".ah-cap-probe-{}", std::process::id()));
        std::fs::write(probe, b"").expect("the probe cgroup's name");
        assert_eq!(
            detect_capabilities(root, root),
            CgroupCapabilities {
                cgroup_v2_available: true,
                cgroup_v2_writable: true,
                ..Default::default()
            }
        );
    }

    /// A probe that does not fork waits for no child: a child of the caller
    /// that has exited is still there for the caller to collect. A directory
    /// that is not a cgroup makes `clone3` fail before it forks, on any
    /// kernel.
    ///
    /// Serial, because it holds an exited child unreaped on purpose, and a
    /// `waitpid(-1)` in a test running beside it would collect that child.
    #[test]
    #[serial_test::serial(process_state)]
    fn a_probe_that_does_not_fork_leaves_the_callers_children_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let mut child = std::process::Command::new("true").spawn().expect("spawn true");
        let pid: libc::id_t = child.id();
        // SAFETY: an all-zero `siginfo_t` is a valid value for `waitid` to
        // fill in.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits for this test's own child to exit and leaves it
        // unreaped (`WNOWAIT`); `info` outlives the call.
        let waited =
            unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
        assert_eq!(waited, 0, "waitid: {}", std::io::Error::last_os_error());

        let _ = clone_into_cgroup_available(dir.path());

        let status = child.try_wait().expect("the exited child is still the caller's to collect");
        assert!(status.is_some_and(|status| status.success()), "{status:?}");
    }
}
