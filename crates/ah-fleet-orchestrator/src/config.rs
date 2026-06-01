// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for fleet orchestration.
//!
//! This module provides TOML-friendly configuration types for defining VM fleets,
//! including per-VM SSH details, operating systems, tags, workspace paths, and
//! build profile overrides.
//!
//! # Configuration Example
//!
//! ```toml
//! [fleet]
//! name = "dev-fleet"
//! concurrency = 3
//! connect_timeout_secs = 30
//!
//! [[vms]]
//! name = "linux-vm"
//! hostname = "192.168.8.75"
//! username = "zahary"
//! os = "linux"
//! tags = ["primary"]
//! workspace = "~/workspace"
//!
//! [[vms]]
//! name = "macos-vm"
//! hostname = "10.211.55.5"
//! username = "zahary"
//! os = "darwin"
//! tags = ["secondary"]
//! workspace = "~/workspace"
//! ```
//!
//! # References
//!
//! - SSH configuration: <https://man.openbsd.org/ssh_config.5>
//! - TOML specification: <https://toml.io/en/>

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::{OperatingSystem, Tag};
use ah_remote_exec::AuthMethod;
use serde::{Deserialize, Serialize};

use crate::error::{OrchestratorError, Result};

/// Default concurrency limit (run all VMs in parallel).
pub const DEFAULT_CONCURRENCY: usize = 0; // 0 means unlimited

/// Default SSH connection timeout in seconds.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 30;

/// Default provisioning timeout per VM in seconds.
pub const DEFAULT_PROVISION_TIMEOUT_SECS: u64 = 600;

/// Default sync timeout in seconds.
pub const DEFAULT_SYNC_TIMEOUT_SECS: u64 = 120;

/// Default build timeout per VM in seconds.
pub const DEFAULT_BUILD_TIMEOUT_SECS: u64 = 600;

/// Top-level fleet configuration.
///
/// This is the root configuration structure parsed from a TOML file.
/// It contains fleet-level settings and a list of VM configurations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FleetConfig {
    /// Fleet settings section.
    pub fleet: FleetSettings,

    /// List of VM configurations.
    #[serde(default)]
    pub vms: Vec<VmConfig>,

    /// Optional build settings.
    #[serde(default)]
    pub build: Option<BuildSettings>,

    /// Optional sync settings.
    #[serde(default)]
    pub sync: Option<SyncSettings>,
}

/// Fleet-level settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FleetSettings {
    /// Name of the fleet for identification and logging.
    pub name: String,

    /// Maximum number of VMs to process in parallel.
    ///
    /// 0 means unlimited (process all VMs simultaneously).
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,

    /// SSH connection timeout in seconds.
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: u64,

    /// Provisioning timeout per VM in seconds.
    #[serde(default = "default_provision_timeout_secs")]
    pub provision_timeout_secs: u64,

    /// Sync timeout in seconds.
    #[serde(default = "default_sync_timeout_secs")]
    pub sync_timeout_secs: u64,

    /// Build timeout per VM in seconds.
    #[serde(default = "default_build_timeout_secs")]
    pub build_timeout_secs: u64,

    /// SSH public key for provisioning (if running provisioning stage).
    #[serde(default)]
    pub ssh_public_key: Option<String>,
}

fn default_concurrency() -> usize {
    DEFAULT_CONCURRENCY
}

fn default_connect_timeout_secs() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_SECS
}

fn default_provision_timeout_secs() -> u64 {
    DEFAULT_PROVISION_TIMEOUT_SECS
}

fn default_sync_timeout_secs() -> u64 {
    DEFAULT_SYNC_TIMEOUT_SECS
}

fn default_build_timeout_secs() -> u64 {
    DEFAULT_BUILD_TIMEOUT_SECS
}

impl FleetSettings {
    /// Get the connection timeout as a Duration.
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs)
    }

    /// Get the provision timeout as a Duration.
    pub fn provision_timeout(&self) -> Duration {
        Duration::from_secs(self.provision_timeout_secs)
    }

    /// Get the sync timeout as a Duration.
    pub fn sync_timeout(&self) -> Duration {
        Duration::from_secs(self.sync_timeout_secs)
    }

    /// Get the build timeout as a Duration.
    pub fn build_timeout(&self) -> Duration {
        Duration::from_secs(self.build_timeout_secs)
    }

    /// Get the effective concurrency limit.
    ///
    /// Returns `None` if unlimited, `Some(n)` otherwise.
    pub fn effective_concurrency(&self, vm_count: usize) -> usize {
        if self.concurrency == 0 {
            vm_count
        } else {
            self.concurrency.min(vm_count)
        }
    }
}

