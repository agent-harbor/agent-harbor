// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the supervisor answers each path syscall the dynamic filter sends it
//! (specs/Sandboxing/Local-Sandboxing-on-Linux.md § 18).
//!
//! Every notification is answered once, whatever happens: a syscall the
//! supervisor cannot read, resolve or allow fails with an errno, never waits
//! for an answer that does not come.
//!
//! The supervisor reads what the call names from the target
//! ([`crate::target`]): the pathname from the target's memory, and a relative
//! pathname from the target's directory descriptor or working directory. It
//! resolves the pathname itself with `openat2(2)`: an absolute one inside the
//! sandbox root (`RESOLVE_IN_ROOT`), a relative one from the target's
//! directory, never through a `/proc` magic link (`RESOLVE_NO_MAGICLINKS`).
//! The policy is asked about the canonical path of what it found
//! (`/proc/self/fd/<n>` of the supervisor's descriptor), so `..`, symbolic
//! links and relative names cannot make the policy see a path other than
//! the file the call reaches. It then checks that the notification is still
//! pending ([`target::notification_is_pending`]) before it asks or acts on
//! anything it read through the target's thread id.
//!
//! What it does then depends on the call:
//!
//! - **Opens** (`open`, `openat`, `creat`): the supervisor opens the file
//!   itself, from the descriptor it resolved (or creates it in the directory
//!   it resolved), and installs the descriptor in the target
//!   (`SECCOMP_IOCTL_NOTIF_ADDFD` with `SECCOMP_ADDFD_FLAG_SEND`). The target
//!   gets exactly the file the policy allowed, whatever it changes in its
//!   memory or the filesystem after the check.
//! - **Inspections** (the `stat`, `access`, `readlink`, `statfs`, `chdir` and
//!   `inotify_add_watch` calls): they reveal metadata only. The supervisor
//!   audits them and lets the kernel run them
//!   (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`).
//! - **Executions** (`execve`, `execveat`): the policy decides, and an
//!   allowed call runs in the kernel (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`);
//!   the supervisor cannot exec on the target's behalf. The kernel resolves
//!   the pathname again, so a target that rewrites it between the check and
//!   the exec runs another file: the spec accepts this for exec.
//! - **Changes** (`mkdir`, `mknod`, `unlink`, `rmdir`, `symlink`, `rename`,
//!   `link`, `chmod`, `chown`, `truncate`, `utimensat` and their older
//!   forms): the policy decides, and the supervisor makes the change itself,
//!   relative to the descriptors it resolved, and returns its result. Letting
//!   the kernel rerun the call would let the target point it elsewhere after
//!   the check (seccomp_unotify(2) warns against exactly that).
//!
//! References:
//! - seccomp_unotify(2): <https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html>
//! - openat2(2): <https://man7.org/linux/man-pages/man2/openat2.2.html>

use crate::notify::{SECCOMP_IOCTL_NOTIF_ADDFD, SupervisorClient};
use crate::path_resolver::PathResolver;
use crate::target::{self, Errno};
use libseccomp_sys::{
    SECCOMP_ADDFD_FLAG_SEND, SECCOMP_USER_NOTIF_FLAG_CONTINUE, seccomp_notif, seccomp_notif_addfd,
    seccomp_notif_resp,
};
use sandbox_proto::{AuditEntry, FilesystemRequest};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use tracing::{debug, warn};

/// `SECCOMP_IOCTL_NOTIF_SEND`: `_IOWR('!', 1, struct seccomp_notif_resp)`
/// from `<linux/seccomp.h>` (`(3 << 30) | (24 << 16) | (0x21 << 8) | 1`).
const SECCOMP_IOCTL_NOTIF_SEND: libc::c_ulong = 0xC018_2101;

/// `fchmodat2(2)` (Linux 6.6): the same number on every architecture
/// (`include/uapi/asm-generic/unistd.h`, `arch/x86/entry/syscalls/syscall_64.tbl`);
/// the libc crate names it on x86_64 only.
pub(crate) const SYS_FCHMODAT2: libc::c_long = 452;

/// `PROC_SUPER_MAGIC`, the `f_type` statfs(2) reports for procfs
/// (`include/uapi/linux/magic.h`).
const PROC_SUPER_MAGIC: u64 = 0x9fa0;

/// The `st_rdev` of `/dev/tty`, which opens the *caller's* controlling
/// terminal (`makedev(5, 0)`, Documentation/admin-guide/devices.txt).
const DEV_TTY: (u32, u32) = (5, 0);

/// How the supervisor answers a notification.
#[derive(Debug)]
pub(crate) enum Reply {
    /// Fail the call with this errno.
    Errno(Errno),
    /// Let the kernel run the call (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`).
    Continue,
    /// Complete the call with this return value: the supervisor made it.
    Value(i64),
    /// Install `fd` in the target and complete the call with its number
    /// there (`SECCOMP_IOCTL_NOTIF_ADDFD` with `SECCOMP_ADDFD_FLAG_SEND`),
    /// close-on-exec when `cloexec`.
    Inject { fd: OwnedFd, cloexec: bool },
    /// Answer nothing: the notification is no longer pending.
    Drop,
}

impl From<Errno> for Reply {
    fn from(errno: Errno) -> Self {
        Self::Errno(errno)
    }
}

