// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network hang diagnosis module.
//!
//! This module provides cross-platform types and traits for diagnosing network-related
//! hangs in processes. It defines the core abstractions that platform-specific
//! implementations (Linux, macOS, Windows) will build upon.
//!
//! # Architecture
//!
//! The module is organized as follows:
//!
//! - [`types`]: Core enums for socket address families, protocols, and TCP states.
//! - [`socket_info`]: The [`SocketInfo`] struct representing a single socket.
//! - [`diagnostics`]: The [`NetworkDiagnostics`] struct aggregating socket information.
//! - [`traits`]: The [`NetworkClassifier`] trait for platform-specific implementations.
//! - [`classify`]: Classification helpers for detecting network-related hangs.
//! - [`error`]: The [`NetworkDiagError`] error type.
//!
//! # Usage
//!
//! ```ignore
//! use ah_hang_diag::network::{NetworkClassifier, NetworkDiagConfig, TcpState};
//!
//! fn check_network_hang(classifier: &impl NetworkClassifier, pid: u32) {
//!     let diagnostics = classifier.diagnose(pid).unwrap();
//!
//!     for socket in &diagnostics.sockets {
//!         if socket.looks_stuck() {
//!             println!("Socket appears stuck: {:?}", socket);
//!         }
//!     }
//! }
//! ```
//!
//! # Diagnostic Levels
//!
//! Network diagnosis typically occurs at L3 (10 second budget) because:
//! - Socket enumeration can be time-consuming for processes with many connections
//! - We may need to retry connections or wait for state changes
//! - Network issues often require observing behavior over time
//!
//! # Platform Support
//!
//! This module provides the cross-platform core. Platform-specific implementations:
//! - **Linux**: Uses `/proc/[pid]/fd` and `/proc/net/*` (M18)
//! - **macOS**: Uses `libproc` (`proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`) (M20)
//! - **Windows**: Uses Windows TCP tables (M19)

#![deny(clippy::unwrap_used, clippy::expect_used)]

// Make the classify module public so its functions can be used
pub mod classify;

mod diagnostics;
mod error;
mod socket_info;
mod traits;
mod types;

// Platform-specific implementations
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;

// Re-export all public types
pub use classify::{ClassificationHelpers, TcpStateClassification};
pub use diagnostics::NetworkDiagnostics;
pub use error::NetworkDiagError;
pub use socket_info::SocketInfo;
pub use traits::{NetworkClassifier, NetworkClassifierExt, NetworkDiagConfig};
pub use types::{AddressFamily, Protocol, TcpState};

// Platform-specific re-exports
#[cfg(target_os = "linux")]
pub use linux::LinuxNetworkClassifier;
#[cfg(target_os = "macos")]
pub use macos::MacosNetworkClassifier;

#[cfg(test)]
mod tests;
