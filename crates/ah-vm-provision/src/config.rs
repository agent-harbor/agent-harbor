// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for VM provisioning.
//!
//! This module provides TOML-based configuration for provisioning targets
//! and options. Configuration files specify:
//!
//! - SSH connection details for target hosts
//! - SSH public keys for authorization
//! - Custom workspace paths
//! - Follower daemon installation settings
//! - Fleet enrollment configuration
//! - Step-specific options
//!
//! # Configuration File Format
//!
//! ```toml
//! # Provisioning configuration
//! [target]
//! host = "192.168.1.100"
//! username = "admin"
//! key_file = "/path/to/private/key"
//! port = 22
//!
//! [provisioning]
//! ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"
//! workspace_path = "~/workspace"
//!
//! [provisioning.follower]
//! mode = "nix"  # or "binary-copy"
//! flake_ref = "github:blocksense/agent-harbor#ah-followerd"
//! local_binary_path = "./target/release/ah-followerd"  # for binary-copy mode
//! remote_binary_path = "/usr/local/bin/ah-followerd"
//! expected_version = "1.0.0"  # optional
//!
//! [provisioning.enrollment]
//! fleet_name = "dev-fleet"
//! host_name_template = "{hostname}"  # can use {hostname}, {ip}, etc.
//! tags = ["arch=x86_64", "env=dev"]
//! enrollment_records_dir = "./.agents/enrollments"
//!
//! [options]
//! skip_nix = false
//! skip_prerequisites = false
//! skip_follower = false
//! skip_enrollment = false
//! verify_only = false
//! ```

use crate::error::{ProvisionError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// SSH authentication method configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// SSH key file authentication.
    KeyFile {
        /// Path to the private key file.
        path: String,
    },
    /// Password authentication (requires sshpass).
    Password {
        /// Password for authentication.
        password: String,
    },
    /// SSH agent authentication.
    #[default]
    Agent,
}

/// Target host configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetConfig {
    /// Hostname or IP address of the target.
    pub host: String,
    /// SSH username.
    pub username: String,
    /// SSH port (default: 22).
    pub port: u16,
    /// Authentication method.
    pub auth: AuthMethod,
}

impl Default for TargetConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            username: String::new(),
            port: 22,
            auth: AuthMethod::default(),
        }
    }
}

impl TargetConfig {
    /// Create a new target configuration with key file authentication.
    pub fn with_key_file(
        host: impl Into<String>,
        username: impl Into<String>,
        key_path: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            username: username.into(),
            port: 22,
            auth: AuthMethod::KeyFile {
                path: key_path.into(),
            },
        }
    }

    /// Create a new target configuration with password authentication.
    pub fn with_password(
        host: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            username: username.into(),
            port: 22,
            auth: AuthMethod::Password {
                password: password.into(),
            },
        }
    }

    /// Create a new target configuration with SSH agent authentication.
    pub fn with_agent(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            username: username.into(),
            port: 22,
            auth: AuthMethod::Agent,
        }
    }

    /// Validate the configuration.
    pub fn validate(&self) -> Result<()> {
        if self.host.is_empty() {
            return Err(ProvisionError::invalid_config("Target host is required"));
        }
        if self.username.is_empty() {
            return Err(ProvisionError::invalid_config(
                "Target username is required",
            ));
        }
        if self.port == 0 {
            return Err(ProvisionError::invalid_config("Target port cannot be 0"));
        }

        // Validate auth method.
        if let AuthMethod::KeyFile { ref path } = self.auth {
            if path.is_empty() {
                return Err(ProvisionError::invalid_config(
                    "Key file path is required for key file authentication",
                ));
            }
        }

        Ok(())
    }
}

/// Installation mode for the follower daemon.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum FollowerInstallModeConfig {
    /// Install via Nix profile from a flake reference.
    #[default]
    Nix,
    /// Copy binary from local path to remote.
    BinaryCopy,
}