impl Reply {
    /// Sends this answer to notification `id` on `listener`.
    ///
    /// A notification that stopped pending meanwhile (`ENOENT`) needs no
    /// answer and is not an error.
    pub(crate) fn send(self, listener: RawFd, id: u64) -> crate::Result<()> {
        let response = |val: i64, error: i32, flags: u32| seccomp_notif_resp {
            id,
            val,
            error,
            flags,
        };
        let sent = match self {
            Self::Drop => return Ok(()),
            Self::Errno(errno) => respond(listener, response(0, -errno, 0)),
            Self::Continue => respond(listener, response(0, 0, SECCOMP_USER_NOTIF_FLAG_CONTINUE)),
            Self::Value(value) => respond(listener, response(value, 0, 0)),
            Self::Inject { fd, cloexec } => {
                let request = seccomp_notif_addfd {
                    id,
                    flags: SECCOMP_ADDFD_FLAG_SEND,
                    srcfd: fd.as_raw_fd() as u32,
                    newfd: 0,
                    newfd_flags: if cloexec { libc::O_CLOEXEC as u32 } else { 0 },
                };
                // SAFETY: the ioctl reads the `seccomp_notif_addfd` it is
                // given; `fd` stays open until the call returns.
                let added = unsafe {
                    libc::ioctl(
                        listener,
                        SECCOMP_IOCTL_NOTIF_ADDFD as _,
                        &request as *const seccomp_notif_addfd,
                    )
                };
                if added >= 0 {
                    Ok(())
                } else {
                    match last_errno() {
                        // The target's descriptor table is full, or the
                        // kernel refused the descriptor: the call fails.
                        errno @ (libc::EMFILE | libc::EBADF | libc::EINVAL) => {
                            respond(listener, response(0, -errno, 0))
                        }
                        errno => Err(errno),
                    }
                }
            }
        };
        match sent {
            Ok(()) | Err(libc::ENOENT) => Ok(()),
            Err(errno) => Err(crate::error::Error::Notification(format!(
                "answering notification {id} failed: {}",
                std::io::Error::from_raw_os_error(errno)
            ))),
        }
    }
}

/// Sends `response` (`SECCOMP_IOCTL_NOTIF_SEND`).
fn respond(listener: RawFd, mut response: seccomp_notif_resp) -> Result<(), Errno> {
    // SAFETY: the ioctl reads the `seccomp_notif_resp` it is given.
    let sent = unsafe {
        libc::ioctl(
            listener,
            SECCOMP_IOCTL_NOTIF_SEND as _,
            &mut response as *mut seccomp_notif_resp,
        )
    };
    if sent < 0 { Err(last_errno()) } else { Ok(()) }
}

/// The errno of the last failed libc call.
fn last_errno() -> Errno {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// Turns a libc return value into the call's result.
fn done(returned: libc::c_int) -> Result<Reply, Reply> {
    if returned < 0 {
        Err(Reply::Errno(last_errno()))
    } else {
        Ok(Reply::Value(i64::from(returned)))
    }
}

/// A pathname argument: the address of the string in the target's memory
/// and the directory descriptor a relative one starts from (`AT_FDCWD` for
/// the working directory).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PathArg {
    pub dirfd: i32,
    pub address: u64,
}

/// The file a call acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Object {
    /// The file at a pathname, through a final symbolic link when `follow`;
    /// an empty pathname names the directory descriptor's own file when
    /// `empty_ok` (`AT_EMPTY_PATH`).
    Path {
        path: PathArg,
        follow: bool,
        empty_ok: bool,
    },
    /// The file a descriptor of the target refers to (`fstat`).
    Fd(i32),
}

/// The times a `utimensat`-family call sets: in its argument's format, at
/// an address in the target's memory, or now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Times {
    /// A null pointer: both times become the current time.
    Now,
    /// `struct timespec[2]` (`utimensat`).
    Timespec(u64),
    /// `struct timeval[2]` (`utimes`, `futimesat`).
    Timeval(u64),
    /// `struct utimbuf` (`utime`).
    Utimbuf(u64),
}

/// A notified syscall, decoded from its number and arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Open {
        path: PathArg,
        flags: i32,
        mode: u32,
    },
    Inspect {
        operation: &'static str,
        object: Object,
    },
    Exec {
        object: Object,
    },
    Mkdir {
        path: PathArg,
        mode: u32,
    },
    Mknod {
        path: PathArg,
        mode: u32,
        dev: u64,
    },
    Unlink {
        path: PathArg,
        flags: i32,
    },
    Symlink {
        target: u64,
        path: PathArg,
    },
    Rename {
        from: PathArg,
        to: PathArg,
        flags: u32,
    },
    Link {
        from: Object,
        to: PathArg,
    },
    Chmod {
        object: Object,
        mode: u32,
    },
    Chown {
        object: Object,
        uid: u32,
        gid: u32,
    },
    Truncate {
        object: Object,
        length: i64,
    },
    Utimes {
        object: Object,
        times: Times,
    },
}

