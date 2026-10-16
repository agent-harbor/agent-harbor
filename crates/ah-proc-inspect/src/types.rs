// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core types for process inspection.
//!
//! This module defines the data structures used to represent process,
//! thread, and file descriptor information in a platform-agnostic way.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::SystemTime;

/// Information about a running process.
///
/// This struct captures essential information about a process, including
/// its identity, resource usage, and current state. The fields are designed
/// to be portable across Linux, macOS, and other Unix-like systems.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcessInfo {
    /// The process ID (PID).
    ///
    /// On Unix systems, this is the unique identifier assigned by the kernel
    /// to identify the process.
    pub pid: u32,

    /// The parent process ID (PPID).
    ///
    /// This is the PID of the process that created this process. If the
    /// parent has exited, this may be 1 (init/systemd) on Unix systems.
    pub ppid: u32,

    /// Path to the executable that started this process.
    ///
    /// This corresponds to `/proc/[pid]/exe` on Linux or the equivalent
    /// on other platforms. The path may be empty if the executable has
    /// been deleted or is inaccessible.
    pub exe: PathBuf,

    /// The command line arguments used to start this process.
    ///
    /// The first element is typically the program name, followed by any
    /// arguments passed to the program. This corresponds to
    /// `/proc/[pid]/cmdline` on Linux.
    pub cmdline: Vec<String>,

    /// The current state of the process.
    pub state: ProcessState,

    /// CPU usage as a percentage (0.0 to 100.0+).
    ///
    /// This represents the CPU usage over a recent sampling period.
    /// Values above 100.0 are possible on multi-core systems when
    /// the process is using multiple cores.
    pub cpu_percent: f32,

    /// Resident set size in bytes.
    ///
    /// This is the amount of physical memory (RAM) currently allocated
    /// to the process. It does not include memory that has been swapped
    /// out.
    pub rss_bytes: u64,

    /// The time when the process was started.
    ///
    /// This is the wall-clock time when the process was created.
    /// Note that this may not be available on all platforms, in which
    /// case it will be set to UNIX_EPOCH.
    pub start_time: SystemTime,
}

impl ProcessInfo {
    /// Creates a new `ProcessInfo` with the given PID and default values.
    ///
    /// This is useful for testing or when constructing process info
    /// incrementally.
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            ppid: 0,
            exe: PathBuf::new(),
            cmdline: Vec::new(),
            state: ProcessState::Unknown,
            cpu_percent: 0.0,
            rss_bytes: 0,
            start_time: SystemTime::UNIX_EPOCH,
        }
    }

    /// Returns the process name (typically the executable basename).
    ///
    /// If the command line is available, returns the first argument.
    /// Otherwise, returns the executable file name, or "unknown" if
    /// neither is available.
    pub fn name(&self) -> &str {
        // Try command line first (more reliable for scripts)
        if let Some(first_arg) = self.cmdline.first() {
            if !first_arg.is_empty() {
                // Return just the basename of the first argument
                return first_arg.rsplit('/').next().unwrap_or(first_arg.as_str());
            }
        }
        // Fall back to executable path
        self.exe.file_name().and_then(|s| s.to_str()).unwrap_or("unknown")
    }
}

/// The state of a process.
///
/// These states are based on Unix/Linux process states but are
/// generalized to work across different platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ProcessState {
    /// The process is currently running or runnable (on the run queue).
    Running,

    /// The process is sleeping in an interruptible wait.
    ///
    /// This is the most common state for processes that are waiting
    /// for I/O, timers, or other events.
    Sleeping,

    /// The process has been stopped (e.g., by a signal like SIGSTOP).
    ///
    /// Stopped processes can be resumed with SIGCONT.
    Stopped,

    /// The process has terminated but has not yet been reaped by its parent.
    ///
    /// Zombie processes exist until their parent calls wait() to retrieve
    /// their exit status.
    Zombie,

    /// The process state could not be determined.
    ///
    /// This is used when the platform does not provide state information
    /// or when the state could not be read.
    #[default]
    Unknown,
}

impl ProcessState {
    /// Returns a short string representation of the state.
    ///
    /// These match the traditional Unix single-character state codes:
    /// - R: Running
    /// - S: Sleeping
    /// - T: Stopped
    /// - Z: Zombie
    /// - ?: Unknown
    pub fn as_code(&self) -> &'static str {
        match self {
            ProcessState::Running => "R",
            ProcessState::Sleeping => "S",
            ProcessState::Stopped => "T",
            ProcessState::Zombie => "Z",
            ProcessState::Unknown => "?",
        }
    }

    /// Returns a human-readable description of the state.
    pub fn description(&self) -> &'static str {
        match self {
            ProcessState::Running => "running",
            ProcessState::Sleeping => "sleeping",
            ProcessState::Stopped => "stopped",
            ProcessState::Zombie => "zombie",
            ProcessState::Unknown => "unknown",
        }
    }
}