/// Follower daemon installation configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FollowerConfig {
    /// Installation mode (nix or binary-copy).
    pub mode: FollowerInstallModeConfig,
    /// Nix flake reference for the follower daemon.
    /// Used when mode is "nix".
    pub flake_ref: String,
    /// Local path to the follower binary for binary-copy mode.
    pub local_binary_path: Option<PathBuf>,
    /// Remote path where the binary will be installed.
    /// For binary-copy mode, this is the target path.
    pub remote_binary_path: Option<String>,
    /// Expected version (if set, check version matches before skipping).
    pub expected_version: Option<String>,
}

impl Default for FollowerConfig {
    fn default() -> Self {
        Self {
            mode: FollowerInstallModeConfig::Nix,
            flake_ref: "github:blocksense/agent-harbor#ah-followerd".to_string(),
            local_binary_path: None,
            remote_binary_path: None,
            expected_version: None,
        }
    }
}

impl FollowerConfig {
    /// Check if the configuration is valid.
    pub fn validate(&self) -> Result<()> {
        match self.mode {
            FollowerInstallModeConfig::Nix => {
                if self.flake_ref.is_empty() {
                    return Err(ProvisionError::invalid_config(
                        "Nix mode requires a flake_ref",
                    ));
                }
            }
            FollowerInstallModeConfig::BinaryCopy => {
                if self.local_binary_path.is_none() {
                    return Err(ProvisionError::invalid_config(
                        "Binary copy mode requires local_binary_path",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Fleet enrollment configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EnrollmentConfig {
    /// Name of the fleet to enroll in.
    pub fleet_name: String,
    /// Template for the host name.
    /// Supports placeholders: {hostname}, {ip}, {uuid}
    pub host_name_template: String,
    /// Tags to associate with the enrolled host.
    pub tags: Vec<String>,
    /// Directory to store enrollment records locally.
    pub enrollment_records_dir: PathBuf,
}

impl Default for EnrollmentConfig {
    fn default() -> Self {
        Self {
            fleet_name: String::new(),
            host_name_template: "{hostname}".to_string(),
            tags: Vec::new(),
            enrollment_records_dir: PathBuf::from("./.agents/enrollments"),
        }
    }
}

impl EnrollmentConfig {
    /// Check if the configuration is valid.
    pub fn validate(&self) -> Result<()> {
        if self.fleet_name.is_empty() {
            return Err(ProvisionError::invalid_config(
                "Fleet name is required for enrollment",
            ));
        }
        if self.host_name_template.is_empty() {
            return Err(ProvisionError::invalid_config(
                "Host name template is required for enrollment",
            ));
        }
        Ok(())
    }

    /// Expand the host name template with actual values.
    ///
    /// Supported placeholders:
    /// - `{hostname}`: The target hostname from the config
    /// - `{ip}`: The target IP address (same as hostname if hostname is an IP)
    /// - `{uuid}`: A generated UUID
    pub fn expand_host_name(&self, hostname: &str) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        self.host_name_template
            .replace("{hostname}", hostname)
            .replace("{ip}", hostname)
            .replace("{uuid}", &uuid)
    }
}

/// Per-project sync-ignore overrides.
///
/// This configuration provides project-specific overrides for the file
/// synchronization ignore patterns used by `ah-mutagen-sync` when the
/// provisioned workspace is later wired up for code sync. The hardcoded
/// default ignore list lives in `ah_mutagen_sync::DEFAULT_IGNORES`; this
/// struct lets a project add extra patterns or completely replace the
/// defaults from a TOML config file.
///
/// # Example
///
/// ```toml
/// [provisioning.sync_ignores]
/// # Append project-specific patterns to the defaults.
/// extra = ["coverage/", "*.bak", ".turbo/"]
/// # Optionally replace the defaults entirely.
/// replace_defaults = false
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SyncIgnoreConfig {
    /// Additional ignore patterns to merge into the sync configuration.
    ///
    /// When `replace_defaults` is false (the default), these are appended
    /// to `ah_mutagen_sync::DEFAULT_IGNORES`. When `replace_defaults` is
    /// true, these are the only patterns used.
    pub extra: Vec<String>,

    /// If true, the default ignore patterns are dropped and only `extra`
    /// is used. Defaults to false.
    pub replace_defaults: bool,
}

impl SyncIgnoreConfig {
    /// Resolve the effective ignore patterns by merging with a default set.
    ///
    /// If `replace_defaults` is true, only `self.extra` is returned.
    /// Otherwise, `defaults` is concatenated with `self.extra`, preserving
    /// the order (defaults first, project overrides last).
    pub fn resolve<S: AsRef<str>>(&self, defaults: &[S]) -> Vec<String> {
        if self.replace_defaults {
            return self.extra.clone();
        }
        let mut out: Vec<String> =
            defaults.iter().map(|s| s.as_ref().to_string()).collect();
        out.extend(self.extra.iter().cloned());
        out
    }
}

/// Provisioning options configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvisioningConfig {
    /// SSH public key to add to authorized_keys.
    pub ssh_public_key: String,
    /// Custom workspace path (optional).
    pub workspace_path: Option<String>,
    /// Follower daemon installation configuration.
    pub follower: FollowerConfig,
    /// Fleet enrollment configuration.
    pub enrollment: EnrollmentConfig,
    /// Per-project sync-ignore TOML overrides.
    ///
    /// Defaults to an empty override set (i.e. the hardcoded defaults from
    /// `ah_mutagen_sync::DEFAULT_IGNORES` are used unchanged).
    pub sync_ignores: SyncIgnoreConfig,
    /// Optional ZFS/Btrfs setup configuration (consumed by `ZfsSetupStep`
    /// when `options.setup_zfs` is true).
    pub zfs: ZfsSetupConfig,
}

/// Configuration for the optional ZFS/Btrfs workspace pool setup step.
///
/// When `options.setup_zfs` is true, the standard plan inserts a
/// `ZfsSetupStep` between workspace setup (step 5) and follower install
/// (step 6). This struct controls which filesystem and which canonical
/// pool layout to assert.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ZfsSetupConfig {
    /// Filesystem kind to provision: "zfs" (default) or "btrfs".
    ///
    /// The step is a precondition-only validator on the remote — it
    /// verifies that the pool/subvolume already exists. Actual creation
    /// happens at image-build time (see Packer templates in
    /// `ah-vm-image-templates`); the step is a guard rail that ensures
    /// the provisioned host actually carries the expected snapshot-capable
    /// FS before downstream code starts relying on it.
    pub kind: ZfsFilesystemKind,

    /// Pool / volume name to expect. Defaults to the canonical AH name
    /// `ah-workspaces`.
    pub pool_name: String,

    /// Mount point to expect. Defaults to `/var/lib/ah/workspaces`.
    pub mountpoint: String,
}

impl Default for ZfsSetupConfig {
    fn default() -> Self {
        Self {
            kind: ZfsFilesystemKind::default(),
            pool_name: "ah-workspaces".to_string(),
            mountpoint: "/var/lib/ah/workspaces".to_string(),
        }
    }
}

/// Snapshot-capable filesystem kind for `ZfsSetupStep`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ZfsFilesystemKind {
    /// ZFS — verified via `zpool list <name>` and `zfs get mountpoint`.
    #[default]
    Zfs,
    /// Btrfs — verified via `btrfs subvolume list` on the mount point.
    Btrfs,
}

impl ProvisioningConfig {
    /// Validate the provisioning configuration.
    pub fn validate(&self) -> Result<()> {
        if self.ssh_public_key.is_empty() {
            return Err(ProvisionError::invalid_config(
                "SSH public key is required for provisioning",
            ));
        }

        // Validate key format (basic check).
        let parts: Vec<&str> = self.ssh_public_key.split_whitespace().collect();
        if parts.len() < 2 {
            return Err(ProvisionError::invalid_config(
                "Invalid SSH public key format (expected 'type key [comment]')",
            ));
        }

        let valid_key_types = [
            "ssh-rsa",
            "ssh-ed25519",
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp384",
            "ecdsa-sha2-nistp521",
            "ssh-dss",
        ];

        if !valid_key_types.contains(&parts[0]) {
            return Err(ProvisionError::invalid_config(format!(
                "Unknown SSH key type '{}'. Expected one of: {:?}",
                parts[0], valid_key_types
            )));
        }

        // Note: follower and enrollment configs are validated only when those
        // steps are not skipped.

        Ok(())
    }

    /// Validate follower configuration (called when follower step is enabled).
    pub fn validate_follower(&self) -> Result<()> {
        self.follower.validate()
    }

    /// Validate enrollment configuration (called when enrollment step is enabled).
    pub fn validate_enrollment(&self) -> Result<()> {
        self.enrollment.validate()
    }
}

/// Step control options.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StepOptions {
    /// Skip Nix installation step.
    pub skip_nix: bool,
    /// Skip build prerequisites step.
    pub skip_prerequisites: bool,
    /// Skip SSH key setup step.
    pub skip_ssh_key: bool,
    /// Skip workspace setup step.
    pub skip_workspace: bool,
    /// Skip follower daemon installation step.
    pub skip_follower: bool,
    /// Skip fleet enrollment step.
    pub skip_enrollment: bool,
    /// Run in verify mode (check without executing).
    pub verify_only: bool,
    /// Enable optional ZFS/Btrfs setup step (5b) between workspace setup
    /// and follower install. Wired up by `ProvisionPlan::standard_with_options`.
    pub setup_zfs: bool,
}

/// Complete provisioning configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProvisionConfig {
    /// Target host configuration.
    #[serde(default)]
    pub target: TargetConfig,
    /// Provisioning settings.
    #[serde(default)]
    pub provisioning: ProvisioningConfig,
    /// Step options.
    #[serde(default)]
    pub options: StepOptions,
}

impl ProvisionConfig {
    /// Load configuration from a TOML file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let content = std::fs::read_to_string(path.as_ref()).map_err(|e| {
            ProvisionError::invalid_config(format!("Failed to read config file: {}", e))
        })?;

        Self::from_toml(&content)
    }

    /// Parse configuration from a TOML string.
    pub fn from_toml(content: &str) -> Result<Self> {
        let config: Self = toml::from_str(content)?;
        config.validate()?;
        Ok(config)
    }

    /// Validate the complete configuration.
    pub fn validate(&self) -> Result<()> {
        self.target.validate()?;
        self.provisioning.validate()?;
        Ok(())
    }

    /// Serialize configuration to TOML.
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| {
            ProvisionError::invalid_config(format!("Failed to serialize config: {}", e))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_target_config_with_key_file() {
        let config = TargetConfig::with_key_file("example.com", "admin", "/path/to/key");

        assert_eq!(config.host, "example.com");
        assert_eq!(config.username, "admin");
        assert_eq!(config.port, 22);
        assert!(matches!(config.auth, AuthMethod::KeyFile { .. }));
    }

    #[test]
    fn test_target_config_validation() {
        let mut config = TargetConfig::default();

        // Empty host.
        assert!(config.validate().is_err());

        config.host = "example.com".to_string();
        // Empty username.
        assert!(config.validate().is_err());

        config.username = "admin".to_string();
        // Default auth (agent) is valid.
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_provisioning_config_validation() {
        let mut config = ProvisioningConfig::default();

        // Empty key.
        assert!(config.validate().is_err());

        config.ssh_public_key = "invalid".to_string();
        // Invalid format.
        assert!(config.validate().is_err());

        config.ssh_public_key = "invalid-type AAAA...".to_string();
        // Invalid key type.
        assert!(config.validate().is_err());

        config.ssh_public_key = "ssh-ed25519 AAAA... comment".to_string();
        // Valid.
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_config_from_toml() {
        let toml = r#"
[target]
host = "192.168.1.100"
username = "admin"
port = 22

[target.auth]
key_file = { path = "/path/to/key" }

[provisioning]
ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"

[options]
skip_nix = true
verify_only = false
"#;

        let config = ProvisionConfig::from_toml(toml).unwrap();

        assert_eq!(config.target.host, "192.168.1.100");
        assert_eq!(config.target.username, "admin");
        assert!(matches!(config.target.auth, AuthMethod::KeyFile { .. }));
        assert!(config.options.skip_nix);
        assert!(!config.options.verify_only);
    }

    #[test]
    fn test_config_to_toml() {
        let config = ProvisionConfig {
            target: TargetConfig::with_key_file("example.com", "admin", "/path/to/key"),
            provisioning: ProvisioningConfig {
                ssh_public_key: "ssh-ed25519 AAAA... test@example.com".to_string(),
                workspace_path: Some("/custom/workspace".to_string()),
                ..Default::default()
            },
            options: StepOptions {
                skip_nix: true,
                ..Default::default()
            },
        };

        let toml = config.to_toml().unwrap();
        assert!(toml.contains("example.com"));
        assert!(toml.contains("skip_nix = true"));
    }

    #[test]
    fn test_step_options_default() {
        let options = StepOptions::default();

        assert!(!options.skip_nix);
        assert!(!options.skip_prerequisites);
        assert!(!options.skip_ssh_key);
        assert!(!options.skip_workspace);
        assert!(!options.skip_follower);
        assert!(!options.skip_enrollment);
        assert!(!options.verify_only);
        assert!(!options.setup_zfs);
    }

    #[test]
    fn test_sync_ignore_config_default_merges_defaults() {
        let cfg = SyncIgnoreConfig::default();
        assert!(cfg.extra.is_empty());
        assert!(!cfg.replace_defaults);

        let defaults = [".git/", "target/"];
        let resolved = cfg.resolve(&defaults);
        assert_eq!(resolved, vec![".git/".to_string(), "target/".to_string()]);
    }

    #[test]
    fn test_sync_ignore_config_extra_appends() {
        let cfg = SyncIgnoreConfig {
            extra: vec!["coverage/".to_string(), "*.bak".to_string()],
            replace_defaults: false,
        };
        let defaults = [".git/", "target/"];
        let resolved = cfg.resolve(&defaults);
        assert_eq!(
            resolved,
            vec![
                ".git/".to_string(),
                "target/".to_string(),
                "coverage/".to_string(),
                "*.bak".to_string(),
            ]
        );
    }

    #[test]
    fn test_sync_ignore_config_replace_drops_defaults() {
        let cfg = SyncIgnoreConfig {
            extra: vec!["only-me/".to_string()],
            replace_defaults: true,
        };
        let defaults = [".git/", "target/"];
        let resolved = cfg.resolve(&defaults);
        assert_eq!(resolved, vec!["only-me/".to_string()]);
    }

    #[test]
    fn test_sync_ignore_config_from_toml() {
        let toml = r#"
[target]
host = "192.168.1.100"
username = "admin"

[provisioning]
ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"

[provisioning.sync_ignores]
extra = ["coverage/", "*.bak"]
replace_defaults = false
"#;
        let cfg = ProvisionConfig::from_toml(toml).unwrap();
        assert_eq!(cfg.provisioning.sync_ignores.extra.len(), 2);
        assert!(!cfg.provisioning.sync_ignores.replace_defaults);
        let resolved =
            cfg.provisioning.sync_ignores.resolve(&[".git/", "target/"]);
        assert_eq!(resolved.len(), 4);
    }

    #[test]
    fn test_zfs_setup_config_defaults() {
        let cfg = ZfsSetupConfig::default();
        assert_eq!(cfg.kind, ZfsFilesystemKind::Zfs);
        assert_eq!(cfg.pool_name, "ah-workspaces");
        assert_eq!(cfg.mountpoint, "/var/lib/ah/workspaces");
    }

    #[test]
    fn test_zfs_setup_config_from_toml_btrfs() {
        let toml = r#"
[target]
host = "192.168.1.100"
username = "admin"

[provisioning]
ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"

[provisioning.zfs]
kind = "btrfs"
pool_name = "ah-vol"
mountpoint = "/srv/ah"

[options]
setup_zfs = true
"#;
        let cfg = ProvisionConfig::from_toml(toml).unwrap();
        assert_eq!(cfg.provisioning.zfs.kind, ZfsFilesystemKind::Btrfs);
        assert_eq!(cfg.provisioning.zfs.pool_name, "ah-vol");
        assert_eq!(cfg.provisioning.zfs.mountpoint, "/srv/ah");
        assert!(cfg.options.setup_zfs);
    }

    #[test]
    fn test_follower_config_default() {
        let config = FollowerConfig::default();

        assert_eq!(config.mode, FollowerInstallModeConfig::Nix);
        assert!(config.flake_ref.contains("agent-harbor"));
        assert!(config.local_binary_path.is_none());
        assert!(config.remote_binary_path.is_none());
        assert!(config.expected_version.is_none());
    }

    #[test]
    fn test_follower_config_validation_nix() {
        let mut config = FollowerConfig::default();
        assert!(config.validate().is_ok());

        config.flake_ref = String::new();
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_follower_config_validation_binary_copy() {
        let mut config = FollowerConfig {
            mode: FollowerInstallModeConfig::BinaryCopy,
            local_binary_path: None,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        config.local_binary_path = Some(PathBuf::from("/path/to/binary"));
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_enrollment_config_default() {
        let config = EnrollmentConfig::default();

        assert!(config.fleet_name.is_empty());
        assert_eq!(config.host_name_template, "{hostname}");
        assert!(config.tags.is_empty());
        assert_eq!(
            config.enrollment_records_dir,
            PathBuf::from("./.agents/enrollments")
        );
    }

    #[test]
    fn test_enrollment_config_validation() {
        let mut config = EnrollmentConfig::default();

        // Empty fleet name.
        assert!(config.validate().is_err());

        config.fleet_name = "dev-fleet".to_string();
        assert!(config.validate().is_ok());

        config.host_name_template = String::new();
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_enrollment_config_expand_host_name() {
        let config = EnrollmentConfig {
            host_name_template: "vm-{hostname}".to_string(),
            ..Default::default()
        };

        let expanded = config.expand_host_name("test-host");
        assert_eq!(expanded, "vm-test-host");
    }

    #[test]
    fn test_config_from_toml_with_follower_and_enrollment() {
        let toml = r#"
[target]
host = "192.168.1.100"
username = "admin"

[provisioning]
ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"

[provisioning.follower]
mode = "nix"
flake_ref = "github:example/repo#ah-followerd"
expected_version = "1.0.0"

[provisioning.enrollment]
fleet_name = "dev-fleet"
host_name_template = "vm-{hostname}"
tags = ["arch=x86_64", "env=dev"]
enrollment_records_dir = "/custom/enrollments"

[options]
skip_follower = false
skip_enrollment = false
"#;

        let config = ProvisionConfig::from_toml(toml).unwrap();

        assert_eq!(
            config.provisioning.follower.mode,
            FollowerInstallModeConfig::Nix
        );
        assert_eq!(
            config.provisioning.follower.flake_ref,
            "github:example/repo#ah-followerd"
        );
        assert_eq!(
            config.provisioning.follower.expected_version,
            Some("1.0.0".to_string())
        );
        assert_eq!(config.provisioning.enrollment.fleet_name, "dev-fleet");
        assert_eq!(config.provisioning.enrollment.tags.len(), 2);
        assert!(!config.options.skip_follower);
        assert!(!config.options.skip_enrollment);
    }

    #[test]
    fn test_config_from_toml_binary_copy_mode() {
        let toml = r#"
[target]
host = "192.168.1.100"
username = "admin"

[provisioning]
ssh_public_key = "ssh-ed25519 AAAA... fleet@example.com"

[provisioning.follower]
mode = "binary-copy"
local_binary_path = "./target/release/ah-followerd"
remote_binary_path = "/usr/local/bin/ah-followerd"
"#;

        let config = ProvisionConfig::from_toml(toml).unwrap();

        assert_eq!(
            config.provisioning.follower.mode,
            FollowerInstallModeConfig::BinaryCopy
        );
        assert_eq!(
            config.provisioning.follower.local_binary_path,
            Some(PathBuf::from("./target/release/ah-followerd"))
        );
    }

    #[test]
    fn test_auth_method_serialization() {
        // Key file auth.
        let auth = AuthMethod::KeyFile {
            path: "/path/to/key".to_string(),
        };
        let json = serde_json::to_string(&auth).unwrap();
        assert!(json.contains("key_file"));

        // Agent auth.
        let auth = AuthMethod::Agent;
        let json = serde_json::to_string(&auth).unwrap();
        assert!(json.contains("agent"));
    }
}
