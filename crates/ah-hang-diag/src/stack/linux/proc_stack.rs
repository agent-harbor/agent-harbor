// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsing of `/proc/<pid>/stack` for kernel stack traces.
//!
//! This module provides functionality to read and parse kernel stack traces
//! from the Linux procfs filesystem. The `/proc/<pid>/stack` file shows where
//! a thread is currently blocked in the kernel.
//!
//! # File Format
//!
//! The `/proc/<pid>/stack` file contains one frame per line in the format:
//!
//! ```text
//! [<ffffffff81234567>] symbol_name+0xoffset/0xsize
//! ```
//!
//! Example output:
//!
//! ```text
//! [<0>] futex_wait_queue+0x68/0xa0
//! [<0>] futex_wait+0x138/0x240
//! [<0>] do_futex+0x30c/0xa70
//! [<0>] __x64_sys_futex+0xa4/0x100
//! [<0>] do_syscall_64+0x3c/0x90
//! [<0>] entry_SYSCALL_64_after_hwframe+0x6e/0xd6
//! ```
//!
//! # Notes
//!
//! - The address field often shows `0` or a masked address for security
//! - The `+0xoffset/0xsize` suffix may be absent for some symbols
//! - Empty stacks indicate the thread is running in userspace
//! - Reading requires `CAP_SYS_PTRACE` or same UID as target process
//!
//! # Kernel Configuration
//!
//! The stack trace feature requires `CONFIG_STACKTRACE` in the kernel.
//! Most distribution kernels have this enabled.
//!
//! # References
//!
//! - `/proc/<pid>/stack`: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Kernel stack tracing: <https://www.kernel.org/doc/Documentation/trace/ftrace.txt>

use super::error::StackSampleError;
use crate::stack::StackFrame;
use regex::Regex;
use std::fs;
use std::sync::LazyLock;

/// Regular expression for parsing `/proc/<pid>/stack` lines.
///
/// Matches the format: `[<address>] symbol_name+0xoffset/0xsize`
///
/// Capture groups:
/// 1. Address (hex, may be 0 or masked)
/// 2. Symbol name
/// 3. Offset (optional, hex without 0x prefix)
/// 4. Size (optional, hex without 0x prefix)
///
/// The regex handles several edge cases:
/// - Addresses may be `0` (for security reasons)
/// - The `+offset/size` suffix may be absent
/// - Symbol names may contain special characters
static STACK_LINE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    // Pattern explanation:
    // \[<([0-9a-fA-F]+)>\] - matches [<hex_address>]
    // \s+ - whitespace separator
    // ([^\s+]+) - symbol name (anything that's not whitespace or +)
    // (?:\+0x([0-9a-fA-F]+)/0x([0-9a-fA-F]+))? - optional +0xoffset/0xsize
    Regex::new(r"\[<([0-9a-fA-F]+)>\]\s+([^\s+]+)(?:\+0x([0-9a-fA-F]+)/0x([0-9a-fA-F]+))?")
        .unwrap_or_else(|e| panic!("Invalid regex in proc_stack module: {}", e))
});

/// A parsed frame from `/proc/<pid>/stack`.
///
/// This struct captures all information available in a single line
/// of the kernel stack trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStackFrame {
    /// The instruction address (may be 0 for security reasons).
    pub address: u64,

    /// The kernel symbol name.
    pub symbol: String,

    /// Offset within the function (if available).
    pub offset: Option<u64>,

    /// Size of the function (if available).
    pub size: Option<u64>,
}

impl ProcStackFrame {
    /// Converts this parsed frame to a `StackFrame`.
    ///
    /// The kernel module name is set to "kernel" since `/proc/pid/stack`
    /// only shows kernel frames.
    pub fn to_stack_frame(&self) -> StackFrame {
        StackFrame::builder(self.address)
            .symbol(self.symbol.clone())
            .module("[kernel]")
            .offset(self.offset.unwrap_or(0))
            .build()
    }
}

