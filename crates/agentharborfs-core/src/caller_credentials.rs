// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Making a host open with the calling process's credentials.
//!
//! In interpose mode [`crate::FsCore::fd_open`] opens host paths outside the
//! workspace (read-only passthrough, writable carve-outs, overlay-backed
//! cache reads), and the daemon passes the descriptor to the interposed
//! process over `SCM_RIGHTS`. The kernel checks such an open against the
//! daemon's identity, not the caller's, so a daemon running as root opened
//! `/etc/shadow`, or created files in a root-owned carve-out, for any session
//! user
//! (`issues/2026-12-10-the-per-session-agentharborfs-daemon-runs-as-root-so-an-interposed-process-opens-host-files-with-roots-rights.org`).
//! The snapshots daemon now starts the per-session daemon as the session
//! user; this module is the defence in depth for a daemon that has root's
//! rights all the same (started by hand, or by another launcher). On Linux
//! it switches the calling thread's filesystem uid and gid and its
//! supplementary groups to the caller's for the duration of the open.
//!
//! Linux keeps credentials per thread, and `setfsuid(2)`/`setfsgid(2)` change
//! only the calling thread's. The C library's `setgroups(3)` changes every
//! thread of the process (glibc and musl broadcast it to all threads), so the
//! thread's groups are set with the raw system call, which does not. A
//! filesystem uid change away from 0 clears the effective file-system
//! capabilities (`CAP_DAC_OVERRIDE`, `CAP_DAC_READ_SEARCH`, `CAP_FOWNER`, ...)
//! and the change back to 0 restores them, unless `SECBIT_NO_SETUID_FIXUP` is
//! set. With that bit set the switch would leave root's override in place, so
//! the open is refused instead.
//!
//! References:
//! - <https://man7.org/linux/man-pages/man2/setfsuid.2.html>
//! - <https://man7.org/linux/man-pages/man2/setgroups.2.html> ("C library/kernel differences")
//! - <https://man7.org/linux/man-pages/man7/capabilities.7.html> ("Effect of user ID changes on capabilities")
//! - <https://man7.org/linux/man-pages/man7/credentials.7.html>
//!
//! On other Unix systems the open runs unchanged. macOS has no supported
//! per-thread filesystem identity (`pthread_setugid_np` is deprecated), and
//! there the session daemon's own identity, set when it is started, is the
//! only control.

use std::io;

/// The identity a host open is made for.
#[derive(Clone, Debug, PartialEq, Eq)]
// Only the Linux switch reads the fields; elsewhere the open runs unchanged.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct CallerIdentity {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    /// The supplementary groups; listing the primary group is optional.
    pub(crate) groups: Vec<u32>,
}

/// Runs `open` with the calling thread's filesystem identity set to
/// `caller`'s when this process has root's rights and the caller is not
/// root, and gives the thread its own identity back afterwards.
///
/// When the switch cannot be made, `open` does not run and the result is
/// `EACCES`: the caller sees the denial an unprivileged open would get.
pub(crate) fn open_as_caller<T>(
    caller: &CallerIdentity,
    open: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    imp::open_as_caller(caller, open)
}

#[cfg(target_os = "linux")]
mod imp {
    use super::CallerIdentity;
    use std::io;

