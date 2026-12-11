// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Descriptors that are close-on-exec from the moment they exist (#666).
//!
//! The descriptor table belongs to the process, not to a thread. A descriptor
//! made inheritable and marked close-on-exec afterwards (`pipe`, then
//! `fcntl(F_SETFD, FD_CLOEXEC)`) is inheritable in between, and a child that
//! another thread forks in that window keeps it across its `exec`: a
//! launch-secrets pipe's read end, in a process the launch was not for, which
//! can then read the secrets the server writes into it. Only the kernel can
//! close that window, by creating the descriptor with the flag already set:
//! `pipe2(O_CLOEXEC)` for a pipe
//! (<https://man7.org/linux/man-pages/man2/pipe.2.html>) and
//! `MSG_CMSG_CLOEXEC` for the descriptors `recvmsg` installs
//! (<https://man7.org/linux/man-pages/man2/recvmsg.2.html>, which received
//! descriptors otherwise get without the flag, for as long as they are held).
//! A command that is meant to inherit one clears the flag in its own child,
//! between `fork` and `exec`
//! ([`crate::launch_secrets::attach_descriptor`]), and nowhere else.
//!
//! Every pipe this crate makes, and every descriptor it receives, goes
//! through here, so the one place that cannot be atomic is this module.
//! Apple's platforms have neither call (no `pipe2`, no `MSG_CMSG_CLOEXEC`,
//! no `SOCK_CLOEXEC`), so there the flag is set right after the descriptor is
//! made: the window is as short as the platform allows, and still open (the
//! Rust standard library's own pipes and socket pairs have the same window on
//! those platforms).

pub(crate) use platform::{RECVMSG_FLAGS, after_receive, pipe};

/// Where the kernel sets the flag as it makes the descriptor: each of these
/// has both `pipe2` and `MSG_CMSG_CLOEXEC` (and the `libc` crate exposes
/// them).
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "illumos"
))]
mod platform {
    use std::io;
    use std::os::fd::{FromRawFd as _, OwnedFd, RawFd};

    /// A pipe, `(read, write)`, whose ends are close-on-exec from creation.
    /// `flags` are file status flags both ends also get (`O_NONBLOCK`; `0`
    /// for none).
    pub(crate) fn pipe(flags: libc::c_int) -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds: [RawFd; 2] = [-1; 2];
        // SAFETY: `fds` has room for the two descriptors `pipe2` writes.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` succeeded, so each is an open descriptor nothing
        // else owns.
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    /// The `recvmsg` flags under which the kernel installs every descriptor
    /// it receives close-on-exec.
    pub(crate) const RECVMSG_FLAGS: libc::c_int = libc::MSG_CMSG_CLOEXEC;

    /// Nothing to do: [`RECVMSG_FLAGS`] had the kernel set the flag.
    pub(crate) fn after_receive(_received: &OwnedFd) -> io::Result<()> {
        Ok(())
    }
}

/// Apple's platforms, and any other without `pipe2` and `MSG_CMSG_CLOEXEC`:
/// the flag is set as soon as the descriptor exists (see the module's
/// documentation for the window that leaves).
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "illumos"
)))]
mod platform {
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};

    /// A pipe, `(read, write)`, whose ends are marked close-on-exec right after
    /// `pipe` made them, before anything else, then given the file status
    /// `flags` (`O_NONBLOCK`; `0` for none).
    pub(crate) fn pipe(flags: libc::c_int) -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds: [RawFd; 2] = [-1; 2];
        // SAFETY: `fds` has room for the two descriptors `pipe` writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe` succeeded, so each is an open descriptor nothing else
        // owns.
        let pair = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&pair.0, &pair.1] {
            set_close_on_exec(fd)?;
        }
        if flags != 0 {
            for fd in [&pair.0, &pair.1] {
                // SAFETY: an open descriptor and valid commands.
                let current = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
                if current < 0
                    || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, current | flags) } != 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(pair)
    }

    /// No flag makes `recvmsg` install the descriptors close-on-exec here:
    /// [`after_receive`] marks each one.
    pub(crate) const RECVMSG_FLAGS: libc::c_int = 0;

    /// Mark a descriptor `recvmsg` just installed close-on-exec.
    pub(crate) fn after_receive(received: &OwnedFd) -> io::Result<()> {
        set_close_on_exec(received)
    }

    /// Set `FD_CLOEXEC` on a descriptor that could not be created with it.
    fn set_close_on_exec(fd: &OwnedFd) -> io::Result<()> {
        // SAFETY: an open descriptor and a valid command.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::{ensure, logged};
    use std::os::fd::{AsRawFd as _, OwnedFd};

    fn descriptor_flags(fd: &OwnedFd) -> libc::c_int {
        // SAFETY: querying an open descriptor.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) }
    }

    fn status_flags(fd: &OwnedFd) -> libc::c_int {
        // SAFETY: querying an open descriptor.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) }
    }

    /// Both ends are close-on-exec, and get the status flags asked for and no
    /// others.
    #[test]
    fn both_ends_are_close_on_exec_with_the_flags_asked_for() {
        logged(
            "both_ends_are_close_on_exec_with_the_flags_asked_for",
            |log| {
                for (flags, nonblocking) in [(0, false), (libc::O_NONBLOCK, true)] {
                    let (read, write) = pipe(flags).map_err(|e| format!("pipe: {e}"))?;
                    for (end, fd) in [("read", &read), ("write", &write)] {
                        ensure!(
                            log,
                            descriptor_flags(fd) & libc::FD_CLOEXEC != 0,
                            "the {end} end is close-on-exec (flags {flags:#x})"
                        );
                        ensure!(
                            log,
                            (status_flags(fd) & libc::O_NONBLOCK != 0) == nonblocking,
                            "the {end} end is non-blocking exactly when asked (flags {flags:#x})"
                        );
                    }
                }
                Ok(())
            },
        );
    }

    /// A descriptor received with [`RECVMSG_FLAGS`] is close-on-exec once
    /// [`after_receive`] has run, whichever of the two set it.
    #[test]
    fn a_received_descriptor_is_close_on_exec() {
        logged("a_received_descriptor_is_close_on_exec", |log| {
            let (a, b) =
                std::os::unix::net::UnixStream::pair().map_err(|e| format!("socket pair: {e}"))?;
            let (read, _write) = pipe(0).map_err(|e| format!("pipe: {e}"))?;
            crate::fd_passing::send_fds(&a, &[read.as_raw_fd()], b"x")
                .map_err(|e| format!("send: {e}"))?;
            let mut data = [0u8; 1];
            let (received, _) = crate::fd_passing::recv_fds(&b, 1, &mut data)
                .map_err(|e| format!("receive: {e}"))?;
            ensure!(log, received.len() == 1, "one descriptor received");
            for fd in &received {
                ensure!(
                    log,
                    descriptor_flags(fd) & libc::FD_CLOEXEC != 0,
                    "the received descriptor {} is close-on-exec",
                    fd.as_raw_fd()
                );
            }
            Ok(())
        });
    }
}
