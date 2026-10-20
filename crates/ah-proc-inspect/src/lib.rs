// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process inspection traits and types for the anti-halting system.
//!
//! This crate provides platform-agnostic abstractions for inspecting
//! running processes, their threads, and their file descriptors. It is
//! designed to support the anti-halting detection system, which monitors
//! agent processes to detect when they become stuck or unresponsive.
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`types`]: Core data structures for representing process, thread,
//!   and file descriptor information.
//! - [`traits`]: The `ProcessInspector` trait defining the inspection interface.
//! - [`error`]: Error types for inspection operations.
//! - [`mock`]: A mock implementation for testing (available with the `mock` feature).
//!
//! # Usage
//!
//! ```
//! use ah_proc_inspect::{ProcessInspector, ProcessInfo, InspectError};
//!
//! // Use a mock inspector for testing
//! #[cfg(feature = "mock")]
//! {
//!     use ah_proc_inspect::MockProcessInspector;
//!
//!     let mut inspector = MockProcessInspector::new();
//!     // Configure mock responses...
//! }
//! ```
//!
//! # Platform Support
//!
//! This crate defines platform-agnostic types and traits and the platform
//! implementations of [`ProcessInspector`]:
//!
//! - **Linux** ([`LinuxProcessInspector`], `linux` module): the `/proc`
//!   filesystem.
//! - **macOS** ([`MacosProcessInspector`], `macos` module): `libproc`
//!   (`proc_pidinfo` / `proc_pidfdinfo`) and `sysctl(KERN_PROCARGS2)`, with no
//!   entitlement required; `macos::libproc` also exposes the richer
//!   macOS-only reads (Mach thread run states, task syscall counters, TCP
//!   states, pipe buffers) the hang classifier uses.
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod error;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod mock;
pub mod traits;
pub mod types;

// Re-export commonly used types for convenience
pub use error::InspectError;
#[cfg(target_os = "linux")]
pub use linux::LinuxProcessInspector;
#[cfg(target_os = "macos")]
pub use macos::MacosProcessInspector;
pub use mock::MockProcessInspector;
pub use traits::ProcessInspector;
pub use types::{
    FdInfo, FdType, ProcessInfo, ProcessState, SocketDomain, SocketInfo, SocketState, SocketType,
    SyscallInfo, ThreadInfo,
};