/// Reads and parses the kernel stack trace for a process.
///
/// This function reads `/proc/<pid>/stack` and returns the parsed frames.
/// An empty result indicates the thread is running in userspace (not blocked
/// in a kernel call).
///
/// # Arguments
///
/// * `pid` - The process ID (or thread ID in `/proc/<pid>/task/<tid>/stack`)
///
/// # Returns
///
/// A vector of parsed stack frames, from top (current) to bottom (entry).
///
/// # Errors
///
/// - `StackSampleError::ProcessNotFound` - Process does not exist
/// - `StackSampleError::PermissionDenied` - Insufficient privileges
/// - `StackSampleError::IoError` - Other I/O errors
///
/// # Example
///
/// ```no_run
/// use ah_hang_diag::stack::linux::proc_stack::read_proc_stack;
///
/// let pid = std::process::id();
/// match read_proc_stack(pid) {
///     Ok(frames) => {
///         for frame in frames {
///             // Process each kernel stack frame
///         }
///     }
///     Err(e) => {
///         // Handle error
///     }
/// }
/// ```
pub fn read_proc_stack(pid: u32) -> Result<Vec<ProcStackFrame>, StackSampleError> {
    let path = format!("/proc/{}/stack", pid);
    read_proc_stack_path(&path)
}

/// Reads and parses the kernel stack trace for a specific thread.
///
/// This function reads `/proc/<pid>/task/<tid>/stack` for per-thread stacks.
///
/// # Arguments
///
/// * `pid` - The process ID
/// * `tid` - The thread ID
///
/// # Returns
///
/// A vector of parsed stack frames for the specific thread.
///
/// # Errors
///
/// Same as `read_proc_stack`.
pub fn read_thread_stack(pid: u32, tid: u32) -> Result<Vec<ProcStackFrame>, StackSampleError> {
    let path = format!("/proc/{}/task/{}/stack", pid, tid);
    read_proc_stack_path(&path)
}

/// Internal function to read and parse a stack file at a given path.
fn read_proc_stack_path(path: &str) -> Result<Vec<ProcStackFrame>, StackSampleError> {
    let content = fs::read_to_string(path)?;
    parse_proc_stack(&content)
}

/// Parses the content of a `/proc/<pid>/stack` file.
///
/// This function is separated from file I/O to enable testing with
/// synthetic stack traces.
///
/// # Arguments
///
/// * `content` - The raw content of the stack file
///
/// # Returns
///
/// A vector of parsed stack frames.
///
/// # Errors
///
/// Returns `StackSampleError::ParseError` if the content format is invalid.
/// However, most malformed lines are simply skipped since the kernel
/// format can vary between versions.
pub fn parse_proc_stack(content: &str) -> Result<Vec<ProcStackFrame>, StackSampleError> {
    let mut frames = Vec::new();

    for line in content.lines() {
        let line = line.trim();

        // Skip empty lines
        if line.is_empty() {
            continue;
        }

        // Try to parse the line
        if let Some(frame) = parse_stack_line(line) {
            frames.push(frame);
        }
        // Lines that don't match are silently skipped since kernel
        // format may vary between versions
    }

    Ok(frames)
}

/// Parses a single line from `/proc/<pid>/stack`.
///
/// # Arguments
///
/// * `line` - A single line from the stack file
///
/// # Returns
///
/// The parsed frame, or `None` if the line doesn't match the expected format.
fn parse_stack_line(line: &str) -> Option<ProcStackFrame> {
    let captures = STACK_LINE_REGEX.captures(line)?;

    // Parse address (group 1)
    let address = u64::from_str_radix(captures.get(1)?.as_str(), 16).ok()?;

    // Parse symbol (group 2)
    let symbol = captures.get(2)?.as_str().to_string();

    // Parse optional offset (group 3)
    let offset = captures.get(3).and_then(|m| u64::from_str_radix(m.as_str(), 16).ok());

    // Parse optional size (group 4)
    let size = captures.get(4).and_then(|m| u64::from_str_radix(m.as_str(), 16).ok());

    Some(ProcStackFrame {
        address,
        symbol,
        offset,
        size,
    })
}

/// Lists all thread IDs for a process.
///
/// Reads `/proc/<pid>/task/` to enumerate all threads.
///
/// # Arguments
///
/// * `pid` - The process ID
///
/// # Returns
///
/// A vector of thread IDs.
///
/// # Errors
///
/// - `StackSampleError::ProcessNotFound` - Process does not exist
/// - `StackSampleError::PermissionDenied` - Cannot read task directory
/// - `StackSampleError::IoError` - Other I/O errors
pub fn list_threads(pid: u32) -> Result<Vec<u32>, StackSampleError> {
    let task_path = format!("/proc/{}/task", pid);

    let entries = match fs::read_dir(&task_path) {
        Ok(entries) => entries,
        Err(e) => {
            return Err(e.into());
        }
    };

    let mut tids = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // Skip entries we can't read
        };

        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();

        // Each directory in /proc/<pid>/task/ is a thread ID
        if let Ok(tid) = name_str.parse::<u32>() {
            tids.push(tid);
        }
    }

    // Sort for deterministic ordering
    tids.sort();

    Ok(tids)
}