/// Decodes notified syscall `nr` with arguments `args`, or `None` for a
/// syscall the supervisor does not mediate.
///
/// The layouts are the kernel's (`include/linux/syscalls.h`); every syscall
/// the dynamic filter notifies ([`crate::filter`]) has one here, which the
/// filter's unit tests check.
pub(crate) fn decode(nr: libc::c_long, args: &[u64; 6]) -> Option<Call> {
    let int = |index: usize| args[index] as i32;
    let at = |dirfd: usize, address: usize| PathArg {
        dirfd: int(dirfd),
        address: args[address],
    };
    let cwd = |address: usize| PathArg {
        dirfd: libc::AT_FDCWD,
        address: args[address],
    };
    // A pathname with `AT_SYMLINK_NOFOLLOW` and `AT_EMPTY_PATH` in `flags`.
    let at_object = |path: PathArg, flags: i32| Object::Path {
        path,
        follow: flags & libc::AT_SYMLINK_NOFOLLOW == 0,
        empty_ok: flags & libc::AT_EMPTY_PATH != 0,
    };
    let followed = |path: PathArg| Object::Path {
        path,
        follow: true,
        empty_ok: false,
    };
    let inspect = |operation, object| Some(Call::Inspect { operation, object });
    let call = match nr {
        libc::SYS_openat => Call::Open {
            path: at(0, 1),
            flags: int(2),
            mode: args[3] as u32,
        },
        libc::SYS_fstat => return inspect("stat", Object::Fd(int(0))),
        libc::SYS_newfstatat => return inspect("stat", at_object(at(0, 1), int(3))),
        libc::SYS_statx => return inspect("stat", at_object(at(0, 1), int(2))),
        libc::SYS_faccessat => return inspect("access", followed(at(0, 1))),
        libc::SYS_faccessat2 => return inspect("access", at_object(at(0, 1), int(3))),
        // `readlinkat(fd, "")` reads the link `fd` refers to (Linux 2.6.39).
        libc::SYS_readlinkat => {
            return inspect(
                "readlink",
                Object::Path {
                    path: at(0, 1),
                    follow: false,
                    empty_ok: true,
                },
            );
        }
        libc::SYS_statfs => return inspect("statfs", followed(cwd(0))),
        libc::SYS_chdir => return inspect("chdir", followed(cwd(0))),
        libc::SYS_inotify_add_watch => {
            let follow = args[2] as u32 & libc::IN_DONT_FOLLOW == 0;
            return inspect(
                "watch",
                Object::Path {
                    path: cwd(1),
                    follow,
                    empty_ok: false,
                },
            );
        }
        libc::SYS_execve => Call::Exec {
            object: followed(cwd(0)),
        },
        libc::SYS_execveat => Call::Exec {
            object: at_object(at(0, 1), int(4)),
        },
        libc::SYS_mkdirat => Call::Mkdir {
            path: at(0, 1),
            mode: args[2] as u32,
        },
        libc::SYS_mknodat => Call::Mknod {
            path: at(0, 1),
            mode: args[2] as u32,
            dev: args[3],
        },
        libc::SYS_unlinkat => Call::Unlink {
            path: at(0, 1),
            flags: int(2),
        },
        libc::SYS_symlinkat => Call::Symlink {
            target: args[0],
            path: at(1, 2),
        },
        libc::SYS_renameat2 => Call::Rename {
            from: at(0, 1),
            to: at(2, 3),
            flags: args[4] as u32,
        },
        libc::SYS_linkat => Call::Link {
            from: Object::Path {
                path: at(0, 1),
                follow: int(4) & libc::AT_SYMLINK_FOLLOW != 0,
                empty_ok: int(4) & libc::AT_EMPTY_PATH != 0,
            },
            to: at(2, 3),
        },
        libc::SYS_fchmodat => Call::Chmod {
            object: followed(at(0, 1)),
            mode: args[2] as u32,
        },
        SYS_FCHMODAT2 => Call::Chmod {
            object: at_object(at(0, 1), int(3)),
            mode: args[2] as u32,
        },
        libc::SYS_fchownat => Call::Chown {
            object: at_object(at(0, 1), int(4)),
            uid: args[2] as u32,
            gid: args[3] as u32,
        },
        libc::SYS_truncate => Call::Truncate {
            object: followed(cwd(0)),
            length: args[1] as i64,
        },
        // A null pathname makes `utimensat` act on `dirfd` itself, as
        // `futimens(3)` does.
        libc::SYS_utimensat => Call::Utimes {
            object: if args[1] == 0 {
                Object::Fd(int(0))
            } else {
                at_object(at(0, 1), int(3))
            },
            times: if args[2] == 0 {
                Times::Now
            } else {
                Times::Timespec(args[2])
            },
        },
        _ => return decode_legacy(nr, args),
    };
    Some(call)
}

/// Decodes the legacy path syscalls only x86_64 has.
#[cfg(target_arch = "x86_64")]
fn decode_legacy(nr: libc::c_long, args: &[u64; 6]) -> Option<Call> {
    let cwd = |address: usize| PathArg {
        dirfd: libc::AT_FDCWD,
        address: args[address],
    };
    let object = |address: usize, follow: bool| Object::Path {
        path: cwd(address),
        follow,
        empty_ok: false,
    };
    let timeval = |address: u64| {
        if address == 0 {
            Times::Now
        } else {
            Times::Timeval(address)
        }
    };
    let call = match nr {
        libc::SYS_open => Call::Open {
            path: cwd(0),
            flags: args[1] as i32,
            mode: args[2] as u32,
        },
        // creat(2) is open(2) with O_CREAT | O_WRONLY | O_TRUNC.
        libc::SYS_creat => Call::Open {
            path: cwd(0),
            flags: libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            mode: args[1] as u32,
        },
        libc::SYS_stat => Call::Inspect {
            operation: "stat",
            object: object(0, true),
        },
        libc::SYS_lstat => Call::Inspect {
            operation: "stat",
            object: object(0, false),
        },
        libc::SYS_access => Call::Inspect {
            operation: "access",
            object: object(0, true),
        },
        libc::SYS_readlink => Call::Inspect {
            operation: "readlink",
            object: object(0, false),
        },
        libc::SYS_mkdir => Call::Mkdir {
            path: cwd(0),
            mode: args[1] as u32,
        },
        libc::SYS_mknod => Call::Mknod {
            path: cwd(0),
            mode: args[1] as u32,
            dev: args[2],
        },
        libc::SYS_unlink => Call::Unlink {
            path: cwd(0),
            flags: 0,
        },
        libc::SYS_rmdir => Call::Unlink {
            path: cwd(0),
            flags: libc::AT_REMOVEDIR,
        },
        libc::SYS_symlink => Call::Symlink {
            target: args[0],
            path: cwd(1),
        },
        libc::SYS_rename => Call::Rename {
            from: cwd(0),
            to: cwd(1),
            flags: 0,
        },
        libc::SYS_renameat => Call::Rename {
            from: PathArg {
                dirfd: args[0] as i32,
                address: args[1],
            },
            to: PathArg {
                dirfd: args[2] as i32,
                address: args[3],
            },
            flags: 0,
        },
        // link(2) does not follow a final symbolic link on Linux.
        libc::SYS_link => Call::Link {
            from: object(0, false),
            to: cwd(1),
        },
        libc::SYS_chmod => Call::Chmod {
            object: object(0, true),
            mode: args[1] as u32,
        },
        libc::SYS_chown => Call::Chown {
            object: object(0, true),
            uid: args[1] as u32,
            gid: args[2] as u32,
        },
        libc::SYS_lchown => Call::Chown {
            object: object(0, false),
            uid: args[1] as u32,
            gid: args[2] as u32,
        },
        libc::SYS_utime => Call::Utimes {
            object: object(0, true),
            times: if args[1] == 0 {
                Times::Now
            } else {
                Times::Utimbuf(args[1])
            },
        },
        libc::SYS_utimes => Call::Utimes {
            object: object(0, true),
            times: timeval(args[1]),
        },
        // A null pathname makes `futimesat` act on `dirfd` itself.
        libc::SYS_futimesat => Call::Utimes {
            object: if args[1] == 0 {
                Object::Fd(args[0] as i32)
            } else {
                Object::Path {
                    path: PathArg {
                        dirfd: args[0] as i32,
                        address: args[1],
                    },
                    follow: true,
                    empty_ok: false,
                }
            },
            times: timeval(args[2]),
        },
        _ => return None,
    };
    Some(call)
}

