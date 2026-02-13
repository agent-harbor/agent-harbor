// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific process containment implementations.
//!
//! This module provides process containment using Linux-specific mechanisms:
//!
//! - [`cgroup`]: cgroup v2-based containment with atomic freeze/kill support
//!
//! # Usage
//!
//! ```ignore
//! use ah_proc_contain::linux::CgroupContainer;
//! use ah_proc_contain::ProcessContainer;
//! use std::process::Command;
//!
//! // Create a container factory
//! let container = CgroupContainer::new_with_detection()?;
//!
//! // Check containment tier
//! println!("Tier: {:?}", container.tier());
//!
//! // Spawn processes
//! let mut cmd = Command::new("/bin/my_process");
//! let contained = container.spawn(&cmd)?;
//! ```
//!
//! # Containment Tiers
//!
//! The containment tier depends on available kernel features:
//!
//! | Tier              | Requirements                                      |
//! | ----------------- | ------------------------------------------------- |
//! | FullContainment   | cgroup v2 + writable + cgroup.freeze (kernel 5.2+) |
//! | PartialContainment | cgroup v2 + writable (kernel 4.5+)               |
//! | ProcessGroupOnly  | Fallback when cgroups not available              |
//!
//! # Kernel Feature Matrix
//!
//! | Feature                    | Minimum Kernel | Benefit                          |
//! | -------------------------- | -------------- | -------------------------------- |
//! | cgroup v2 basic            | 4.5            | Escape-proof containment         |
//! | cgroup.freeze              | 5.2            | Atomic freeze/thaw               |
//! | clone3 + CLONE_INTO_CGROUP | 5.7            | Race-free process spawning       |
//! | cgroup.kill                | 5.14           | Atomic kill (vs. PID enumeration)|

pub mod cgroup;

// Re-export main types at the linux module level for convenience
pub use cgroup::{
    CgroupCapabilities, CgroupContainedProcess, CgroupContainer, CgroupContainerConfig,
};
