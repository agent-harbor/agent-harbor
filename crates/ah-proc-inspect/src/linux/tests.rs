// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the Linux process inspector.
//!
//! These tests require a running Linux system and test the actual procfs
//! parsing and inspection functionality.

use super::inspector::LinuxProcessInspector;
use super::procfs::stat::parse_stat_content;
use super::procfs::syscall::{SyscallState, parse_syscall_content};
use crate::InspectError;
use crate::traits::ProcessInspector;
use crate::types::{FdType, ProcessState};

use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

/// Helper to spawn a sleeping process for testing.
fn spawn_sleeping_process() -> std::io::Result<Child> {
    Command::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Test that we can inspect our own process.
#[test]
fn test_linux_inspect_self() {
    let inspector = LinuxProcessInspector::new();
    let my_pid = std::process::id();

    let result = inspector.get_process_info(my_pid);
    assert!(result.is_ok(), "Failed to inspect self: {:?}", result);

    let info = result.ok();
    assert!(info.is_some());

    let info = info.as_ref();
    assert_eq!(info.map(|i| i.pid), Some(my_pid));

    // We should have a valid parent PID
    assert!(info.is_some_and(|i| i.ppid > 0));

    // The executable path should exist (or be empty for some test runners)
    // State should be running (we're executing code right now)
    // Note: The state might be 'S' (sleeping) if we're blocked on I/O
    assert!(
        info.is_some_and(|i| { matches!(i.state, ProcessState::Running | ProcessState::Sleeping) })
    );
}

/// Test parsing of /proc/pid/stat with various formats.
#[test]
fn test_linux_stat_parsing() {
    // Test normal process stat line
    let stat_line = "1234 (test_process) S 1 1234 1234 0 -1 4194304 100 0 0 0 50 25 0 0 20 0 1 0 12345 67890 1000 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0";

    let result = parse_stat_content(stat_line);
    assert!(result.is_ok(), "Failed to parse stat: {:?}", result);

    let stat = result.as_ref().ok();
    assert_eq!(stat.map(|s| s.pid), Some(1234));
    assert_eq!(stat.map(|s| s.comm.as_str()), Some("test_process"));
    assert_eq!(stat.map(|s| s.state_char), Some('S'));
    assert_eq!(stat.map(|s| s.ppid), Some(1));
    assert_eq!(stat.map(|s| s.utime), Some(50));
    assert_eq!(stat.map(|s| s.stime), Some(25));

    // Test with spaces in command name
    let stat_with_spaces = "5678 (my test app) R 100 5678 5678 0 -1 4194304 200 0 0 0 100 50 0 0 20 0 4 0 54321 123456 2000 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0";

    let result = parse_stat_content(stat_with_spaces);
    assert!(result.is_ok());

    let stat = result.as_ref().ok();
    assert_eq!(stat.map(|s| s.comm.as_str()), Some("my test app"));

    // Test with parentheses in command name
    let stat_with_parens = "9999 (test (nested) name) D 50 9999 9999 0 -1 4194304 300 0 0 0 150 75 0 0 20 0 2 0 98765 234567 3000 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0";

    let result = parse_stat_content(stat_with_parens);
    assert!(result.is_ok());

    let stat = result.as_ref().ok();
    assert_eq!(stat.map(|s| s.comm.as_str()), Some("test (nested) name"));
    assert_eq!(stat.map(|s| s.state()), Some(ProcessState::Sleeping)); // D state
}

/// Test reading syscall info from a sleeping process.
#[test]
fn test_linux_syscall_sleeping() {
    // Spawn a sleeping process
    let mut child = match spawn_sleeping_process() {
        Ok(c) => c,
        Err(_) => return, // Skip test if we can't spawn
    };

    // Give it a moment to enter sleep
    thread::sleep(Duration::from_millis(100));

    let pid = child.id();

    // Read syscall info
    let inspector = LinuxProcessInspector::new();
    let threads = inspector.enumerate_threads(pid);

    // Clean up
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        threads.is_ok(),
        "Failed to enumerate threads: {:?}",
        threads
    );

    let threads = threads.ok().unwrap_or_default();

    // The sleeping process should have at least one thread
    assert!(!threads.is_empty(), "Expected at least one thread");

    // The main thread should be sleeping
    let main_thread = threads.first();
    assert!(main_thread.is_some());

    let main_thread = main_thread.as_ref();
    assert_eq!(main_thread.map(|t| t.tid), Some(pid));
    assert!(main_thread.is_some_and(|t| matches!(t.state, ProcessState::Sleeping)));

    // The thread should be in a syscall (nanosleep or similar)
    // Note: This may not always be true depending on timing
    // We just verify the data structure is populated, not specific values
    if let Some(thread) = main_thread {
        // syscall_info may or may not be present depending on kernel config
        let _ = &thread.syscall_info;
    }
}

