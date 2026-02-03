// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSKitMode - Apple FSKit filesystem backend for AgentFS.
//!
//! This mode uses Apple's FSKit framework (macOS 15.4+) to mount a user-space
//! filesystem. Unlike FUSE, FSKit is a native Apple framework that doesn't
//! require kernel extensions.
//!
//! # How It Works
//!
//! 1. Check that the AgentFS FSKit extension is installed and activated
//! 2. Create a backing disk image using hdiutil
//! 3. Attach the image as a raw device
//! 4. Mount using `mount -F -t AgentHarborFS <device> <mount_point>`
//! 5. Applications access files normally through the mount point
//!
//! # Requirements
//!
//! - macOS 15.4+ (Sequoia)
//! - AgentFS FSKit extension installed (in /Applications/AgentHarbor.app)
//! - Extension activated via System Settings
//! - Developer mode enabled for development: `sudo systemextensionsctl developer on`
//!
//! # Platform Support
//!
//! FSKit is macOS-only. On other platforms, use FUSE or Interpose modes.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentFsError;
use crate::mode::AgentFsMode;
use crate::output::{CommandOutput, SetupResult};

// FSKit is only available on macOS 15.4+ (Sequoia)
#[cfg(target_os = "macos")]
mod fskit_impl {
    use super::*;

    /// FSKit-based AgentFS mode for macOS 15.4+.
    ///
    /// Manages the full mount lifecycle:
    /// 1. Extension validation (via pluginkit)
    /// 2. Backing disk image creation (via hdiutil)
    /// 3. Device attachment
    /// 4. FSKit mount (via `mount -F`)
    /// 5. Cleanup (reverse order)
    pub struct FSKitMode {
        // Will be populated in M1 with mount state
    }

    impl FSKitMode {
        /// Creates a new FSKitMode instance.
        pub fn new() -> Self {
            Self {}
        }
    }

    impl Default for FSKitMode {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait]
    impl AgentFsMode for FSKitMode {
        fn name(&self) -> &'static str {
            "fskit"
        }

        async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
            Err(AgentFsError::InvalidConfig(
                "FSKit mode not yet implemented (M1 pending)".to_string(),
            ))
        }

        async fn execute_command(
            &self,
            _command: &str,
            _args: &[&str],
            _working_dir: &Path,
        ) -> Result<CommandOutput, AgentFsError> {
            Err(AgentFsError::CommandFailed(
                "FSKit mode not yet implemented (M1 pending)".to_string(),
            ))
        }

        async fn teardown(&self) -> Result<(), AgentFsError> {
            // Teardown is idempotent - nothing to clean up yet
            Ok(())
        }

        fn supports(&self, capability: Capability) -> bool {
            match capability {
                // FSKit supports ioctl-like operations through its native XPC protocol,
                // but we don't use traditional ioctl. For now, report false since
                // the FSKit control plane uses a different mechanism.
                Capability::Ioctl => false,
            }
        }
    }
}

// On non-macOS, provide a stub that always fails
#[cfg(not(target_os = "macos"))]
mod fskit_impl {
    use super::*;

    /// Stub FSKitMode for non-macOS platforms.
    ///
    /// FSKit is only available on macOS 15.4+. This stub always returns
    /// errors when used, but allows the code to compile on all platforms.
    pub struct FSKitMode;

    impl FSKitMode {
        /// Creates a new FSKitMode instance (stub on unsupported platforms).
        pub fn new() -> Self {
            Self
        }
    }

    impl Default for FSKitMode {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait]
    impl AgentFsMode for FSKitMode {
        fn name(&self) -> &'static str {
            "fskit"
        }

        async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
            Err(AgentFsError::InvalidConfig(
                "FSKit mode is only available on macOS 15.4+".to_string(),
            ))
        }

        async fn execute_command(
            &self,
            _command: &str,
            _args: &[&str],
            _working_dir: &Path,
        ) -> Result<CommandOutput, AgentFsError> {
            Err(AgentFsError::CommandFailed(
                "FSKit mode is only available on macOS 15.4+".to_string(),
            ))
        }

        async fn teardown(&self) -> Result<(), AgentFsError> {
            Ok(())
        }

        fn supports(&self, _capability: Capability) -> bool {
            false
        }
    }
}

pub use fskit_impl::FSKitMode;

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that FSKitMode returns the correct mode name "fskit".
    #[test]
    fn test_fskit_mode_name() {
        let mode = FSKitMode::new();
        assert_eq!(mode.name(), "fskit");
    }

    /// Verifies that FSKitMode reports no ioctl support.
    ///
    /// FSKit uses a different control plane mechanism (XPC) rather than
    /// traditional ioctl, so this capability is reported as unsupported.
    #[test]
    fn test_fskit_mode_no_ioctl_support() {
        let mode = FSKitMode::new();
        assert!(
            !mode.supports(Capability::Ioctl),
            "FSKitMode should not report ioctl support"
        );
    }

    /// Verifies that teardown succeeds even without prior setup (idempotent).
    #[tokio::test]
    async fn test_fskit_mode_teardown_without_setup() {
        let mode = FSKitMode::new();
        let result = mode.teardown().await;
        assert!(
            result.is_ok(),
            "Teardown without prior setup should succeed"
        );
    }

    /// Verifies that setup returns a proper error since FSKit is not yet implemented.
    #[tokio::test]
    async fn test_fskit_mode_setup_returns_error() {
        let mode = FSKitMode::new();
        let config = ModeConfig::default();
        let result = mode.setup(&config).await;
        assert!(
            result.is_err(),
            "Setup should return an error for unimplemented FSKit mode"
        );
    }

    /// Verifies that execute_command returns a proper error since FSKit is not yet implemented.
    #[tokio::test]
    async fn test_fskit_mode_execute_returns_error() {
        let mode = FSKitMode::new();
        let result = mode.execute_command("ls", &["-la"], Path::new("/tmp")).await;
        assert!(
            result.is_err(),
            "execute_command should return an error for unimplemented FSKit mode"
        );
    }
}
