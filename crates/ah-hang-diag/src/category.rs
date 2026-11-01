// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blocked process category enumeration.
//!
//! This module defines the various categories of reasons why a process
//! might be blocked or unresponsive. These categories are used by the
//! anti-halting system to determine the appropriate response strategy.

use serde::{Deserialize, Serialize};

/// Classification of why a process is blocked.
///
/// Each category represents a distinct reason for process unresponsiveness,
/// guiding the anti-halting system's intervention strategy:
///
/// - **Interactive**: Requires user input; may need automatic response.
/// - **DeadlockOrContention**: Lock-related issues; may need process restart.
/// - **Network**: Network I/O; may need timeout handling.
/// - **WaitingForEvent**: Event loops; typically normal operation.
/// - **FileIO**: Filesystem I/O; may indicate storage issues.
/// - **ResourceWait**: Waiting for system resources; may need resource management.
/// - **BusyLoop**: CPU-bound loops; may need interruption.
/// - **Unknown**: Cannot determine cause; needs deeper investigation.
///
/// # Confidence Levels
///
/// When classifying a blocked process, confidence levels indicate reliability:
/// - **0.9+**: High confidence, clear evidence
/// - **0.7-0.9**: Medium confidence, some ambiguity
/// - **< 0.7**: Low confidence, invoke diagnostic agent for deeper analysis
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BlockedCategory {
    /// Process is waiting for TTY/terminal input.
    ///
    /// This occurs when a process is blocked on `read()` from a terminal
    /// device, typically waiting for user input. Common scenarios:
    /// - Interactive prompts (y/n questions, password prompts)
    /// - REPL shells waiting for commands
    /// - Interactive installers or setup scripts
    ///
    /// # Indicators
    /// - Thread blocked on `read` syscall
    /// - File descriptor is a TTY (FdType::Tty)
    /// - Output may contain prompt patterns like "[y/n]", "password:", etc.
    Interactive,

    /// Process is experiencing lock contention or deadlock.
    ///
    /// This occurs when a thread is waiting to acquire a lock that is
    /// held by another thread, potentially forming a deadlock cycle.
    ///
    /// # Indicators
    /// - Thread blocked on `futex` syscall with FUTEX_WAIT
    /// - Multiple threads blocked on mutexes
    /// - Wchan shows lock-related kernel functions
    /// - No progress over multiple sampling intervals
    DeadlockOrContention,

    /// Process is blocked on network I/O operations.
    ///
    /// This occurs when a process is waiting for network data to arrive
    /// or for a network connection to complete.
    ///
    /// # Indicators
    /// - Thread blocked on `read`/`recvfrom`/`recvmsg` syscall
    /// - File descriptor is a socket (FdType::Socket)
    /// - Socket state may indicate connection issues
    Network,

    /// Process is waiting for events via poll/epoll/select.
    ///
    /// This is typically normal behavior for event-driven programs
    /// that multiplex I/O across multiple file descriptors.
    ///
    /// # Indicators
    /// - Thread blocked on `poll`, `epoll_wait`, `select`, or `pselect` syscall
    /// - Process has multiple open file descriptors
    /// - This is often expected behavior and may not indicate a problem
    WaitingForEvent,

    /// Process is blocked on file I/O operations.
    ///
    /// This occurs when a process is waiting for filesystem operations
    /// to complete, which may indicate slow storage or filesystem issues.
    ///
    /// # Indicators
    /// - Thread blocked on `read`/`write` syscall
    /// - File descriptor is a regular file (FdType::File)
    /// - Wchan may show filesystem-related kernel functions
    FileIO,

    /// Process is waiting for system resources.
    ///
    /// This includes waiting on semaphores, message queues, shared memory,
    /// or other IPC mechanisms.
    ///
    /// # Indicators
    /// - Thread blocked on `semop`, `msgrcv`, `shmget`, or similar syscalls
    /// - Wchan shows IPC-related kernel functions
    /// - Process may be part of a multi-process application
    ResourceWait,

    /// Process is in a CPU-intensive infinite loop.
    ///
    /// This occurs when a process is consuming high CPU without making
    /// useful progress, potentially due to a bug or pathological input.
    ///
    /// # Indicators
    /// - High CPU usage (close to 100% on a core)
    /// - Thread in Running state but not blocked on syscalls
    /// - No I/O activity or syscall blocking
    /// - Same instruction pointer over multiple samples (if available)
    BusyLoop,

    /// Cannot determine why the process is blocked.
    ///
    /// This is the default category when classification cannot be
    /// determined with sufficient confidence. It triggers deeper
    /// investigation by the diagnostic agent.
    ///
    /// # When This Occurs
    /// - Insufficient information available
    /// - Multiple possible causes with similar likelihood
    /// - Platform-specific behavior not yet understood
    #[default]
    Unknown,
}