/// Role of a VM in the fleet under the M27 leader/followers model.
///
/// Per `blocksense/agent-harbor/main/specs/Public/Multi-OS-Testing.md`:
///
/// - The **leader** is the primary executor — it owns FsSnapshots and
///   initiates `sync-fence` / `run-everywhere`. Exactly one VM in a
///   fleet should be marked `Leader`.
/// - **Follower** VMs receive synced state and execute commands
///   dispatched by the leader.
///
/// When no VM is explicitly marked Leader, callers can use
/// [`FleetConfig::leader`] / [`FleetConfig::followers`] which fall back
/// to the first VM as the implicit leader (matches the historical
/// "treat all hosts uniformly" behaviour while still surfacing a
/// distinguished primary).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VmRole {
    /// Primary executor: owns FsSnapshots, initiates sync-fence.
    Leader,
    /// Secondary executor: receives synced state, runs dispatched commands.
    #[default]
    Follower,
}

/// Configuration for a single VM in the fleet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct VmConfig {
    /// Unique name for this VM (used in logs and results).
    pub name: String,

    /// SSH hostname or IP address.
    pub hostname: String,

    /// SSH username.
    pub username: String,

    /// SSH port (defaults to 22).
    #[serde(default = "default_ssh_port")]
    pub port: u16,

    /// Operating system of the VM.
    pub os: OperatingSystem,

    /// Authentication method for SSH.
    ///
    /// If not specified, uses SSH agent authentication.
    #[serde(default)]
    pub auth: Option<AuthMethod>,

    /// Tags for this VM (used for filtering and selection).
    #[serde(default)]
    pub tags: Vec<String>,

    /// Remote workspace path where code is synced.
    pub workspace: String,

    /// Optional build profile overrides for this VM.
    #[serde(default)]
    pub build_overrides: Option<BuildOverrides>,

    /// Role this VM plays in the M27 leader/followers model.
    ///
    /// Defaults to `Follower`. Exactly one VM in a fleet should be
    /// `Leader`; when zero VMs are marked Leader, [`FleetConfig::leader`]
    /// falls back to the first VM. The fleet config validator warns (but
    /// does not error) if more than one VM is marked Leader.
    #[serde(default)]
    pub role: VmRole,
}

fn default_ssh_port() -> u16 {
    22
}

impl VmConfig {
    /// Create a new VM configuration with minimal settings.
    pub fn new(
        name: impl Into<String>,
        hostname: impl Into<String>,
        username: impl Into<String>,
        os: OperatingSystem,
        workspace: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            hostname: hostname.into(),
            username: username.into(),
            port: 22,
            os,
            auth: None,
            tags: Vec::new(),
            workspace: workspace.into(),
            build_overrides: None,
            role: VmRole::default(),
        }
    }

    /// Set the VM role explicitly (Leader / Follower).
    pub fn with_role(mut self, role: VmRole) -> Self {
        self.role = role;
        self
    }

    /// Returns true if this VM is the fleet leader.
    pub fn is_leader(&self) -> bool {
        self.role == VmRole::Leader
    }

    /// Set the SSH port.
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Set the authentication method.
    pub fn with_auth(mut self, auth: AuthMethod) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Add a tag.
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// Set tags.
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    /// Set build overrides.
    pub fn with_build_overrides(mut self, overrides: BuildOverrides) -> Self {
        self.build_overrides = Some(overrides);
        self
    }

    /// Get the effective authentication method.
    ///
    /// Returns the configured auth method, or SSH agent if not specified.
    pub fn effective_auth(&self) -> AuthMethod {
        self.auth.clone().unwrap_or(AuthMethod::Agent)
    }

    /// Get the SSH connection string (user@host).
    pub fn connection_string(&self) -> String {
        format!("{}@{}", self.username, self.hostname)
    }

    /// Convert string tags to domain Tag type.
    pub fn domain_tags(&self) -> Vec<Tag> {
        self.tags
            .iter()
            .map(|t| Tag {
                key: "tag".to_string(),
                value: t.clone(),
            })
            .collect()
    }

    /// Check if this VM has a specific tag.
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }
}

