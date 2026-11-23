// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS mode implementations.
//!
//! This module contains implementations of the `AgentHarborFsMode` trait for different
//! transport backends:
//!
//! - `InterposeMode`: DYLD_INSERT_LIBRARIES injection on macOS
//! - `FuseMode`: FUSE filesystem mount
//! - `FSKitMode`: Apple FSKit filesystem (macOS 15.4+)
//! - `WinFspMode`: WinFSP filesystem on Windows
//!
//! # Platform Support
//!
//! - **macOS**: Interpose, FUSE, and FSKit modes are supported
//! - **Linux**: Interpose and FUSE modes are supported
//! - **Windows**: WinFSP and Interpose modes are supported

mod binary_paths;
mod fskit;
pub mod fskit_enablement;
mod fuse;
mod interpose;
mod winfsp;

pub use fskit::FSKIT_INMEMORY_BACKSTORE_MARKER;
pub use fskit::FSKitMode;
pub use fskit::enable_fskit_extension;
pub use fskit::fskit_unavailable_reason;
pub use fskit::is_fskit_extension_active;
pub use fskit::is_macos_15_4_or_later;
pub use fskit::supports_fskit;
pub use fuse::FuseMode;
pub use interpose::InterposeMode;
pub use winfsp::WinFspMode;

// Re-export utility functions for Unix interpose mode (macOS and Linux)
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use interpose::{find_daemon_path, find_shim_path};

// Re-export utility functions for Windows interpose mode
#[cfg(target_os = "windows")]
pub use interpose::{find_daemon_path, find_dll_path};

// Re-export FUSE host path finder for tests
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use fuse::find_fuse_host_path;

// Re-export WinFSP host path finder for tests
#[cfg(target_os = "windows")]
pub use winfsp::find_winfsp_host_path;
