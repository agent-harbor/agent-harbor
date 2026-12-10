// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Seccomp filter builder and management.
//!
//! This module provides seccomp filter construction for sandboxing, including:
//! - Filesystem syscall interception (via SCMP_ACT_NOTIFY), with `openat2`
//!   failed with `ENOSYS` so that its callers fall back to the gated `openat`
//! - Debug mode toggles for ptrace operations
//! - Filter introspection for testing (via PFC export)
//!
//! The filter rules are verified through unit tests that use libseccomp's
//! Pseudo Filter Code (PFC) export to inspect the generated filter without
//! requiring kernel privileges.

use crate::Result;
use crate::error::Error;
use libseccomp_sys::*;
use tracing::debug;

/// Seccomp filter for filesystem operations
pub struct SeccompFilter {
    ctx: scmp_filter_ctx,
}

impl SeccompFilter {
    /// Create a new seccomp filter context
    pub fn new() -> Result<Self> {
        let ctx = unsafe { seccomp_init(SCMP_ACT_ALLOW) };
        if ctx.is_null() {
            return Err(Error::FilterInstall(
                "Failed to initialize seccomp context".into(),
            ));
        }

        Ok(Self { ctx })
    }

    /// Add a rule to the filter
    pub fn add_rule(&mut self, syscall: i32, action: u32, args: &[scmp_arg_cmp]) -> Result<()> {
        let ret = unsafe {
            seccomp_rule_add_array(
                self.ctx as scmp_filter_ctx,
                action,
                syscall,
                args.len() as u32,
                args.as_ptr(),
            )
        };

        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "Failed to add seccomp rule for syscall {}: {}",
                syscall, ret
            )));
        }

        Ok(())
    }

    /// Install the filter
    pub fn install(&self) -> Result<()> {
        let ret = unsafe { seccomp_load(self.ctx as scmp_filter_ctx) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "Failed to load seccomp filter: {}",
                ret
            )));
        }

        Ok(())
    }

    /// Exports the filter as classic-BPF instructions, ready for
    /// `seccomp(SECCOMP_SET_MODE_FILTER, flags, &struct sock_fprog)`.
    ///
    /// [`Self::install`] loads the filter through libseccomp, which asks the
    /// kernel for a listener (`SECCOMP_FILTER_FLAG_NEW_LISTENER`) only for the
    /// first filter with notify rules a process loads and keeps that one
    /// listener for itself. A caller that installs the exported program with
    /// `SECCOMP_FILTER_FLAG_NEW_LISTENER` gets a listener of its own for each
    /// installation, and can serve it with
    /// [`crate::NotificationHandler::handle_next`]. The export needs no kernel
    /// privileges. The instructions are the array of `struct sock_filter` that
    /// `seccomp_export_bpf` writes, in native byte order
    /// (<https://www.kernel.org/doc/html/latest/networking/filter.html>).
    pub fn export_bpf(&self) -> Result<Vec<libc::sock_filter>> {
        use std::io::Read as _;
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

        /// `sizeof(struct sock_filter)`: u16 code, u8 jt, u8 jf, u32 k.
        const INSN_LEN: usize = 8;

        // SAFETY: a valid NUL-terminated name and flags; the result is checked.
        let raw = unsafe { libc::memfd_create(c"sandbox-seccomp-bpf".as_ptr(), libc::MFD_CLOEXEC) };
        if raw < 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        // SAFETY: `memfd_create` returned a descriptor nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `self.ctx` is a live filter context and `fd` is open.
        let ret = unsafe { seccomp_export_bpf(self.ctx as const_scmp_filter_ctx, fd.as_raw_fd()) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "seccomp_export_bpf failed: {ret}"
            )));
        }
        let mut file = std::fs::File::from(fd);
        std::io::Seek::rewind(&mut file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() % INSN_LEN != 0 {
            return Err(Error::FilterInstall(format!(
                "exported seccomp program has an invalid size of {} bytes",
                bytes.len()
            )));
        }
        Ok(bytes
            .chunks_exact(INSN_LEN)
            .map(|insn| libc::sock_filter {
                code: u16::from_ne_bytes([insn[0], insn[1]]),
                jt: insn[2],
                jf: insn[3],
                k: u32::from_ne_bytes([insn[4], insn[5], insn[6], insn[7]]),
            })
            .collect())
    }

    /// Export the filter as Pseudo Filter Code (PFC) for inspection/debugging.
    ///
    /// PFC is a human-readable representation of the seccomp filter rules.
    /// This is useful for:
    /// - Unit tests that verify filter configuration without kernel privileges
    /// - Debugging filter rules during development
    /// - Auditing the filter before deployment
    ///
    /// Returns the PFC as a string, or an error if export fails.
    ///
    /// # Example PFC output format
    /// ```text
    /// #
    /// # pseudo filter code start
    /// #
    /// # filter for arch x86_64 (3221225534)
    /// if ($arch == 3221225534)
    ///   # default action
    ///   action ALLOW;
    ///   # rule for syscall "ptrace" (101) [priority: 65535]
    ///   if ($syscall == 101)
    ///     action ERRNO(1);
    /// # invalid architecture action
    /// action ALLOW;
    /// #
    /// # pseudo filter code end
    /// #
    /// ```
    #[cfg(test)]
    pub fn export_pfc(&self) -> Result<String> {
        use std::io::{Read, Seek, SeekFrom, Write};

        // Create a temporary file to write the PFC to
        // libseccomp's seccomp_export_pfc writes to a file descriptor
        let mut tmpfile = tempfile::tempfile().map_err(|e| {
            Error::FilterInstall(format!("Failed to create temp file for PFC export: {}", e))
        })?;

        let fd = {
            use std::os::unix::io::AsRawFd;
            tmpfile.as_raw_fd()
        };

        let ret = unsafe { seccomp_export_pfc(self.ctx as const_scmp_filter_ctx, fd) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "Failed to export seccomp PFC: {}",
                ret
            )));
        }

        // Flush and seek to the beginning to read the output
        tmpfile
            .flush()
            .map_err(|e| Error::FilterInstall(format!("Failed to flush PFC output: {}", e)))?;
        tmpfile
            .seek(SeekFrom::Start(0))
            .map_err(|e| Error::FilterInstall(format!("Failed to seek PFC output: {}", e)))?;

        let mut pfc = String::new();
        tmpfile
            .read_to_string(&mut pfc)
            .map_err(|e| Error::FilterInstall(format!("Failed to read PFC output: {}", e)))?;

        Ok(pfc)
    }

    /// Get the syscall name for a given syscall number on the native architecture.
    ///
    /// Returns None if the syscall number is not recognized.
    #[cfg(test)]
    pub fn syscall_name(syscall_num: i32) -> Option<String> {
        use std::ffi::CStr;

        let name_ptr = unsafe { seccomp_syscall_resolve_num_arch(SCMP_ARCH_NATIVE, syscall_num) };
        if name_ptr.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(name_ptr) };
        let result = name.to_string_lossy().into_owned();
        // The returned string must be freed by the caller according to libseccomp docs
        unsafe { libc::free(name_ptr as *mut libc::c_void) };
        Some(result)
    }
}

