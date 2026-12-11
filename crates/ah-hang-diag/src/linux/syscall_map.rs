// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Syscall number to blocked category classification.
//!
//! This module provides mappings from Linux syscall numbers to [`BlockedCategory`]
//! classifications. The mappings are architecture-specific; this module currently
//! supports x86_64.
//!
//! # Classification Strategy
//!
//! Syscalls are classified based on their typical blocking behavior:
//!
//! | Syscall              | Category                 | Notes                              |
//! |----------------------|--------------------------|-----------------------------------|
//! | `read` (fd=0, TTY)   | `Interactive`            | Terminal input waiting            |
//! | `read` (fd=0, pipe)  | `WaitingForEvent`        | Pipe input (stdin from pipe)      |
//! | `read` (socket)      | `Network`                | Socket read                       |
//! | `read` (file)        | `FileIO`                 | Regular file read                 |
//! | `write`              | (varies by fd type)      | Similar to read                   |
//! | `poll`/`epoll_wait`  | `WaitingForEvent`        | Event multiplexing                |
//! | `futex`              | `DeadlockOrContention`   | Mutex/condvar wait                |
//! | `connect`            | `Network`                | TCP connection establishment      |
//! | `recvfrom`/`recvmsg` | `Network`                | Socket receive                    |
//! | `nanosleep`          | `WaitingForEvent`        | Timed sleep                       |
//! | `semop`              | `ResourceWait`           | System V semaphore wait           |
//!
//! # Context-Dependent Classification
//!
//! Some syscalls like `read` and `write` require additional context (FD type)
//! for accurate classification. Use [`classify_syscall_with_context`] when
//! FD information is available, otherwise use [`classify_syscall`] for a
//! best-effort classification based on the syscall alone.
//!
//! # References
//!
//! - x86_64 syscall table: <https://github.com/torvalds/linux/blob/master/arch/x86/entry/syscalls/syscall_64.tbl>
//! - syscall(2) man page: <https://man7.org/linux/man-pages/man2/syscall.2.html>

use crate::category::BlockedCategory;
use ah_proc_inspect::FdType;

/// x86_64 syscall numbers for commonly blocking syscalls.
///
/// These constants are from `/usr/include/asm/unistd_64.h` on Linux x86_64.
/// Different architectures (arm64, etc.) use different syscall numbers.
pub mod x86_64 {
    /// read(2) - read from a file descriptor
    pub const SYS_READ: i64 = 0;

    /// write(2) - write to a file descriptor
    pub const SYS_WRITE: i64 = 1;

    /// poll(2) - wait for some event on file descriptors
    pub const SYS_POLL: i64 = 7;

    /// select(2) - synchronous I/O multiplexing
    pub const SYS_SELECT: i64 = 23;

    /// nanosleep(2) - high-resolution sleep
    pub const SYS_NANOSLEEP: i64 = 35;

    /// connect(2) - initiate a connection on a socket
    pub const SYS_CONNECT: i64 = 42;

    /// accept(2) - accept a connection on a socket
    pub const SYS_ACCEPT: i64 = 43;

    /// sendto(2) - send a message on a socket
    pub const SYS_SENDTO: i64 = 44;

    /// recvfrom(2) - receive a message from a socket
    pub const SYS_RECVFROM: i64 = 45;

    /// sendmsg(2) - send a message on a socket
    pub const SYS_SENDMSG: i64 = 46;

    /// recvmsg(2) - receive a message from a socket
    pub const SYS_RECVMSG: i64 = 47;

    /// wait4(2) - wait for process to change state
    pub const SYS_WAIT4: i64 = 61;

    /// semget(2) - get a System V semaphore set identifier (not blocking)
    pub const SYS_SEMGET: i64 = 64;

    /// semop(2) - System V semaphore operations (blocking)
    pub const SYS_SEMOP: i64 = 65;

    /// msgrcv(2) - receive messages from a System V message queue
    pub const SYS_MSGRCV: i64 = 70;

    /// flock(2) - apply or remove an advisory lock
    pub const SYS_FLOCK: i64 = 73;

    /// futex(2) - fast userspace locking
    pub const SYS_FUTEX: i64 = 202;

    /// epoll_wait(2) - wait for events on an epoll instance
    pub const SYS_EPOLL_WAIT: i64 = 232;

    /// pselect6(2) - synchronous I/O multiplexing with signal mask
    pub const SYS_PSELECT6: i64 = 270;

    /// ppoll(2) - poll with signal mask
    pub const SYS_PPOLL: i64 = 271;

