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
//! [options]
//! skip_nix = false
//! skip_prerequisites = false
//! verify_only = false
//! ```

use crate::error::{ProvisionError, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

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
            return Err(ProvisionError::invalid_config("Target username is required"));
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

/// Provisioning options configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvisioningConfig {
    /// SSH public key to add to authorized_keys.
    pub ssh_public_key: String,
    /// Custom workspace path (optional).
    pub workspace_path: Option<String>,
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

        Ok(())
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
    /// Run in verify mode (check without executing).
    pub verify_only: bool,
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
        assert!(!options.verify_only);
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