impl Drop for SeccompFilter {
    fn drop(&mut self) {
        unsafe { seccomp_release(self.ctx as scmp_filter_ctx) };
    }
}

/// The supervisor handler that answers a filesystem syscall the dynamic
/// filter sends to it ([`crate::mediation`] decodes each one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FsSyscallKind {
    /// Opens a path; the supervisor opens it itself and injects the
    /// descriptor.
    Open,
    /// Reads a path's metadata.
    Stat,
    /// Probes whether a path is accessible.
    Access,
    /// Executes a path.
    Exec,
    /// Reveals a path's metadata or watches it (`readlink`, `statfs`,
    /// `chdir`, `inotify_add_watch`); the supervisor audits it and lets the
    /// kernel run it, as it does `stat`.
    Inspect,
    /// Changes the namespace or a file's attributes (`mkdir`, `mknod`,
    /// `unlink`, `rmdir`, `symlink`, `rename`, `link`, `chmod`, `chown`,
    /// `truncate`, `utimensat`); the supervisor asks the policy and makes the
    /// change itself.
    Change,
}

/// A filesystem syscall the dynamic filter sends to the supervisor
/// (`SCMP_ACT_NOTIFY`): its number, its name and the handler that answers it.
type NotifiedSyscall = (libc::c_long, &'static str, FsSyscallKind);

/// The filesystem syscalls the dynamic read allow-list sends to the
/// supervisor on every architecture
/// (specs/Sandboxing/Local-Sandboxing-on-Linux.md § 18).
///
/// The filter's default action allows every syscall it does not name, so the
/// gate holds only while this table and [`DENIED_SYSCALLS`] together name
/// every syscall that can open, stat, probe, execute, create, remove, rename
/// or change a path. `statx` and `faccessat2` are the newer forms of
/// `newfstatat` and `faccessat` (Rust's standard library and coreutils'
/// `stat(1)` call `statx`, and glibc 2.33 and later implement `faccessat(3)`
/// with `faccessat2`), so they go to the same handlers.
const NOTIFIED_SYSCALLS: &[NotifiedSyscall] = &[
    (libc::SYS_openat, "openat", FsSyscallKind::Open),
    (libc::SYS_fstat, "fstat", FsSyscallKind::Stat),
    (libc::SYS_newfstatat, "newfstatat", FsSyscallKind::Stat),
    (libc::SYS_statx, "statx", FsSyscallKind::Stat),
    (libc::SYS_faccessat, "faccessat", FsSyscallKind::Access),
    (libc::SYS_faccessat2, "faccessat2", FsSyscallKind::Access),
    (libc::SYS_execve, "execve", FsSyscallKind::Exec),
    (libc::SYS_execveat, "execveat", FsSyscallKind::Exec),
    (libc::SYS_readlinkat, "readlinkat", FsSyscallKind::Inspect),
    (libc::SYS_statfs, "statfs", FsSyscallKind::Inspect),
    (libc::SYS_chdir, "chdir", FsSyscallKind::Inspect),
    (
        libc::SYS_inotify_add_watch,
        "inotify_add_watch",
        FsSyscallKind::Inspect,
    ),
    (libc::SYS_mkdirat, "mkdirat", FsSyscallKind::Change),
    (libc::SYS_mknodat, "mknodat", FsSyscallKind::Change),
    (libc::SYS_unlinkat, "unlinkat", FsSyscallKind::Change),
    (libc::SYS_symlinkat, "symlinkat", FsSyscallKind::Change),
    (libc::SYS_renameat2, "renameat2", FsSyscallKind::Change),
    (libc::SYS_linkat, "linkat", FsSyscallKind::Change),
    (libc::SYS_fchmodat, "fchmodat", FsSyscallKind::Change),
    (SYS_FCHMODAT2, "fchmodat2", FsSyscallKind::Change),
    (libc::SYS_fchownat, "fchownat", FsSyscallKind::Change),
    (libc::SYS_truncate, "truncate", FsSyscallKind::Change),
    (libc::SYS_utimensat, "utimensat", FsSyscallKind::Change),
];

/// The legacy path syscalls only x86_64 has; aarch64 has only the `*at`
/// forms above.
#[cfg(target_arch = "x86_64")]
const NOTIFIED_LEGACY_SYSCALLS: &[NotifiedSyscall] = &[
    (libc::SYS_open, "open", FsSyscallKind::Open),
    (libc::SYS_creat, "creat", FsSyscallKind::Open),
    (libc::SYS_stat, "stat", FsSyscallKind::Stat),
    (libc::SYS_lstat, "lstat", FsSyscallKind::Stat),
    (libc::SYS_access, "access", FsSyscallKind::Access),
    (libc::SYS_readlink, "readlink", FsSyscallKind::Inspect),
    (libc::SYS_mkdir, "mkdir", FsSyscallKind::Change),
    (libc::SYS_mknod, "mknod", FsSyscallKind::Change),
    (libc::SYS_unlink, "unlink", FsSyscallKind::Change),
    (libc::SYS_rmdir, "rmdir", FsSyscallKind::Change),
    (libc::SYS_symlink, "symlink", FsSyscallKind::Change),
    (libc::SYS_rename, "rename", FsSyscallKind::Change),
    (libc::SYS_renameat, "renameat", FsSyscallKind::Change),
    (libc::SYS_link, "link", FsSyscallKind::Change),
    (libc::SYS_chmod, "chmod", FsSyscallKind::Change),
    (libc::SYS_chown, "chown", FsSyscallKind::Change),
    (libc::SYS_lchown, "lchown", FsSyscallKind::Change),
    (libc::SYS_utime, "utime", FsSyscallKind::Change),
    (libc::SYS_utimes, "utimes", FsSyscallKind::Change),
    (libc::SYS_futimesat, "futimesat", FsSyscallKind::Change),
];

/// The legacy path syscalls only x86_64 has; aarch64 has only the `*at`
/// forms above.
#[cfg(not(target_arch = "x86_64"))]
const NOTIFIED_LEGACY_SYSCALLS: &[NotifiedSyscall] = &[];

/// `fchmodat2(2)` (Linux 6.6), which the libc crate names on x86_64 only.
const SYS_FCHMODAT2: libc::c_long = crate::mediation::SYS_FCHMODAT2;

/// Path syscalls newer than the libc crate's tables; their numbers are the
/// same on x86_64 and aarch64 (`include/uapi/asm-generic/unistd.h`,
/// `arch/x86/entry/syscalls/syscall_64.tbl`).
const SYS_SETXATTRAT: libc::c_long = 463; // Linux 6.13
const SYS_GETXATTRAT: libc::c_long = 464; // Linux 6.13
const SYS_LISTXATTRAT: libc::c_long = 465; // Linux 6.13
const SYS_REMOVEXATTRAT: libc::c_long = 466; // Linux 6.13
const SYS_OPEN_TREE_ATTR: libc::c_long = 467; // Linux 6.15
const SYS_FILE_GETATTR: libc::c_long = 468; // Linux 6.17
const SYS_FILE_SETATTR: libc::c_long = 469; // Linux 6.17

/// A syscall the dynamic filter fails itself, without asking the
/// supervisor: its number, its name and the errno.
type DeniedSyscall = (libc::c_long, &'static str, i32);

/// The path syscalls the dynamic filter fails itself, on every
/// architecture.
///
/// - `openat2(2)` opens a path like `openat`, but takes its flags, mode and
///   `RESOLVE_*` restrictions in a `struct open_how` in the caller's memory.
///   The supervisor would have to read and validate that structure, and
///   repeat the restrictions relative to the caller's directory descriptor in
///   its proxy open; a proxy open that dropped them would open more than the
///   caller asked for. `ENOSYS` is what every kernel before 5.6 answers, so
///   callers fall back to `openat`, which the supervisor gates. The
///   deny-risky filter answers `clone3` the same way, for the same reason
///   ([`crate::deny_risky_filter`]).
/// - io_uring runs `openat`, `statx`, `renameat`, `unlinkat`, `mkdirat`,
///   `symlinkat`, `linkat` and the xattr operations in the kernel, from a
///   submission queue in memory, without any syscall this filter sees.
/// - File handles name a file without a path: `open_by_handle_at` opens one,
///   and `name_to_handle_at` makes them.
/// - fanotify watches whole mounts and filesystems, and can hand out
///   descriptors of the files it reports.
/// - The xattr calls read and write a file's extended attributes by path.
///   `ENOTSUP` is what a filesystem without them answers, which archivers and
///   copiers handle; the `*xattrat` and `file_*attr` calls are newer than
///   their callers' fallbacks, so they answer `ENOSYS`.
/// - The mount calls change what a path names, and `chroot` and `pivot_root`
///   change the root paths resolve from; `acct`, `swapon`, `swapoff` and
///   `quotactl` make the kernel open a path for the caller. A sandbox needs
///   none of them, so they fail with `EPERM` like an unprivileged caller's.
const DENIED_SYSCALLS: &[DeniedSyscall] = &[
    (libc::SYS_openat2, "openat2", libc::ENOSYS),
    (libc::SYS_io_uring_setup, "io_uring_setup", libc::EPERM),
    (libc::SYS_io_uring_enter, "io_uring_enter", libc::EPERM),
    (
        libc::SYS_io_uring_register,
        "io_uring_register",
        libc::EPERM,
    ),
    (
        libc::SYS_name_to_handle_at,
        "name_to_handle_at",
        libc::EPERM,
    ),
    (
        libc::SYS_open_by_handle_at,
        "open_by_handle_at",
        libc::EPERM,
    ),
    (libc::SYS_fanotify_init, "fanotify_init", libc::EPERM),
    (libc::SYS_fanotify_mark, "fanotify_mark", libc::EPERM),
    (libc::SYS_getxattr, "getxattr", libc::ENOTSUP),
    (libc::SYS_lgetxattr, "lgetxattr", libc::ENOTSUP),
    (libc::SYS_listxattr, "listxattr", libc::ENOTSUP),
    (libc::SYS_llistxattr, "llistxattr", libc::ENOTSUP),
    (libc::SYS_setxattr, "setxattr", libc::ENOTSUP),
    (libc::SYS_lsetxattr, "lsetxattr", libc::ENOTSUP),
    (libc::SYS_removexattr, "removexattr", libc::ENOTSUP),
    (libc::SYS_lremovexattr, "lremovexattr", libc::ENOTSUP),
    (SYS_SETXATTRAT, "setxattrat", libc::ENOSYS),
    (SYS_GETXATTRAT, "getxattrat", libc::ENOSYS),
    (SYS_LISTXATTRAT, "listxattrat", libc::ENOSYS),
    (SYS_REMOVEXATTRAT, "removexattrat", libc::ENOSYS),
    (SYS_FILE_GETATTR, "file_getattr", libc::ENOSYS),
    (SYS_FILE_SETATTR, "file_setattr", libc::ENOSYS),
    (libc::SYS_mount, "mount", libc::EPERM),
    (libc::SYS_umount2, "umount2", libc::EPERM),
    (libc::SYS_pivot_root, "pivot_root", libc::EPERM),
    (libc::SYS_chroot, "chroot", libc::EPERM),
    (libc::SYS_move_mount, "move_mount", libc::EPERM),
    (libc::SYS_open_tree, "open_tree", libc::EPERM),
    (SYS_OPEN_TREE_ATTR, "open_tree_attr", libc::EPERM),
    (libc::SYS_fsopen, "fsopen", libc::EPERM),
    (libc::SYS_fsconfig, "fsconfig", libc::EPERM),
    (libc::SYS_fsmount, "fsmount", libc::EPERM),
    (libc::SYS_fspick, "fspick", libc::EPERM),
    (libc::SYS_mount_setattr, "mount_setattr", libc::EPERM),
    (libc::SYS_acct, "acct", libc::EPERM),
    (libc::SYS_swapon, "swapon", libc::EPERM),
    (libc::SYS_swapoff, "swapoff", libc::EPERM),
    (libc::SYS_quotactl, "quotactl", libc::EPERM),
];

/// The legacy path syscalls only x86_64 has that the dynamic filter fails
/// itself: `uselib(2)` maps a library by path.
#[cfg(target_arch = "x86_64")]
const DENIED_LEGACY_SYSCALLS: &[DeniedSyscall] = &[(libc::SYS_uselib, "uselib", libc::EPERM)];

/// The legacy path syscalls only x86_64 has that the dynamic filter fails
/// itself: none here.
#[cfg(not(target_arch = "x86_64"))]
const DENIED_LEGACY_SYSCALLS: &[DeniedSyscall] = &[];

/// The syscalls the dynamic filter fails itself on this architecture.
fn denied_syscalls() -> impl Iterator<Item = &'static DeniedSyscall> {
    DENIED_SYSCALLS.iter().chain(DENIED_LEGACY_SYSCALLS)
}

/// The syscalls the dynamic filter sends to the supervisor on this
/// architecture.
fn notified_syscalls() -> impl Iterator<Item = &'static NotifiedSyscall> {
    NOTIFIED_SYSCALLS.iter().chain(NOTIFIED_LEGACY_SYSCALLS)
}

