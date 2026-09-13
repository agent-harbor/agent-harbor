// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability detection for AgentHarborFS transport backends.
//!
//! Both interpose and FUSE transport modes support all standard filesystem
//! operations. The only capability that varies is `Ioctl`, which is not
//! supported by FUSE-T on macOS.

/// Capabilities that may vary between AgentHarborFS transport backends.
///
/// Use `AgentHarborFsMode::supports(capability)` to check if a specific capability
/// is available in the current mode before using capability-dependent features.
///
/// Currently, the only capability that varies between modes is `Ioctl`:
/// - Interpose mode: Always supported (native syscalls)
/// - FUSE mode with macFUSE: Supported
/// - FUSE mode with FUSE-T: Not supported (FUSE-T limitation)
/// - FUSE mode on Linux: Always supported (libfuse)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// ioctl support for control operations.
    ///
    /// This is the only capability that varies between transport modes:
    /// - Interpose mode: Always supported (native syscalls)
    /// - FUSE mode with macFUSE: Supported
    /// - FUSE mode with FUSE-T: Not supported (FUSE-T limitation)
    /// - FUSE mode on Linux: Always supported (libfuse)
    Ioctl,
}

impl Capability {
    /// Returns a human-readable description of this capability.
    pub fn description(&self) -> &'static str {
        match self {
            Capability::Ioctl => "ioctl system calls for control operations",
        }
    }
}
