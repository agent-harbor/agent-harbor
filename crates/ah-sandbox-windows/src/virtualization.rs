// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Virtualization configuration stubs for the Windows sandbox.
//!
//! Provides configuration types and toggles for container and VM support:
//! - `--containers` flag to enable brokered container support
//! - `--vm` flag to enable VM support with user-mode networking
//! - `--allow-hyperv` flag to enable Hyper-V acceleration for VMs
//!
//! Actual container and VM brokering requires external services that are not
//! yet available. This module provides the configuration types so the sandbox
//! can track the desired mode and apply appropriate blacklisting.

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Container runtime mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerMode {
    /// Containers are disabled (default).
    Disabled,
    /// Brokered container support enabled.
    Enabled,
}

/// VM mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmMode {
    /// VMs disabled (default).
    Disabled,
    /// VMs enabled with user-mode networking.
    UserNetworking,
    /// VMs enabled with Hyper-V acceleration.
    HyperV,
}

/// Virtualization configuration for the sandbox session.
///
/// Controls whether container and VM features are available inside the sandbox.
/// When features are disabled, their associated control paths (e.g., Docker
/// named pipes) are added to the blacklist.
#[derive(Debug, Clone)]
pub struct VirtualizationConfig {
    /// Container runtime mode.
    pub container_mode: ContainerMode,
    /// VM mode.
    pub vm_mode: VmMode,
}

impl Default for VirtualizationConfig {
    fn default() -> Self {
        Self {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::Disabled,
        }
    }
}

impl VirtualizationConfig {
    /// Create a new default virtualization configuration (all disabled).
    pub fn new() -> Self {
        Self::default()
    }

    /// Get paths that should be blacklisted based on the current configuration.
    ///
    /// When containers are disabled, Docker and Containerd named pipes are
    /// blacklisted to prevent the sandboxed process from accessing container
    /// runtimes.
    pub fn blacklisted_paths(&self) -> Vec<&'static str> {
        let mut paths = Vec::new();

        if self.container_mode == ContainerMode::Disabled {
            paths.push(r"\\.\pipe\docker_engine");
            paths.push(r"\\.\pipe\containerd-containerd");
        }

        paths
    }

    /// Check if containers are enabled.
    pub fn containers_enabled(&self) -> bool {
        self.container_mode == ContainerMode::Enabled
    }

    /// Check if VMs are enabled (in any mode).
    pub fn vms_enabled(&self) -> bool {
        self.vm_mode != VmMode::Disabled
    }

    /// Check if Hyper-V acceleration is enabled.
    pub fn hyperv_enabled(&self) -> bool {
        self.vm_mode == VmMode::HyperV
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = VirtualizationConfig::default();
        assert_eq!(config.container_mode, ContainerMode::Disabled);
        assert_eq!(config.vm_mode, VmMode::Disabled);
    }

    #[test]
    fn test_containers_disabled_blacklists_pipes() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::Disabled,
        };
        let paths = config.blacklisted_paths();
        assert!(
            paths.contains(&r"\\.\pipe\docker_engine"),
            "should blacklist Docker pipe when containers disabled"
        );
        assert!(
            paths.contains(&r"\\.\pipe\containerd-containerd"),
            "should blacklist Containerd pipe when containers disabled"
        );
    }

    #[test]
    fn test_containers_enabled_no_pipe_blacklist() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Enabled,
            vm_mode: VmMode::Disabled,
        };
        let paths = config.blacklisted_paths();
        assert!(
            !paths.contains(&r"\\.\pipe\docker_engine"),
            "should NOT blacklist Docker pipe when containers enabled"
        );
        assert!(
            !paths.contains(&r"\\.\pipe\containerd-containerd"),
            "should NOT blacklist Containerd pipe when containers enabled"
        );
    }

    #[test]
    fn test_vm_mode_disabled() {
        let config = VirtualizationConfig::new();
        assert!(!config.vms_enabled());
        assert!(!config.hyperv_enabled());
    }

    #[test]
    fn test_vm_mode_user_networking() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::UserNetworking,
        };
        assert!(config.vms_enabled());
        assert!(!config.hyperv_enabled());
    }

    #[test]
    fn test_vm_mode_hyperv() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::HyperV,
        };
        assert!(config.vms_enabled());
        assert!(config.hyperv_enabled());
    }

    #[test]
    fn test_containers_enabled_helper() {
        let mut config = VirtualizationConfig::new();
        assert!(!config.containers_enabled());

        config.container_mode = ContainerMode::Enabled;
        assert!(config.containers_enabled());
    }

    #[test]
    fn test_vm_modes_do_not_add_blacklist_paths() {
        // VM modes don't expose paths the same way containers do
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Enabled,
            vm_mode: VmMode::HyperV,
        };
        let paths = config.blacklisted_paths();
        assert!(
            paths.is_empty(),
            "should have no blacklisted paths when containers enabled"
        );
    }
}