/// Build profile overrides for a specific VM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct BuildOverrides {
    /// Override build command.
    #[serde(default)]
    pub build_command: Option<String>,

    /// Override test command.
    #[serde(default)]
    pub test_command: Option<String>,

    /// Additional environment variables.
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// Build settings for the fleet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct BuildSettings {
    /// Project name for build logs.
    #[serde(default)]
    pub project_name: Option<String>,

    /// Directory for build logs.
    #[serde(default)]
    pub log_dir: Option<PathBuf>,

    /// Global environment variables for all builds.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Whether to skip Mutagen flush before build.
    #[serde(default)]
    pub skip_flush: bool,
}

/// Sync settings for Mutagen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SyncSettings {
    /// Local path to sync from.
    #[serde(default)]
    pub local_path: Option<PathBuf>,

    /// Sync mode (e.g., "two-way-resolved").
    #[serde(default)]
    pub sync_mode: Option<String>,

    /// Additional ignore patterns.
    #[serde(default)]
    pub extra_ignores: Vec<String>,
}

impl FleetConfig {
    /// Load configuration from a TOML file.
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| OrchestratorError::config_load_failed(path, e.to_string()))?;

        Self::from_str(&content, path)
    }

    /// Parse configuration from a TOML string.
    pub fn from_str(content: &str, path: &Path) -> Result<Self> {
        let config: Self = toml::from_str(content)
            .map_err(|e| OrchestratorError::config_load_failed(path, e.to_string()))?;

        config.validate()?;
        Ok(config)
    }

    /// Validate the configuration.
    pub fn validate(&self) -> Result<()> {
        if self.vms.is_empty() {
            return Err(OrchestratorError::EmptyFleet);
        }

        // Check for duplicate VM names
        let mut names = std::collections::HashSet::new();
        for vm in &self.vms {
            if !names.insert(&vm.name) {
                return Err(OrchestratorError::config_validation_failed(format!(
                    "Duplicate VM name: {}",
                    vm.name
                )));
            }

            // Validate VM name is not empty
            if vm.name.trim().is_empty() {
                return Err(OrchestratorError::config_validation_failed(
                    "VM name cannot be empty",
                ));
            }

            // Validate hostname is not empty
            if vm.hostname.trim().is_empty() {
                return Err(OrchestratorError::config_validation_failed(format!(
                    "VM '{}' has empty hostname",
                    vm.name
                )));
            }

            // Validate username is not empty
            if vm.username.trim().is_empty() {
                return Err(OrchestratorError::config_validation_failed(format!(
                    "VM '{}' has empty username",
                    vm.name
                )));
            }

            // Validate workspace is not empty
            if vm.workspace.trim().is_empty() {
                return Err(OrchestratorError::config_validation_failed(format!(
                    "VM '{}' has empty workspace path",
                    vm.name
                )));
            }
        }

        Ok(())
    }

    /// Get VMs filtered by tags.
    ///
    /// If `tags` is empty, returns all VMs.
    pub fn vms_with_tags(&self, tags: &[String]) -> Vec<&VmConfig> {
        if tags.is_empty() {
            return self.vms.iter().collect();
        }

        self.vms.iter().filter(|vm| tags.iter().any(|t| vm.has_tag(t))).collect()
    }

    /// Get VMs filtered by operating system.
    pub fn vms_with_os(&self, os: OperatingSystem) -> Vec<&VmConfig> {
        self.vms.iter().filter(|vm| vm.os == os).collect()
    }

    /// Get a VM by name.
    pub fn vm_by_name(&self, name: &str) -> Option<&VmConfig> {
        self.vms.iter().find(|vm| vm.name == name)
    }

    /// Get the fleet leader (per M27 leader/followers model).
    ///
    /// Returns the first VM whose `role` is `Leader`. If no VM is
    /// explicitly marked Leader, falls back to the first VM in the fleet
    /// (matching the historical "treat all hosts uniformly" semantics
    /// while still surfacing a distinguished primary for downstream
    /// consumers like `sync-fence`).
    ///
    /// Returns `None` only if the fleet is empty.
    pub fn leader(&self) -> Option<&VmConfig> {
        self.vms.iter().find(|vm| vm.is_leader()).or_else(|| self.vms.first())
    }

    /// Get the follower VMs (per M27 leader/followers model).
    ///
    /// Returns every VM except the one returned by [`Self::leader`].
    pub fn followers(&self) -> Vec<&VmConfig> {
        let leader_name = self.leader().map(|l| l.name.as_str());
        self.vms
            .iter()
            .filter(|vm| leader_name.is_none_or(|n| vm.name != n))
            .collect()
    }

    /// Returns true if any VM in the fleet is explicitly marked Leader.
    pub fn has_explicit_leader(&self) -> bool {
        self.vms.iter().any(|vm| vm.is_leader())
    }

    /// Returns the number of VMs explicitly marked Leader.
    pub fn explicit_leader_count(&self) -> usize {
        self.vms.iter().filter(|vm| vm.is_leader()).count()
    }
}