    /// The 32-bit-id system calls. On 32-bit x86 and Arm the plain names
    /// are the legacy 16-bit-id calls.
    #[cfg(any(target_arch = "x86", target_arch = "arm"))]
    mod nr {
        pub(super) const SETGROUPS: libc::c_long = libc::SYS_setgroups32;
        pub(super) const SETFSUID: libc::c_long = libc::SYS_setfsuid32;
        pub(super) const SETFSGID: libc::c_long = libc::SYS_setfsgid32;
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "arm")))]
    mod nr {
        pub(super) const SETGROUPS: libc::c_long = libc::SYS_setgroups;
        pub(super) const SETFSUID: libc::c_long = libc::SYS_setfsuid;
        pub(super) const SETFSGID: libc::c_long = libc::SYS_setfsgid;
    }

    /// `SECBIT_NO_SETUID_FIXUP` from `<linux/securebits.h>`.
    const SECBIT_NO_SETUID_FIXUP: libc::c_int = 1 << 2;

    pub(super) fn open_as_caller<T>(
        caller: &CallerIdentity,
        open: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 || caller.uid == 0 {
            // An unprivileged daemon's own identity already limits the open
            // (the kernel checks it), and a root caller may open anything.
            return open();
        }
        let _restore = ThreadIdentity::switch_to(caller).map_err(|error| {
            tracing::warn!(
                operation = "host_open_as_caller",
                caller_uid = caller.uid,
                caller_gid = caller.gid,
                error = %error,
                "cannot take the caller's identity for a host open; refusing it"
            );
            io::Error::from_raw_os_error(libc::EACCES)
        })?;
        open()
    }

    /// The calling thread's own filesystem identity, given back on drop.
    struct ThreadIdentity {
        fsuid: libc::uid_t,
        fsgid: libc::gid_t,
        groups: Vec<libc::gid_t>,
    }

    impl ThreadIdentity {
        /// Saves the thread's identity, then takes `caller`'s. On an error
        /// the returned guard is dropped, which restores what was saved.
        fn switch_to(caller: &CallerIdentity) -> io::Result<Self> {
            // SAFETY: PR_GET_SECUREBITS takes no further arguments.
            let securebits = unsafe { libc::prctl(libc::PR_GET_SECUREBITS) };
            if securebits < 0 {
                return Err(io::Error::last_os_error());
            }
            if securebits & SECBIT_NO_SETUID_FIXUP != 0 {
                return Err(io::Error::other(
                    "SECBIT_NO_SETUID_FIXUP keeps root's file-system capabilities after setfsuid",
                ));
            }
            let saved = Self {
                fsuid: current_fsuid(),
                fsgid: current_fsgid(),
                groups: thread_groups()?,
            };
            set_thread_groups(&caller.groups)?;
            set_fsgid(caller.gid)?;
            set_fsuid(caller.uid)?;
            Ok(saved)
        }
    }

    impl Drop for ThreadIdentity {
        fn drop(&mut self) {
            // The uid first: back at fsuid 0 the thread regains its
            // file-system capabilities. A thread left with another identity
            // would serve later requests with it, so a failure ends the
            // process rather than continue.
            let restored = set_fsuid(self.fsuid)
                .and_then(|()| set_fsgid(self.fsgid))
                .and_then(|()| set_thread_groups(&self.groups));
            if let Err(error) = restored {
                tracing::error!(
                    operation = "host_open_as_caller",
                    error = %error,
                    "cannot restore the daemon thread's identity after a host open; aborting"
                );
                std::process::abort();
            }
        }
    }

    /// `setfsuid(-1)` changes nothing and returns the current value.
    fn current_fsuid() -> libc::uid_t {
        // SAFETY: an invalid id makes setfsuid(2) a pure query.
        unsafe { libc::syscall(nr::SETFSUID, libc::uid_t::MAX as libc::c_long) as libc::uid_t }
    }

    fn current_fsgid() -> libc::gid_t {
        // SAFETY: an invalid id makes setfsgid(2) a pure query.
        unsafe { libc::syscall(nr::SETFSGID, libc::gid_t::MAX as libc::c_long) as libc::gid_t }
    }

    /// setfsuid(2) reports no error, so the change is read back.
    fn set_fsuid(uid: libc::uid_t) -> io::Result<()> {
        // SAFETY: setfsuid(2) takes a plain id and changes only this thread.
        unsafe { libc::syscall(nr::SETFSUID, uid as libc::c_long) };
        if current_fsuid() == uid {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "setfsuid({uid}) did not take effect"
            )))
        }
    }

    fn set_fsgid(gid: libc::gid_t) -> io::Result<()> {
        // SAFETY: setfsgid(2) takes a plain id and changes only this thread.
        unsafe { libc::syscall(nr::SETFSGID, gid as libc::c_long) };
        if current_fsgid() == gid {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "setfsgid({gid}) did not take effect"
            )))
        }
    }

    /// The calling thread's supplementary groups (getgroups(2) reads the
    /// calling thread's credentials).
    fn thread_groups() -> io::Result<Vec<libc::gid_t>> {
        // SAFETY: a zero size asks only for the count.
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut groups = vec![0; count as usize];
        // SAFETY: the buffer holds `count` entries.
        let filled = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        if filled < 0 {
            return Err(io::Error::last_os_error());
        }
        groups.truncate(filled as usize);
        Ok(groups)
    }

    /// Sets the calling thread's supplementary groups only (the raw system
    /// call, not the C library's process-wide wrapper).
    fn set_thread_groups(groups: &[libc::gid_t]) -> io::Result<()> {
        // SAFETY: the pointer and length describe a live slice; the kernel
        // reads `len` ids from it and does not read it when `len` is 0.
        let rc =
            unsafe { libc::syscall(nr::SETGROUPS, groups.len() as libc::c_long, groups.as_ptr()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::CallerIdentity;
    use std::io;

    pub(super) fn open_as_caller<T>(
        _caller: &CallerIdentity,
        open: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        open()
    }
}
