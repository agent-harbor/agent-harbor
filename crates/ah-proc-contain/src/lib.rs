// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process containment traits and types for the anti-halting system.
//!
//! This crate provides platform-agnostic abstractions for containing and
//! managing groups of processes. It is designed to support the anti-halting
//! detection and termination system, which needs to reliably track and
//! terminate agent processes that become stuck or unresponsive.
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`tier`]: The [`ContainmentTier`] enum indicating the level of containment
//!   capability available on the current system.
//! - [`id`]: The [`ContainerId`] opaque identifier for process containers.
//! - [`error`]: Error types ([`ContainError`]) for containment operations.
//! - [`timeout`]: The [`Deadline`] type for timeout-bounded operations.
//! - [`traits`]: The [`ProcessContainer`] and [`ContainedProcess`] traits
//!   defining the containment interface.
//!
//! # Containment Tiers
//!
//! Different systems provide different levels of containment capability:
//!
//! - **Full Containment**: Atomic operations on all contained processes,
//!   no escape possible. Available with Linux cgroup v2 or unrestricted
//!   Windows Job Objects.
//!
//! - **Partial Containment**: Must enumerate PIDs for operations, possible
//!   race conditions with `fork()`. Available in nested containers or when
//!   some controllers are unavailable.
//!
//! - **Process Group Only**: Processes can escape via `setsid()`. Used as
//!   a fallback when cgroups/Job Objects are unavailable.
//!
//! # Usage
//!
//! This crate defines traits and types only. Platform-specific implementations
//! will be provided in separate modules or crates that implement the
//! [`ProcessContainer`] trait.
//!
//! ```
//! use ah_proc_contain::{ContainmentTier, ContainerId, Deadline};
//! use std::time::Duration;
//!
//! // Check containment capabilities
//! let tier = ContainmentTier::FullContainment;
//! if tier.supports_atomic_freeze() {
//!     println!("Atomic freeze is available");
//! }
//!
//! // Create a container identifier
//! let id = ContainerId::new("/sys/fs/cgroup/agent-harbor/session-42");
//! println!("Container: {id}");
//!
//! // Create a deadline for timeout-bounded operations
//! let deadline = Deadline::from_duration(Duration::from_secs(30));
//! while !deadline.is_expired() {
//!     // Perform work with timeout checking
//!     break;
//! }
//! ```
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.
//!
//! # Related Crates
//!
//! - `ah-proc-inspect`: Process inspection traits (M0 dependency)
//! - Future platform-specific implementation crates

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod error;
pub mod id;
pub mod tier;
pub mod timeout;
pub mod traits;

// Platform-specific implementations
#[cfg(target_os = "linux")]
pub mod linux;

// Re-export Linux cgroup container for convenience
#[cfg(target_os = "linux")]
pub use linux::CgroupContainer;

// Re-export commonly used types for convenience
pub use error::ContainError;
pub use id::ContainerId;
pub use tier::ContainmentTier;
pub use timeout::Deadline;
pub use traits::{ContainedProcess, ProcessContainer};

#[cfg(test)]
mod tests {
    use super::*;

    /// Integration test verifying all public types are accessible and work together.
    #[test]
    fn test_public_api_integration() {
        // Test ContainmentTier
        let tier = ContainmentTier::FullContainment;
        assert!(tier.supports_atomic_freeze());
        assert!(tier.is_escape_proof());

        // Test ContainerId
        let id = ContainerId::new("test-container");
        assert_eq!(id.as_str(), "test-container");

        // Test Deadline
        let deadline = Deadline::from_duration(std::time::Duration::from_secs(1));
        assert!(!deadline.is_expired());

        // Test ContainError
        let error = ContainError::Timeout;
        assert!(error.is_retryable());
    }
}