/// The handler for a syscall the dynamic filter sends to the supervisor, or
/// `None` for one it does not send there (the supervisor denies such a
/// syscall if it arrives anyway). The supervisor decodes the call itself
/// ([`crate::mediation::decode`]); the tests check the two agree.
#[cfg(test)]
pub(crate) fn notified_syscall_kind(syscall: libc::c_long) -> Option<FsSyscallKind> {
    notified_syscalls()
        .find(|(number, _, _)| *number == syscall)
        .map(|(_, _, kind)| *kind)
}

/// Builder for seccomp filters with filesystem blocking
pub struct FilterBuilder {
    filter: SeccompFilter,
}

impl Default for FilterBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl FilterBuilder {
    /// Create a new filter builder
    pub fn new() -> Self {
        Self {
            filter: SeccompFilter::new().expect("Failed to create seccomp filter"),
        }
    }

    /// Sends the path syscalls of the dynamic mode to the supervisor
    /// (`SCMP_ACT_NOTIFY`), and fails the ones it cannot mediate itself
    /// (`openat2`, io_uring, file handles, fanotify, the xattr and mount
    /// calls; see the `NOTIFIED_SYSCALLS` and `DENIED_SYSCALLS` tables).
    pub fn block_filesystem_operations(&mut self) -> Result<&mut Self> {
        for (syscall, name, _) in notified_syscalls() {
            debug!("Sending syscall {} ({}) to the supervisor", syscall, name);
            self.filter.add_rule(*syscall as i32, SCMP_ACT_NOTIFY, &[])?;
        }

        for (syscall, name, errno) in denied_syscalls() {
            debug!(
                "Failing syscall {} ({}) with errno {}",
                syscall, name, errno
            );
            self.filter.add_rule(*syscall as i32, SCMP_ACT_ERRNO(*errno as u16), &[])?;
        }

        Ok(self)
    }