/// Information about a thread within a process.
///
/// On Linux, threads are sometimes called "light-weight processes" (LWPs)
/// and share the same address space as other threads in the same process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThreadInfo {
    /// The thread ID (TID).
    ///
    /// On Linux, this is the thread's unique identifier, which is
    /// distinct from the process ID. The main thread of a process
    /// has a TID equal to the PID.
    pub tid: u32,

    /// The current state of the thread.
    pub state: ProcessState,

    /// Information about the current syscall, if any.
    ///
    /// This is populated when the thread is blocked in a system call.
    /// It may be `None` if the thread is not in a syscall or if
    /// syscall information is not available on the current platform.
    pub syscall_info: Option<SyscallInfo>,

    /// Optional name of the thread.
    ///
    /// On Linux, threads can be named via `prctl(PR_SET_NAME, ...)`.
    /// This field captures that name if available.
    pub name: Option<String>,
}

impl ThreadInfo {
    /// Creates a new `ThreadInfo` with the given TID.
    pub fn new(tid: u32) -> Self {
        Self {
            tid,
            state: ProcessState::Unknown,
            syscall_info: None,
            name: None,
        }
    }
}

/// Information about a system call that a thread is currently executing.
///
/// This is useful for detecting when a process is stuck in a blocking
/// syscall (e.g., waiting for network I/O, sleeping, or polling).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyscallInfo {
    /// The syscall number.
    ///
    /// This is platform-specific (e.g., x86_64 vs ARM64 on Linux).
    /// Common syscalls have standard numbers defined in libc headers.
    pub number: i64,

    /// Human-readable name of the syscall, if known.
    ///
    /// For example: "read", "write", "poll", "epoll_wait", "futex", etc.
    pub name: Option<String>,
}

impl SyscallInfo {
    /// Creates a new `SyscallInfo` with the given syscall number.
    pub fn new(number: i64) -> Self {
        Self { number, name: None }
    }

    /// Creates a new `SyscallInfo` with the given number and name.
    pub fn with_name(number: i64, name: impl Into<String>) -> Self {
        Self {
            number,
            name: Some(name.into()),
        }
    }
}

/// Information about a file descriptor opened by a process.
///
/// File descriptors can refer to regular files, sockets, pipes, TTYs,
/// and other types of I/O resources.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FdInfo {
    /// The file descriptor number.
    ///
    /// Standard file descriptors are:
    /// - 0: stdin
    /// - 1: stdout
    /// - 2: stderr
    pub fd: u32,

    /// The type of resource this file descriptor refers to.
    pub fd_type: FdType,

    /// Path or description of the resource.
    ///
    /// For files, this is the file path.
    /// For sockets, this may be the socket address or a description.
    /// For pipes, this may be a pipe identifier.
    pub path: Option<String>,

    /// Additional socket-specific information.
    ///
    /// Only populated when `fd_type` is `FdType::Socket`.
    pub socket_info: Option<SocketInfo>,
}

impl FdInfo {
    /// Creates a new `FdInfo` for a file descriptor.
    pub fn new(fd: u32, fd_type: FdType) -> Self {
        Self {
            fd,
            fd_type,
            path: None,
            socket_info: None,
        }
    }

    /// Creates a new `FdInfo` for a regular file.
    pub fn file(fd: u32, path: impl Into<String>) -> Self {
        Self {
            fd,
            fd_type: FdType::File,
            path: Some(path.into()),
            socket_info: None,
        }
    }

    /// Creates a new `FdInfo` for a socket.
    pub fn socket(fd: u32, socket_info: SocketInfo) -> Self {
        Self {
            fd,
            fd_type: FdType::Socket,
            path: None,
            socket_info: Some(socket_info),
        }
    }
}

/// The type of resource referenced by a file descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum FdType {
    /// A regular file on the filesystem.
    File,

    /// A network or Unix domain socket.
    Socket,

    /// A pipe (anonymous or named).
    Pipe,

    /// A terminal/TTY device.
    Tty,

    /// The type could not be determined.
    #[default]
    Unknown,
}

impl FdType {
    /// Returns a human-readable description of the file descriptor type.
    pub fn description(&self) -> &'static str {
        match self {
            FdType::File => "file",
            FdType::Socket => "socket",
            FdType::Pipe => "pipe",
            FdType::Tty => "tty",
            FdType::Unknown => "unknown",
        }
    }
}

/// Additional information about a socket file descriptor.
///
/// This captures details about network and Unix domain sockets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SocketInfo {
    /// The socket domain (e.g., AF_INET, AF_INET6, AF_UNIX).
    pub domain: SocketDomain,

    /// The socket type (e.g., SOCK_STREAM, SOCK_DGRAM).
    pub socket_type: SocketType,

    /// The socket state (for connection-oriented sockets).
    pub state: Option<SocketState>,

    /// Local address (IP:port for network sockets, path for Unix sockets).
    pub local_addr: Option<String>,

    /// Remote address (for connected sockets).
    pub remote_addr: Option<String>,
}

