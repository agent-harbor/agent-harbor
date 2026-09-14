// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transport selection for AgentHarborFS.
//!
//! This module provides the `Transport` enum and helper functions for selecting
//! the appropriate AgentHarborFS transport backend based on environment variables
//! and platform defaults.

use tracing::info;

/// Environment variable for transport selection.
pub const ENV_TRANSPORT: &str = "AGENTHARBORFS_TRANSPORT";

/// Requested AgentHarborFS transport backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    /// Interpose mode - uses DYLD_INSERT_LIBRARIES (macOS) or LD_PRELOAD (Linux).
    ///
    /// This mode intercepts filesystem syscalls at the library level and
    /// redirects them to the AgentHarborFS daemon via a Unix socket.
    Interpose,

    /// FUSE mode - mounts a user-space filesystem.
    ///
    /// This mode uses FUSE (Filesystem in Userspace) to provide the AgentHarborFS
    /// filesystem as a regular mount point. On macOS, requires macFUSE or FUSE-T.
    Fuse,

    /// FSKit mode - Apple's native user-space filesystem framework.
    ///
    /// Available on macOS 15.4+ (Sequoia). Uses the FSKit framework to mount
    /// a user-space filesystem without requiring kernel extensions or FUSE.
    /// The AgentHarborFS FSKit extension must be installed and activated.
    FSKit,

    /// WinFSP mode - Windows File System Proxy.
    ///
    /// Uses WinFSP to mount a user-space filesystem as a drive letter on Windows.
    /// The `agentharborfs-winfsp-host.exe` binary must be built.
    WinFsp,
}

impl Transport {
    /// Returns a human-readable name for this transport.
    pub fn name(&self) -> &'static str {
        match self {
            Transport::Interpose => "interpose",
            Transport::Fuse => "fuse",
            Transport::FSKit => "fskit",
            Transport::WinFsp => "winfsp",
        }
    }
}

/// Returns the requested transport from the environment, falling back to platform default.
///
/// Reads the `AGENTHARBORFS_TRANSPORT` environment variable and parses it as a transport type.
/// Valid values are "interpose", "fuse", or "fskit" (case-insensitive). If the variable
/// is not set, falls back to the platform default:
///
/// - Linux: FUSE (default; interpose is available via `AGENTHARBORFS_TRANSPORT=interpose`)
/// - macOS 15.4+ with FSKit extension: FSKit (native Apple framework)
/// - macOS (other): Interpose (native syscall interception)
pub fn requested_transport() -> Transport {
    match std::env::var(ENV_TRANSPORT) {
        Ok(value) => {
            let lower = value.to_lowercase();
            match lower.as_str() {
                "fuse" => Transport::Fuse,
                "interpose" => Transport::Interpose,
                "fskit" => Transport::FSKit,
                "winfsp" => Transport::WinFsp,
                other => {
                    info!(
                        requested = other,
                        "unknown AGENTHARBORFS_TRANSPORT value, defaulting to platform"
                    );
                    default_transport_for_platform()
                }
            }
        }
        Err(_) => default_transport_for_platform(),
    }
}

/// Returns the default transport for the current platform.
///
/// - Linux: FUSE (default; interpose is selectable via env var or CLI flag)
/// - macOS 15.4+ with FSKit extension: FSKit (native Apple framework, no kernel extensions)
/// - macOS (other): Interpose (uses DYLD_INSERT_LIBRARIES)
fn default_transport_for_platform() -> Transport {
    #[cfg(target_os = "linux")]
    {
        Transport::Fuse
    }
    #[cfg(target_os = "macos")]
    {
        if crate::modes::supports_fskit() {
            info!("FSKit available: using FSKit as default transport");
            Transport::FSKit
        } else {
            Transport::Interpose
        }
    }
    #[cfg(target_os = "windows")]
    {
        Transport::WinFsp
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Transport::Interpose
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that each Transport variant returns the correct human-readable name.
    #[test]
    fn test_transport_names() {
        assert_eq!(Transport::Interpose.name(), "interpose");
        assert_eq!(Transport::Fuse.name(), "fuse");
        assert_eq!(Transport::FSKit.name(), "fskit");
        assert_eq!(Transport::WinFsp.name(), "winfsp");
    }

    /// Verifies that default_transport_for_platform returns a valid transport.
    #[test]
    fn test_default_transport_for_platform() {
        let transport = default_transport_for_platform();
        // On any platform, should return a valid transport without panicking
        let _ = transport.name();

        #[cfg(target_os = "linux")]
        assert_eq!(transport, Transport::Fuse);

        // On macOS, it depends on FSKit availability. Just verify it doesn't panic.
        #[cfg(target_os = "macos")]
        {
            assert!(
                transport == Transport::Interpose || transport == Transport::FSKit,
                "macOS default should be Interpose or FSKit"
            );
        }

        #[cfg(target_os = "windows")]
        assert_eq!(transport, Transport::WinFsp);
    }

    /// Verifies that Transport variants implement PartialEq correctly.
    #[test]
    fn test_transport_equality() {
        assert_eq!(Transport::Interpose, Transport::Interpose);
        assert_eq!(Transport::Fuse, Transport::Fuse);
        assert_eq!(Transport::FSKit, Transport::FSKit);
        assert_eq!(Transport::WinFsp, Transport::WinFsp);
        assert_ne!(Transport::Interpose, Transport::Fuse);
        assert_ne!(Transport::Interpose, Transport::FSKit);
        assert_ne!(Transport::Fuse, Transport::FSKit);
        assert_ne!(Transport::Fuse, Transport::WinFsp);
    }
}
