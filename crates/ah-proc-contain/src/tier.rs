// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Containment tier definitions for the anti-halting system.
//!
//! This module defines the [`ContainmentTier`] enum which represents
//! the level of containment capability available on a given system.
//! Different tiers provide different levels of isolation and control
//! over contained processes.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Indicates the level of containment capability available.
///
/// The containment tier determines what operations are possible and how
/// reliably they can be performed. Higher tiers provide stronger guarantees
/// about process isolation and atomic operations on process groups.
///
/// # Platform Support
///
/// - **Linux with cgroup v2**: Can provide [`FullContainment`](ContainmentTier::FullContainment)
///   when running with appropriate privileges in a non-nested cgroup namespace.
/// - **Linux with nested cgroups**: Typically provides [`PartialContainment`](ContainmentTier::PartialContainment)
///   due to cgroup namespace restrictions.
/// - **Linux without cgroups**: Falls back to [`ProcessGroupOnly`](ContainmentTier::ProcessGroupOnly).
/// - **Windows with Job Objects**: Can provide full or partial containment depending
///   on job object nesting.
/// - **macOS**: Typically limited to process groups.
///
/// # Security Considerations
///
/// - [`ProcessGroupOnly`](ContainmentTier::ProcessGroupOnly) can be escaped by processes that call `setsid()`.
/// - [`PartialContainment`](ContainmentTier::PartialContainment) requires PID enumeration which may race with fork().
/// - Only [`FullContainment`](ContainmentTier::FullContainment) provides atomic operations on all contained processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ContainmentTier {
    /// Full cgroup v2 or unrestricted Job Object - atomic operations.
    ///
    /// This tier provides the strongest containment guarantees:
    /// - Atomic freeze/kill operations on all contained processes
    /// - No race conditions with fork() during enumeration
    /// - Processes cannot escape containment
    /// - Reliable tracking of all descendant processes
    ///
    /// On Linux, this requires:
    /// - cgroup v2 unified hierarchy
    /// - Write access to the cgroup directory
    /// - The cgroup freezer controller (for freeze/thaw operations)
    ///
    /// On Windows, this requires:
    /// - An unrestricted Job Object (not nested within another)
    /// - JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE enabled
    FullContainment,

    /// Partial cgroup v2 or nested Job Object - must enumerate PIDs.
    ///
    /// This tier provides good containment with some limitations:
    /// - Must enumerate PIDs to perform operations
    /// - Possible race conditions with fork() during enumeration
    /// - Processes cannot escape containment
    /// - Operations may miss newly forked processes
    ///
    /// This tier is typical when:
    /// - Running inside a container (nested cgroup namespace)
    /// - Using a nested Job Object on Windows
    /// - The freezer controller is unavailable
    PartialContainment,

    /// No containment boundary — the platform offers process groups and nothing
    /// stronger.
    ///
    /// This tier provides minimal containment:
    /// - There is no kernel object holding the processes together, so
    ///   membership has to be discovered by enumeration
    /// - A process can leave any grouping the platform *does* offer by calling
    ///   `setsid()`
    /// - Not suitable for untrusted processes
    /// - Useful as a fallback when cgroups/Job Objects are unavailable
    ///
    /// This is typically used when:
    /// - cgroups are not available (e.g., on macOS)
    /// - Running without sufficient privileges
    /// - As a fallback for graceful degradation
    ///
    /// # This tier names a *capability bound*, not a kill mechanism
    ///
    /// Its two siblings are named for capability; this variant is, for
    /// historical reasons, named for a mechanism. Read it as a statement about
    /// the containment boundary — there isn't one — and **not** as a statement
    /// that termination is performed with `killpg`. How strong the termination
    /// built on top of a tier is, is separable from the tier, and on macOS the
    /// two come apart. Were the enum ever renamed, `NoContainmentBoundary`
    /// would be the name matching its siblings; the variant is left alone
    /// because a fourth variant or a rename would split the code from
    /// `specs/Public/Agent-Anti-Halting.md`, whose tier table and
    /// `detect_containment_tier()` both enumerate exactly these three, while
    /// answering every capability predicate identically.
    ///
    /// # macOS
    ///
    /// This is the tier macOS reports, from
    /// `macos::ProcessTreeContainer`, and
    /// all three capability predicates below are correct for it: no atomic
    /// freeze, not escape-proof (a descendant that double-forks between two
    /// observations is unreachable), and PID enumeration required.
    ///
    /// Its termination, however, is *not* `killpg`. It snapshots the root's
    /// PPID tree before signalling and escalates SIGTERM → SIGKILL over that
    /// snapshot, deliberately avoiding `killpg` since a process group is exactly
    /// what a `setsid()` descendant escapes. `ah_mux_ah::AhPane::kill`
    /// implements the same algorithm. See
    /// `specs/Public/Agent-Anti-Halting.md`, "macOS: Process-Tree Snapshot
    /// Termination".
    ProcessGroupOnly,
}