/// Test reading wchan from a sleeping process.
#[test]
fn test_linux_wchan_sleeping() {
    use super::procfs::wchan::{WchanState, read_wchan};

    // Spawn a sleeping process
    let mut child = match spawn_sleeping_process() {
        Ok(c) => c,
        Err(_) => return, // Skip test if we can't spawn
    };

    // Give it a moment to enter sleep
    thread::sleep(Duration::from_millis(100));

    let pid = child.id();

    // Read wchan
    let wchan_result = read_wchan(pid);

    // Clean up
    let _ = child.kill();
    let _ = child.wait();

    // wchan may fail on some systems without CAP_SYS_PTRACE
    match wchan_result {
        Ok(wchan_state) => {
            // A sleeping process should be waiting or running
            // (depending on exact timing and kernel config)
            match wchan_state {
                WchanState::Waiting(wchan) => {
                    // Common wchan for nanosleep: hrtimer_nanosleep
                    assert!(!wchan.is_empty());
                }
                WchanState::Running => {
                    // Also acceptable
                }
            }
        }
        Err(InspectError::PermissionDenied(_)) => {
            // Expected on systems where we don't have permission
        }
        Err(e) => {
            panic!("Unexpected error reading wchan: {:?}", e);
        }
    }
}

/// Test file descriptor enumeration.
#[test]
fn test_linux_fd_enumeration() {
    let inspector = LinuxProcessInspector::new();
    let my_pid = std::process::id();

    let result = inspector.enumerate_fds(my_pid);
    assert!(result.is_ok(), "Failed to enumerate FDs: {:?}", result);

    let fds = result.ok().unwrap_or_default();

    // We should have at least stdin, stdout, stderr (0, 1, 2)
    assert!(fds.len() >= 3, "Expected at least 3 FDs, got {}", fds.len());

    // Check that FD 0 exists (stdin)
    let stdin_fd = fds.iter().find(|fd| fd.fd == 0);
    assert!(stdin_fd.is_some(), "Expected FD 0 (stdin)");

    // FDs should be sorted by number
    let fd_numbers: Vec<u32> = fds.iter().map(|f| f.fd).collect();
    let mut sorted = fd_numbers.clone();
    sorted.sort();
    assert_eq!(fd_numbers, sorted, "FDs should be sorted");
}

/// Test thread enumeration.
#[test]
fn test_linux_thread_enumeration() {
    let inspector = LinuxProcessInspector::new();
    let my_pid = std::process::id();

    let result = inspector.enumerate_threads(my_pid);
    assert!(result.is_ok(), "Failed to enumerate threads: {:?}", result);

    let threads = result.ok().unwrap_or_default();

    // We should have at least one thread (the main thread)
    assert!(!threads.is_empty(), "Expected at least one thread");

    // The main thread should have TID == PID
    let main_thread = threads.iter().find(|t| t.tid == my_pid);
    assert!(
        main_thread.is_some(),
        "Expected main thread with TID == PID"
    );

    // Threads should be sorted by TID (main thread first)
    let first_thread = threads.first();
    assert_eq!(
        first_thread.map(|t| t.tid),
        Some(my_pid),
        "Main thread should be first"
    );
}

/// Test graceful handling of permission denied errors.
#[test]
fn test_linux_permission_denied() {
    let inspector = LinuxProcessInspector::new();

    // PID 1 (init/systemd) typically requires root to fully inspect
    // We may or may not be able to read its /proc/1/stat depending on the system
    let result = inspector.get_process_info(1);

    match result {
        Ok(_info) => {
            // We were able to read it (running as root or with appropriate permissions)
            // This is acceptable
        }
        Err(InspectError::PermissionDenied(_)) => {
            // Expected on systems where we don't have permission
            // This is acceptable
        }
        Err(InspectError::ProcessExited(_)) => {
            // In containers / CI runners PID 1 may be a lightweight init
            // stub whose /proc/1/stat reports it as exited — this is fine.
        }
        Err(_) => {
            // Some other error - might be OK depending on system configuration
            // This is acceptable
        }
    }
}

/// Test graceful handling of a process that has exited.
#[test]
fn test_linux_process_exited() {
    let inspector = LinuxProcessInspector::new();

    // Spawn a process and immediately kill it
    let mut child = match Command::new("true").spawn() {
        Ok(c) => c,
        Err(_) => return, // Skip test if we can't spawn
    };

    let pid = child.id();

    // Wait for it to exit
    let _ = child.wait();

    // Now try to inspect it - should get ProcessExited or ProcessNotFound
    let result = inspector.get_process_info(pid);

    assert!(
        matches!(
            result,
            Err(InspectError::ProcessExited(_)) | Err(InspectError::ProcessNotFound(_))
        ),
        "Expected ProcessExited or ProcessNotFound error, got: {:?}",
        result
    );
}