/// Decodes the legacy path syscalls only x86_64 has: none here.
#[cfg(not(target_arch = "x86_64"))]
fn decode_legacy(_nr: libc::c_long, _args: &[u64; 6]) -> Option<Call> {
    None
}

/// A file the supervisor found for the target: an `O_PATH` descriptor and
/// the path the policy knows it by.
struct Located {
    fd: OwnedFd,
    path: String,
}

/// A name a call creates, removes or renames: an `O_PATH` descriptor of its
/// directory, its last component (with the trailing slash the target gave,
/// which the kernel checks), and the path the policy knows it by.
struct Entry {
    parent: OwnedFd,
    name: CString,
    path: String,
}

/// The directory a pathname is resolved from.
enum Anchor {
    /// The sandbox root, which the resolver owns.
    Root(RawFd),
    /// A directory of the target.
    Target(OwnedFd),
}

impl Anchor {
    fn raw(&self) -> RawFd {
        match self {
            Self::Root(fd) => *fd,
            Self::Target(fd) => fd.as_raw_fd(),
        }
    }
}

/// Answers notifications for a supervisor policy, resolving absolute paths
/// inside the resolver's root.
pub(crate) struct Mediator<'a> {
    pub supervisor: &'a dyn SupervisorClient,
    pub resolver: &'a PathResolver,
}