/// Checks if the `/proc/<pid>/stack` file is readable.
///
/// This is useful for checking permissions before attempting to sample.
///
/// The check is an actual **read**, not a `stat`. The kernel creates
/// `/proc/<pid>/stack` for every process of this user — it is mode `0400`
/// and owned by them — and refuses the read itself with `EPERM` unless the
/// reader holds `CAP_SYS_ADMIN`. So on an ordinary unprivileged Linux host
/// the file exists for every pid and is readable for none, and a `stat`
/// answers `true` everywhere: L2 then passes its own availability gate and
/// fails one sampling call later, reporting "L2 sampling failed" where the
/// truth is "L2 is unavailable on this host". A read costs one `openat` and
/// one `read` of a file whose content is a few hundred bytes.
///
/// # Arguments
///
/// * `pid` - The process ID to check
///
/// # Returns
///
/// `true` if the stack file can be read, `false` otherwise.
pub fn can_read_stack(pid: u32) -> bool {
    let path = format!("/proc/{}/stack", pid);
    fs::read(&path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Example kernel stack trace output
    const EXAMPLE_STACK: &str = r#"[<0>] futex_wait_queue+0x68/0xa0
[<0>] futex_wait+0x138/0x240
[<0>] do_futex+0x30c/0xa70
[<0>] __x64_sys_futex+0xa4/0x100
[<0>] do_syscall_64+0x3c/0x90
[<0>] entry_SYSCALL_64_after_hwframe+0x6e/0xd6
"#;

    // Stack with actual addresses (older kernel format)
    const EXAMPLE_STACK_WITH_ADDRS: &str = r#"[<ffffffff81234567>] schedule+0x40/0x100
[<ffffffff81234890>] schedule_timeout+0x20/0x80
[<ffffffff81234abc>] wait_event_interruptible+0x30/0x60
"#;

    // Stack without offset/size (some symbols)
    const EXAMPLE_STACK_NO_OFFSET: &str = r#"[<0>] simple_symbol
[<0>] another_symbol+0x10/0x20
"#;

    #[test]
    fn test_parse_proc_stack_futex() {
        let frames = parse_proc_stack(EXAMPLE_STACK);
        assert!(frames.is_ok());

        let frames = frames.unwrap_or_default();
        assert_eq!(frames.len(), 6);

        // Check first frame (futex_wait_queue)
        assert_eq!(frames[0].symbol, "futex_wait_queue");
        assert_eq!(frames[0].address, 0);
        assert_eq!(frames[0].offset, Some(0x68));
        assert_eq!(frames[0].size, Some(0xa0));

        // Check syscall frame
        assert_eq!(frames[3].symbol, "__x64_sys_futex");
        assert_eq!(frames[3].offset, Some(0xa4));
    }

    #[test]
    fn test_parse_proc_stack_with_addresses() {
        let frames = parse_proc_stack(EXAMPLE_STACK_WITH_ADDRS);
        assert!(frames.is_ok());

        let frames = frames.unwrap_or_default();
        assert_eq!(frames.len(), 3);

        // Check that addresses are parsed correctly
        assert_eq!(frames[0].symbol, "schedule");
        assert_eq!(frames[0].address, 0xffffffff81234567);
        assert_eq!(frames[0].offset, Some(0x40));
        assert_eq!(frames[0].size, Some(0x100));
    }

    #[test]
    fn test_parse_proc_stack_no_offset() {
        let frames = parse_proc_stack(EXAMPLE_STACK_NO_OFFSET);
        assert!(frames.is_ok());

        let frames = frames.unwrap_or_default();
        assert_eq!(frames.len(), 2);

        // First frame has no offset/size
        assert_eq!(frames[0].symbol, "simple_symbol");
        assert!(frames[0].offset.is_none());
        assert!(frames[0].size.is_none());

        // Second frame has offset/size
        assert_eq!(frames[1].symbol, "another_symbol");
        assert_eq!(frames[1].offset, Some(0x10));
    }

    #[test]
    fn test_parse_empty_stack() {
        let frames = parse_proc_stack("");
        assert!(frames.is_ok());
        assert!(frames.unwrap_or_default().is_empty());

        let frames = parse_proc_stack("   \n   \n   ");
        assert!(frames.is_ok());
        assert!(frames.unwrap_or_default().is_empty());
    }

    #[test]
    fn test_parse_stack_line_valid() {
        let line = "[<ffffffff81234567>] my_function+0x10/0x20";
        let frame = parse_stack_line(line);

        assert!(frame.is_some());
        let frame = frame.unwrap_or_else(|| panic!("Expected frame"));
        assert_eq!(frame.address, 0xffffffff81234567);
        assert_eq!(frame.symbol, "my_function");
        assert_eq!(frame.offset, Some(0x10));
        assert_eq!(frame.size, Some(0x20));
    }

    #[test]
    fn test_parse_stack_line_zero_address() {
        let line = "[<0>] futex_wait+0x138/0x240";
        let frame = parse_stack_line(line);

        assert!(frame.is_some());
        let frame = frame.unwrap_or_else(|| panic!("Expected frame"));
        assert_eq!(frame.address, 0);
        assert_eq!(frame.symbol, "futex_wait");
    }

    #[test]
    fn test_parse_stack_line_invalid() {
        // Invalid formats
        assert!(parse_stack_line("").is_none());
        assert!(parse_stack_line("random garbage").is_none());
        assert!(parse_stack_line("[<notahex>] symbol").is_none());
        assert!(parse_stack_line("<0> symbol").is_none()); // Missing brackets
    }

    #[test]
    fn test_proc_stack_frame_to_stack_frame() {
        let proc_frame = ProcStackFrame {
            address: 0xdeadbeef,
            symbol: "test_symbol".to_string(),
            offset: Some(0x42),
            size: Some(0x100),
        };

        let stack_frame = proc_frame.to_stack_frame();

        assert_eq!(stack_frame.address, 0xdeadbeef);
        assert_eq!(stack_frame.symbol, Some("test_symbol".to_string()));
        assert_eq!(stack_frame.module, Some("[kernel]".to_string()));
        assert_eq!(stack_frame.offset, Some(0x42));
    }

    #[test]
    fn test_proc_stack_frame_to_stack_frame_no_offset() {
        let proc_frame = ProcStackFrame {
            address: 0,
            symbol: "no_offset_symbol".to_string(),
            offset: None,
            size: None,
        };

        let stack_frame = proc_frame.to_stack_frame();

        // Offset defaults to 0 when not present
        assert_eq!(stack_frame.offset, Some(0));
    }

    #[test]
    fn test_read_proc_stack_self() {
        // Try to read our own stack - may fail due to permissions
        let pid = std::process::id();
        let result = read_proc_stack(pid);

        // We can't guarantee success (depends on kernel config and permissions)
        // but we can check that errors are properly categorized
        match result {
            Ok(_frames) => {
                // Success is fine
            }
            Err(StackSampleError::PermissionDenied) => {
                // Expected on systems with restricted ptrace_scope
            }
            Err(StackSampleError::ProcessNotFound) => {
                // Unexpected for our own process
                panic!("Our own process should exist");
            }
            Err(e) => {
                // Other errors are acceptable (e.g., kernel config)
                let _ = e; // Suppress unused warning
            }
        }
    }

    #[test]
    fn test_list_threads_self() {
        // List our own threads
        let pid = std::process::id();
        let result = list_threads(pid);

        // Should succeed for our own process
        assert!(result.is_ok());

        let tids = result.unwrap_or_default();

        // Should have at least one thread (the main thread)
        assert!(!tids.is_empty());

        // Our main thread ID should be in the list
        // Note: main thread TID equals PID on Linux
        assert!(tids.contains(&pid));
    }

    #[test]
    fn test_list_threads_nonexistent() {
        // Use an unlikely PID
        let result = list_threads(99999999);
        assert!(matches!(result, Err(StackSampleError::ProcessNotFound)));
    }

    #[test]
    fn test_can_read_stack() {
        // Our own process should be checkable (but not necessarily readable)
        let pid = std::process::id();

        // This just checks file existence, not actual read permission
        let result = can_read_stack(pid);

        // Should return true (file exists) or false (doesn't exist)
        // We can't predict which due to kernel configuration
        let _ = result;

        // Nonexistent process should return false
        assert!(!can_read_stack(99999999));
    }

    #[test]
    fn test_proc_stack_frame_equality() {
        let frame1 = ProcStackFrame {
            address: 0x1000,
            symbol: "test".to_string(),
            offset: Some(0x10),
            size: Some(0x20),
        };

        let frame2 = ProcStackFrame {
            address: 0x1000,
            symbol: "test".to_string(),
            offset: Some(0x10),
            size: Some(0x20),
        };

        let frame3 = ProcStackFrame {
            address: 0x2000,
            symbol: "different".to_string(),
            offset: None,
            size: None,
        };

        assert_eq!(frame1, frame2);
        assert_ne!(frame1, frame3);
    }
}
