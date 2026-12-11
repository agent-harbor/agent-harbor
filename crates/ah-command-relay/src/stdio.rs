// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the agent gave a command as its standard streams, and the
//! descriptors the command gets instead.
//!
//! The relay looks at its own descriptors 0, 1 and 2 — the ones the agent set
//! up for the command — and decides, per stream, how the command sees it:
//!
//! | The agent gave            | The command gets                             | Relayed by the keeper |
//! | ------------------------- | -------------------------------------------- | --------------------- |
//! | nothing (closed)          | nothing (closed)                             | no                    |
//! | its own terminal          | a pseudo-terminal of its own (same termios)  | yes                   |
//! | a pipe                    | a pipe                                       | yes                   |
//! | a socket (Node's `pipe`)  | a socket pair                                | yes                   |
//! | a regular file            | a pipe                                       | yes                   |
//! | `/dev/null`, another device | the same descriptor                        | no                    |
//!
//! So `isatty` and the descriptor's type are what the command would have
//! seen, except that a **regular file** (Claude Code's task output file)
//! becomes a pipe: a command kept running after a takeover must never write
//! into the agent's file again, and an open file cannot be taken away from a
//! running process. A device has no end-of-file a harness could wait for and
//! carries nothing to capture, so it is handed through unchanged.
//!
//! Standard output and standard error that are **the same object** (one
//! pipe, socket or file: `2>&1`, Claude Code's single output file) stay one
//! object for the command, so their interleaving is exactly the command's.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// How a standard stream reaches the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioKind {
    /// Not open.
    Closed,
    /// A terminal (`isatty`).
    Terminal,
    /// A pipe (FIFO).
    Fifo,
    /// A socket (Node.js and Bun create `pipe` stdio as Unix socket pairs).
    Socket,
    /// A regular file.
    File,
    /// Anything else (`/dev/null`, another device): handed to the command
    /// unchanged.
    Device,
}

impl StdioKind {
    /// Whether the keeper relays this stream (the command gets a descriptor
    /// of the keeper's instead of the agent's).
    #[must_use]
    pub fn relayed(self) -> bool {
        matches!(
            self,
            Self::Terminal | Self::Fifo | Self::Socket | Self::File
        )
    }
}

/// One of the relay's standard descriptors, classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdioEntry {
    /// The descriptor (0, 1 or 2).
    pub fd: RawFd,
    /// How it reaches the agent.
    pub kind: StdioKind,
    /// `st_dev` of the object (0 when closed).
    pub dev: u64,
    /// `st_ino` of the object (0 when closed).
    pub ino: u64,
}

impl StdioEntry {
    /// Whether `other` is the same object (same kind, device and inode).
    #[must_use]
    pub fn same_object(&self, other: &Self) -> bool {
        self.kind != StdioKind::Closed
            && self.kind == other.kind
            && self.dev == other.dev
            && self.ino == other.ino
    }
}

/// Classify descriptor `fd`.
#[must_use]
// `dev_t` and `ino_t` differ by platform (`st_dev` is `i32` on macOS, `u64`
// on 64-bit Linux), so the `as u64` casts below are needed on some targets
// and redundant on others.
#[allow(clippy::unnecessary_cast)]
pub fn classify(fd: RawFd) -> StdioEntry {
    // SAFETY: an all-zero stat is a valid output buffer.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat writes into `stat`; a closed fd fails with EBADF.
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return StdioEntry {
            fd,
            kind: StdioKind::Closed,
            dev: 0,
            ino: 0,
        };
    }
    // SAFETY: isatty on an open descriptor.
    let kind = if unsafe { libc::isatty(fd) } == 1 {
        StdioKind::Terminal
    } else {
        match stat.st_mode & libc::S_IFMT {
            libc::S_IFIFO => StdioKind::Fifo,
            libc::S_IFSOCK => StdioKind::Socket,
            libc::S_IFREG => StdioKind::File,
            _ => StdioKind::Device,
        }
    };
    StdioEntry {
        fd,
        kind,
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    }
}

/// Classify the standard descriptors 0, 1 and 2.
#[must_use]
pub fn classify_standard() -> [StdioEntry; 3] {
    [classify(0), classify(1), classify(2)]
}

/// A close-on-exec duplicate of `fd` numbered at least `min`, made so the
/// command-trace shim loaded in this process does **not** take writes to it
/// for this process's own output: the shim attributes writes to descriptors
/// it saw duplicated from 1 or 2 (its `dup`/`dup2`/`fcntl` hooks), and the
/// relayed output is the command's, already reported by the command's own
/// processes. On macOS the shim does not hook `fcntl`; on Linux the
/// duplicate is made by the raw system call, which no preloaded library sees.
///
/// # Errors
///
/// The duplication's error.
pub fn dup_untraced(fd: RawFd, min: RawFd) -> io::Result<OwnedFd> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: the raw fcntl(F_DUPFD_CLOEXEC) system call on a descriptor this
    // process holds; it returns a new descriptor or -1.
    let new = unsafe { libc::syscall(libc::SYS_fcntl, fd, libc::F_DUPFD_CLOEXEC, min) as RawFd };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: fcntl(F_DUPFD_CLOEXEC) on a descriptor this process holds.
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, min) };
    if new < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