impl Mediator<'_> {
    /// Decides how to answer `request`, received from `listener`, and
    /// carries the decision out (it creates, removes or opens what the
    /// policy allowed). Never fails: every failure is the call's errno.
    pub(crate) async fn answer(&self, listener: RawFd, request: &seccomp_notif) -> Reply {
        let nr = libc::c_long::from(request.data.nr);
        let Some(call) = decode(nr, &request.data.args) else {
            warn!("notification for a syscall the supervisor does not mediate: {nr}");
            return Reply::Errno(libc::EACCES);
        };
        match self.mediate(listener, request, call).await {
            Ok(reply) | Err(reply) => reply,
        }
    }

    /// `Err(Reply::Drop)` unless `request` is still pending: then nothing
    /// read through its thread id may reach the policy, the audit or the
    /// filesystem.
    fn pending(&self, listener: RawFd, request: &seccomp_notif) -> Result<(), Reply> {
        if target::notification_is_pending(listener, request.id) {
            Ok(())
        } else {
            debug!("notification {} is no longer pending; dropped", request.id);
            Err(Reply::Drop)
        }
    }

    async fn mediate(
        &self,
        listener: RawFd,
        request: &seccomp_notif,
        call: Call,
    ) -> Result<Reply, Reply> {
        let tid = request.pid;
        // A device node gives access to whatever the device holds, and the
        // supervisor's credentials may let it create one the target could
        // not; the sandbox never needs one.
        if let Call::Mknod { mode, .. } = call {
            let kind = mode & libc::S_IFMT;
            if kind == libc::S_IFCHR || kind == libc::S_IFBLK {
                return Err(Reply::Errno(libc::EPERM));
            }
        }
        let status = target::status(tid)?;
        let tgid = status.tgid;
        match call {
            Call::Open { path, flags, mode } => {
                self.open(listener, request, status, path, flags, mode).await
            }
            Call::Inspect { operation, object } => {
                let (literal, found) = self.locate(tid, tgid, object)?;
                self.pending(listener, request)?;
                let resolved = found.as_ref().ok().map(|found| found.path.as_str());
                self.audit(request, operation, &literal, resolved, true).await;
                Ok(Reply::Continue)
            }
            Call::Exec { object } => {
                let (literal, found) = self.locate(tid, tgid, object)?;
                self.pending(listener, request)?;
                let found = found?;
                guard(&found, tgid)?;
                self.ask(request, "execute", &found.path, &literal).await?;
                Ok(Reply::Continue)
            }
            Call::Mkdir { path, mode } => {
                let (literal, entry) = self.entry(tid, tgid, path)?;
                self.pending(listener, request)?;
                self.ask(request, "mkdir", &entry.path, &literal).await?;
                let mode = mode & 0o7777 & !status.umask;
                // SAFETY: a directory descriptor and a NUL-terminated name.
                done(unsafe { libc::mkdirat(entry.parent.as_raw_fd(), entry.name.as_ptr(), mode) })
            }
            Call::Mknod { path, mode, dev } => {
                let (literal, entry) = self.entry(tid, tgid, path)?;
                self.pending(listener, request)?;
                self.ask(request, "create", &entry.path, &literal).await?;
                let mode = (mode & libc::S_IFMT) | (mode & 0o7777 & !status.umask);
                // SAFETY: a directory descriptor and a NUL-terminated name.
                done(unsafe {
                    libc::mknodat(entry.parent.as_raw_fd(), entry.name.as_ptr(), mode, dev)
                })
            }
            Call::Unlink { path, flags } => {
                let (literal, entry) = self.entry(tid, tgid, path)?;
                self.pending(listener, request)?;
                let operation = if flags & libc::AT_REMOVEDIR != 0 {
                    "rmdir"
                } else {
                    "unlink"
                };
                self.ask(request, operation, &entry.path, &literal).await?;
                // SAFETY: a directory descriptor and a NUL-terminated name.
                done(unsafe {
                    libc::unlinkat(entry.parent.as_raw_fd(), entry.name.as_ptr(), flags)
                })
            }
            Call::Symlink {
                target: contents,
                path,
            } => {
                let contents =
                    CString::new(target::read_cstring(tid, contents)?).map_err(|_| libc::EINVAL)?;
                let (literal, entry) = self.entry(tid, tgid, path)?;
                self.pending(listener, request)?;
                self.ask(request, "create", &entry.path, &literal).await?;
                // SAFETY: NUL-terminated strings and a directory descriptor.
                done(unsafe {
                    libc::symlinkat(
                        contents.as_ptr(),
                        entry.parent.as_raw_fd(),
                        entry.name.as_ptr(),
                    )
                })
            }
            Call::Rename { from, to, flags } => {
                let (from_literal, source) = self.entry(tid, tgid, from)?;
                let (to_literal, destination) = self.entry(tid, tgid, to)?;
                self.pending(listener, request)?;
                // The renamed file becomes reachable at the destination, so
                // the policy must let the target read it; an exchange moves
                // both ways.
                self.ask(request, "read", &source.path, &from_literal).await?;
                self.ask(request, "rename", &source.path, &from_literal).await?;
                if flags & libc::RENAME_EXCHANGE != 0 {
                    self.ask(request, "read", &destination.path, &to_literal).await?;
                }
                self.ask(request, "rename", &destination.path, &to_literal).await?;
                // SAFETY: directory descriptors and NUL-terminated names.
                let renamed = unsafe {
                    libc::syscall(
                        libc::SYS_renameat2,
                        source.parent.as_raw_fd(),
                        source.name.as_ptr(),
                        destination.parent.as_raw_fd(),
                        destination.name.as_ptr(),
                        flags,
                    )
                };
                done(if renamed < 0 { -1 } else { 0 })
            }
            Call::Link { from, to } => {
                let (from_literal, found) = self.locate(tid, tgid, from)?;
                let (to_literal, destination) = self.entry(tid, tgid, to)?;
                self.pending(listener, request)?;
                let source = found?;
                guard(&source, tgid)?;
                // A second name for a file reaches its contents: the policy
                // must let the target read and write the file itself.
                self.ask(request, "read", &source.path, &from_literal).await?;
                self.ask(request, "write", &source.path, &from_literal).await?;
                self.ask(request, "create", &destination.path, &to_literal).await?;
                let magic = magic_path(&source.fd);
                // SAFETY: NUL-terminated strings and a directory descriptor.
                done(unsafe {
                    libc::linkat(
                        libc::AT_FDCWD,
                        magic.as_ptr(),
                        destination.parent.as_raw_fd(),
                        destination.name.as_ptr(),
                        libc::AT_SYMLINK_FOLLOW,
                    )
                })
            }
            Call::Chmod { object, mode } => {
                let (literal, found) = self.locate(tid, tgid, object)?;
                self.pending(listener, request)?;
                let found = found?;
                // Linux has no mode for a symbolic link (fchmodat2(2)).
                if matches!(object, Object::Path { follow: false, .. }) && is_symlink(&found.fd) {
                    return Err(Reply::Errno(libc::EOPNOTSUPP));
                }
                guard(&found, tgid)?;
                self.ask(request, "setattr", &found.path, &literal).await?;
                let magic = magic_path(&found.fd);
                // SAFETY: a NUL-terminated path.
                done(unsafe { libc::fchmodat(libc::AT_FDCWD, magic.as_ptr(), mode, 0) })
            }
            Call::Chown { object, uid, gid } => {
                let (literal, found) = self.locate(tid, tgid, object)?;
                self.pending(listener, request)?;
                let found = found?;
                guard(&found, tgid)?;
                self.ask(request, "setattr", &found.path, &literal).await?;
                // SAFETY: an `O_PATH` descriptor and an empty path.
                done(unsafe {
                    libc::fchownat(
                        found.fd.as_raw_fd(),
                        c"".as_ptr(),
                        uid,
                        gid,
                        libc::AT_EMPTY_PATH,
                    )
                })
            }
            Call::Truncate { object, length } => {
                let (literal, found) = self.locate(tid, tgid, object)?;
                self.pending(listener, request)?;
                let found = found?;
                guard(&found, tgid)?;
                self.ask(request, "write", &found.path, &literal).await?;
                let magic = magic_path(&found.fd);
                // SAFETY: a NUL-terminated path.
                done(unsafe { libc::truncate(magic.as_ptr(), length) })
            }
            Call::Utimes { object, times } => {
                let times = read_times(tid, times)?;
                let (literal, found) = self.locate(tid, tgid, object)?;
                self.pending(listener, request)?;
                let found = found?;
                guard(&found, tgid)?;
                self.ask(request, "setattr", &found.path, &literal).await?;
                let magic = magic_path(&found.fd);
                let times_ptr = times.as_ref().map_or(std::ptr::null(), |times| times.as_ptr());
                // SAFETY: a NUL-terminated path and null or two timespecs.
                done(unsafe { libc::utimensat(libc::AT_FDCWD, magic.as_ptr(), times_ptr, 0) })
            }
        }
    }

    /// Answers an `open`, `openat` or `creat`: opens (or creates) the file
    /// itself and hands the target the descriptor.
    async fn open(
        &self,
        listener: RawFd,
        request: &seccomp_notif,
        status: target::Status,
        path: PathArg,
        flags: i32,
        mode: u32,
    ) -> Result<Reply, Reply> {
        let tid = request.pid;
        let literal = target::read_cstring(tid, path.address)?;
        if literal.is_empty() {
            return Err(Reply::Errno(libc::ENOENT));
        }
        let creates = flags & libc::O_CREAT != 0;
        let exclusive = creates && flags & libc::O_EXCL != 0;
        // O_CREAT | O_EXCL never follows a final symbolic link (open(2)).
        let nofollow = flags & libc::O_NOFOLLOW != 0 || exclusive;
        let o_path = flags & libc::O_PATH != 0;
        let found = self.lookup(
            tid,
            status.tgid,
            path.dirfd,
            &literal,
            !nofollow,
            flags & libc::O_DIRECTORY,
        );
        let creation = match &found {
            // Create the name the target wrote, from the same read.
            Err(libc::ENOENT) if creates => {
                Some(self.entry_of(tid, status.tgid, path.dirfd, &literal)?)
            }
            _ => None,
        };
        self.pending(listener, request)?;
        let shown = String::from_utf8_lossy(&literal).into_owned();
        let cloexec = flags & libc::O_CLOEXEC != 0;
        let mode = mode & 0o7777 & !status.umask;
        if let Some(entry) = creation {
            self.ask(request, "write", &entry.path, &shown).await?;
            let create = (flags & !libc::O_NOFOLLOW)
                | libc::O_CREAT
                | libc::O_EXCL
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK
                | libc::O_NOCTTY;
            // SAFETY: a directory descriptor and a NUL-terminated name.
            let fd = unsafe {
                libc::openat(entry.parent.as_raw_fd(), entry.name.as_ptr(), create, mode)
            };
            if fd < 0 {
                return Err(Reply::Errno(last_errno()));
            }
            // SAFETY: a descriptor this function just opened and owns.
            let fd = restore_blocking(unsafe { OwnedFd::from_raw_fd(fd) }, flags)?;
            return Ok(Reply::Inject { fd, cloexec });
        }
        let found = self.located(found?)?;
        if exclusive {
            return Err(Reply::Errno(libc::EEXIST));
        }
        if nofollow && !o_path && is_symlink(&found.fd) {
            return Err(Reply::Errno(libc::ELOOP));
        }
        guard(&found, status.tgid)?;
        let writes = flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0;
        let operation = if writes { "write" } else { "read" };
        self.ask(request, operation, &found.path, &shown).await?;
        if o_path {
            return Ok(Reply::Inject {
                fd: found.fd,
                cloexec,
            });
        }
        // Open the file found, not the pathname again: what the target gets
        // is what the policy saw. O_NONBLOCK keeps a FIFO without a writer
        // from blocking the supervisor; it is cleared again unless asked for.
        let reopen = (flags & !(libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW))
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | libc::O_NOCTTY;
        let magic = magic_path(&found.fd);
        // SAFETY: a NUL-terminated path.
        let fd = unsafe { libc::open(magic.as_ptr(), reopen, mode) };
        if fd < 0 {
            return Err(Reply::Errno(last_errno()));
        }
        // SAFETY: a descriptor this function just opened and owns.
        let fd = restore_blocking(unsafe { OwnedFd::from_raw_fd(fd) }, flags)?;
        Ok(Reply::Inject { fd, cloexec })
    }

    /// Asks the policy for `operation` on `path` and audits the answer;
    /// `Err` with `EACCES` unless it allows. A policy that cannot be reached
    /// denies.
    async fn ask(
        &self,
        request: &seccomp_notif,
        operation: &'static str,
        path: &str,
        literal: &str,
    ) -> Result<(), Reply> {
        let answer = self
            .supervisor
            .request_access(FilesystemRequest {
                path: path.to_string(),
                operation: operation.to_string(),
                pid: request.pid,
            })
            .await;
        let allowed = match answer {
            Ok(response) => response.allow,
            Err(error) => {
                warn!("the supervisor policy failed for {operation} {path}: {error}; denied");
                false
            }
        };
        self.audit(request, operation, literal, Some(path), allowed).await;
        if allowed {
            Ok(())
        } else {
            Err(Reply::Errno(libc::EACCES))
        }
    }

    /// Sends the supervisor an audit entry for a call.
    async fn audit(
        &self,
        request: &seccomp_notif,
        operation: &str,
        literal: &str,
        resolved: Option<&str>,
        allowed: bool,
    ) {
        let entry = AuditEntry {
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "syscall": request.data.nr,
                "operation": operation,
                "path": literal,
                "resolved_path": resolved,
                "pid": request.pid,
                "allowed": allowed,
            }),
        };
        if let Err(error) = self.supervisor.send_audit(entry).await {
            debug!("sending an audit entry failed: {error}");
        }
    }

    /// The directory a pathname of thread `tid` is resolved from, the
    /// pathname to resolve and the `RESOLVE_*` flags for it.
    ///
    /// The target's own `/proc/self` and `/proc/thread-self` name the
    /// supervisor in the supervisor, so they are rewritten to the target's
    /// numbers first.
    fn anchor(
        &self,
        tid: u32,
        tgid: u32,
        dirfd: i32,
        literal: &[u8],
    ) -> Result<(Anchor, CString, u64), Errno> {
        let path =
            CString::new(translate_proc_self(literal, tgid, tid)).map_err(|_| libc::EINVAL)?;
        if path.as_bytes().starts_with(b"/") {
            let Some(root) = self.resolver.root_fd() else {
                warn!("the path resolver is not initialized; denying");
                return Err(libc::EACCES);
            };
            Ok((
                Anchor::Root(root),
                path,
                libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS,
            ))
        } else {
            Ok((
                Anchor::Target(target::open_dirfd(tid, dirfd)?),
                path,
                libc::RESOLVE_NO_MAGICLINKS,
            ))
        }
    }

    /// Looks `literal` up for thread `tid` as `O_PATH` (plus `extra`, such
    /// as `O_DIRECTORY`), through a final symbolic link when `follow`.
    fn lookup(
        &self,
        tid: u32,
        tgid: u32,
        dirfd: i32,
        literal: &[u8],
        follow: bool,
        extra: i32,
    ) -> Result<OwnedFd, Errno> {
        let (anchor, path, resolve) = self.anchor(tid, tgid, dirfd, literal)?;
        let nofollow = if follow { 0 } else { libc::O_NOFOLLOW };
        openat2(
            anchor.raw(),
            &path,
            libc::O_PATH | libc::O_CLOEXEC | nofollow | extra,
            resolve,
        )
    }

    /// The path the policy knows a found file by.
    fn located(&self, fd: OwnedFd) -> Result<Located, Errno> {
        let path = self.policy_path(&fd_path(fd.as_raw_fd())?)?;
        Ok(Located { fd, path })
    }

    /// The canonical path of a file inside the sandbox root, as the policy
    /// knows it: relative to the root, which is `/` to the target. A file
    /// outside the root is refused.
    fn policy_path(&self, canonical: &[u8]) -> Result<String, Errno> {
        let root = self.resolver.root_dir().as_os_str().as_encoded_bytes();
        if root == b"/" {
            return Ok(String::from_utf8_lossy(canonical).into_owned());
        }
        let root_fd = self.resolver.root_fd().ok_or(libc::EACCES)?;
        let root = fd_path(root_fd)?;
        match canonical.strip_prefix(root.as_slice()) {
            Some(b"") => Ok("/".to_string()),
            Some(rest) if rest.starts_with(b"/") => Ok(String::from_utf8_lossy(rest).into_owned()),
            _ => Err(libc::EACCES),
        }
    }

    /// Reads what `object` names for thread `tid`: the pathname as the
    /// target wrote it, and the file the supervisor found there (or the
    /// errno it did not find it with, which the call would fail with too).
    fn locate(
        &self,
        tid: u32,
        tgid: u32,
        object: Object,
    ) -> Result<(String, Result<Located, Errno>), Errno> {
        match object {
            Object::Fd(fd) => {
                if fd < 0 {
                    return Err(libc::EBADF);
                }
                Ok((
                    String::new(),
                    target::open_dirfd(tid, fd).and_then(|fd| self.located(fd)),
                ))
            }
            Object::Path {
                path,
                follow,
                empty_ok,
            } => {
                // Linux 6.11 and later take a null pathname with
                // AT_EMPTY_PATH as an empty one.
                let literal = if path.address == 0 && empty_ok {
                    Vec::new()
                } else {
                    target::read_cstring(tid, path.address)?
                };
                let shown = String::from_utf8_lossy(&literal).into_owned();
                let found = if literal.is_empty() {
                    if empty_ok {
                        target::open_dirfd(tid, path.dirfd)
                    } else {
                        Err(libc::ENOENT)
                    }
                } else {
                    self.lookup(tid, tgid, path.dirfd, &literal, follow, 0)
                };
                Ok((shown, found.and_then(|fd| self.located(fd))))
            }
        }
    }

    /// Reads the name `path` creates, removes or renames: the directory it
    /// is in and its last component. Returns the pathname as the target
    /// wrote it too.
    fn entry(&self, tid: u32, tgid: u32, path: PathArg) -> Result<(String, Entry), Errno> {
        let literal = target::read_cstring(tid, path.address)?;
        let entry = self.entry_of(tid, tgid, path.dirfd, &literal)?;
        Ok((String::from_utf8_lossy(&literal).into_owned(), entry))
    }

    /// The directory and last component of `literal`, a pathname thread
    /// `tid` already wrote, relative to its `dirfd`.
    fn entry_of(&self, tid: u32, tgid: u32, dirfd: i32, literal: &[u8]) -> Result<Entry, Errno> {
        if literal.is_empty() {
            return Err(libc::ENOENT);
        }
        let trimmed_len =
            literal.len() - literal.iter().rev().take_while(|byte| **byte == b'/').count();
        let trimmed = &literal[..trimmed_len];
        if trimmed.is_empty() {
            // The root directory itself: it cannot be created, removed or
            // renamed.
            return Err(libc::EBUSY);
        }
        let (parent, last) = match trimmed.iter().rposition(|byte| *byte == b'/') {
            Some(0) => (&b"/"[..], &trimmed[1..]),
            Some(slash) => (&trimmed[..slash], &trimmed[slash + 1..]),
            None => (&b"."[..], trimmed),
        };
        if last == b"." || last == b".." {
            return Err(libc::EINVAL);
        }
        let parent = self.lookup(tid, tgid, dirfd, parent, true, libc::O_DIRECTORY)?;
        let parent_path = self.policy_path(&fd_path(parent.as_raw_fd())?)?;
        let last_shown = String::from_utf8_lossy(last);
        let policy_path = if parent_path.ends_with('/') {
            format!("{parent_path}{last_shown}")
        } else {
            format!("{parent_path}/{last_shown}")
        };
        // Keep a trailing slash: the kernel checks it against the file.
        let name =
            CString::new(&literal[trimmed.len() - last.len()..]).map_err(|_| libc::EINVAL)?;
        Ok(Entry {
            parent,
            name,
            path: policy_path,
        })
    }
}

