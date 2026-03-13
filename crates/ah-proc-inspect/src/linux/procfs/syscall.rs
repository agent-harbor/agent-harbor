// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for `/proc/[pid]/syscall` files.
//!
//! The syscall file shows information about the system call that the process
//! is currently blocked in. If the process is not in a syscall, the file
//! contains "running" or similar indicator.
//!
//! # Format
//!
//! When in a syscall:
//! ```text
//! syscall_nr arg0 arg1 arg2 arg3 arg4 arg5 stack_pointer program_counter
//! ```
//!
//! When not in a syscall:
//! ```text
//! running
//! ```
//!
//! The value `-1` in the syscall number field indicates that the process is
//! not currently in a syscall (it's running in user space).
//!
//! # x86_64 Syscall Numbers
//!
//! Common syscall numbers (from `/usr/include/asm/unistd_64.h`):
//!
//! - 0: read
//! - 1: write
//! - 2: open
//! - 3: close
//! - 7: poll
//! - 23: select
//! - 42: connect
//! - 43: accept
//! - 44: sendto
//! - 45: recvfrom
//! - 202: futex
//! - 232: epoll_wait
//! - 270: pselect6
//! - 271: ppoll
//! - 281: epoll_pwait
//! - 435: clone3
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - x86_64 syscall table: <https://github.com/torvalds/linux/blob/master/arch/x86/entry/syscalls/syscall_64.tbl>

use crate::error::InspectError;
use crate::types::SyscallInfo;
use std::fs;
use std::path::Path;

/// Represents the syscall state of a process or thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyscallState {
    /// The process is executing in user space (not in a syscall).
    Running,

    /// The process is blocked in a syscall.
    InSyscall(SyscallInfo),
}

/// Looks up the name of a syscall by its number (x86_64).
///
/// This function returns the syscall name for common syscalls on x86_64.
/// For unknown syscall numbers, returns `None`.
///
/// # Note
///
/// Syscall numbers are architecture-specific. This function only provides
/// correct names for x86_64 Linux. Other architectures (arm64, etc.) use
/// different syscall numbers.
pub fn syscall_name(number: i64) -> Option<&'static str> {
    // x86_64 syscall numbers from /usr/include/asm/unistd_64.h
    // Only including the most common ones relevant to process blocking detection.
    match number {
        0 => Some("read"),
        1 => Some("write"),
        2 => Some("open"),
        3 => Some("close"),
        4 => Some("stat"),
        5 => Some("fstat"),
        6 => Some("lstat"),
        7 => Some("poll"),
        8 => Some("lseek"),
        9 => Some("mmap"),
        17 => Some("pread64"),
        18 => Some("pwrite64"),
        19 => Some("readv"),
        20 => Some("writev"),
        21 => Some("access"),
        22 => Some("pipe"),
        23 => Some("select"),
        32 => Some("dup"),
        33 => Some("dup2"),
        35 => Some("nanosleep"),
        41 => Some("socket"),
        42 => Some("connect"),
        43 => Some("accept"),
        44 => Some("sendto"),
        45 => Some("recvfrom"),
        46 => Some("sendmsg"),
        47 => Some("recvmsg"),
        48 => Some("shutdown"),
        49 => Some("bind"),
        50 => Some("listen"),
        52 => Some("getpeername"),
        53 => Some("socketpair"),
        56 => Some("clone"),
        57 => Some("fork"),
        58 => Some("vfork"),
        59 => Some("execve"),
        60 => Some("exit"),
        61 => Some("wait4"),
        62 => Some("kill"),
        72 => Some("fcntl"),
        73 => Some("flock"),
        74 => Some("fsync"),
        75 => Some("fdatasync"),
        202 => Some("futex"),
        217 => Some("getdents64"),
        228 => Some("clock_gettime"),
        229 => Some("clock_getres"),
        230 => Some("clock_nanosleep"),
        232 => Some("epoll_wait"),
        233 => Some("epoll_ctl"),
        257 => Some("openat"),
        262 => Some("newfstatat"),
        270 => Some("pselect6"),
        271 => Some("ppoll"),
        280 => Some("utimensat"),
        281 => Some("epoll_pwait"),
        288 => Some("accept4"),
        292 => Some("dup3"),
        293 => Some("pipe2"),
        295 => Some("preadv"),
        296 => Some("pwritev"),
        318 => Some("getrandom"),
        327 => Some("preadv2"),
        328 => Some("pwritev2"),
        435 => Some("clone3"),
        _ => None,
    }
}