    /// epoll_pwait(2) - epoll_wait with signal mask
    pub const SYS_EPOLL_PWAIT: i64 = 281;

    /// accept4(2) - accept a connection on a socket (with flags)
    pub const SYS_ACCEPT4: i64 = 288;

    /// clock_nanosleep(2) - high-resolution sleep with a specified clock
    pub const SYS_CLOCK_NANOSLEEP: i64 = 230;

    /// preadv(2) - read data into multiple buffers
    pub const SYS_PREADV: i64 = 295;

    /// pwritev(2) - write data from multiple buffers
    pub const SYS_PWRITEV: i64 = 296;

    /// epoll_pwait2(2) - epoll_wait with timespec timeout and signal mask
    pub const SYS_EPOLL_PWAIT2: i64 = 441;
}

/// Context for syscall classification, providing FD information.
#[derive(Debug, Clone, Default)]
pub struct SyscallContext {
    /// The file descriptor the syscall operates on, if applicable.
    pub fd: Option<u32>,

    /// The type of the file descriptor, if known.
    pub fd_type: Option<FdType>,

    /// Whether the FD is stdin (fd 0).
    pub is_stdin: bool,
}

impl SyscallContext {
    /// Creates an empty context with no FD information.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates a context with the given file descriptor.
    pub fn with_fd(fd: u32, fd_type: FdType) -> Self {
        Self {
            fd: Some(fd),
            fd_type: Some(fd_type),
            is_stdin: fd == 0,
        }
    }

    /// Creates a context for stdin with the given type.
    pub fn stdin(fd_type: FdType) -> Self {
        Self {
            fd: Some(0),
            fd_type: Some(fd_type),
            is_stdin: true,
        }
    }
}

/// Result of syscall classification.
#[derive(Debug, Clone)]
pub struct SyscallClassification {
    /// The blocked category determined from the syscall.
    pub category: BlockedCategory,

    /// Confidence level (0.0 to 1.0) based on available information.
    pub confidence: f32,

    /// Human-readable explanation of the classification.
    pub reason: String,
}

impl SyscallClassification {
    /// Creates a new classification with the given category and confidence.
    fn new(category: BlockedCategory, confidence: f32, reason: impl Into<String>) -> Self {
        Self {
            category,
            confidence,
            reason: reason.into(),
        }
    }
}

/// Classifies a syscall number without additional context.
///
/// This function provides a best-effort classification based only on the
/// syscall number. For syscalls that depend on FD type (like read/write),
/// this returns a lower confidence classification.
///
/// # Arguments
///
/// * `syscall_nr` - The syscall number (x86_64 ABI)
///
/// # Returns
///
/// A classification with category, confidence, and reasoning.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::linux::syscall_map::classify_syscall;
///
/// let result = classify_syscall(202); // futex
/// assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
/// assert!(result.confidence >= 0.7);
/// ```
pub fn classify_syscall(syscall_nr: i64) -> SyscallClassification {
    classify_syscall_with_context(syscall_nr, &SyscallContext::empty())
}

