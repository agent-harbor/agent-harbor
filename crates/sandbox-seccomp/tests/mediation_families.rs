// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every path system call family the dynamic filter used to let through
//! unseen is now mediated by the supervisor or denied by the filter.
//!
//! The filter allows every call it does not name, so a call that reaches a
//! path without passing the supervisor bypasses the dynamic mode's gate:
//! `creat` opens for writing, `readlink`, `statfs`, `chdir` and inotify probe
//! paths, the xattr calls read and write a file's attributes by path, file
//! handles open a file with no path at all, fanotify watches the filesystem,
//! the namespace calls (`mknod`, `mkdir`, `rename`, `link`, `unlink`,
//! `symlink`, `chmod`, `chown`, `truncate`, `utimensat`) change it, and
//! `mount` changes what a path names.
//!
//! The table names each call, how the dynamic mode treats it and the fixture
//! path it acts on:
//!
//! - `Gated`: the supervisor asks the policy, here a policy that denies
//!   everything, so the call fails with `EACCES`; the policy's first request
//!   is the one named.
//! - `Audited`: the supervisor records the call and lets the kernel run it
//!   (it reveals metadata only, like `stat`), so it succeeds.
//! - `Refused`: the supervisor fails it itself, without asking the policy:
//!   a device node the target may not create through the supervisor, whose
//!   credentials may allow it.
//! - `Denied`: the filter fails it with the errno named; the supervisor never
//!   sees it.
//!
//! The control runs the same calls on a fresh fixture without any filter:
//! every gated, audited or refused call succeeds there, and every denied
//! call fails with another errno (or succeeds), so no case passes without
//! the filter.
//! Without `CAP_SYS_ADMIN`, `CAP_DAC_READ_SEARCH` or `CAP_MKNOD` the kernel
//! itself fails some mount, file handle and device node calls with `EPERM`
//! before it looks at their arguments; such a case cannot tell the filter's
//! denial apart on that host, so the test notes it (the filter's unit tests
//! check those rules).
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

#[path = "support/supervised.rs"]
mod supervised;
mod support;

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use supervised::{
    Arg, CallResult, Exit, Fixture, Ran, Record, TestPolicy, Workload, args, at_fdcwd, describe, v,
};
use support::TestLog;

/// How the dynamic mode treats a call.
#[derive(Clone, Copy, Debug)]
enum Treatment {
    /// The filter fails the call with this errno.
    Denied(i32),
    /// The supervisor asks the policy for `operation` on the fixture path
    /// `name` first.
    Gated {
        operation: &'static str,
        name: &'static str,
    },
    /// The supervisor audits the call as `operation` on the fixture path
    /// `name` and lets it run.
    Audited {
        operation: &'static str,
        name: &'static str,
    },
    /// The supervisor fails the call with this errno without asking the
    /// policy.
    Refused(i32),
}

/// Builds a case's arguments in a workload for a fixture.
type Build = fn(&mut Workload, &Fixture) -> [Arg; 6];

/// One call of the table.
struct Case {
    family: &'static str,
    call: &'static str,
    nr: libc::c_long,
    build: Build,
    treatment: Treatment,
}

/// The fixture path `name` as a call argument.
fn p(workload: &mut Workload, fixture: &Fixture, name: &str) -> Arg {
    workload.path(&fixture.path(name))
}

/// The attribute name the xattr cases use.
fn xattr_name(workload: &mut Workload) -> Arg {
    workload.cstr(b"user.sandbox-seccomp")
}

/// `struct xattr_args` (Linux 6.13, <linux/xattr.h>): the value's address,
/// its size and flags, as the `*xattrat` calls take it.
fn xattr_args(workload: &mut Workload) -> Arg {
    let (value, _) = workload.out(16);
    let (args, _) = workload.out(16);
    let Arg::Value(address) = args else {
        unreachable!("out returns a value")
    };
    let Arg::Value(value) = value else {
        unreachable!("out returns a value")
    };
    // SAFETY: `args` points at 16 zeroed bytes of the shared region.
    unsafe {
        std::ptr::write_unaligned(address as *mut u64, value as u64);
        std::ptr::write_unaligned((address + 8) as *mut u32, 16);
    }
    Arg::Value(address)
}

