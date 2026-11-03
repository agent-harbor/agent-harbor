// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux system calls the broker's peer identification rests on, each
//! wrapped once with its error handling.
//!
//! * Per-message sender identity: `SO_PASSCRED` makes the kernel attach the
//!   sending process's `SCM_CREDENTIALS` to every message, and `SO_PASSPIDFD`
//!   (Linux 6.5) a pidfd for it (`SCM_PIDFD`), see
//!   [unix(7)](https://man7.org/linux/man-pages/man7/unix.7.html). Unlike
//!   `SO_PEERCRED`, which records whoever called `connect(2)`, these name the
//!   process that wrote the bytes, so a socket handed to another process (by
//!   `fork`, `SCM_RIGHTS` or an inherited descriptor) is identified as that
//!   other process.
//! * Liveness: `pidfd_send_signal(2)` with signal 0. While the process a pidfd
//!   refers to is alive, its pid cannot be given to another process, so
//!   `/proc/<pid>` opened before a successful liveness check is that process's.
//! * The pid a pidfd refers to, in this PID namespace: the `Pid:` line of
//!   `/proc/self/fdinfo/<pidfd>` (`-1` once it has exited, `0` when it is not
//!   visible from here), see
//!   [pidfd_open(2)](https://man7.org/linux/man-pages/man2/pidfd_open.2.html).

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

/// `SCM_PIDFD` (Linux 6.5, `include/linux/socket.h`); the libc crate does not
/// name it yet.
const SCM_PIDFD: libc::c_int = 0x04;

/// `CAP_SYS_PTRACE` (`uapi/linux/capability.h`), the capability number the
/// `libc` crate does not expose. A process with it in its effective set may
/// `ptrace`/`PTRACE_MODE_READ` any process, which is what a cross-uid custodian
/// needs to read its clients' `/proc/<pid>/exe` and `maps`.
const CAP_SYS_PTRACE: u32 = 19;

/// Ask the kernel to attach the sender's credentials and a pidfd for it to
/// every message received on `socket`. On a listening socket the setting is
/// inherited by the sockets it accepts. Fails on a kernel without
/// `SO_PASSPIDFD` (before 6.5), which the broker treats as fatal: without it a
/// sender's pid could be reused before it is checked.
pub fn enable_per_message_credentials(socket: RawFd) -> io::Result<()> {
    set_int_option(socket, libc::SO_PASSCRED, 1)?;
    set_int_option(socket, libc::SO_PASSPIDFD, 1)
}