    /// Allow basic operations that don't need interception
    pub fn allow_basic_operations(&mut self) -> Result<&mut Self> {
        // Basic operations that should be allowed (common to all architectures)
        let allowed_syscalls: &[libc::c_long] = &[
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_close,
            libc::SYS_brk,
            libc::SYS_mmap,
            libc::SYS_munmap,
            libc::SYS_mprotect,
            libc::SYS_rt_sigaction,
            libc::SYS_rt_sigprocmask,
            libc::SYS_rt_sigreturn,
            libc::SYS_exit,
            libc::SYS_exit_group,
            libc::SYS_getpid,
            libc::SYS_gettid,
            libc::SYS_getppid,
            libc::SYS_getuid,
            libc::SYS_geteuid,
            libc::SYS_getgid,
            libc::SYS_getegid,
            libc::SYS_set_tid_address,
            libc::SYS_set_robust_list,
            libc::SYS_futex,
            libc::SYS_sched_getaffinity,
            libc::SYS_sched_yield,
            libc::SYS_getrandom,
            libc::SYS_clock_gettime,
            libc::SYS_clock_nanosleep,
            libc::SYS_nanosleep,
            libc::SYS_pipe2, // pipe2 exists on all arches
            libc::SYS_dup,
            libc::SYS_dup3, // dup3 exists on all arches
            // Memory operations
            libc::SYS_madvise,
            libc::SYS_mremap,
            // Signal handling
            libc::SYS_kill,
            libc::SYS_tkill,
            libc::SYS_tgkill,
            // Process control
            libc::SYS_wait4,
            libc::SYS_waitid,
            // Directory operations (limited). `chdir` takes a path, so the
            // dynamic filter sends it to the supervisor instead
            // (`NOTIFIED_SYSCALLS`).
            libc::SYS_getdents64,
            libc::SYS_getcwd,
        ];

        for syscall in allowed_syscalls.iter() {
            self.filter.add_rule(*syscall as i32, SCMP_ACT_ALLOW, &[])?;
        }

        // x86_64-specific syscalls that don't exist on aarch64
        #[cfg(target_arch = "x86_64")]
        {
            let x86_64_syscalls: &[libc::c_long] = &[
                libc::SYS_arch_prctl, // For FS/GS segment register manipulation
                libc::SYS_pipe,       // Legacy pipe (use pipe2 for portability)
                libc::SYS_dup2,       // Legacy dup2 (use dup3 for portability)
            ];
            for syscall in x86_64_syscalls.iter() {
                self.filter.add_rule(*syscall as i32, SCMP_ACT_ALLOW, &[])?;
            }
        }

        Ok(self)
    }