/// Put `fd` in non-blocking mode (only ever done to descriptors the keeper
/// created: the agent's descriptors share their open file description with
/// processes the relay does not own).
pub fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor the caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A pipe, both ends close-on-exec: `(read, write)`.
///
/// On Linux both ends are close-on-exec **from the moment they exist**
/// (`pipe2(O_CLOEXEC)`,
/// <https://man7.org/linux/man-pages/man2/pipe.2.html>). A pipe made
/// inheritable and marked close-on-exec afterwards is inherited by any child
/// another thread of the process forks in between, and that child could then
/// read or inject the I/O the pipe carries.
///
/// macOS has no `pipe2`, so there the flag is set right after `pipe(2)`, as
/// the Rust standard library does for its own pipes on that platform. That
/// leaves the window open there, so this is for single-threaded callers on
/// macOS: the relay and the keeper call it, never the recorder's
/// multi-threaded [takeover server](crate::server::TakeoverServer).
///
/// # Errors
///
/// `pipe2(2)`'s (macOS: `pipe(2)`'s) error.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: room for two descriptors.
    let created = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: room for two descriptors.
    let created = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if created != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: freshly created and owned here.
    let pair = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use std::os::fd::AsRawFd;
        crate::protocol::set_cloexec(pair.0.as_raw_fd());
        crate::protocol::set_cloexec(pair.1.as_raw_fd());
    }
    Ok(pair)
}

/// The descriptors this process has open, by number (best effort: what the
/// platform lists).
#[must_use]
pub fn open_descriptors() -> Vec<RawFd> {
    #[cfg(target_os = "macos")]
    {
        macos_open_descriptors()
    }
    #[cfg(not(target_os = "macos"))]
    {
        match std::fs::read_dir("/proc/self/fd") {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<RawFd>().ok())
                .collect(),
            Err(_) => {
                // No procfs: probe the low descriptors.
                (0..1024)
                    // SAFETY: F_GETFD only queries.
                    .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } >= 0)
                    .collect()
            }
        }
    }
}

/// macOS: `proc_pidinfo(PROC_PIDLISTFDS)` for this process.
#[cfg(target_os = "macos")]
fn macos_open_descriptors() -> Vec<RawFd> {
    // `struct proc_fdinfo { int32_t proc_fd; uint32_t proc_fdtype; }`
    // (<sys/proc_info.h>).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFdInfo {
        proc_fd: i32,
        proc_fdtype: u32,
    }
    const PROC_PIDLISTFDS: libc::c_int = 1;
    // SAFETY: getpid has no preconditions.
    let pid = unsafe { libc::getpid() };
    let mut entries = vec![
        ProcFdInfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        256
    ];
    loop {
        let capacity = (entries.len() * std::mem::size_of::<ProcFdInfo>()) as libc::c_int;
        // SAFETY: the buffer holds `capacity` bytes of proc_fdinfo records.
        let used = unsafe {
            libc::proc_pidinfo(
                pid,
                PROC_PIDLISTFDS,
                0,
                entries.as_mut_ptr().cast(),
                capacity,
            )
        };
        if used <= 0 {
            return Vec::new();
        }
        let count = used as usize / std::mem::size_of::<ProcFdInfo>();
        if count < entries.len() || entries.len() >= 1 << 16 {
            return entries[..count].iter().map(|entry| entry.proc_fd).collect();
        }
        entries.resize(entries.len() * 4, entries[0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    /// Each kind of object a harness hands a command is told apart.
    #[test]
    fn standard_stream_kinds_are_classified() {
        let (read, write) = pipe().expect("pipe");
        assert_eq!(classify(read.as_raw_fd()).kind, StdioKind::Fifo);
        let (left, _right) = crate::protocol::socket_pair().expect("socketpair");
        assert_eq!(classify(left.as_raw_fd()).kind, StdioKind::Socket);
        let file = tempfile::tempfile().expect("tempfile");
        assert_eq!(classify(file.as_raw_fd()).kind, StdioKind::File);
        let null = std::fs::File::open("/dev/null").expect("/dev/null");
        assert_eq!(classify(null.as_raw_fd()).kind, StdioKind::Device);
        assert!(!StdioKind::Device.relayed());
        // A descriptor number nothing holds.
        assert_eq!(classify(9_999).kind, StdioKind::Closed);
        // Two descriptors of one pipe end are one object; another pipe is not.
        let (other, _other_write) = pipe().expect("pipe");
        let copy = write.try_clone().expect("dup");
        assert!(classify(write.as_raw_fd()).same_object(&classify(copy.as_raw_fd())));
        assert!(!classify(read.as_raw_fd()).same_object(&classify(other.as_raw_fd())));
        let listed = open_descriptors();
        assert!(listed.contains(&read.as_raw_fd()), "{listed:?}");
    }
}