fn set_int_option(socket: RawFd, option: libc::c_int, value: libc::c_int) -> io::Result<()> {
    // SAFETY: `value` is a valid c_int for the duration of the call.
    let rc = unsafe {
        libc::setsockopt(
            socket,
            libc::SOL_SOCKET,
            option,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// What one `recvmsg(2)` returned: the bytes and the identity the kernel
/// attached to them.
pub struct ReceivedSegment {
    /// The bytes read; empty at end of stream.
    pub bytes: Vec<u8>,
    /// The sender's `SCM_CREDENTIALS`, when attached.
    pub credentials: Option<libc::ucred>,
    /// The sender's `SCM_PIDFD`: `Ok` with the descriptor, `Err` with the
    /// errno the kernel put in its place (a sender that could not be given a
    /// pidfd, such as one already reaped), or `None` when none was attached.
    pub pidfd: Option<Result<OwnedFd, i32>>,
    /// The kernel truncated the control data (`MSG_CTRUNC`).
    pub control_truncated: bool,
}

/// One `recvmsg(2)` of at most `max` bytes from `socket`, collecting
/// `SCM_CREDENTIALS` and `SCM_PIDFD`. Descriptors arrive close-on-exec
/// (`MSG_CMSG_CLOEXEC`). A stream socket never merges, into one read, bytes
/// that carry different credentials, so the identity describes every byte
/// returned.
pub fn receive_segment(socket: RawFd, max: usize) -> io::Result<ReceivedSegment> {
    let mut bytes = vec![0u8; max];
    // u64 storage keeps the control buffer aligned for cmsghdr.
    let mut control = [0u64; 32];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: an all-zero msghdr is a valid empty header.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iov;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    // glibc exposes size_t here, while musl exposes socklen_t. This fixed
    // 256-byte buffer fits either ABI; let the field choose its integer type.
    header.msg_controllen = std::mem::size_of_val(&control) as _;
    let received = loop {
        // SAFETY: `header` points at `iov` (into `bytes`) and `control`, both
        // alive and sized as declared.
        let rc = unsafe { libc::recvmsg(socket, &mut header, libc::MSG_CMSG_CLOEXEC) };
        if rc >= 0 {
            break rc as usize;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    };
    bytes.truncate(received);
    let mut segment = ReceivedSegment {
        bytes,
        credentials: None,
        pidfd: None,
        control_truncated: header.msg_flags & libc::MSG_CTRUNC != 0,
    };
    // SAFETY: the CMSG_* macros walk the control buffer the kernel filled,
    // bounded by `msg_controllen`.
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&header) };
    while !cmsg.is_null() {
        // SAFETY: `cmsg` is a header inside the control buffer.
        let (level, kind) = unsafe { ((*cmsg).cmsg_level, (*cmsg).cmsg_type) };
        // SAFETY: CMSG_DATA points at the payload of this header.
        let data = unsafe { libc::CMSG_DATA(cmsg) };
        if level == libc::SOL_SOCKET && kind == libc::SCM_CREDENTIALS {
            // SAFETY: an SCM_CREDENTIALS payload is a struct ucred; it may be
            // unaligned within the buffer.
            segment.credentials = Some(unsafe { std::ptr::read_unaligned(data.cast()) });
        } else if level == libc::SOL_SOCKET && kind == SCM_PIDFD {
            // SAFETY: an SCM_PIDFD payload is one int.
            let fd: libc::c_int = unsafe { std::ptr::read_unaligned(data.cast()) };
            segment.pidfd = Some(if fd >= 0 {
                // SAFETY: the kernel installed this descriptor for us.
                Ok(unsafe { OwnedFd::from_raw_fd(fd) })
            } else {
                Err(-fd)
            });
        } else if level == libc::SOL_SOCKET && kind == libc::SCM_RIGHTS {
            // A client may not smuggle descriptors in; close any it sent.
            close_rights(cmsg);
        }
        // SAFETY: advances within the same control buffer.
        cmsg = unsafe { libc::CMSG_NXTHDR(&header, cmsg) };
    }
    Ok(segment)
}

fn close_rights(cmsg: *const libc::cmsghdr) {
    // SAFETY: `cmsg` is an SCM_RIGHTS header; its payload is an array of ints
    // filling cmsg_len minus the header.
    unsafe {
        let header_len = libc::CMSG_LEN(0) as usize;
        // musl's cmsg_len is socklen_t too. Normalize to the address-sized
        // type before subtracting the header or indexing the bounded payload.
        let control_len: usize = (*cmsg).cmsg_len as _;
        let count = control_len.saturating_sub(header_len) / std::mem::size_of::<libc::c_int>();
        let data = libc::CMSG_DATA(cmsg).cast::<libc::c_int>();
        for index in 0..count {
            let fd = std::ptr::read_unaligned(data.add(index));
            if fd >= 0 {
                libc::close(fd);
            }
        }
    }
}

/// Whether the process `pidfd` refers to is still alive (it may be a zombie
/// that has not been reaped; its pid is still not reusable then).
pub fn pidfd_alive(pidfd: BorrowedFd<'_>) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    rc == 0
}

/// The pid `pidfd` refers to in this PID namespace: `Some(pid > 0)`, or
/// `Some(-1)` once the process exited, or `Some(0)` when it is not visible
/// here. `None` when fdinfo has no `Pid:` line (not a pidfd).
pub fn pidfd_pid(pidfd: BorrowedFd<'_>) -> io::Result<Option<i32>> {
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()))?;
    Ok(parse_fdinfo_pid(&fdinfo))
}

/// The `Pid:` field of a pidfd's fdinfo.
pub fn parse_fdinfo_pid(fdinfo: &str) -> Option<i32> {
    fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|value| value.trim().parse().ok())
}