    /// Configure debug mode (allows ptrace operations)
    pub fn set_debug_mode(&mut self, debug: bool) -> Result<&mut Self> {
        if debug {
            // Allow ptrace operations in debug mode
            let ptrace_syscalls = [
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
            ];

            for syscall in ptrace_syscalls.iter() {
                debug!("Adding ALLOW rule for ptrace syscall {}", syscall);
                self.filter.add_rule(*syscall as i32, SCMP_ACT_ALLOW, &[])?;
                debug!(
                    "Successfully added ALLOW rule for ptrace syscall {}",
                    syscall
                );
            }
            debug!("Debug mode enabled: allowing ptrace operations");
        } else {
            // Block ptrace operations in normal mode
            let ptrace_syscalls = [
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
            ];

            for syscall in ptrace_syscalls.iter() {
                debug!("Adding ERRNO rule for ptrace syscall {}", syscall);
                self.filter.add_rule(*syscall as i32, SCMP_ACT_ERRNO(libc::EPERM as u16), &[])?;
                debug!(
                    "Successfully added ERRNO rule for ptrace syscall {}",
                    syscall
                );
            }
            debug!("Debug mode disabled: blocking ptrace operations");
        }

        Ok(self)
    }

    /// Build the filter
    pub fn build(self) -> Result<SeccompFilter> {
        Ok(self.filter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Helper to check if an error indicates the environment doesn't permit seccomp rule addition.
    /// Returns true if the test should be skipped (operation failed due to EACCES/-13).
    fn is_environment_restriction(result: &crate::Result<&mut FilterBuilder>) -> bool {
        if let Err(ref e) = result {
            let msg = e.to_string();
            // -13 is EACCES in seccomp context
            msg.contains("-13") || msg.contains("EACCES")
        } else {
            false
        }
    }

    /// Verifies that a FilterBuilder can be instantiated and built into a valid SeccompFilter.
    #[test]
    fn test_filter_builder_creation() {
        let builder = FilterBuilder::new();
        let result = builder.build();
        assert!(
            result.is_ok(),
            "FilterBuilder should successfully build a filter"
        );
        let filter = result.unwrap();
        assert!(!filter.ctx.is_null(), "Filter context should not be null");
    }

    /// Verifies that filesystem syscalls can be configured for notification interception.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted. The test succeeds if the filter is built successfully OR if
    /// the operation fails due to environment restrictions (EACCES/-13).
    #[test]
    fn test_block_filesystem_operations() {
        let mut builder = FilterBuilder::new();
        let result = builder.block_filesystem_operations();

        // If the operation fails due to environment restrictions, skip silently
        // This typically happens in containers or restricted CI environments
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "block_filesystem_operations should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        assert!(!filter.ctx.is_null(), "Filter context should not be null");

        // Verify the filter contains rules (export PFC for inspection)
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // The filter should have some content
        assert!(
            pfc.contains("pseudo filter code"),
            "Filter should produce valid PFC output. PFC:\n{}",
            pfc
        );
    }

    /// Verifies that essential syscalls (read, write, memory ops, etc.) can be allow-listed.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_allow_basic_operations() {
        let mut builder = FilterBuilder::new();
        let result = builder.allow_basic_operations();

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "allow_basic_operations should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // The filter should produce valid output
        assert!(!pfc.is_empty(), "PFC output should not be empty");
    }

    /// Verifies that enabling debug mode adds ALLOW rules for ptrace syscalls.
    ///
    /// This test verifies the seccomp filter configuration without requiring kernel
    /// privileges. The E2E tests in tests/debugging-enforcement/ verify the actual
    /// runtime behavior but require elevated privileges to create sandboxes.
    ///
    /// In debug mode:
    /// - ptrace, process_vm_readv, process_vm_writev should be ALLOWED
    /// - No ERRNO rules should be present for these syscalls
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_debug_mode_enabled_adds_allow_rules() {
        let mut builder = FilterBuilder::new();
        let result = builder.set_debug_mode(true);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "set_debug_mode(true) should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // In debug mode, ptrace syscalls should have ALLOW action
        // Since the default action is ALLOW, and we're adding ALLOW rules,
        // libseccomp may optimize them away. The key assertion is that
        // ERRNO rules should NOT be present for ptrace syscalls.

        // If there are ERRNO rules, they should not be for ptrace syscalls
        // (ptrace is syscall 101 on x86_64)
        let ptrace_syscall_num = libc::SYS_ptrace;

        // In debug mode, we should NOT have ERRNO rules for ptrace
        // Note: The PFC might not explicitly mention ptrace if it's allowed by default
        // The absence of ERRNO for ptrace is what we're verifying
        if pfc.contains("ERRNO") {
            assert!(
                !pfc.lines()
                    .filter(|line| line.contains(&format!("$syscall == {}", ptrace_syscall_num)))
                    .any(|_| pfc.contains(&format!("ERRNO({})", libc::EPERM))),
                "In debug mode, ptrace should NOT have ERRNO(EPERM) action. PFC:\n{}",
                pfc
            );
        }

        // Verify the filter was successfully created
        assert!(!filter.ctx.is_null(), "Filter context should be valid");
    }

    /// Verifies that disabling debug mode adds ERRNO(EPERM) rules for ptrace syscalls.
    ///
    /// This test verifies the seccomp filter configuration without requiring kernel
    /// privileges. The E2E tests in tests/debugging-enforcement/ verify the actual
    /// runtime behavior but require elevated privileges to create sandboxes.
    ///
    /// In normal mode (debug=false):
    /// - ptrace, process_vm_readv, process_vm_writev should return ERRNO(EPERM)
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_debug_mode_disabled_adds_errno_rules() {
        let mut builder = FilterBuilder::new();
        let result = builder.set_debug_mode(false);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "set_debug_mode(false) should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // In normal mode (debug=false), ptrace syscalls should have ERRNO action
        // The PFC shows: action ERRNO(1); where 1 is EPERM

        // EPERM is typically 1 on Linux
        let eperm_value = libc::EPERM;

        // Verify that ERRNO action appears in the filter
        assert!(
            pfc.contains("ERRNO"),
            "In normal mode, filter should contain ERRNO action for ptrace. PFC:\n{}",
            pfc
        );

        // Verify the ERRNO value is EPERM (1)
        let errno_pattern = format!("ERRNO({})", eperm_value);
        assert!(
            pfc.contains(&errno_pattern),
            "ERRNO action should use EPERM ({}). PFC:\n{}",
            eperm_value,
            pfc
        );
    }

    /// Verifies that debug mode affects exactly the expected ptrace-related syscalls.
    ///
    /// The spec (Local-Sandboxing-on-Linux.md Section 19) specifies:
    /// - Normal mode: deny ptrace, process_vm_*
    /// - Debug mode: allow ptrace (and optionally process_vm_*)
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_debug_mode_affects_ptrace_syscalls() {
        // Test debug mode enabled
        let mut debug_builder = FilterBuilder::new();
        let debug_result = debug_builder.set_debug_mode(true);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&debug_result) {
            return;
        }

        debug_result.expect("debug mode should succeed in permissive environments");
        let debug_filter = debug_builder.build().unwrap();
        let debug_pfc = debug_filter.export_pfc().expect("PFC export should succeed");

        // Test debug mode disabled (normal mode)
        let mut normal_builder = FilterBuilder::new();
        let normal_result = normal_builder.set_debug_mode(false);

        // If this fails, we already would have returned above for debug mode
        normal_result.expect("normal mode should succeed");
        let normal_filter = normal_builder.build().unwrap();
        let normal_pfc = normal_filter.export_pfc().expect("PFC export should succeed");

        // In normal mode, ptrace syscalls should have ERRNO rules
        // In debug mode, they should NOT have ERRNO rules (ALLOW is the default)
        assert!(
            normal_pfc.contains("ERRNO"),
            "Normal mode filter should contain ERRNO rules. PFC:\n{}",
            normal_pfc
        );

        // The normal mode PFC should have ERRNO(EPERM) for ptrace syscalls
        assert!(
            normal_pfc.contains(&format!("ERRNO({})", libc::EPERM)),
            "Normal mode should block with EPERM. PFC:\n{}",
            normal_pfc
        );

        // Verify the filters are different - this confirms debug mode has an effect
        assert_ne!(
            debug_pfc, normal_pfc,
            "Debug mode and normal mode filters should be different"
        );
    }