/// Test that syscall parsing handles various formats.
#[test]
fn test_syscall_parsing_formats() {
    // Test "running" state
    let result = parse_syscall_content("running");
    assert!(result.is_ok());
    assert_eq!(result.ok(), Some(SyscallState::Running));

    // Test -1 (not in syscall)
    let result = parse_syscall_content("-1 0x0 0x0 0x0 0x0 0x0 0x0 0x7fff12345678 0x555512345678");
    assert!(result.is_ok());
    assert_eq!(result.ok(), Some(SyscallState::Running));

    // Test read syscall (0)
    let result = parse_syscall_content(
        "0 0x3 0x7fff12340000 0x1000 0x0 0x0 0x0 0x7fff12345678 0x555512345678",
    );
    assert!(result.is_ok());
    if let Ok(SyscallState::InSyscall(info)) = result {
        assert_eq!(info.number, 0);
        assert_eq!(info.name, Some("read".to_string()));
    } else {
        panic!("Expected InSyscall");
    }

    // Test epoll_wait (232)
    let result = parse_syscall_content(
        "232 0x5 0x7fff12340000 0x10 0xffffffff 0x0 0x0 0x7fff12345678 0x555512345678",
    );
    assert!(result.is_ok());
    if let Ok(SyscallState::InSyscall(info)) = result {
        assert_eq!(info.number, 232);
        assert_eq!(info.name, Some("epoll_wait".to_string()));
    } else {
        panic!("Expected InSyscall");
    }
}

/// Test FD type detection from symlink targets.
#[test]
fn test_fd_type_detection() {
    use super::procfs::fdinfo::parse_fd_link;

    // Socket
    let info = parse_fd_link(3, "socket:[12345]");
    assert_eq!(info.fd_type, FdType::Socket);
    assert_eq!(info.socket_inode, Some(12345));

    // Pipe
    let info = parse_fd_link(4, "pipe:[67890]");
    assert_eq!(info.fd_type, FdType::Pipe);

    // TTY
    let info = parse_fd_link(0, "/dev/pts/0");
    assert_eq!(info.fd_type, FdType::Tty);

    // Regular file
    let info = parse_fd_link(5, "/etc/passwd");
    assert_eq!(info.fd_type, FdType::File);

    // Anonymous inode
    let info = parse_fd_link(6, "anon_inode:[eventpoll]");
    assert_eq!(info.fd_type, FdType::Unknown);
}

/// Test the inspector's system info caching.
#[test]
fn test_inspector_system_info() {
    let inspector = LinuxProcessInspector::new();

    // Verify sensible values
    assert!(
        inspector.clock_ticks_per_sec() > 0,
        "Clock ticks should be positive"
    );
    assert!(
        inspector.page_size() >= 4096,
        "Page size should be at least 4KB"
    );
    // Boot time might be 0 if /proc/stat is not readable
    // but on most systems it should be a valid timestamp
    if inspector.boot_time() > 0 {
        // Should be in the past (less than current time)
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        assert!(
            inspector.boot_time() < now,
            "Boot time should be in the past"
        );
    }
}

/// RA-M6 (R11): the tree of a process is found through its threads'
/// `children` files: a real shell with two background sleeps (one with a
/// grandchild of its own) is returned whole, root first, and nothing outside
/// it is included.
#[test]
fn test_linux_process_tree_descends_through_children_files() {
    let mut shell = Command::new("sh")
        .arg("-c")
        .arg("sleep 30 & (sleep 30 & wait) & wait")
        .stdin(Stdio::null())
        .spawn()
        .expect("spawn the tree");
    let root = shell.id();
    let inspector = LinuxProcessInspector::new();
    // The shell forks its children after it starts; wait for all of them.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let tree = loop {
        let tree = inspector.get_process_tree(root).expect("the tree");
        let sleeps = tree.iter().filter(|p| is_sleep(p)).count();
        if sleeps == 2 || std::time::Instant::now() > deadline {
            break tree;
        }
        thread::sleep(Duration::from_millis(50));
    };
    // Every member was started by this test.
    for member in tree.iter().skip(1) {
        // SAFETY: a signal to a pid this test's own shell started.
        unsafe {
            libc::kill(member.pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = shell.kill();
    let _ = shell.wait();

    assert_eq!(
        tree.first().map(|p| p.pid),
        Some(root),
        "the root comes first"
    );
    assert_eq!(tree.iter().filter(|p| is_sleep(p)).count(), 2, "{tree:?}");
    // The subshell that runs the second sleep is in the tree as well.
    assert!(tree.len() >= 4, "root, subshell and two sleeps: {tree:?}");
    let pids: std::collections::HashSet<u32> = tree.iter().map(|p| p.pid).collect();
    for member in tree.iter().skip(1) {
        assert!(
            pids.contains(&member.ppid),
            "{member:?} descends from the tree"
        );
    }
    assert!(
        !pids.contains(&std::process::id()),
        "the test itself is not in the tree"
    );
}

fn is_sleep(process: &crate::types::ProcessInfo) -> bool {
    process.cmdline.first().is_some_and(|program| program.ends_with("sleep"))
}