impl ContainmentTier {
    /// Returns `true` if this tier supports atomic freeze operations.
    ///
    /// Only [`FullContainment`](ContainmentTier::FullContainment) supports atomic freeze,
    /// where all processes in the container are frozen simultaneously without
    /// any possibility of race conditions.
    #[must_use]
    pub const fn supports_atomic_freeze(&self) -> bool {
        matches!(self, ContainmentTier::FullContainment)
    }

    /// Returns `true` if this tier provides escape-proof containment.
    ///
    /// Both [`FullContainment`](ContainmentTier::FullContainment) and
    /// [`PartialContainment`](ContainmentTier::PartialContainment) prevent processes from
    /// escaping the container. Only [`ProcessGroupOnly`](ContainmentTier::ProcessGroupOnly)
    /// allows escape via `setsid()`.
    #[must_use]
    pub const fn is_escape_proof(&self) -> bool {
        matches!(
            self,
            ContainmentTier::FullContainment | ContainmentTier::PartialContainment
        )
    }

    /// Returns `true` if this tier requires PID enumeration for operations.
    ///
    /// [`PartialContainment`](ContainmentTier::PartialContainment) and
    /// [`ProcessGroupOnly`](ContainmentTier::ProcessGroupOnly) require iterating
    /// over process IDs to perform operations like kill, which introduces
    /// potential race conditions with fork().
    #[must_use]
    pub const fn requires_pid_enumeration(&self) -> bool {
        matches!(
            self,
            ContainmentTier::PartialContainment | ContainmentTier::ProcessGroupOnly
        )
    }
}

impl fmt::Display for ContainmentTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContainmentTier::FullContainment => write!(f, "full"),
            ContainmentTier::PartialContainment => write!(f, "partial"),
            ContainmentTier::ProcessGroupOnly => write!(f, "process-group-only"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that ContainmentTier can be serialized and deserialized correctly.
    #[test]
    fn test_containment_tier_serialization() {
        let tiers = [
            ContainmentTier::FullContainment,
            ContainmentTier::PartialContainment,
            ContainmentTier::ProcessGroupOnly,
        ];

        for tier in tiers {
            // Serialize to JSON
            let json = serde_json::to_string(&tier);
            assert!(
                json.is_ok(),
                "Failed to serialize ContainmentTier::{tier:?}"
            );

            // Deserialize back
            let json_str = match json {
                Ok(s) => s,
                Err(_) => continue,
            };
            let deserialized: Result<ContainmentTier, _> = serde_json::from_str(&json_str);
            assert!(
                deserialized.is_ok(),
                "Failed to deserialize ContainmentTier from: {json_str}"
            );

            // Verify round-trip equality
            if let Ok(restored) = deserialized {
                assert_eq!(
                    restored, tier,
                    "Round-trip failed for ContainmentTier::{tier:?}"
                );
            }
        }
    }

    /// Test the capability query methods for each tier.
    #[test]
    fn test_tier_capabilities() {
        // FullContainment has all capabilities
        assert!(ContainmentTier::FullContainment.supports_atomic_freeze());
        assert!(ContainmentTier::FullContainment.is_escape_proof());
        assert!(!ContainmentTier::FullContainment.requires_pid_enumeration());

        // PartialContainment is escape-proof but requires enumeration
        assert!(!ContainmentTier::PartialContainment.supports_atomic_freeze());
        assert!(ContainmentTier::PartialContainment.is_escape_proof());
        assert!(ContainmentTier::PartialContainment.requires_pid_enumeration());

        // ProcessGroupOnly has minimal capabilities
        assert!(!ContainmentTier::ProcessGroupOnly.supports_atomic_freeze());
        assert!(!ContainmentTier::ProcessGroupOnly.is_escape_proof());
        assert!(ContainmentTier::ProcessGroupOnly.requires_pid_enumeration());
    }

    /// Test the Display implementation for ContainmentTier.
    #[test]
    fn test_tier_display() {
        assert_eq!(ContainmentTier::FullContainment.to_string(), "full");
        assert_eq!(ContainmentTier::PartialContainment.to_string(), "partial");
        assert_eq!(
            ContainmentTier::ProcessGroupOnly.to_string(),
            "process-group-only"
        );
    }

    /// Test that ContainmentTier implements Hash correctly.
    #[test]
    fn test_tier_hash() {
        use std::collections::HashSet;

        let mut set = HashSet::new();
        set.insert(ContainmentTier::FullContainment);
        set.insert(ContainmentTier::PartialContainment);
        set.insert(ContainmentTier::ProcessGroupOnly);

        assert_eq!(set.len(), 3);
        assert!(set.contains(&ContainmentTier::FullContainment));
        assert!(set.contains(&ContainmentTier::PartialContainment));
        assert!(set.contains(&ContainmentTier::ProcessGroupOnly));
    }
}
