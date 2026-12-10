// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the supervisor reads from the target of a seccomp notification.
//!
//! A notification carries the target's syscall arguments as numbers: a
//! pathname argument is an address in the *target's* memory, and a relative
//! pathname is relative to a descriptor or the working directory of the
//! *target*. The supervisor is another process, so it reads that memory with
//! `process_vm_readv(2)` and opens the target's directories through
//! `/proc/<tid>/cwd` and `/proc/<tid>/fd/<n>`; it never dereferences a
//! target address in its own memory.
//!
//! The notification names the target by thread id, and the id can name
//! another process by the time the supervisor reads it (the target died and
//! its id was reused). The kernel tells whether the notification is still
//! pending (`SECCOMP_IOCTL_NOTIF_ID_VALID`); the supervisor asks after its
//! last read and before it acts on what it read
//! ([`notification_is_pending`]), as seccomp_unotify(2) prescribes:
//! <https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html>.

use std::ffi::CString;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// An errno to fail the target's call with.
pub(crate) type Errno = i32;

/// The longest pathname the kernel accepts, its NUL included (`PATH_MAX`).
const PATH_MAX: usize = 4096;

/// The unit `read_cstring` reads in. A read never crosses a 4 KiB boundary,
/// so it never spans a readable and an unreadable page (pages are 4 KiB or a
/// multiple of it).
const CHUNK: u64 = 4096;

/// `SECCOMP_IOCTL_NOTIF_ID_VALID`: `_IOW('!', 2, __u64)` from
/// `<linux/seccomp.h>` (`(1 << 30) | (8 << 16) | (0x21 << 8) | 2`).
const SECCOMP_IOCTL_NOTIF_ID_VALID: libc::c_ulong = 0x4008_2102;

/// The errno of the last failed libc call.
fn last_errno() -> Errno {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// Reads up to `buffer.len()` bytes at `address` in the memory of thread
/// `tid`; returns how many it read.
fn read_some(tid: u32, address: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
    let local = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    let remote = libc::iovec {
        iov_base: address as *mut libc::c_void,
        iov_len: buffer.len(),
    };
    // SAFETY: `local` describes `buffer`, which outlives the call; the
    // kernel checks `remote` against the target's address space.
    let read = unsafe { libc::process_vm_readv(tid as libc::pid_t, &local, 1, &remote, 1, 0) };
    if read < 0 {
        return Err(last_errno());
    }
    Ok(read as usize)
}

/// Reads exactly `len` bytes at `address` in the memory of thread `tid`
/// (a `struct timespec[2]` a call points to, for instance).
///
/// Fails with `EFAULT` when any of them is unreadable, as the call would.
pub(crate) fn read_bytes(tid: u32, address: u64, len: usize) -> Result<Vec<u8>, Errno> {
    let mut buffer = vec![0; len];
    if address == 0 || read_some(tid, address, &mut buffer)? != len {
        return Err(libc::EFAULT);
    }
    Ok(buffer)
}

/// Reads the NUL-terminated string at `address` in the memory of thread
/// `tid`, without its NUL.
///
/// Fails as the kernel fails the call: `EFAULT` when the string runs into
/// memory the target cannot read, `ENAMETOOLONG` when it holds no NUL within
/// `PATH_MAX` bytes. `ESRCH` means the target is gone.
pub(crate) fn read_cstring(tid: u32, address: u64) -> Result<Vec<u8>, Errno> {
    if address == 0 {
        return Err(libc::EFAULT);
    }
    let mut string = Vec::new();
    let mut next = address;
    while string.len() < PATH_MAX {
        let room = PATH_MAX - string.len();
        let to_boundary = (CHUNK - next % CHUNK) as usize;
        let mut chunk = vec![0; room.min(to_boundary)];
        let read = match read_some(tid, next, &mut chunk) {
            Ok(0) | Err(libc::EFAULT) => return Err(libc::EFAULT),
            Ok(read) => read,
            Err(errno) => return Err(errno),
        };
        if let Some(end) = chunk[..read].iter().position(|byte| *byte == 0) {
            string.extend_from_slice(&chunk[..end]);
            return Ok(string);
        }
        string.extend_from_slice(&chunk[..read]);
        next += read as u64;
    }
    Err(libc::ENAMETOOLONG)
}

/// Opens `/proc/<tid>/<entry>` as `O_PATH`, following the magic link it is
/// (`cwd`, `fd/<n>`, `root`) to the file the target has there.
fn open_proc_link(tid: u32, entry: &str) -> Result<OwnedFd, Errno> {
    let path = CString::new(format!("/proc/{tid}/{entry}")).map_err(|_| libc::EINVAL)?;
    // SAFETY: a NUL-terminated path; the result is checked.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(last_errno());
    }
    // SAFETY: a descriptor this function just opened and owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens, as `O_PATH`, the file a call of thread `tid` names with `dirfd`:
/// its working directory for `AT_FDCWD`, else its descriptor `dirfd`.
///
/// A relative pathname is relative to it, and with `AT_EMPTY_PATH` (or for a
/// call such as `fstat`) it is the file the call acts on. Fails with `EBADF`
/// when the target has no such descriptor, as the call would.
pub(crate) fn open_dirfd(tid: u32, dirfd: i32) -> Result<OwnedFd, Errno> {
    if dirfd == libc::AT_FDCWD {
        return open_proc_link(tid, "cwd");
    }
    if dirfd < 0 {
        return Err(libc::EBADF);
    }
    match open_proc_link(tid, &format!("fd/{dirfd}")) {
        Err(libc::ENOENT) => Err(libc::EBADF),
        other => other,
    }
}

/// What `/proc/<tid>/status` says about the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    /// The target's process id (`Tgid:`): the number its `/proc/self`
    /// names.
    pub tgid: u32,
    /// The target's file mode creation mask (`Umask:`, Linux 4.7 and later).
    pub umask: libc::mode_t,
}