/// Rewrites a leading `/proc/self` to `/proc/<tgid>` and a leading
/// `/proc/thread-self` to `/proc/<tgid>/task/<tid>`, the files they name
/// for the target.
fn translate_proc_self(literal: &[u8], tgid: u32, tid: u32) -> Vec<u8> {
    let rewrites = [
        (&b"/proc/self"[..], format!("/proc/{tgid}")),
        (
            &b"/proc/thread-self"[..],
            format!("/proc/{tgid}/task/{tid}"),
        ),
    ];
    for (prefix, replacement) in rewrites {
        if let Some(rest) = literal.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with(b"/") {
                return [replacement.as_bytes(), rest].concat();
            }
        }
    }
    literal.to_vec()
}

/// Refuses a file the supervisor must not hand out for the target although
/// the policy may allow its path: a `/proc` file of another process (the
/// supervisor's own included), which the supervisor's credentials may
/// reach, and `/dev/tty`, which would be the supervisor's terminal.
fn guard(found: &Located, tgid: u32) -> Result<(), Errno> {
    let fd = found.fd.as_raw_fd();
    // SAFETY: an all-zero statfs is valid; fstatfs fills it.
    let mut filesystem: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open; `filesystem` is a valid buffer.
    if unsafe { libc::fstatfs(fd, &mut filesystem) } != 0 {
        return Err(last_errno());
    }
    if filesystem.f_type as u64 == PROC_SUPER_MAGIC {
        let canonical = fd_path(fd)?;
        let own = tgid.to_string();
        let process = canonical
            .split(|byte| *byte == b'/')
            .find(|component| !component.is_empty() && component.iter().all(u8::is_ascii_digit));
        if process.is_some_and(|process| process != own.as_bytes()) {
            return Err(libc::EACCES);
        }
    }
    // SAFETY: an all-zero stat is valid; fstat fills it.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open; `stat` is a valid buffer.
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(last_errno());
    }
    if stat.st_mode & libc::S_IFMT == libc::S_IFCHR
        && (libc::major(stat.st_rdev), libc::minor(stat.st_rdev)) == DEV_TTY
    {
        return Err(libc::ENXIO);
    }
    Ok(())
}