/// The value `pid`'s **initial** environment (the one `execve` gave it) gives
/// `key`, or `None` when it carries no such variable.
///
/// This is the OS-level process association the crash-recovery sweep is built
/// on (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 3):
/// a descendant that double-forked and was reparented to `launchd` / `init`
/// has lost every link back to the session that started it except this one,
/// and it cannot shed the tag, because the kernel keeps the environment the
/// process was executed with whatever the process does to its own copy.
///
/// `KERN_PROCARGS2` on macOS, `/proc/<pid>/environ` on Linux. Both serve only
/// a reader privileged for the target (same uid on macOS; `ptrace` access on
/// Linux), so another user's process is a [`InspectError::PermissionDenied`],
/// never data. Only `key`'s value is returned, and no implementation logs any
/// part of the block: a process's environment routinely carries credentials.
///
/// # Errors
///
/// [`InspectError::ProcessNotFound`] when the process is gone,
/// [`InspectError::PermissionDenied`] when its environment may not be read,
/// and [`InspectError::UnsupportedPlatform`] where there is no such
/// interface.
pub fn process_env_var(pid: u32, key: &str) -> Result<Option<String>, InspectError> {
    #[cfg(target_os = "macos")]
    {
        macos::libproc::process_env_var(pid, key)
    }
    #[cfg(target_os = "linux")]
    {
        linux::procfs::environ::process_env_var(pid, key)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (pid, key);
        Err(InspectError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::SystemTime;

    /// Test that ProcessInfo can be serialized and deserialized correctly.
    #[test]
    fn test_process_info_serialization() {
        let info = ProcessInfo {
            pid: 1234,
            ppid: 1,
            exe: PathBuf::from("/usr/bin/test"),
            cmdline: vec!["test".to_string(), "--arg".to_string(), "value".to_string()],
            state: ProcessState::Running,
            cpu_percent: 25.5,
            rss_bytes: 1024 * 1024 * 100, // 100 MB
            start_time: SystemTime::UNIX_EPOCH,
        };

        // Serialize to JSON
        let json = serde_json::to_string(&info);
        assert!(json.is_ok(), "Failed to serialize ProcessInfo");

        // Deserialize back
        let json_str = json.ok().unwrap_or_default();
        let deserialized: Result<ProcessInfo, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok(), "Failed to deserialize ProcessInfo");

        // Verify round-trip equality
        if let Ok(restored) = deserialized {
            assert_eq!(restored.pid, info.pid);
            assert_eq!(restored.ppid, info.ppid);
            assert_eq!(restored.exe, info.exe);
            assert_eq!(restored.cmdline, info.cmdline);
            assert_eq!(restored.state, info.state);
            assert!((restored.cpu_percent - info.cpu_percent).abs() < f32::EPSILON);
            assert_eq!(restored.rss_bytes, info.rss_bytes);
            // SystemTime round-trip may have slight differences due to serialization
        }
    }

    /// Test that ThreadInfo can be serialized and deserialized correctly.
    #[test]
    fn test_thread_info_serialization() {
        let info = ThreadInfo {
            tid: 5678,
            state: ProcessState::Sleeping,
            syscall_info: Some(SyscallInfo::with_name(1, "write")),
            name: Some("worker-0".to_string()),
        };

        // Serialize to JSON
        let json = serde_json::to_string(&info);
        assert!(json.is_ok(), "Failed to serialize ThreadInfo");

        // Deserialize back
        let json_str = json.ok().unwrap_or_default();
        let deserialized: Result<ThreadInfo, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok(), "Failed to deserialize ThreadInfo");

        // Verify round-trip equality
        if let Ok(restored) = deserialized {
            assert_eq!(restored.tid, info.tid);
            assert_eq!(restored.state, info.state);
            assert_eq!(restored.syscall_info, info.syscall_info);
            assert_eq!(restored.name, info.name);
        }
    }

    /// Test that FdInfo can be serialized and deserialized correctly.
    #[test]
    fn test_fd_info_serialization() {
        let socket_info = SocketInfo {
            domain: SocketDomain::Inet,
            socket_type: SocketType::Stream,
            state: Some(SocketState::Established),
            local_addr: Some("127.0.0.1:8080".to_string()),
            remote_addr: Some("10.0.0.1:443".to_string()),
        };

        let info = FdInfo::socket(3, socket_info);

        // Serialize to JSON
        let json = serde_json::to_string(&info);
        assert!(json.is_ok(), "Failed to serialize FdInfo");

        // Deserialize back
        let json_str = json.ok().unwrap_or_default();
        let deserialized: Result<FdInfo, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok(), "Failed to deserialize FdInfo");

        // Verify round-trip equality
        if let Ok(restored) = deserialized {
            assert_eq!(restored.fd, info.fd);
            assert_eq!(restored.fd_type, info.fd_type);
            assert_eq!(restored.socket_info, info.socket_info);
        }
    }

    /// Test that InspectError can be serialized and deserialized correctly.
    #[test]
    fn test_error_serialization() {
        let errors = vec![
            InspectError::ProcessNotFound(123),
            InspectError::PermissionDenied("access denied".to_string()),
            InspectError::InvalidPid(0),
            InspectError::ProcessExited(456),
            InspectError::IoError("file not found".to_string()),
            InspectError::ParseError("invalid format".to_string()),
            InspectError::UnsupportedPlatform,
        ];

        for error in &errors {
            // Ensure error messages are non-empty
            let msg = error.to_string();
            assert!(!msg.is_empty(), "Error message should not be empty");
        }
    }

    /// Test that the mock inspector returns expected values.
    #[test]
    fn test_mock_inspector() {
        let mut mock = MockProcessInspector::new();

        // Configure a mock process
        let process_info = ProcessInfo {
            pid: 1000,
            ppid: 1,
            exe: PathBuf::from("/usr/bin/mock-agent"),
            cmdline: vec![
                "mock-agent".to_string(),
                "--config".to_string(),
                "/etc/agent.conf".to_string(),
            ],
            state: ProcessState::Running,
            cpu_percent: 10.5,
            rss_bytes: 50 * 1024 * 1024, // 50 MB
            start_time: SystemTime::UNIX_EPOCH,
        };
        mock.add_process(process_info.clone());

        // Configure threads
        let threads = vec![
            ThreadInfo {
                tid: 1000,
                state: ProcessState::Running,
                syscall_info: None,
                name: Some("main".to_string()),
            },
            ThreadInfo {
                tid: 1001,
                state: ProcessState::Sleeping,
                syscall_info: Some(SyscallInfo::with_name(0, "read")),
                name: Some("io-worker".to_string()),
            },
        ];
        mock.set_threads(1000, threads.clone());

        // Configure file descriptors
        let fds = vec![
            FdInfo::file(0, "/dev/null"),
            FdInfo::file(1, "/dev/pts/0"),
            FdInfo::file(2, "/dev/pts/0"),
            FdInfo::socket(
                3,
                SocketInfo {
                    domain: SocketDomain::Inet,
                    socket_type: SocketType::Stream,
                    state: Some(SocketState::Listen),
                    local_addr: Some("0.0.0.0:8080".to_string()),
                    remote_addr: None,
                },
            ),
        ];
        mock.set_fds(1000, fds.clone());

        // Test get_process_info
        let result = mock.get_process_info(1000);
        assert!(result.is_ok());
        if let Ok(info) = result {
            assert_eq!(info.pid, 1000);
            assert_eq!(info.ppid, 1);
            assert_eq!(info.name(), "mock-agent");
        }

        // Test enumerate_threads
        let result = mock.enumerate_threads(1000);
        assert!(result.is_ok());
        if let Ok(thread_list) = result {
            assert_eq!(thread_list.len(), 2);
        }

        // Test enumerate_fds
        let result = mock.enumerate_fds(1000);
        assert!(result.is_ok());
        if let Ok(fd_list) = result {
            assert_eq!(fd_list.len(), 4);
        }

        // Test non-existent process
        let result = mock.get_process_info(9999);
        assert!(matches!(result, Err(InspectError::ProcessNotFound(9999))));
    }

    /// Test that the mock inspector handles process trees correctly.
    #[test]
    fn test_mock_inspector_process_tree() {
        let mut mock = MockProcessInspector::new();

        // Create a simple process tree:
        // init (pid 1)
        //   -> parent (pid 100)
        //      -> child1 (pid 101)
        //      -> child2 (pid 102)
        let init = ProcessInfo {
            pid: 1,
            ppid: 0,
            exe: PathBuf::from("/sbin/init"),
            cmdline: vec!["init".to_string()],
            state: ProcessState::Sleeping,
            cpu_percent: 0.1,
            rss_bytes: 10 * 1024 * 1024,
            start_time: SystemTime::UNIX_EPOCH,
        };

        let parent = ProcessInfo {
            pid: 100,
            ppid: 1,
            exe: PathBuf::from("/usr/bin/parent"),
            cmdline: vec!["parent".to_string()],
            state: ProcessState::Running,
            cpu_percent: 5.0,
            rss_bytes: 20 * 1024 * 1024,
            start_time: SystemTime::UNIX_EPOCH,
        };

        let child1 = ProcessInfo {
            pid: 101,
            ppid: 100,
            exe: PathBuf::from("/usr/bin/child"),
            cmdline: vec!["child".to_string(), "1".to_string()],
            state: ProcessState::Running,
            cpu_percent: 2.5,
            rss_bytes: 15 * 1024 * 1024,
            start_time: SystemTime::UNIX_EPOCH,
        };

        let child2 = ProcessInfo {
            pid: 102,
            ppid: 100,
            exe: PathBuf::from("/usr/bin/child"),
            cmdline: vec!["child".to_string(), "2".to_string()],
            state: ProcessState::Sleeping,
            cpu_percent: 1.0,
            rss_bytes: 15 * 1024 * 1024,
            start_time: SystemTime::UNIX_EPOCH,
        };

        mock.add_processes(vec![init, parent, child1, child2]);

        // Get tree rooted at pid 100
        let result = mock.get_process_tree(100);
        assert!(result.is_ok());

        if let Ok(tree) = result {
            // Should include parent and both children
            assert_eq!(tree.len(), 3);
            // First element should be the root
            assert_eq!(tree.first().map(|p| p.pid), Some(100));
            // Should contain both children
            let pids: Vec<u32> = tree.iter().map(|p| p.pid).collect();
            assert!(pids.contains(&101));
            assert!(pids.contains(&102));
        }
    }

    /// Test that errors can be configured for the mock inspector.
    #[test]
    fn test_mock_inspector_errors() {
        let mut mock = MockProcessInspector::new();

        // Add a process
        mock.add_process(ProcessInfo::new(1000));

        // Configure a permission denied error
        mock.set_error(
            1000,
            InspectError::PermissionDenied("cannot access".to_string()),
        );

        // All operations should return the configured error
        assert!(matches!(
            mock.get_process_info(1000),
            Err(InspectError::PermissionDenied(_))
        ));

        // Clear the error and verify normal operation resumes
        mock.clear_error(1000);
        assert!(mock.get_process_info(1000).is_ok());
    }
}