/// Classifies a syscall number with additional FD context.
///
/// This function provides more accurate classification when FD information
/// is available. For example, `read(0, ...)` on a TTY is classified as
/// `Interactive`, while `read(0, ...)` on a pipe is `WaitingForEvent`.
///
/// # Arguments
///
/// * `syscall_nr` - The syscall number (x86_64 ABI)
/// * `context` - Additional context including FD type information
///
/// # Returns
///
/// A classification with category, confidence, and reasoning.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::linux::syscall_map::{classify_syscall_with_context, SyscallContext};
/// use ah_proc_inspect::FdType;
///
/// // read from TTY stdin
/// let ctx = SyscallContext::stdin(FdType::Tty);
/// let result = classify_syscall_with_context(0, &ctx);
/// assert_eq!(result.category, BlockedCategory::Interactive);
/// assert!(result.confidence >= 0.8);
/// ```
pub fn classify_syscall_with_context(
    syscall_nr: i64,
    context: &SyscallContext,
) -> SyscallClassification {
    use x86_64::*;

    match syscall_nr {
        // Read syscall - classification depends heavily on FD type
        SYS_READ => classify_read_syscall(context),

        // Write syscall - similar to read, depends on FD type
        SYS_WRITE => classify_write_syscall(context),

        // Poll/select family - waiting for events
        SYS_POLL | SYS_SELECT | SYS_PSELECT6 | SYS_PPOLL => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.85,
            "Waiting in poll/select for file descriptor events",
        ),

        // epoll family - waiting for events
        SYS_EPOLL_WAIT | SYS_EPOLL_PWAIT | SYS_EPOLL_PWAIT2 => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.85,
            "Waiting in epoll for file descriptor events",
        ),

        // Futex - lock contention or condition variable wait
        SYS_FUTEX => SyscallClassification::new(
            BlockedCategory::DeadlockOrContention,
            0.75,
            "Waiting on futex (mutex, condvar, or semaphore)",
        ),

        // Network connect - establishing connection
        SYS_CONNECT => SyscallClassification::new(
            BlockedCategory::Network,
            0.90,
            "Blocked on TCP/IP connect establishing connection",
        ),

        // Network accept - waiting for incoming connection
        SYS_ACCEPT | SYS_ACCEPT4 => SyscallClassification::new(
            BlockedCategory::Network,
            0.85,
            "Waiting for incoming network connection",
        ),

        // Network receive
        SYS_RECVFROM | SYS_RECVMSG => SyscallClassification::new(
            BlockedCategory::Network,
            0.85,
            "Waiting to receive data from network socket",
        ),

        // Network send - usually doesn't block long, but can
        SYS_SENDTO | SYS_SENDMSG => SyscallClassification::new(
            BlockedCategory::Network,
            0.70,
            "Waiting to send data to network socket",
        ),

        // Sleep syscalls
        SYS_NANOSLEEP | SYS_CLOCK_NANOSLEEP => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.95,
            "Sleeping in nanosleep/clock_nanosleep",
        ),

        // Wait for child process
        SYS_WAIT4 => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.80,
            "Waiting for child process state change",
        ),

        // System V semaphore operations
        SYS_SEMOP => SyscallClassification::new(
            BlockedCategory::ResourceWait,
            0.85,
            "Waiting on System V semaphore",
        ),

        // System V message queue receive
        SYS_MSGRCV => SyscallClassification::new(
            BlockedCategory::ResourceWait,
            0.85,
            "Waiting to receive from System V message queue",
        ),

        // File locking
        SYS_FLOCK => SyscallClassification::new(
            BlockedCategory::DeadlockOrContention,
            0.80,
            "Waiting on file lock (flock)",
        ),

        // Vectored I/O - depends on fd type
        SYS_PREADV | SYS_PWRITEV => {
            // Similar to read/write but less context available
            SyscallClassification::new(
                BlockedCategory::FileIO,
                0.60,
                "Performing vectored I/O (preadv/pwritev)",
            )
        }

        // Unknown syscall
        _ => SyscallClassification::new(
            BlockedCategory::Unknown,
            0.30,
            format!("Unknown syscall number {}", syscall_nr),
        ),
    }
}

/// Classifies a read syscall based on FD context.
fn classify_read_syscall(context: &SyscallContext) -> SyscallClassification {
    match (context.is_stdin, context.fd_type) {
        // Stdin from TTY - interactive input
        (true, Some(FdType::Tty)) => SyscallClassification::new(
            BlockedCategory::Interactive,
            0.90,
            "Reading from TTY stdin (likely waiting for user input)",
        ),

        // Stdin from pipe - waiting for data from another process
        (true, Some(FdType::Pipe)) => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.80,
            "Reading from piped stdin (waiting for input from pipe)",
        ),

        // Reading from any TTY (not necessarily stdin)
        (false, Some(FdType::Tty)) => SyscallClassification::new(
            BlockedCategory::Interactive,
            0.85,
            "Reading from TTY device",
        ),

        // Reading from socket - network I/O
        (_, Some(FdType::Socket)) => SyscallClassification::new(
            BlockedCategory::Network,
            0.85,
            "Reading from network socket",
        ),

        // Reading from pipe - inter-process communication
        (_, Some(FdType::Pipe)) => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.75,
            "Reading from pipe (waiting for data)",
        ),

        // Reading from regular file
        (_, Some(FdType::File)) => {
            SyscallClassification::new(BlockedCategory::FileIO, 0.80, "Reading from regular file")
        }

        // Unknown FD type - default to lower confidence
        (true, _) => SyscallClassification::new(
            BlockedCategory::Interactive,
            0.60,
            "Reading from stdin (FD type unknown, possibly interactive)",
        ),

        (false, _) => SyscallClassification::new(
            BlockedCategory::Unknown,
            0.40,
            "Reading from unknown FD type",
        ),
    }
}

