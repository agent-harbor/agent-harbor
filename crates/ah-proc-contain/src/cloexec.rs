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
//! The pipes this crate makes on every platform, and the descriptors it
//! receives, go through here (Linux-only code calls `pipe2(O_CLOEXEC)`
//! itself). Apple's platforms have neither call (no `pipe2`, no
//! `MSG_CMSG_CLOEXEC`, no `SOCK_CLOEXEC`). There [`pipe`] and
//! [`after_receive`] set the flag right after the descriptor is made, which
//! leaves the window as short as those calls allow, and still open (the Rust
//! standard library's own pipes and socket pairs have the same window there).
//! The pipe that carries the launch's secrets has no window there either:
//! [`secret_pipe`] makes it with [`fifo_pipe`], whose ends `open` creates
//! close-on-exec, which it does atomically on every platform.

pub(crate) use platform::{RECVMSG_FLAGS, after_receive, pipe, secret_pipe};

use std::io;
use std::os::fd::{AsRawFd as _, BorrowedFd};

/// Set or clear `O_NONBLOCK` on `fd`, leaving its other status flags as they
/// are.
pub(crate) fn set_nonblocking(fd: BorrowedFd<'_>, on: bool) -> io::Result<()> {
    // SAFETY: a borrowed, so open, descriptor and a valid command.
    let status = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if status < 0 {
        return Err(io::Error::last_os_error());
    }
    let wanted = if on {
        status | libc::O_NONBLOCK
    } else {
        status & !libc::O_NONBLOCK
    };
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, wanted) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A pipe, `(read, write)`, with no moment at which either end is
/// inheritable, made without `pipe2`: a FIFO in a fresh directory only this
/// user can enter, each end opened with `O_CLOEXEC` (which `open` sets as it
/// makes the descriptor, on every platform:
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html>),
/// and its name removed before this returns. Both ends block, as a pipe's do.
///
/// [`secret_pipe`] uses it where there is no `pipe2`. It is compiled for tests
/// everywhere, so that Linux runs this same code, and races it.
#[cfg(any(
    test,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "illumos"
    ))
))]
pub(crate) fn fifo_pipe() -> io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{AsFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::Builder::new().prefix("ahfifo").tempdir()?;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
    let path = directory.path().join("fifo");
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a NUL-terminated path.
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let open = |flags: libc::c_int| -> io::Result<OwnedFd> {
        // SAFETY: a NUL-terminated path, and no `O_CREAT`, so no mode.
        let fd = unsafe { libc::open(name.as_ptr(), flags | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `open` succeeded, so it is an open descriptor nothing else
        // owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    };
    // The read end first, without waiting for a writer; then the write end,
    // which finds that reader and so does not wait either.
    let read = open(libc::O_RDONLY | libc::O_NONBLOCK)?;
    let write = open(libc::O_WRONLY)?;
    // From here on nothing can open it by name.
    std::fs::remove_file(&path)?;
    directory.close()?;
    set_nonblocking(read.as_fd(), false)?;
    Ok((read, write))
}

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

    /// The pipe that carries the launch's secrets: [`pipe`], which has no
    /// window here.
    pub(crate) fn secret_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        pipe(0)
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
/// documentation for the window that leaves), except on the pipe that
/// carries secrets, which [`super::fifo_pipe`] makes with no window.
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

    /// The pipe that carries the launch's secrets: a FIFO whose ends are
    /// opened close-on-exec, so that unlike [`pipe`] it has no window.
    pub(crate) fn secret_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        super::fifo_pipe()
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
    use std::os::fd::OwnedFd;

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

    /// The FIFO pipe [`secret_pipe`] uses where there is no `pipe2`: both ends
    /// close-on-exec and blocking, a FIFO, nameless, and what is written into
    /// it is read back, then end of file.
    #[test]
    fn a_fifo_pipe_is_close_on_exec_blocking_and_nameless() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::fs::FileTypeExt as _;
        logged(
            "a_fifo_pipe_is_close_on_exec_blocking_and_nameless",
            |log| {
                let (read, write) = fifo_pipe().map_err(|e| format!("FIFO pipe: {e}"))?;
                for (end, fd) in [("read", &read), ("write", &write)] {
                    ensure!(
                        log,
                        descriptor_flags(fd) & libc::FD_CLOEXEC != 0,
                        "the {end} end is close-on-exec"
                    );
                    ensure!(
                        log,
                        status_flags(fd) & libc::O_NONBLOCK == 0,
                        "the {end} end blocks"
                    );
                }
                let read = std::fs::File::from(read);
                let kind = read.metadata().map_err(|e| format!("fstat: {e}"))?.file_type();
                ensure!(log, kind.is_fifo(), "the read end is a FIFO: {kind:?}");
                #[cfg(target_os = "linux")]
                {
                    let name = std::fs::read_link(format!("/proc/self/fd/{}", read.as_raw_fd()))
                        .map_err(|e| format!("read the name: {e}"))?;
                    ensure!(
                        log,
                        name.to_string_lossy().ends_with(" (deleted)"),
                        "its name is removed: {name:?}"
                    );
                }
                std::fs::File::from(write)
                    .write_all(b"through")
                    .map_err(|e| format!("write: {e}"))?;
                let mut seen = Vec::new();
                (&read).read_to_end(&mut seen).map_err(|e| format!("read: {e}"))?;
                ensure!(
                    log,
                    seen == b"through",
                    "read back, then end of file: {seen:?}"
                );
                Ok(())
            },
        );
    }

    /// #666 where there is no `pipe2`: the FIFO pipe's ends are close-on-exec
    /// from the moment `open` makes them, so a child that another thread
    /// spawns meanwhile never holds either ([`crate::test_inheritance`]). Linux
    /// runs the same [`fifo_pipe`] Apple platforms use for the secrets pipe.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(inheritance_race)]
    fn a_child_another_thread_spawns_never_holds_a_fifo_pipe() {
        const NAME: &str = "a_child_another_thread_spawns_never_holds_a_fifo_pipe";
        logged(NAME, |log| {
            crate::test_inheritance::no_child_holds_what_was_made(
                log,
                (module_path!(), NAME),
                "FIFO pipes",
                // A FIFO pipe takes far longer to make than its window lasts:
                // more children, for as many chances to fork in the window.
                10 * crate::test_inheritance::SPAWNS,
                || {
                    let (read, write) = fifo_pipe()?;
                    Ok(vec![read, write])
                },
            )
        });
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