/// Parses the content of a `/proc/[pid]/syscall` file.
///
/// # Arguments
///
/// * `content` - The raw content of the syscall file
///
/// # Returns
///
/// The syscall state (running or in a specific syscall).
pub fn parse_syscall_content(content: &str) -> Result<SyscallState, InspectError> {
    let content = content.trim();

    // Check for "running" indicator (process is not in a syscall)
    if content == "running" {
        return Ok(SyscallState::Running);
    }

    // Parse the syscall number from the first field
    let fields: Vec<&str> = content.split_whitespace().collect();

    if fields.is_empty() {
        return Err(InspectError::parse("syscall: empty content"));
    }

    // First field is the syscall number
    let syscall_nr: i64 = fields[0].parse().map_err(|e| {
        InspectError::parse(format!(
            "syscall: invalid syscall number '{}': {}",
            fields[0], e
        ))
    })?;

    // -1 means "not in a syscall" (running in user space)
    if syscall_nr == -1 {
        return Ok(SyscallState::Running);
    }

    // Look up the syscall name
    let name = syscall_name(syscall_nr);

    let info = match name {
        Some(name) => SyscallInfo::with_name(syscall_nr, name),
        None => SyscallInfo::new(syscall_nr),
    };

    Ok(SyscallState::InSyscall(info))
}

/// Reads and parses `/proc/[pid]/syscall`.
///
/// # Arguments
///
/// * `pid` - The process ID to read syscall info for
///
/// # Returns
///
/// The syscall state or an error.
pub fn read_syscall(pid: u32) -> Result<SyscallState, InspectError> {
    let path = super::proc_path(pid, "syscall");
    let path = Path::new(&path);

    let content = fs::read_to_string(path).map_err(|e| super::map_io_error(pid, path, e))?;

    parse_syscall_content(&content)
}

/// Reads and parses `/proc/[pid]/task/[tid]/syscall` for a specific thread.
///
/// # Arguments
///
/// * `pid` - The process ID
/// * `tid` - The thread ID
///
/// # Returns
///
/// The syscall state for the thread.
pub fn read_thread_syscall(pid: u32, tid: u32) -> Result<SyscallState, InspectError> {
    let path = super::proc_task_path(pid, tid, "syscall");
    let path = Path::new(&path);

    let content = fs::read_to_string(path).map_err(|e| super::map_io_error(pid, path, e))?;

    parse_syscall_content(&content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_syscall_running() {
        let result = parse_syscall_content("running");
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::Running));
    }

    #[test]
    fn test_parse_syscall_not_in_syscall() {
        // -1 indicates not in a syscall
        let result =
            parse_syscall_content("-1 0x0 0x0 0x0 0x0 0x0 0x0 0x7fff12345678 0x555512345678");
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::Running));
    }

    #[test]
    fn test_parse_syscall_read() {
        // Syscall 0 is read
        let result = parse_syscall_content(
            "0 0x3 0x7fff12340000 0x1000 0x0 0x0 0x0 0x7fff12345678 0x555512345678",
        );
        assert!(result.is_ok());

        if let Ok(SyscallState::InSyscall(info)) = result {
            assert_eq!(info.number, 0);
            assert_eq!(info.name, Some("read".to_string()));
        } else {
            panic!("Expected InSyscall state");
        }
    }

    #[test]
    fn test_parse_syscall_futex() {
        // Syscall 202 is futex (common when waiting on locks)
        let result = parse_syscall_content(
            "202 0x7f1234567890 0x80 0x0 0x0 0x0 0x0 0x7fff12345678 0x555512345678",
        );
        assert!(result.is_ok());

        if let Ok(SyscallState::InSyscall(info)) = result {
            assert_eq!(info.number, 202);
            assert_eq!(info.name, Some("futex".to_string()));
        } else {
            panic!("Expected InSyscall state");
        }
    }

    #[test]
    fn test_parse_syscall_epoll_wait() {
        // Syscall 232 is epoll_wait
        let result = parse_syscall_content(
            "232 0x5 0x7fff12340000 0x10 0xffffffff 0x0 0x0 0x7fff12345678 0x555512345678",
        );
        assert!(result.is_ok());

        if let Ok(SyscallState::InSyscall(info)) = result {
            assert_eq!(info.number, 232);
            assert_eq!(info.name, Some("epoll_wait".to_string()));
        } else {
            panic!("Expected InSyscall state");
        }
    }

    #[test]
    fn test_parse_syscall_unknown() {
        // Use a very high syscall number that's unlikely to be defined
        let result =
            parse_syscall_content("99999 0x0 0x0 0x0 0x0 0x0 0x0 0x7fff12345678 0x555512345678");
        assert!(result.is_ok());

        if let Ok(SyscallState::InSyscall(info)) = result {
            assert_eq!(info.number, 99999);
            assert_eq!(info.name, None);
        } else {
            panic!("Expected InSyscall state");
        }
    }

    #[test]
    fn test_parse_syscall_empty() {
        let result = parse_syscall_content("");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_syscall_with_newline() {
        let result = parse_syscall_content("running\n");
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::Running));
    }

    #[test]
    fn test_syscall_name_lookup() {
        assert_eq!(syscall_name(0), Some("read"));
        assert_eq!(syscall_name(1), Some("write"));
        assert_eq!(syscall_name(7), Some("poll"));
        assert_eq!(syscall_name(23), Some("select"));
        assert_eq!(syscall_name(42), Some("connect"));
        assert_eq!(syscall_name(43), Some("accept"));
        assert_eq!(syscall_name(202), Some("futex"));
        assert_eq!(syscall_name(232), Some("epoll_wait"));
        assert_eq!(syscall_name(281), Some("epoll_pwait"));
        assert_eq!(syscall_name(99999), None);
    }
}