/// Classifies a write syscall based on FD context.
fn classify_write_syscall(context: &SyscallContext) -> SyscallClassification {
    match context.fd_type {
        // Writing to socket - network I/O
        Some(FdType::Socket) => SyscallClassification::new(
            BlockedCategory::Network,
            0.75,
            "Writing to network socket (may block on buffer full)",
        ),

        // Writing to pipe - IPC
        Some(FdType::Pipe) => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.70,
            "Writing to pipe (may block on buffer full)",
        ),

        // Writing to regular file
        Some(FdType::File) => {
            SyscallClassification::new(BlockedCategory::FileIO, 0.75, "Writing to regular file")
        }

        // Writing to TTY - usually non-blocking unless terminal control
        Some(FdType::Tty) => SyscallClassification::new(
            BlockedCategory::WaitingForEvent,
            0.60,
            "Writing to TTY (usually quick unless flow control)",
        ),

        // Unknown FD type
        _ => {
            SyscallClassification::new(BlockedCategory::Unknown, 0.40, "Writing to unknown FD type")
        }
    }
}

/// Returns the syscall name for the given syscall number.
///
/// This is a wrapper around `ah_proc_inspect::linux::procfs::syscall::syscall_name`
/// for convenience within this module.
pub fn syscall_name(syscall_nr: i64) -> Option<&'static str> {
    ah_proc_inspect::linux::procfs::syscall::syscall_name(syscall_nr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_futex() {
        let result = classify_syscall(x86_64::SYS_FUTEX);
        assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
        assert!(result.confidence >= 0.7);
    }

    #[test]
    fn test_classify_connect() {
        let result = classify_syscall(x86_64::SYS_CONNECT);
        assert_eq!(result.category, BlockedCategory::Network);
        assert!(result.confidence >= 0.8);
    }

    #[test]
    fn test_classify_poll() {
        let result = classify_syscall(x86_64::SYS_POLL);
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);

        let result = classify_syscall(x86_64::SYS_EPOLL_WAIT);
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
    }

    #[test]
    fn test_classify_nanosleep() {
        let result = classify_syscall(x86_64::SYS_NANOSLEEP);
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
        assert!(result.confidence >= 0.9);
    }

    #[test]
    fn test_classify_semop() {
        let result = classify_syscall(x86_64::SYS_SEMOP);
        assert_eq!(result.category, BlockedCategory::ResourceWait);
    }

    #[test]
    fn test_classify_read_stdin_tty() {
        let ctx = SyscallContext::stdin(FdType::Tty);
        let result = classify_syscall_with_context(x86_64::SYS_READ, &ctx);
        assert_eq!(result.category, BlockedCategory::Interactive);
        assert!(result.confidence >= 0.8);
    }

    #[test]
    fn test_classify_read_stdin_pipe() {
        let ctx = SyscallContext::stdin(FdType::Pipe);
        let result = classify_syscall_with_context(x86_64::SYS_READ, &ctx);
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
    }

    #[test]
    fn test_classify_read_socket() {
        let ctx = SyscallContext::with_fd(3, FdType::Socket);
        let result = classify_syscall_with_context(x86_64::SYS_READ, &ctx);
        assert_eq!(result.category, BlockedCategory::Network);
    }

    #[test]
    fn test_classify_read_file() {
        let ctx = SyscallContext::with_fd(5, FdType::File);
        let result = classify_syscall_with_context(x86_64::SYS_READ, &ctx);
        assert_eq!(result.category, BlockedCategory::FileIO);
    }

    #[test]
    fn test_classify_recvfrom() {
        let result = classify_syscall(x86_64::SYS_RECVFROM);
        assert_eq!(result.category, BlockedCategory::Network);
    }

    #[test]
    fn test_classify_recvmsg() {
        let result = classify_syscall(x86_64::SYS_RECVMSG);
        assert_eq!(result.category, BlockedCategory::Network);
    }

    #[test]
    fn test_classify_unknown_syscall() {
        let result = classify_syscall(99999);
        assert_eq!(result.category, BlockedCategory::Unknown);
        assert!(result.confidence < 0.5);
    }

    #[test]
    fn test_syscall_context_empty() {
        let ctx = SyscallContext::empty();
        assert!(ctx.fd.is_none());
        assert!(ctx.fd_type.is_none());
        assert!(!ctx.is_stdin);
    }

    #[test]
    fn test_syscall_context_with_fd() {
        let ctx = SyscallContext::with_fd(3, FdType::Socket);
        assert_eq!(ctx.fd, Some(3));
        assert_eq!(ctx.fd_type, Some(FdType::Socket));
        assert!(!ctx.is_stdin);
    }

    #[test]
    fn test_syscall_context_stdin() {
        let ctx = SyscallContext::stdin(FdType::Tty);
        assert_eq!(ctx.fd, Some(0));
        assert_eq!(ctx.fd_type, Some(FdType::Tty));
        assert!(ctx.is_stdin);
    }

    /// Every blocking syscall the map knows is classified by what a thread
    /// blocked in it waits on, never as `Unknown`, which is left for the
    /// numbers it does not know. The socket calls are network I/O whichever
    /// way the data flows: `Network` is "Blocked on network I/O (connect,
    /// recv, send)" (`specs/Agent-Anti-Halting.md` § "Linux: procfs syscall +
    /// wchan + fdinfo"). The positional vectored calls are file I/O: they
    /// fail with `ESPIPE` on a pipe, socket or FIFO, so a thread blocked in
    /// one is blocked on a file
    /// (<https://man7.org/linux/man-pages/man2/preadv.2.html>).
    #[test]
    fn every_known_blocking_syscall_maps_to_what_it_waits_on() {
        use x86_64::*;

        let table = [
            (SYS_POLL, BlockedCategory::WaitingForEvent),
            (SYS_SELECT, BlockedCategory::WaitingForEvent),
            (SYS_PSELECT6, BlockedCategory::WaitingForEvent),
            (SYS_PPOLL, BlockedCategory::WaitingForEvent),
            (SYS_EPOLL_WAIT, BlockedCategory::WaitingForEvent),
            (SYS_EPOLL_PWAIT, BlockedCategory::WaitingForEvent),
            (SYS_EPOLL_PWAIT2, BlockedCategory::WaitingForEvent),
            (SYS_NANOSLEEP, BlockedCategory::WaitingForEvent),
            (SYS_CLOCK_NANOSLEEP, BlockedCategory::WaitingForEvent),
            (SYS_WAIT4, BlockedCategory::WaitingForEvent),
            (SYS_FUTEX, BlockedCategory::DeadlockOrContention),
            (SYS_FLOCK, BlockedCategory::DeadlockOrContention),
            (SYS_CONNECT, BlockedCategory::Network),
            (SYS_ACCEPT, BlockedCategory::Network),
            (SYS_ACCEPT4, BlockedCategory::Network),
            (SYS_RECVFROM, BlockedCategory::Network),
            (SYS_RECVMSG, BlockedCategory::Network),
            (SYS_SENDTO, BlockedCategory::Network),
            (SYS_SENDMSG, BlockedCategory::Network),
            (SYS_SEMOP, BlockedCategory::ResourceWait),
            (SYS_MSGRCV, BlockedCategory::ResourceWait),
            (SYS_PREADV, BlockedCategory::FileIO),
            (SYS_PWRITEV, BlockedCategory::FileIO),
        ];
        for (syscall_nr, category) in table {
            let result = classify_syscall(syscall_nr);
            assert_eq!(result.category, category, "{syscall_nr}: {result:?}");
        }
    }

    /// A blocked `write` is classified by the descriptor it writes to, like
    /// a `read` (module table: "`write` | (varies by fd type)"): a full
    /// socket buffer is network I/O, a full pipe waits for its reader, a file
    /// waits for the disk, and a terminal blocks only while it takes no
    /// output (flow control, or a pseudo-terminal nobody reads), which is an
    /// event to wait for rather than an unknown wait. Without the
    /// descriptor's type there is nothing to go on.
    #[test]
    fn a_blocked_write_is_classified_by_the_descriptor_it_writes_to() {
        let cases = [
            (FdType::Socket, BlockedCategory::Network),
            (FdType::Pipe, BlockedCategory::WaitingForEvent),
            (FdType::File, BlockedCategory::FileIO),
            (FdType::Tty, BlockedCategory::WaitingForEvent),
            (FdType::Unknown, BlockedCategory::Unknown),
        ];
        for (fd_type, category) in cases {
            let context = SyscallContext::with_fd(1, fd_type);
            let result = classify_syscall_with_context(x86_64::SYS_WRITE, &context);
            assert_eq!(result.category, category, "{fd_type:?}: {result:?}");
        }
        let result = classify_syscall_with_context(x86_64::SYS_WRITE, &SyscallContext::empty());
        assert_eq!(result.category, BlockedCategory::Unknown, "{result:?}");
    }
}