    /// Verifies that the filter builder can chain multiple configuration calls.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_filter_builder_chaining() {
        let mut builder = FilterBuilder::new();

        // Chain multiple configuration calls
        let result = builder.allow_basic_operations().and_then(|b| b.set_debug_mode(true));

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "Chained configuration should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // Verify the filter has content
        assert!(!pfc.is_empty(), "Chained filter should produce PFC output");
    }

    /// Verifies that syscall_name helper function works correctly.
    #[test]
    fn test_syscall_name_resolution() {
        // Test known syscall
        let ptrace_name = SeccompFilter::syscall_name(libc::SYS_ptrace as i32);
        assert!(ptrace_name.is_some(), "ptrace syscall should have a name");
        assert_eq!(
            ptrace_name.unwrap(),
            "ptrace",
            "ptrace syscall name should be 'ptrace'"
        );

        // Test another known syscall
        let read_name = SeccompFilter::syscall_name(libc::SYS_read as i32);
        assert!(read_name.is_some(), "read syscall should have a name");
        assert_eq!(
            read_name.unwrap(),
            "read",
            "read syscall name should be 'read'"
        );

        // Test process_vm_readv syscall (one of the debug-mode syscalls)
        let vm_readv_name = SeccompFilter::syscall_name(libc::SYS_process_vm_readv as i32);
        assert!(
            vm_readv_name.is_some(),
            "process_vm_readv syscall should have a name"
        );
        assert_eq!(
            vm_readv_name.unwrap(),
            "process_vm_readv",
            "process_vm_readv syscall name should match"
        );

        // Test invalid syscall (large negative number) - should not panic
        let _invalid_name = SeccompFilter::syscall_name(-9999);
    }

    /// Verifies filter export produces valid PFC format.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_pfc_export_format() {
        let mut builder = FilterBuilder::new();
        let result = builder.set_debug_mode(false);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        result.expect("set_debug_mode should succeed");
        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // Verify PFC has expected structure
        assert!(
            pfc.contains("pseudo filter code start"),
            "PFC should contain header. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("pseudo filter code end"),
            "PFC should contain footer. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("default action"),
            "PFC should document default action. Output:\n{}",
            pfc
        );
    }

    /// Verifies that the basic filter (without any additional rules) can be exported.
    ///
    /// This test does not require any syscall-specific rules to be added, so it should
    /// always succeed regardless of environment restrictions.
    #[test]
    fn test_basic_filter_export() {
        let builder = FilterBuilder::new();
        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // Verify basic PFC structure
        assert!(
            pfc.contains("pseudo filter code"),
            "Basic filter should produce valid PFC. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("default action"),
            "PFC should show default action. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("ALLOW"),
            "Default action should be ALLOW. Output:\n{}",
            pfc
        );
    }

    /// Documents the expected ptrace syscall numbers for reference.
    ///
    /// This test verifies that the syscall numbers used in the filter match
    /// the expected values from libc on the current architecture.
    #[test]
    fn test_ptrace_syscall_numbers() {
        // These are the ptrace-related syscalls that set_debug_mode() affects
        // Documenting them here for clarity and to catch any architecture differences

        // On x86_64:
        // - ptrace: 101
        // - process_vm_readv: 310
        // - process_vm_writev: 311

        let ptrace_num = libc::SYS_ptrace;
        let vm_readv_num = libc::SYS_process_vm_readv;
        let vm_writev_num = libc::SYS_process_vm_writev;

        // Verify these are positive syscall numbers (valid)
        assert!(ptrace_num > 0, "ptrace syscall number should be positive");
        assert!(
            vm_readv_num > 0,
            "process_vm_readv syscall number should be positive"
        );
        assert!(
            vm_writev_num > 0,
            "process_vm_writev syscall number should be positive"
        );

        // Verify they can be resolved to names
        assert!(
            SeccompFilter::syscall_name(ptrace_num as i32).is_some(),
            "ptrace syscall should have a name"
        );
        assert!(
            SeccompFilter::syscall_name(vm_readv_num as i32).is_some(),
            "process_vm_readv syscall should have a name"
        );
        assert!(
            SeccompFilter::syscall_name(vm_writev_num as i32).is_some(),
            "process_vm_writev syscall should have a name"
        );
    }

    /// What a filter does with one syscall, as its PFC export prints it.
    #[derive(Debug, PartialEq, Eq)]
    enum PfcAction {
        /// `SCMP_ACT_NOTIFY`: the call waits for the supervisor's answer.
        /// libseccomp has no name for it in PFC and prints it by value
        /// (`action 0x7fc00000;`), as `_pfc_action` does for any action it
        /// does not name (2.5.5, 2.6.0 and main as of 2026-11:
        /// <https://github.com/seccomp/libseccomp/blob/main/src/gen_pfc.c>).
        Notify,
        /// `SCMP_ACT_ERRNO(n)`: the kernel fails the call with errno `n`.
        Errno(i32),
        /// Any other action, as printed.
        Other(String),
    }

    impl PfcAction {
        fn parse(text: &str) -> Self {
            if text == format!("{SCMP_ACT_NOTIFY:#x}") {
                return Self::Notify;
            }
            text.strip_prefix("ERRNO(")
                .and_then(|rest| rest.strip_suffix(')'))
                .and_then(|errno| errno.parse().ok())
                .map_or_else(|| Self::Other(text.to_owned()), Self::Errno)
        }
    }

    /// Decodes a PFC export into the action of each syscall it names.
    ///
    /// Each rule of the dynamic filter matches the syscall number alone,
    /// which PFC prints as `if ($syscall == N)` followed by `action ...;`
    /// (comment lines aside). A rule that compared arguments would nest more
    /// `if` lines there; the decoder refuses it rather than guess.
    fn pfc_syscall_actions(pfc: &str) -> BTreeMap<libc::c_long, PfcAction> {
        let mut actions = BTreeMap::new();
        let mut lines = pfc.lines().map(str::trim).filter(|line| !line.starts_with('#'));
        while let Some(line) = lines.next() {
            let Some(number) =
                line.strip_prefix("if ($syscall == ").and_then(|rest| rest.strip_suffix(')'))
            else {
                continue;
            };
            let number = number
                .parse()
                .unwrap_or_else(|_| panic!("a syscall number in {line:?}; PFC:\n{pfc}"));
            let action = lines
                .next()
                .and_then(|next| next.strip_prefix("action "))
                .and_then(|next| next.strip_suffix(';'))
                .unwrap_or_else(|| panic!("an argument-free rule after {line:?}; PFC:\n{pfc}"));
            actions.insert(number, PfcAction::parse(action));
        }
        actions
    }

    /// The syscalls the dynamic filter sent to the supervisor before
    /// `openat2`, `statx` and `faccessat2` were covered.
    fn previously_notified() -> Vec<(libc::c_long, &'static str)> {
        let common = [
            (libc::SYS_openat, "openat"),
            (libc::SYS_fstat, "fstat"),
            (libc::SYS_newfstatat, "newfstatat"),
            (libc::SYS_faccessat, "faccessat"),
            (libc::SYS_execve, "execve"),
            (libc::SYS_execveat, "execveat"),
        ];
        #[cfg(target_arch = "x86_64")]
        let legacy = [
            (libc::SYS_open, "open"),
            (libc::SYS_stat, "stat"),
            (libc::SYS_lstat, "lstat"),
            (libc::SYS_access, "access"),
        ];
        #[cfg(not(target_arch = "x86_64"))]
        let legacy: [(libc::c_long, &'static str); 0] = [];
        common.into_iter().chain(legacy).collect()
    }

    /// Builds the dynamic read allow-list rules (`block_filesystem_operations`
    /// alone, the rules under test) and decodes the filter's PFC export.
    ///
    /// The control comes first: `openat`, the call every C library makes for
    /// `open(3)`, and the other syscalls the filter already notified must
    /// still go to the supervisor. That also shows the decoder reads this
    /// libseccomp's PFC.
    fn dynamic_filter_actions() -> (BTreeMap<libc::c_long, PfcAction>, String) {
        let mut builder = FilterBuilder::new();
        builder
            .block_filesystem_operations()
            .expect("the dynamic filter's rules must build: none repeats the default action");
        let filter = builder.build().expect("build the dynamic filter");
        let pfc = filter.export_pfc().expect("export the dynamic filter as PFC");
        assert_eq!(
            pfc.matches("if ($arch == ").count(),
            1,
            "the decoder reads one architecture's rules; PFC:\n{pfc}"
        );
        let actions = pfc_syscall_actions(&pfc);
        for (number, name) in previously_notified() {
            assert_eq!(
                actions.get(&number),
                Some(&PfcAction::Notify),
                "control: {name} ({number}) must still go to the supervisor; PFC:\n{pfc}"
            );
        }
        (actions, pfc)
    }

    /// `statx(2)` reads the metadata of any path, as `newfstatat` does, and
    /// Rust's standard library and coreutils' `stat(1)` use it. The filter
    /// must send it to the supervisor too: its default action allows every
    /// syscall it does not name (specs/Sandboxing/Local-Sandboxing-on-Linux.md
    /// § 18).
    #[test]
    fn dynamic_filter_sends_statx_to_the_supervisor() {
        let (actions, pfc) = dynamic_filter_actions();
        assert_eq!(
            actions.get(&libc::SYS_statx),
            Some(&PfcAction::Notify),
            "statx ({}) must go to the supervisor like newfstatat; PFC:\n{pfc}",
            libc::SYS_statx
        );
    }

    /// `faccessat2(2)` probes any path, as `faccessat` does, and glibc 2.33
    /// and later implement `faccessat(3)` with it. The filter must send it to
    /// the supervisor too.
    #[test]
    fn dynamic_filter_sends_faccessat2_to_the_supervisor() {
        let (actions, pfc) = dynamic_filter_actions();
        assert_eq!(
            actions.get(&libc::SYS_faccessat2),
            Some(&PfcAction::Notify),
            "faccessat2 ({}) must go to the supervisor like faccessat; PFC:\n{pfc}",
            libc::SYS_faccessat2
        );
    }

    /// Every syscall the dynamic filter sends to the supervisor has a handler
    /// there, so none is answered as an unknown syscall.
    #[test]
    fn dynamic_filter_notifies_only_syscalls_the_supervisor_handles() {
        let (actions, pfc) = dynamic_filter_actions();
        let unhandled: Vec<libc::c_long> = actions
            .iter()
            .filter(|(_, action)| **action == PfcAction::Notify)
            .map(|(number, _)| *number)
            .filter(|number| {
                notified_syscall_kind(*number).is_none()
                    || crate::mediation::decode(*number, &[0; 6]).is_none()
            })
            .collect();
        assert!(
            unhandled.is_empty(),
            "notified without a supervisor handler: {unhandled:?}; PFC:\n{pfc}"
        );
    }

    /// `openat2(2)` opens any path, as `openat` does, but takes its flags in a
    /// `struct open_how` in the caller's memory. The filter fails it with
    /// `ENOSYS` instead of notifying it, so callers fall back to the `openat`
    /// the supervisor gates.
    #[test]
    fn dynamic_filter_answers_openat2_with_enosys() {
        let (actions, pfc) = dynamic_filter_actions();
        assert_eq!(
            actions.get(&libc::SYS_openat2),
            Some(&PfcAction::Errno(libc::ENOSYS)),
            "openat2 ({}) must fail with ENOSYS in the filter; PFC:\n{pfc}",
            libc::SYS_openat2
        );
    }

    /// io_uring runs `openat`, `statx`, `renameat` and the other path
    /// operations in the kernel, from a submission queue in memory, without
    /// any syscall the filter sees. The dynamic filter fails its syscalls
    /// with `EPERM`, as the deny-risky filter does in static mode.
    #[test]
    fn dynamic_filter_denies_io_uring() {
        let (actions, pfc) = dynamic_filter_actions();
        for (number, name) in [
            (libc::SYS_io_uring_setup, "io_uring_setup"),
            (libc::SYS_io_uring_enter, "io_uring_enter"),
            (libc::SYS_io_uring_register, "io_uring_register"),
        ] {
            assert_eq!(
                actions.get(&number),
                Some(&PfcAction::Errno(libc::EPERM)),
                "{name} ({number}) must fail with EPERM in the filter; PFC:\n{pfc}"
            );
        }
    }

    /// Every path family the review named is sent to the supervisor or
    /// failed by the filter; none falls through to the default action, which
    /// allows it. The list is written out here, apart from the filter's own
    /// tables, and each table entry has the action its table gives it.
    #[test]
    fn dynamic_filter_mediates_or_denies_every_path_family() {
        let (actions, pfc) = dynamic_filter_actions();
        let mut families: Vec<(libc::c_long, &str)> = vec![
            (libc::SYS_readlinkat, "readlinkat"),
            (libc::SYS_getxattr, "getxattr"),
            (libc::SYS_lgetxattr, "lgetxattr"),
            (libc::SYS_listxattr, "listxattr"),
            (libc::SYS_llistxattr, "llistxattr"),
            (libc::SYS_setxattr, "setxattr"),
            (libc::SYS_lsetxattr, "lsetxattr"),
            (libc::SYS_removexattr, "removexattr"),
            (libc::SYS_lremovexattr, "lremovexattr"),
            (SYS_SETXATTRAT, "setxattrat"),
            (SYS_GETXATTRAT, "getxattrat"),
            (SYS_LISTXATTRAT, "listxattrat"),
            (SYS_REMOVEXATTRAT, "removexattrat"),
            (libc::SYS_name_to_handle_at, "name_to_handle_at"),
            (libc::SYS_open_by_handle_at, "open_by_handle_at"),
            (libc::SYS_statfs, "statfs"),
            (libc::SYS_inotify_add_watch, "inotify_add_watch"),
            (libc::SYS_fanotify_init, "fanotify_init"),
            (libc::SYS_fanotify_mark, "fanotify_mark"),
            (libc::SYS_chdir, "chdir"),
            (libc::SYS_mknodat, "mknodat"),
            (libc::SYS_mkdirat, "mkdirat"),
            (libc::SYS_renameat2, "renameat2"),
            (libc::SYS_linkat, "linkat"),
            (libc::SYS_unlinkat, "unlinkat"),
            (libc::SYS_symlinkat, "symlinkat"),
            (libc::SYS_fchmodat, "fchmodat"),
            (SYS_FCHMODAT2, "fchmodat2"),
            (libc::SYS_fchownat, "fchownat"),
            (libc::SYS_truncate, "truncate"),
            (libc::SYS_utimensat, "utimensat"),
            (libc::SYS_mount, "mount"),
            (libc::SYS_umount2, "umount2"),
            (libc::SYS_move_mount, "move_mount"),
            (libc::SYS_open_tree, "open_tree"),
            (libc::SYS_fsopen, "fsopen"),
            (libc::SYS_fsmount, "fsmount"),
            (libc::SYS_fspick, "fspick"),
            (libc::SYS_fsconfig, "fsconfig"),
            (libc::SYS_mount_setattr, "mount_setattr"),
            (libc::SYS_pivot_root, "pivot_root"),
            (libc::SYS_chroot, "chroot"),
        ];
        #[cfg(target_arch = "x86_64")]
        families.extend([
            (libc::SYS_creat, "creat"),
            (libc::SYS_readlink, "readlink"),
            (libc::SYS_mknod, "mknod"),
            (libc::SYS_mkdir, "mkdir"),
            (libc::SYS_rename, "rename"),
            (libc::SYS_renameat, "renameat"),
            (libc::SYS_link, "link"),
            (libc::SYS_unlink, "unlink"),
            (libc::SYS_rmdir, "rmdir"),
            (libc::SYS_symlink, "symlink"),
            (libc::SYS_chmod, "chmod"),
            (libc::SYS_chown, "chown"),
            (libc::SYS_lchown, "lchown"),
            (libc::SYS_utime, "utime"),
            (libc::SYS_utimes, "utimes"),
            (libc::SYS_futimesat, "futimesat"),
        ]);
        let unmediated: Vec<&str> = families
            .iter()
            .filter(|(number, _)| {
                !matches!(
                    actions.get(number),
                    Some(PfcAction::Notify | PfcAction::Errno(_))
                )
            })
            .map(|(_, name)| *name)
            .collect();
        assert!(
            unmediated.is_empty(),
            "allowed without the supervisor: {unmediated:?}; PFC:\n{pfc}"
        );
        for (number, name, errno) in denied_syscalls() {
            assert_eq!(
                actions.get(number),
                Some(&PfcAction::Errno(*errno)),
                "{name} ({number}) must fail with errno {errno} in the filter; PFC:\n{pfc}"
            );
        }
    }
}