impl SocketInfo {
    /// Creates a new `SocketInfo` with the given domain and type.
    pub fn new(domain: SocketDomain, socket_type: SocketType) -> Self {
        Self {
            domain,
            socket_type,
            state: None,
            local_addr: None,
            remote_addr: None,
        }
    }
}

/// The address family (domain) of a socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SocketDomain {
    /// IPv4 socket (AF_INET).
    Inet,

    /// IPv6 socket (AF_INET6).
    Inet6,

    /// Unix domain socket (AF_UNIX).
    Unix,

    /// Unknown or other socket domain.
    #[default]
    Unknown,
}

/// The type of socket (stream, datagram, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SocketType {
    /// Stream socket (TCP, Unix stream).
    Stream,

    /// Datagram socket (UDP, Unix datagram).
    Datagram,

    /// Raw socket.
    Raw,

    /// Unknown or other socket type.
    #[default]
    Unknown,
}

/// The state of a connection-oriented socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SocketState {
    /// Socket is established (connected).
    Established,

    /// Socket is listening for connections.
    Listen,

    /// Socket is in time-wait state.
    TimeWait,

    /// Socket is closed.
    Closed,

    /// Socket is in close-wait state.
    CloseWait,

    /// A connect is in progress: the SYN was sent and not yet answered.
    ///
    /// A process blocked with a socket in this state is waiting on a peer
    /// that does not answer — the clearest single-snapshot network hang.
    SynSent,

    /// A passive open received a SYN and answered it.
    SynReceived,

    /// The local side closed; waiting for the peer's acknowledgement.
    FinWait1,

    /// The local side's close was acknowledged; waiting for the peer's FIN.
    FinWait2,

    /// Both sides closed simultaneously.
    Closing,

    /// The peer closed first and the local close awaits acknowledgement.
    LastAck,

    /// A platform state this crate does not name, as the platform's raw
    /// number (Linux `TCP_*` or macOS `TSI_S_*` numbering — not comparable
    /// across platforms).
    Other(u8),
}

impl SocketState {
    /// The conventional upper-case TCP state name (`SYN_SENT`, ...).
    pub fn name(&self) -> &'static str {
        match self {
            SocketState::Established => "ESTABLISHED",
            SocketState::Listen => "LISTEN",
            SocketState::TimeWait => "TIME_WAIT",
            SocketState::Closed => "CLOSED",
            SocketState::CloseWait => "CLOSE_WAIT",
            SocketState::SynSent => "SYN_SENT",
            SocketState::SynReceived => "SYN_RECEIVED",
            SocketState::FinWait1 => "FIN_WAIT_1",
            SocketState::FinWait2 => "FIN_WAIT_2",
            SocketState::Closing => "CLOSING",
            SocketState::LastAck => "LAST_ACK",
            SocketState::Other(_) => "OTHER",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_info_name() {
        // With command line
        let mut info = ProcessInfo::new(1);
        info.cmdline = vec!["/usr/bin/python3".to_string(), "script.py".to_string()];
        assert_eq!(info.name(), "python3");

        // With just executable path
        let mut info = ProcessInfo::new(2);
        info.exe = PathBuf::from("/usr/bin/bash");
        assert_eq!(info.name(), "bash");

        // Empty process info
        let info = ProcessInfo::new(3);
        assert_eq!(info.name(), "unknown");
    }

    #[test]
    fn test_process_state_codes() {
        assert_eq!(ProcessState::Running.as_code(), "R");
        assert_eq!(ProcessState::Sleeping.as_code(), "S");
        assert_eq!(ProcessState::Stopped.as_code(), "T");
        assert_eq!(ProcessState::Zombie.as_code(), "Z");
        assert_eq!(ProcessState::Unknown.as_code(), "?");
    }

    #[test]
    fn test_fd_info_constructors() {
        let file_fd = FdInfo::file(3, "/etc/passwd");
        assert_eq!(file_fd.fd, 3);
        assert_eq!(file_fd.fd_type, FdType::File);
        assert_eq!(file_fd.path, Some("/etc/passwd".to_string()));

        let socket_info = SocketInfo::new(SocketDomain::Inet, SocketType::Stream);
        let socket_fd = FdInfo::socket(4, socket_info);
        assert_eq!(socket_fd.fd, 4);
        assert_eq!(socket_fd.fd_type, FdType::Socket);
        assert!(socket_fd.socket_info.is_some());
    }

    #[test]
    fn test_default_values() {
        assert_eq!(ProcessState::default(), ProcessState::Unknown);
        assert_eq!(FdType::default(), FdType::Unknown);
        assert_eq!(SocketDomain::default(), SocketDomain::Unknown);
        assert_eq!(SocketType::default(), SocketType::Unknown);
    }
}