impl Default for FleetSettings {
    fn default() -> Self {
        Self {
            name: "fleet".to_string(),
            concurrency: DEFAULT_CONCURRENCY,
            connect_timeout_secs: DEFAULT_CONNECT_TIMEOUT_SECS,
            provision_timeout_secs: DEFAULT_PROVISION_TIMEOUT_SECS,
            sync_timeout_secs: DEFAULT_SYNC_TIMEOUT_SECS,
            build_timeout_secs: DEFAULT_BUILD_TIMEOUT_SECS,
            ssh_public_key: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CONFIG: &str = r#"
[fleet]
name = "test-fleet"
concurrency = 2
connect-timeout-secs = 30

[[vms]]
name = "linux-vm"
hostname = "192.168.8.75"
username = "user"
os = "linux"
tags = ["primary", "build"]
workspace = "~/workspace"

[[vms]]
name = "macos-vm"
hostname = "10.211.55.5"
username = "user"
os = "macos"
tags = ["secondary"]
workspace = "~/workspace"

[[vms]]
name = "windows-vm"
hostname = "10.211.55.4"
username = "admin"
os = "windows"
workspace = "C:\\workspace"
"#;

    #[test]
    fn test_parse_fleet_config() {
        let config: FleetConfig = toml::from_str(SAMPLE_CONFIG).unwrap();

        assert_eq!(config.fleet.name, "test-fleet");
        assert_eq!(config.fleet.concurrency, 2);
        assert_eq!(config.vms.len(), 3);

        // Check Linux VM
        let linux = &config.vms[0];
        assert_eq!(linux.name, "linux-vm");
        assert_eq!(linux.hostname, "192.168.8.75");
        assert_eq!(linux.os, OperatingSystem::Linux);
        assert!(linux.has_tag("primary"));
        assert!(linux.has_tag("build"));

        // Check Windows VM
        let windows = &config.vms[2];
        assert_eq!(windows.os, OperatingSystem::Windows);
        assert_eq!(windows.workspace, "C:\\workspace");
    }

    #[test]
    fn test_config_validation_empty_fleet() {
        let config_str = r#"
[fleet]
name = "empty-fleet"
"#;
        let config: FleetConfig = toml::from_str(config_str).unwrap();
        let result = config.validate();
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), OrchestratorError::EmptyFleet));
    }

    #[test]
    fn test_config_validation_duplicate_names() {
        let config_str = r#"
[fleet]
name = "test"

[[vms]]
name = "vm1"
hostname = "host1"
username = "user"
os = "linux"
workspace = "/ws"

[[vms]]
name = "vm1"
hostname = "host2"
username = "user"
os = "linux"
workspace = "/ws"
"#;
        let config: FleetConfig = toml::from_str(config_str).unwrap();
        let result = config.validate();
        assert!(result.is_err());
        let err_msg = format!("{}", result.unwrap_err());
        assert!(err_msg.contains("Duplicate VM name"));
    }

    #[test]
    fn test_vm_config_builder() {
        let vm = VmConfig::new(
            "test-vm",
            "192.168.1.100",
            "admin",
            OperatingSystem::Linux,
            "/ws",
        )
        .with_port(2222)
        .with_tag("primary")
        .with_tag("build");

        assert_eq!(vm.name, "test-vm");
        assert_eq!(vm.port, 2222);
        assert!(vm.has_tag("primary"));
        assert!(vm.has_tag("build"));
        assert!(!vm.has_tag("secondary"));
    }

    #[test]
    fn test_effective_concurrency() {
        let settings = FleetSettings {
            concurrency: 0,
            ..Default::default()
        };
        assert_eq!(settings.effective_concurrency(5), 5);

        let settings = FleetSettings {
            concurrency: 2,
            ..Default::default()
        };
        assert_eq!(settings.effective_concurrency(5), 2);
        assert_eq!(settings.effective_concurrency(1), 1);
    }

    #[test]
    fn test_vms_with_tags() {
        let config: FleetConfig = toml::from_str(SAMPLE_CONFIG).unwrap();

        let primary_vms = config.vms_with_tags(&["primary".to_string()]);
        assert_eq!(primary_vms.len(), 1);
        assert_eq!(primary_vms[0].name, "linux-vm");

        let all_vms = config.vms_with_tags(&[]);
        assert_eq!(all_vms.len(), 3);
    }

    #[test]
    fn test_vms_with_os() {
        let config: FleetConfig = toml::from_str(SAMPLE_CONFIG).unwrap();

        let linux_vms = config.vms_with_os(OperatingSystem::Linux);
        assert_eq!(linux_vms.len(), 1);

        let windows_vms = config.vms_with_os(OperatingSystem::Windows);
        assert_eq!(windows_vms.len(), 1);
    }

    #[test]
    fn test_connection_string() {
        let vm = VmConfig::new(
            "test",
            "192.168.1.100",
            "admin",
            OperatingSystem::Linux,
            "/ws",
        );
        assert_eq!(vm.connection_string(), "admin@192.168.1.100");
    }

    #[test]
    fn test_config_serde_roundtrip() {
        let config: FleetConfig = toml::from_str(SAMPLE_CONFIG).unwrap();
        let serialized = toml::to_string_pretty(&config).unwrap();
        let reparsed: FleetConfig = toml::from_str(&serialized).unwrap();

        assert_eq!(config.fleet.name, reparsed.fleet.name);
        assert_eq!(config.vms.len(), reparsed.vms.len());
    }

    #[test]
    fn test_vm_role_default_is_follower() {
        let vm = VmConfig::new("a", "h", "u", OperatingSystem::Linux, "/ws");
        assert_eq!(vm.role, VmRole::Follower);
        assert!(!vm.is_leader());
    }

    #[test]
    fn test_vm_role_with_role() {
        let vm = VmConfig::new("a", "h", "u", OperatingSystem::Linux, "/ws")
            .with_role(VmRole::Leader);
        assert!(vm.is_leader());
    }

    #[test]
    fn test_fleet_leader_explicit() {
        let config_str = r#"
[fleet]
name = "f"

[[vms]]
name = "f1"
hostname = "h1"
username = "u"
os = "linux"
workspace = "/ws"

[[vms]]
name = "leader-vm"
hostname = "h2"
username = "u"
os = "linux"
workspace = "/ws"
role = "leader"
"#;
        let cfg: FleetConfig = toml::from_str(config_str).unwrap();
        let leader = cfg.leader().expect("leader expected");
        assert_eq!(leader.name, "leader-vm");
        let followers = cfg.followers();
        assert_eq!(followers.len(), 1);
        assert_eq!(followers[0].name, "f1");
        assert!(cfg.has_explicit_leader());
        assert_eq!(cfg.explicit_leader_count(), 1);
    }

    #[test]
    fn test_fleet_leader_falls_back_to_first_vm() {
        let cfg: FleetConfig = toml::from_str(SAMPLE_CONFIG).unwrap();
        // No vm in SAMPLE_CONFIG is explicitly marked Leader; first wins.
        let leader = cfg.leader().expect("leader expected");
        assert_eq!(leader.name, "linux-vm");
        assert!(!cfg.has_explicit_leader());
        let followers = cfg.followers();
        // Followers = all VMs except the first one.
        assert_eq!(followers.len(), 2);
        assert!(!followers.iter().any(|f| f.name == "linux-vm"));
    }

    #[test]
    fn test_fleet_leader_empty_fleet() {
        let config_str = r#"
[fleet]
name = "empty"
"#;
        let cfg: FleetConfig = toml::from_str(config_str).unwrap();
        assert!(cfg.leader().is_none());
        assert!(cfg.followers().is_empty());
    }

    #[test]
    fn test_vm_role_serde_kebab_case() {
        let cfg = r#"
[fleet]
name = "f"

[[vms]]
name = "a"
hostname = "h"
username = "u"
os = "linux"
workspace = "/ws"
role = "leader"
"#;
        let parsed: FleetConfig = toml::from_str(cfg).unwrap();
        assert_eq!(parsed.vms[0].role, VmRole::Leader);
    }
}