/// `open(2)` with `flags | O_CLOEXEC`.
pub fn open(path: &Path, flags: libc::c_int) -> io::Result<OwnedFd> {
    let path = c_path(path)?;
    // SAFETY: `path` is a valid NUL-terminated string.
    let fd = unsafe { libc::open(path.as_ptr(), flags | libc::O_CLOEXEC) };
    owned(fd)
}

/// `openat(2)` relative to `dir`, with `flags | O_CLOEXEC`.
pub fn openat(dir: BorrowedFd<'_>, name: &str, flags: libc::c_int) -> io::Result<OwnedFd> {
    let name = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `dir` is an open directory and `name` a valid C string.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
    owned(fd)
}

/// The whole contents of `name` under `dir`, as text.
pub fn read_at(dir: BorrowedFd<'_>, name: &str) -> io::Result<String> {
    use std::io::Read as _;
    let fd = openat(dir, name, libc::O_RDONLY)?;
    let mut text = String::new();
    std::fs::File::from(fd).read_to_string(&mut text)?;
    Ok(text)
}

/// `readlinkat(2)` of `name` under `dir`. For `/proc/<pid>/exe` this is the
/// kernel's path of the running executable, with ` (deleted)` appended when
/// it was unlinked.
pub fn readlink_at(dir: BorrowedFd<'_>, name: &str) -> io::Result<PathBuf> {
    let name = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut buffer = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: `buffer` is writable for its length.
    let len = unsafe {
        libc::readlinkat(
            dir.as_raw_fd(),
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if len < 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(len as usize);
    let name = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(buffer);
    Ok(PathBuf::from(name))
}

/// `fstat(2)`.
pub fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    // SAFETY: an all-zero stat is a valid output buffer.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `stat` writable.
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) };
    if rc == 0 {
        Ok(stat)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `lstat(2)`: the path itself, not what a symlink points to.
pub fn lstat(path: &Path) -> io::Result<libc::stat> {
    let path = c_path(path)?;
    // SAFETY: as for fstat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a valid C string and `stat` writable.
    let rc = unsafe { libc::lstat(path.as_ptr(), &mut stat) };
    if rc == 0 {
        Ok(stat)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether this process's effective capability set holds `CAP_SYS_PTRACE`,
/// which a custodian running as another uid than its clients needs to read
/// their `/proc/<pid>/exe` and `maps` (`ptrace_may_access`,
/// `PTRACE_MODE_READ_FSCREDS`, see
/// [ptrace(2)](https://man7.org/linux/man-pages/man2/ptrace.2.html) § "Ptrace
/// access mode checking").
pub fn has_cap_sys_ptrace() -> io::Result<bool> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
        .ok_or_else(|| io::Error::other("no CapEff line in /proc/self/status"))?;
    Ok(effective & (1u64 << CAP_SYS_PTRACE) != 0)
}

/// This process's effective uid.
pub fn effective_uid() -> u32 {
    // SAFETY: geteuid cannot fail.
    unsafe { libc::geteuid() }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a descriptor the kernel just returned to us.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fdinfo_pid_is_parsed() {
        assert_eq!(
            parse_fdinfo_pid("pos:\t0\nflags:\t02000002\nPid:\t4242\nNSpid:\t4242\n"),
            Some(4242)
        );
        assert_eq!(parse_fdinfo_pid("Pid:\t-1\n"), Some(-1));
        assert_eq!(parse_fdinfo_pid("pos:\t0\n"), None);
    }

    #[test]
    fn a_pidfd_of_this_process_is_alive_and_names_its_pid() {
        // SAFETY: pidfd_open of our own pid.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0) };
        let pidfd = owned(fd as libc::c_int).expect("pidfd_open");
        assert!(pidfd_alive(std::os::fd::AsFd::as_fd(&pidfd)));
        assert_eq!(
            pidfd_pid(std::os::fd::AsFd::as_fd(&pidfd)).expect("fdinfo"),
            // SAFETY: getpid cannot fail.
            Some(unsafe { libc::getpid() })
        );
    }
}