impl BlockedCategory {
    /// Every category, in declaration order.
    ///
    /// The halt mechanism catalogue ([`crate::halt_mechanisms`]) keys one
    /// `hang.*` entry per variant and proves the two agree. A variant added
    /// here must be added to this list: `slug` is an exhaustive `match`, so
    /// it does not compile without one, and the catalogue test then requires
    /// its entry.
    pub const ALL: &'static [BlockedCategory] = &[
        BlockedCategory::Interactive,
        BlockedCategory::DeadlockOrContention,
        BlockedCategory::Network,
        BlockedCategory::WaitingForEvent,
        BlockedCategory::FileIO,
        BlockedCategory::ResourceWait,
        BlockedCategory::BusyLoop,
        BlockedCategory::Unknown,
    ];

    /// The snake_case spelling of the variant: the second half of its
    /// catalogue id (`hang.<slug>`).
    ///
    /// Distinct from [`Self::code`], which is the four-letter log tag.
    #[must_use]
    pub fn slug(&self) -> &'static str {
        match self {
            BlockedCategory::Interactive => "interactive",
            BlockedCategory::DeadlockOrContention => "deadlock_or_contention",
            BlockedCategory::Network => "network",
            BlockedCategory::WaitingForEvent => "waiting_for_event",
            BlockedCategory::FileIO => "file_io",
            BlockedCategory::ResourceWait => "resource_wait",
            BlockedCategory::BusyLoop => "busy_loop",
            BlockedCategory::Unknown => "unknown",
        }
    }

    /// Returns a human-readable description of the category.
    pub fn description(&self) -> &'static str {
        match self {
            BlockedCategory::Interactive => "waiting for TTY input",
            BlockedCategory::DeadlockOrContention => "lock contention or deadlock",
            BlockedCategory::Network => "blocked on network I/O",
            BlockedCategory::WaitingForEvent => "waiting for event (poll/epoll/select)",
            BlockedCategory::FileIO => "blocked on file I/O",
            BlockedCategory::ResourceWait => "waiting for system resource (semaphore/IPC)",
            BlockedCategory::BusyLoop => "CPU-bound infinite loop",
            BlockedCategory::Unknown => "unknown blocking reason",
        }
    }

    /// Returns a short code for the category.
    ///
    /// These codes are useful for compact logging and display.
    pub fn code(&self) -> &'static str {
        match self {
            BlockedCategory::Interactive => "INTR",
            BlockedCategory::DeadlockOrContention => "LOCK",
            BlockedCategory::Network => "NET",
            BlockedCategory::WaitingForEvent => "POLL",
            BlockedCategory::FileIO => "FILE",
            BlockedCategory::ResourceWait => "WAIT",
            BlockedCategory::BusyLoop => "BUSY",
            BlockedCategory::Unknown => "????",
        }
    }

    /// Returns whether this category typically requires intervention.
    ///
    /// Some categories (like `WaitingForEvent`) are often normal behavior,
    /// while others (like `Interactive` or `BusyLoop`) usually require action.
    pub fn requires_intervention(&self) -> bool {
        match self {
            BlockedCategory::Interactive => true,
            BlockedCategory::DeadlockOrContention => true,
            BlockedCategory::Network => false, // May be normal, depends on timeout
            BlockedCategory::WaitingForEvent => false, // Usually normal
            BlockedCategory::FileIO => false,  // Usually normal, may need investigation
            BlockedCategory::ResourceWait => false, // Depends on context
            BlockedCategory::BusyLoop => true,
            BlockedCategory::Unknown => true, // Needs investigation
        }
    }

    /// Returns the expected diagnostic level for thorough analysis.
    ///
    /// Higher levels require more time but provide more detailed information.
    /// - L0: Quick classification (200ms)
    /// - L1: Detailed classification (1s)
    /// - L2: Stack sampling (3s)
    /// - L3: Network diagnosis (10s)
    pub fn recommended_diagnostic_level(&self) -> u8 {
        match self {
            BlockedCategory::Interactive => 0,          // Quick TTY check
            BlockedCategory::DeadlockOrContention => 2, // Need stack traces
            BlockedCategory::Network => 3,              // Need network diagnosis
            BlockedCategory::WaitingForEvent => 1,      // Check what events
            BlockedCategory::FileIO => 1,               // Check which files
            BlockedCategory::ResourceWait => 2,         // May need stack traces
            BlockedCategory::BusyLoop => 2,             // Need stack samples
            BlockedCategory::Unknown => 2,              // Default to stack sampling
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that BlockedCategory can be serialized and deserialized via serde.
    #[test]
    fn test_category_serialization() {
        let categories = vec![
            BlockedCategory::Interactive,
            BlockedCategory::DeadlockOrContention,
            BlockedCategory::Network,
            BlockedCategory::WaitingForEvent,
            BlockedCategory::FileIO,
            BlockedCategory::ResourceWait,
            BlockedCategory::BusyLoop,
            BlockedCategory::Unknown,
        ];

        for category in &categories {
            // Serialize to JSON
            let json = serde_json::to_string(category);
            assert!(json.is_ok(), "Failed to serialize {:?}", category);

            let json_str = match json {
                Ok(s) => s,
                Err(_) => continue,
            };

            // Deserialize back
            let deserialized: Result<BlockedCategory, _> = serde_json::from_str(&json_str);
            assert!(
                deserialized.is_ok(),
                "Failed to deserialize {:?} from JSON: {}",
                category,
                json_str
            );

            // Verify round-trip equality
            if let Ok(restored) = deserialized {
                assert_eq!(*category, restored, "Round-trip failed for {:?}", category);
            }
        }
    }

    #[test]
    fn test_category_default() {
        assert_eq!(BlockedCategory::default(), BlockedCategory::Unknown);
    }

    #[test]
    fn test_category_descriptions() {
        // Ensure all categories have non-empty descriptions
        let categories = vec![
            BlockedCategory::Interactive,
            BlockedCategory::DeadlockOrContention,
            BlockedCategory::Network,
            BlockedCategory::WaitingForEvent,
            BlockedCategory::FileIO,
            BlockedCategory::ResourceWait,
            BlockedCategory::BusyLoop,
            BlockedCategory::Unknown,
        ];

        for category in &categories {
            assert!(
                !category.description().is_empty(),
                "Description for {:?} should not be empty",
                category
            );
            assert!(
                !category.code().is_empty(),
                "Code for {:?} should not be empty",
                category
            );
        }
    }

    #[test]
    fn test_category_codes_are_unique() {
        let categories = [
            BlockedCategory::Interactive,
            BlockedCategory::DeadlockOrContention,
            BlockedCategory::Network,
            BlockedCategory::WaitingForEvent,
            BlockedCategory::FileIO,
            BlockedCategory::ResourceWait,
            BlockedCategory::BusyLoop,
            BlockedCategory::Unknown,
        ];

        let codes: Vec<&str> = categories.iter().map(|c| c.code()).collect();
        let mut unique_codes = codes.clone();
        unique_codes.sort();
        unique_codes.dedup();

        assert_eq!(
            codes.len(),
            unique_codes.len(),
            "Category codes should be unique"
        );
    }

    #[test]
    fn test_requires_intervention() {
        // Categories that definitely require intervention
        assert!(BlockedCategory::Interactive.requires_intervention());
        assert!(BlockedCategory::DeadlockOrContention.requires_intervention());
        assert!(BlockedCategory::BusyLoop.requires_intervention());
        assert!(BlockedCategory::Unknown.requires_intervention());

        // Categories that may not require immediate intervention
        assert!(!BlockedCategory::WaitingForEvent.requires_intervention());
    }

    #[test]
    fn test_recommended_diagnostic_level() {
        // Quick classifications
        assert_eq!(
            BlockedCategory::Interactive.recommended_diagnostic_level(),
            0
        );

        // Network needs deep diagnosis
        assert_eq!(BlockedCategory::Network.recommended_diagnostic_level(), 3);

        // Deadlock and busy loop need stack sampling
        assert_eq!(
            BlockedCategory::DeadlockOrContention.recommended_diagnostic_level(),
            2
        );
        assert_eq!(BlockedCategory::BusyLoop.recommended_diagnostic_level(), 2);
    }
}
