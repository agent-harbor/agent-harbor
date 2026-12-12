// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific process containment implementations.
//!
//! This module provides process containment using Linux-specific mechanisms:
//!
//! - [`cgroup`]: cgroup v2-based containment with atomic freeze/kill support
//! - [`pidfd`]: Race-free process signaling via pidfd syscalls (kernel 5.3+)
//! - [`session`]: the supervised session's containment controller (cgroup v2
//!   session cgroup, or a process group with pidfd-pinned identities), which
//!   confirms the exact tree gone before a replacement may start
//! - [`process_tree`]: Ending the process tree a session leaves behind
//!   (subreaper adoption, orphan reaping, deferred termination signals,
//!   `SIGTERM` → `SIGKILL` escalation)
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
//! | pidfd_send_signal          | 5.1            | Race-free signaling (with fd)    |
//! | cgroup.freeze              | 5.2            | Atomic freeze/thaw               |
//! | pidfd_open                 | 5.3            | Open pidfd for any process       |
//! | clone3 + CLONE_INTO_CGROUP | 5.7            | Race-free process spawning       |
//! | PIDFD_NONBLOCK             | 5.10           | Non-blocking pidfd operations    |
//! | cgroup.kill                | 5.14           | Atomic kill (vs. PID enumeration)|

pub mod cgroup;
pub mod delegation;
pub mod pidfd;
pub mod process_tree;
pub mod session;

// Re-export main types at the linux module level for convenience
pub use cgroup::{
    AdoptError, AdoptedCgroup, CgroupCapabilities, CgroupContainedProcess, CgroupContainer,
    CgroupContainerConfig, own_cgroup_dir, process_cgroup_dir,
};

pub use session::{
    AbsenceProof, RecordedCgroupRemoval, RecordedExecutionReading, RecordedRoot, RootTermination,
    SessionContainedProcess, SessionContainer, SessionContainmentKind, TreeRoot,
    read_recorded_execution, read_tree_root, recorded_cgroup_holds_processes,
    remove_recorded_cgroup_if_empty,
};

// Re-export pidfd types for convenience
pub use pidfd::{PidFd, PidFdError, kill_process, pidfd_available};