/// Whether `fd` (an `O_PATH` descriptor) refers to a symbolic link.
fn is_symlink(fd: &OwnedFd) -> bool {
    // SAFETY: an all-zero stat is valid; fstat fills it.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open; `stat` is a valid buffer.
    let stated = unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } == 0;
    stated && stat.st_mode & libc::S_IFMT == libc::S_IFLNK
}

/// `/proc/self/fd/<fd>`: the path that reaches the file `fd` refers to in
/// a call that takes a path.
fn magic_path(fd: &OwnedFd) -> CString {
    CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd())).expect("a path without NUL")
}

/// The canonical path of the file `fd` refers to.
fn fd_path(fd: RawFd) -> Result<Vec<u8>, Errno> {
    std::fs::read_link(format!("/proc/self/fd/{fd}"))
        .map(|path| path.into_os_string().into_vec())
        .map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))
}

/// Clears the `O_NONBLOCK` the supervisor opened `fd` with unless `flags`
/// (the target's) asked for it.
fn restore_blocking(fd: OwnedFd, flags: i32) -> Result<OwnedFd, Errno> {
    if flags & libc::O_NONBLOCK != 0 {
        return Ok(fd);
    }
    // SAFETY: `fd` is open.
    let status = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    // SAFETY: `fd` is open.
    if status < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, status & !libc::O_NONBLOCK) } < 0
    {
        return Err(last_errno());
    }
    Ok(fd)
}

