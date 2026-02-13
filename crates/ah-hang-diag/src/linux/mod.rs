// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific blocked process classification.
//!
//! This module provides the `LinuxClassifier` implementation of the `Classifier`
//! trait for Linux systems. It uses the `/proc` filesystem to inspect processes
//! and determine why they are blocked or unresponsive.
//!
//! # Architecture
//!
//! The classification system is organized into diagnostic levels:
//!
//! - **L0 (Quick)**: Fast classification within 200ms using readily available
//!   information (syscall number, wchan, FD types). See [`l0_quick`].
//! - **L1 (Detailed)**: More thorough analysis within 1 second including
//!   per-thread inspection and FD correlation. See [`l1_wait`].
//!
//! # Modules
//!
//! - [`classifier`]: The main `LinuxClassifier` struct implementing `Classifier`
//! - [`l0_quick`]: L0-level quick classification logic
//! - [`l1_wait`]: L1-level detailed wait analysis
//! - [`syscall_map`]: Syscall number to category mapping
//! - [`wchan_map`]: Wait channel name to category mapping
//!
//! # Example
//!
//! ```ignore
//! use ah_hang_diag::{Classifier, LinuxClassifier};
//!
//! let classifier = LinuxClassifier::new();
//!
//! // Quick classification (200ms budget)
//! let quick = classifier.classify_quick(1234)?;
//! if quick.is_high_confidence() {
//!     println!("Quick: {}", quick.summary());
//! } else {
//!     // Need more detailed analysis
//!     let detailed = classifier.classify_detailed(1234)?;
//!     println!("Detailed: {}", detailed.summary());
//! }
//! ```
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Linux syscall tables: <https://github.com/torvalds/linux/blob/master/arch/x86/entry/syscalls/syscall_64.tbl>

pub mod classifier;
pub mod l0_quick;
pub mod l1_wait;
pub mod syscall_map;
pub mod wchan_map;

pub use classifier::LinuxClassifier;

#[cfg(test)]
mod tests;