/// Reads the target's process id and umask from `/proc/<tid>/status`.
pub(crate) fn status(tid: u32) -> Result<Status, Errno> {
    let text = std::fs::read_to_string(format!("/proc/{tid}/status"))
        .map_err(|error| error.raw_os_error().unwrap_or(libc::ESRCH))?;
    parse_status(&text).ok_or(libc::ESRCH)
}

/// Parses the `Tgid:` and `Umask:` lines of a `/proc/<pid>/status` text.
fn parse_status(text: &str) -> Option<Status> {
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
    Some(Status {
        tgid: field("Tgid:")?.parse().ok()?,
        umask: libc::mode_t::from_str_radix(field("Umask:")?, 8).ok()?,
    })
}

/// Whether notification `id` on `listener` still waits for an answer
/// (`SECCOMP_IOCTL_NOTIF_ID_VALID`).
///
/// It does not once the target was killed or interrupted by a signal, or the
/// notification was answered: then a thread id it carries may name another
/// process, and whatever the supervisor read through it must be discarded.
pub(crate) fn notification_is_pending(listener: RawFd, id: u64) -> bool {
    // SAFETY: the ioctl reads the `u64` `id` points to.
    unsafe {
        libc::ioctl(
            listener,
            SECCOMP_IOCTL_NOTIF_ID_VALID as _,
            &id as *const u64,
        ) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_reads_the_tgid_and_the_octal_umask() {
        let text = "Name:\tsh\nUmask:\t0027\nState:\tS (sleeping)\nTgid:\t4242\nPid:\t4243\n";
        assert_eq!(
            parse_status(text),
            Some(Status {
                tgid: 4242,
                umask: 0o027
            })
        );
        assert_eq!(parse_status("Name:\tsh\nTgid:\t1\n"), None, "no Umask line");
    }

    #[test]
    fn read_cstring_reads_this_process_and_stops_at_the_nul() {
        let text = b"/some/path\0trailing";
        let pid = std::process::id();
        assert_eq!(
            read_cstring(pid, text.as_ptr() as u64),
            Ok(b"/some/path".to_vec())
        );
        assert_eq!(read_cstring(pid, 0), Err(libc::EFAULT));
        assert_eq!(read_cstring(pid, 8), Err(libc::EFAULT));
    }

    #[test]
    fn read_cstring_refuses_a_string_longer_than_path_max() {
        let long = vec![b'a'; PATH_MAX + 16];
        assert_eq!(
            read_cstring(std::process::id(), long.as_ptr() as u64),
            Err(libc::ENAMETOOLONG)
        );
    }

    #[test]
    fn read_cstring_reads_a_string_that_crosses_a_page_boundary() {
        let mut buffer = vec![b'x'; 3 * CHUNK as usize];
        let start = buffer.as_ptr() as u64;
        let offset = (CHUNK - start % CHUNK) as usize - 3;
        buffer[offset + 10] = 0;
        assert_eq!(
            read_cstring(std::process::id(), start + offset as u64),
            Ok(vec![b'x'; 10])
        );
    }
}