/// `openat2(dirfd, path, { flags, resolve })`, retried on the `EAGAIN` it
/// answers when a concurrent rename may have let `..` escape.
fn openat2(dirfd: RawFd, path: &CString, flags: i32, resolve: u64) -> Result<OwnedFd, Errno> {
    // SAFETY: an all-zero open_how is valid.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = flags as u64;
    how.resolve = resolve;
    for _ in 0..16 {
        // SAFETY: a NUL-terminated path and an open_how of the size given.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dirfd,
                path.as_ptr(),
                &how as *const libc::open_how,
                std::mem::size_of::<libc::open_how>(),
            )
        };
        if fd >= 0 {
            // SAFETY: a descriptor this call just opened.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) });
        }
        let errno = last_errno();
        if errno != libc::EAGAIN {
            return Err(errno);
        }
    }
    Err(libc::EAGAIN)
}

/// Reads the times a `utimensat`-family call points to, as the two
/// `timespec`s `utimensat(2)` takes (`None` for the current time).
fn read_times(tid: u32, times: Times) -> Result<Option<[libc::timespec; 2]>, Errno> {
    let pair = |address: u64| -> Result<[i64; 4], Errno> {
        let bytes = target::read_bytes(tid, address, 32)?;
        let mut words = [0i64; 4];
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(8)) {
            *word = i64::from_ne_bytes(chunk.try_into().expect("eight bytes"));
        }
        Ok(words)
    };
    let timespec = |seconds: i64, nanoseconds: i64| libc::timespec {
        tv_sec: seconds,
        tv_nsec: nanoseconds,
    };
    Ok(match times {
        Times::Now => None,
        Times::Timespec(address) => {
            let [a_sec, a_nsec, m_sec, m_nsec] = pair(address)?;
            Some([timespec(a_sec, a_nsec), timespec(m_sec, m_nsec)])
        }
        Times::Timeval(address) => {
            let [a_sec, a_usec, m_sec, m_usec] = pair(address)?;
            if !(0..1_000_000).contains(&a_usec) || !(0..1_000_000).contains(&m_usec) {
                return Err(libc::EINVAL);
            }
            Some([
                timespec(a_sec, a_usec * 1000),
                timespec(m_sec, m_usec * 1000),
            ])
        }
        Times::Utimbuf(address) => {
            let bytes = target::read_bytes(tid, address, 16)?;
            let word =
                |at: usize| i64::from_ne_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
            Some([timespec(word(0), 0), timespec(word(8), 0)])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `*at` stat and access calls, older and newer, take the pathname
    /// after the directory descriptor; `statx` and `faccessat2` are
    /// answered like `newfstatat` and `faccessat`.
    #[test]
    fn decode_reads_statx_and_faccessat2_like_their_older_forms() {
        let args = [7, 0x1000, 0, 0, 0, 0];
        let path = PathArg {
            dirfd: 7,
            address: 0x1000,
        };
        let object = Object::Path {
            path,
            follow: true,
            empty_ok: false,
        };
        for (nr, operation) in [
            (libc::SYS_newfstatat, "stat"),
            (libc::SYS_statx, "stat"),
            (libc::SYS_faccessat, "access"),
            (libc::SYS_faccessat2, "access"),
        ] {
            assert_eq!(
                decode(nr, &args),
                Some(Call::Inspect { operation, object }),
                "syscall {nr}"
            );
        }
    }

    /// `execveat(dirfd, pathname, argv, envp, flags)` names its file with
    /// its first two arguments and its flags, never with `dirfd` alone.
    #[test]
    fn decode_reads_execveat_pathname_relative_to_its_dirfd() {
        let args = [5, 0x2000, 0x3000, 0x4000, libc::AT_EMPTY_PATH as u64, 0];
        assert_eq!(
            decode(libc::SYS_execveat, &args),
            Some(Call::Exec {
                object: Object::Path {
                    path: PathArg {
                        dirfd: 5,
                        address: 0x2000
                    },
                    follow: true,
                    empty_ok: true,
                }
            })
        );
    }

    #[test]
    fn translate_proc_self_names_the_target() {
        assert_eq!(
            translate_proc_self(b"/proc/self/status", 10, 11),
            b"/proc/10/status"
        );
        assert_eq!(translate_proc_self(b"/proc/self", 10, 11), b"/proc/10");
        assert_eq!(
            translate_proc_self(b"/proc/thread-self/comm", 10, 11),
            b"/proc/10/task/11/comm"
        );
        assert_eq!(
            translate_proc_self(b"/proc/selfish", 10, 11),
            b"/proc/selfish"
        );
        assert_eq!(translate_proc_self(b"proc/self", 10, 11), b"proc/self");
    }
}