/// The `*xattrat` system calls (Linux 6.13); the libc crate does not name
/// them yet. Their numbers are the same on x86_64 and aarch64
/// (`include/uapi/asm-generic/unistd.h`, `arch/x86/entry/syscalls/syscall_64.tbl`).
const SYS_SETXATTRAT: libc::c_long = 463;
/// `fchmodat2` (Linux 6.6), which the libc crate names on x86_64 only; the
/// same number on aarch64.
const SYS_FCHMODAT2: libc::c_long = 452;
const SYS_GETXATTRAT: libc::c_long = 464;
const SYS_LISTXATTRAT: libc::c_long = 465;
const SYS_REMOVEXATTRAT: libc::c_long = 466;

/// The table, on this architecture.
fn cases() -> Vec<Case> {
    use Treatment::{Audited, Denied, Gated, Refused};
    let mut cases = vec![
        Case {
            family: "readlink",
            call: "readlinkat",
            nr: libc::SYS_readlinkat,
            build: |w, f| {
                let (buffer, _) = w.out(64);
                args(&[at_fdcwd(), p(w, f, "link"), buffer, v(64)])
            },
            treatment: Audited {
                operation: "readlink",
                name: "link",
            },
        },
        Case {
            family: "xattr",
            call: "getxattr",
            nr: libc::SYS_getxattr,
            build: |w, f| {
                let (buffer, _) = w.out(64);
                args(&[p(w, f, "file"), xattr_name(w), buffer, v(64)])
            },
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "lgetxattr",
            nr: libc::SYS_lgetxattr,
            build: |w, f| {
                let (buffer, _) = w.out(64);
                args(&[p(w, f, "link"), xattr_name(w), buffer, v(64)])
            },
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "listxattr",
            nr: libc::SYS_listxattr,
            build: |w, f| {
                let (buffer, _) = w.out(256);
                args(&[p(w, f, "file"), buffer, v(256)])
            },
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "llistxattr",
            nr: libc::SYS_llistxattr,
            build: |w, f| {
                let (buffer, _) = w.out(256);
                args(&[p(w, f, "link"), buffer, v(256)])
            },
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "setxattr",
            nr: libc::SYS_setxattr,
            build: |w, f| {
                let value = w.cstr(b"value");
                args(&[p(w, f, "file"), xattr_name(w), value, v(5), v(0)])
            },
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "lsetxattr",
            nr: libc::SYS_lsetxattr,
            build: |w, f| {
                let value = w.cstr(b"value");
                args(&[p(w, f, "link"), xattr_name(w), value, v(5), v(0)])
            },
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "removexattr",
            nr: libc::SYS_removexattr,
            build: |w, f| args(&[p(w, f, "file"), xattr_name(w)]),
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "lremovexattr",
            nr: libc::SYS_lremovexattr,
            build: |w, f| args(&[p(w, f, "link"), xattr_name(w)]),
            treatment: Denied(libc::ENOTSUP),
        },
        Case {
            family: "xattr",
            call: "setxattrat",
            nr: SYS_SETXATTRAT,
            build: |w, f| {
                let xattr = xattr_args(w);
                args(&[
                    at_fdcwd(),
                    p(w, f, "file"),
                    v(0),
                    xattr_name(w),
                    xattr,
                    v(16),
                ])
            },
            treatment: Denied(libc::ENOSYS),
        },
        Case {
            family: "xattr",
            call: "getxattrat",
            nr: SYS_GETXATTRAT,
            build: |w, f| {
                let xattr = xattr_args(w);
                args(&[
                    at_fdcwd(),
                    p(w, f, "file"),
                    v(0),
                    xattr_name(w),
                    xattr,
                    v(16),
                ])
            },
            treatment: Denied(libc::ENOSYS),
        },
        Case {
            family: "xattr",
            call: "listxattrat",
            nr: SYS_LISTXATTRAT,
            build: |w, f| {
                let (buffer, _) = w.out(256);
                args(&[at_fdcwd(), p(w, f, "file"), v(0), buffer, v(256)])
            },
            treatment: Denied(libc::ENOSYS),
        },
        Case {
            family: "xattr",
            call: "removexattrat",
            nr: SYS_REMOVEXATTRAT,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "file"), v(0), xattr_name(w)]),
            treatment: Denied(libc::ENOSYS),
        },
        Case {
            family: "file handles",
            call: "name_to_handle_at",
            nr: libc::SYS_name_to_handle_at,
            // A `struct file_handle` with `handle_bytes` 0: the kernel
            // answers EOVERFLOW with the size it needs.
            build: |w, f| {
                let (handle, _) = w.out(128);
                let (mount_id, _) = w.out(8);
                args(&[at_fdcwd(), p(w, f, "file"), handle, mount_id, v(0)])
            },
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "file handles",
            call: "open_by_handle_at",
            nr: libc::SYS_open_by_handle_at,
            build: |w, _| {
                let (handle, _) = w.out(128);
                args(&[at_fdcwd(), handle, v(libc::O_RDONLY)])
            },
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "statfs",
            call: "statfs",
            nr: libc::SYS_statfs,
            build: |w, f| {
                let (buffer, _) = w.out(std::mem::size_of::<libc::statfs>());
                args(&[p(w, f, "file"), buffer])
            },
            treatment: Audited {
                operation: "statfs",
                name: "file",
            },
        },
        Case {
            family: "inotify",
            call: "inotify_add_watch",
            nr: libc::SYS_inotify_add_watch,
            build: |w, f| {
                let inotify =
                    w.before_filter(libc::SYS_inotify_init1, args(&[v(libc::IN_CLOEXEC)]));
                args(&[Arg::Result(inotify), p(w, f, "dir"), v(libc::IN_ALL_EVENTS)])
            },
            treatment: Audited {
                operation: "watch",
                name: "dir",
            },
        },
        Case {
            family: "fanotify",
            call: "fanotify_init",
            nr: libc::SYS_fanotify_init,
            build: |_, _| {
                args(&[
                    v(libc::FAN_CLASS_NOTIF | libc::FAN_CLOEXEC),
                    v(libc::O_RDONLY),
                ])
            },
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "fanotify",
            call: "fanotify_mark",
            nr: libc::SYS_fanotify_mark,
            build: |w, f| {
                args(&[
                    v(-1),
                    v(libc::FAN_MARK_ADD),
                    v(i64::try_from(libc::FAN_OPEN).expect("a mask")),
                    at_fdcwd(),
                    p(w, f, "file"),
                ])
            },
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "chdir",
            call: "chdir",
            nr: libc::SYS_chdir,
            build: |w, f| args(&[p(w, f, "dir")]),
            treatment: Audited {
                operation: "chdir",
                name: "dir",
            },
        },
        Case {
            family: "mknod",
            call: "mknodat",
            nr: libc::SYS_mknodat,
            build: |w, f| {
                args(&[
                    at_fdcwd(),
                    p(w, f, "mknodat-fifo"),
                    v(libc::S_IFIFO | 0o644),
                    v(0),
                ])
            },
            treatment: Gated {
                operation: "create",
                name: "mknodat-fifo",
            },
        },
        Case {
            family: "mknod",
            call: "mknodat (character device)",
            nr: libc::SYS_mknodat,
            build: |w, f| {
                args(&[
                    at_fdcwd(),
                    p(w, f, "mknodat-device"),
                    v(libc::S_IFCHR | 0o644),
                    v(i64::try_from(libc::makedev(1, 3)).expect("a device number")),
                ])
            },
            treatment: Refused(libc::EPERM),
        },
        Case {
            family: "mkdir",
            call: "mkdirat",
            nr: libc::SYS_mkdirat,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "mkdirat-new"), v(0o755)]),
            treatment: Gated {
                operation: "mkdir",
                name: "mkdirat-new",
            },
        },
        Case {
            family: "rename",
            call: "renameat",
            nr: libc::SYS_renameat,
            build: |w, f| {
                args(&[
                    at_fdcwd(),
                    p(w, f, "renameat-src"),
                    at_fdcwd(),
                    p(w, f, "renameat-dst"),
                ])
            },
            treatment: Gated {
                operation: "read",
                name: "renameat-src",
            },
        },
        Case {
            family: "rename",
            call: "renameat2",
            nr: libc::SYS_renameat2,
            build: |w, f| {
                args(&[
                    at_fdcwd(),
                    p(w, f, "renameat2-src"),
                    at_fdcwd(),
                    p(w, f, "renameat2-dst"),
                    v(0),
                ])
            },
            treatment: Gated {
                operation: "read",
                name: "renameat2-src",
            },
        },
        Case {
            family: "link",
            call: "linkat",
            nr: libc::SYS_linkat,
            build: |w, f| {
                args(&[
                    at_fdcwd(),
                    p(w, f, "linkat-src"),
                    at_fdcwd(),
                    p(w, f, "linkat-dst"),
                    v(0),
                ])
            },
            treatment: Gated {
                operation: "read",
                name: "linkat-src",
            },
        },
        Case {
            family: "unlink",
            call: "unlinkat",
            nr: libc::SYS_unlinkat,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "unlinkat-victim"), v(0)]),
            treatment: Gated {
                operation: "unlink",
                name: "unlinkat-victim",
            },
        },
        Case {
            family: "unlink",
            call: "unlinkat (AT_REMOVEDIR)",
            nr: libc::SYS_unlinkat,
            build: |w, f| {
                args(&[
                    at_fdcwd(),
                    p(w, f, "unlinkat-dir-victim"),
                    v(libc::AT_REMOVEDIR),
                ])
            },
            treatment: Gated {
                operation: "rmdir",
                name: "unlinkat-dir-victim",
            },
        },
        Case {
            family: "symlink",
            call: "symlinkat",
            nr: libc::SYS_symlinkat,
            build: |w, f| {
                let target = w.cstr(b"file");
                args(&[target, at_fdcwd(), p(w, f, "symlinkat-new")])
            },
            treatment: Gated {
                operation: "create",
                name: "symlinkat-new",
            },
        },
        Case {
            family: "chmod",
            call: "fchmodat",
            nr: libc::SYS_fchmodat,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "file"), v(0o600)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "chmod",
            call: "fchmodat2",
            nr: SYS_FCHMODAT2,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "file"), v(0o600), v(0)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "chown",
            call: "fchownat",
            nr: libc::SYS_fchownat,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "file"), v(-1), v(-1), v(0)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "truncate",
            call: "truncate",
            nr: libc::SYS_truncate,
            build: |w, f| args(&[p(w, f, "truncate-victim"), v(2)]),
            treatment: Gated {
                operation: "write",
                name: "truncate-victim",
            },
        },
        Case {
            family: "utimensat",
            call: "utimensat",
            nr: libc::SYS_utimensat,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "file"), v(0), v(0)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "mount",
            call: "mount",
            nr: libc::SYS_mount,
            build: |w, f| {
                let source = w.cstr(b"none");
                let kind = w.cstr(b"sandbox-seccomp-no-such-fs");
                args(&[source, p(w, f, "dir"), kind, v(0), v(0)])
            },
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "umount2",
            nr: libc::SYS_umount2,
            build: |w, f| args(&[p(w, f, "dir"), v(0)]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "pivot_root",
            nr: libc::SYS_pivot_root,
            build: |w, f| args(&[p(w, f, "dir"), p(w, f, "dir")]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "chroot",
            nr: libc::SYS_chroot,
            build: |w, f| args(&[p(w, f, "missing")]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "move_mount",
            nr: libc::SYS_move_mount,
            build: |w, _| {
                let empty = w.cstr(b"");
                args(&[v(-1), empty, v(-1), empty, v(0)])
            },
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "open_tree",
            nr: libc::SYS_open_tree,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "missing"), v(0)]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "fsopen",
            nr: libc::SYS_fsopen,
            build: |w, _| args(&[w.cstr(b"sandbox-seccomp-no-such-fs"), v(0)]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "fsconfig",
            nr: libc::SYS_fsconfig,
            build: |_, _| args(&[v(-1), v(0), v(0), v(0), v(0)]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "fsmount",
            nr: libc::SYS_fsmount,
            build: |_, _| args(&[v(-1), v(0), v(0)]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "fspick",
            nr: libc::SYS_fspick,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "missing"), v(0)]),
            treatment: Denied(libc::EPERM),
        },
        Case {
            family: "mount",
            call: "mount_setattr",
            nr: libc::SYS_mount_setattr,
            build: |w, _| {
                let empty = w.cstr(b"");
                args(&[v(-1), empty, v(0), v(0), v(0)])
            },
            treatment: Denied(libc::EPERM),
        },
    ];
    #[cfg(target_arch = "x86_64")]
    cases.extend([
        Case {
            family: "creat",
            call: "creat",
            nr: libc::SYS_creat,
            build: |w, f| args(&[p(w, f, "creat-new"), v(0o644)]),
            treatment: Gated {
                operation: "write",
                name: "creat-new",
            },
        },
        Case {
            family: "readlink",
            call: "readlink",
            nr: libc::SYS_readlink,
            build: |w, f| {
                let (buffer, _) = w.out(64);
                args(&[p(w, f, "link"), buffer, v(64)])
            },
            treatment: Audited {
                operation: "readlink",
                name: "link",
            },
        },
        Case {
            family: "mknod",
            call: "mknod",
            nr: libc::SYS_mknod,
            build: |w, f| args(&[p(w, f, "mknod-fifo"), v(libc::S_IFIFO | 0o644), v(0)]),
            treatment: Gated {
                operation: "create",
                name: "mknod-fifo",
            },
        },
        Case {
            family: "mkdir",
            call: "mkdir",
            nr: libc::SYS_mkdir,
            build: |w, f| args(&[p(w, f, "mkdir-new"), v(0o755)]),
            treatment: Gated {
                operation: "mkdir",
                name: "mkdir-new",
            },
        },
        Case {
            family: "rename",
            call: "rename",
            nr: libc::SYS_rename,
            build: |w, f| args(&[p(w, f, "rename-src"), p(w, f, "rename-dst")]),
            treatment: Gated {
                operation: "read",
                name: "rename-src",
            },
        },
        Case {
            family: "link",
            call: "link",
            nr: libc::SYS_link,
            build: |w, f| args(&[p(w, f, "link-src"), p(w, f, "link-dst")]),
            treatment: Gated {
                operation: "read",
                name: "link-src",
            },
        },
        Case {
            family: "unlink",
            call: "unlink",
            nr: libc::SYS_unlink,
            build: |w, f| args(&[p(w, f, "unlink-victim")]),
            treatment: Gated {
                operation: "unlink",
                name: "unlink-victim",
            },
        },
        Case {
            family: "unlink",
            call: "rmdir",
            nr: libc::SYS_rmdir,
            build: |w, f| args(&[p(w, f, "rmdir-victim")]),
            treatment: Gated {
                operation: "rmdir",
                name: "rmdir-victim",
            },
        },
        Case {
            family: "symlink",
            call: "symlink",
            nr: libc::SYS_symlink,
            build: |w, f| {
                let target = w.cstr(b"file");
                args(&[target, p(w, f, "symlink-new")])
            },
            treatment: Gated {
                operation: "create",
                name: "symlink-new",
            },
        },
        Case {
            family: "chmod",
            call: "chmod",
            nr: libc::SYS_chmod,
            build: |w, f| args(&[p(w, f, "file"), v(0o600)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "chown",
            call: "chown",
            nr: libc::SYS_chown,
            build: |w, f| args(&[p(w, f, "file"), v(-1), v(-1)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "chown",
            call: "lchown",
            nr: libc::SYS_lchown,
            build: |w, f| args(&[p(w, f, "link"), v(-1), v(-1)]),
            treatment: Gated {
                operation: "setattr",
                name: "link",
            },
        },
        Case {
            family: "utimensat",
            call: "utimes",
            nr: libc::SYS_utimes,
            build: |w, f| args(&[p(w, f, "file"), v(0)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "utimensat",
            call: "utime",
            nr: libc::SYS_utime,
            build: |w, f| args(&[p(w, f, "file"), v(0)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
        Case {
            family: "utimensat",
            call: "futimesat",
            nr: libc::SYS_futimesat,
            build: |w, f| args(&[at_fdcwd(), p(w, f, "file"), v(0)]),
            treatment: Gated {
                operation: "setattr",
                name: "file",
            },
        },
    ]);
    cases
}

/// A fixture holding every file and directory the cases act on.
fn prepared_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.file("file", b"file\n");
    std::os::unix::fs::symlink("file", fixture.path("link")).expect("create the fixture's link");
    fixture.dir("dir");
    for name in [
        "rename-src",
        "renameat-src",
        "renameat2-src",
        "link-src",
        "linkat-src",
        "unlink-victim",
        "unlinkat-victim",
        "truncate-victim",
    ] {
        fixture.file(name, b"victim\n");
    }
    for name in ["rmdir-victim", "unlinkat-dir-victim"] {
        fixture.dir(name);
    }
    fixture
}

/// Runs every case on a prepared fixture, supervised by `policy` or (for
/// `None`) without any filter, and returns each case's outcome.
fn run_cases(
    cases: &[Case],
    policy: Option<TestPolicy>,
    log: &mut TestLog,
) -> (Vec<Option<CallResult>>, Ran, Fixture) {
    let fixture = prepared_fixture();
    let mut workload = Workload::new();
    let steps: Vec<usize> = cases
        .iter()
        .map(|case| {
            let call_args = (case.build)(&mut workload, &fixture);
            workload.call(case.nr, call_args)
        })
        .collect();
    let ran = match policy {
        Some(policy) => workload.run_supervised(policy, log),
        None => workload.run_unfiltered(log),
    };
    let outcomes = steps.iter().map(|step| ran.result(*step)).collect();
    (outcomes, ran, fixture)
}

/// Whether `record` mentions `path` in a request or an audit entry.
fn mentions(record: &Record, path: &Path) -> bool {
    let path = path.to_string_lossy();
    record.requests().iter().any(|request| request.path == path)
        || record.audits().iter().any(|entry| entry.details.to_string().contains(&*path))
}

/// Each listed family is mediated by the supervisor or denied by the filter
/// (see the module documentation for the table's terms).
#[test]
fn dynamic_mode_mediates_or_denies_every_path_family() {
    let mut log = TestLog::new("dynamic_mode_mediates_or_denies_every_path_family");
    let cases = cases();

    let (unfiltered, unfiltered_run, _) = run_cases(&cases, None, &mut log);
    assert_eq!(
        unfiltered_run.exit,
        Exit::Code(0),
        "the control child must finish; {}",
        log.hint()
    );
    let (policy, record) = TestPolicy::deny_all();
    let (filtered, filtered_run, fixture) = run_cases(&cases, Some(policy), &mut log);
    log.note(record.summary());
    assert_eq!(
        filtered_run.exit,
        Exit::Code(0),
        "every call must be answered and the child must finish; {}",
        log.hint()
    );

    let mut failures = Vec::new();
    for ((case, control), outcome) in cases.iter().zip(&unfiltered).zip(&filtered) {
        let label = format!("{} / {}", case.family, case.call);
        log.note(format!(
            "{label}: {:?}\n  without the filter: {}\n  under the filter:   {}",
            case.treatment,
            describe(*control),
            describe(*outcome)
        ));
        match case.treatment {
            Treatment::Denied(errno) => {
                if *control == Some(Err(errno)) {
                    log.note(format!(
                        "{label}: the kernel answers {} without the filter on this host, so \
                         this case cannot tell the filter's denial apart",
                        describe(*control)
                    ));
                }
                if *outcome != Some(Err(errno)) {
                    failures.push(format!(
                        "{label}: {} under the filter, expected {}",
                        describe(*outcome),
                        describe(Some(Err(errno)))
                    ));
                }
            }
            Treatment::Refused(errno) => {
                if *control == Some(Err(errno)) {
                    log.note(format!(
                        "{label}: the kernel answers {} without the filter on this host (no \
                         CAP_MKNOD), so this case cannot tell the supervisor's refusal apart",
                        describe(*control)
                    ));
                } else if !control.is_some_and(|result| result.is_ok()) {
                    failures.push(format!(
                        "{label}: {} without the filter; the control must succeed",
                        describe(*control)
                    ));
                }
                if *outcome != Some(Err(errno)) {
                    failures.push(format!(
                        "{label}: {} under the filter, expected {}",
                        describe(*outcome),
                        describe(Some(Err(errno)))
                    ));
                }
                if mentions(&record, &fixture.path("mknodat-device")) {
                    failures.push(format!(
                        "{label}: the policy was asked about the device node"
                    ));
                }
            }
            Treatment::Gated { operation, name } => {
                if !control.is_some_and(|result| result.is_ok()) {
                    failures.push(format!(
                        "{label}: {} without the filter; the control must succeed",
                        describe(*control)
                    ));
                }
                if *outcome != Some(Err(libc::EACCES)) {
                    failures.push(format!(
                        "{label}: {} under a policy that denies everything, expected EACCES",
                        describe(*outcome)
                    ));
                }
                if !record.asked(operation, &fixture.path(name)) {
                    failures.push(format!(
                        "{label}: the policy was not asked for {operation} on {}",
                        fixture.path(name).display()
                    ));
                }
            }
            Treatment::Audited { operation, name } => {
                if !control.is_some_and(|result| result.is_ok()) {
                    failures.push(format!(
                        "{label}: {} without the filter; the control must succeed",
                        describe(*control)
                    ));
                }
                if !outcome.is_some_and(|result| result.is_ok()) {
                    failures.push(format!(
                        "{label}: {} under the filter; an audited call runs",
                        describe(*outcome)
                    ));
                }
                let path = fixture.path(name);
                let audited = record.audits().iter().any(|entry| {
                    entry.details.get("operation").and_then(|value| value.as_str())
                        == Some(operation)
                        && entry.details.get("resolved_path").and_then(|value| value.as_str())
                            == Some(&*path.to_string_lossy())
                });
                if !audited {
                    failures.push(format!(
                        "{label}: no audit entry for {operation} on {}",
                        path.display()
                    ));
                }
            }
        }
    }
    // A denied call never reaches the supervisor: nothing it asked or
    // audited names a path only the denied calls use.
    for name in ["missing"] {
        if mentions(&record, &fixture.path(name)) {
            failures.push(format!(
                "a call the filter denies reached the supervisor with {}",
                fixture.path(name).display()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{}; {}",
        failures.join("; "),
        log.hint()
    );
}

/// What a fixture holds: each entry's type, permission bits, size (of a
/// regular file), link count and owner, and a symbolic link's target. Times
/// are left out: `utimensat` sets them to the current time.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("read a fixture directory") {
            let path = entry.expect("a fixture entry").path();
            let metadata = std::fs::symlink_metadata(&path).expect("stat a fixture entry");
            let kind = metadata.file_type();
            let target = kind
                .is_symlink()
                .then(|| std::fs::read_link(&path).expect("read a fixture link"));
            if kind.is_dir() {
                pending.push(path.clone());
            }
            let relative = path
                .strip_prefix(root)
                .expect("an entry of the fixture")
                .to_string_lossy()
                .into_owned();
            entries.insert(
                relative,
                format!(
                    "type {:o} mode {:o} size {} links {} owner {}:{} target {target:?}",
                    metadata.mode() & libc::S_IFMT,
                    metadata.mode() & 0o7777,
                    if kind.is_file() { metadata.len() } else { 0 },
                    metadata.nlink(),
                    metadata.uid(),
                    metadata.gid()
                ),
            );
        }
    }
    entries
}

/// Under a policy that allows everything, the supervisor asks about every
/// gated call and makes the change itself, and the result is the kernel's:
/// each call returns what it returns without the filter, and the fixture
/// ends up the same as the control's (the device node the supervisor
/// refuses aside).
#[test]
fn dynamic_mode_makes_allowed_path_changes_like_the_kernel() {
    let mut log = TestLog::new("dynamic_mode_makes_allowed_path_changes_like_the_kernel");
    let cases = cases();

    let (unfiltered, unfiltered_run, control_fixture) = run_cases(&cases, None, &mut log);
    assert_eq!(
        unfiltered_run.exit,
        Exit::Code(0),
        "the control child must finish; {}",
        log.hint()
    );
    let (policy, record) = TestPolicy::allow_all();
    let (allowed, allowed_run, fixture) = run_cases(&cases, Some(policy), &mut log);
    log.note(record.summary());
    assert_eq!(
        allowed_run.exit,
        Exit::Code(0),
        "every call must be answered and the child must finish; {}",
        log.hint()
    );

    let mut failures = Vec::new();
    for ((case, control), outcome) in cases.iter().zip(&unfiltered).zip(&allowed) {
        let Treatment::Gated { operation, name } = case.treatment else {
            continue;
        };
        let label = format!("{} / {}", case.family, case.call);
        log.note(format!(
            "{label}: without the filter {}, allowed under the filter {}",
            describe(*control),
            describe(*outcome)
        ));
        let same = match (control, outcome) {
            // A descriptor's number depends on the calls before it.
            (Some(Ok(_)), Some(Ok(_))) => true,
            (control, outcome) => control == outcome,
        };
        if !same {
            failures.push(format!(
                "{label}: {} when allowed, {} without the filter",
                describe(*outcome),
                describe(*control)
            ));
        }
        if !record.asked(operation, &fixture.path(name)) {
            failures.push(format!(
                "{label}: the policy was not asked for {operation} on {}",
                fixture.path(name).display()
            ));
        }
    }
    let mut expected = snapshot(&control_fixture.path(""));
    let mut actual = snapshot(&fixture.path(""));
    expected.remove("mknodat-device");
    actual.remove("mknodat-device");
    for (name, control) in &expected {
        match actual.get(name) {
            Some(entry) if entry == control => {}
            entry => failures.push(format!(
                "{name}: {entry:?} after the allowed calls, {control:?} without the filter"
            )),
        }
    }
    for name in actual.keys().filter(|name| !expected.contains_key(*name)) {
        failures.push(format!("{name}: created by the allowed calls only"));
    }
    assert!(
        failures.is_empty(),
        "{}; {}",
        failures.join("; "),
        log.hint()
    );
}
