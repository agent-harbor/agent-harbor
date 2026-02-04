// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! YAML generation for Mutagen project configuration.
//!
//! This module generates `mutagen.yml` files from fleet sync configuration.
//! The generated YAML follows the Mutagen project configuration format and
//! can be used with `mutagen project start`.
//!
//! # Generated Format
//!
//! ```yaml
//! sync:
//!   linux-vm:
//!     alpha: "."
//!     beta: "user@linux-vm:~/workspace/agent-harbor"
//!     mode: "two-way-resolved"
//!     ignore:
//!       paths:
//!         - ".git/"
//!         - "target/"
//!         - "node_modules/"
//!
//!   windows-vm:
//!     alpha: "."
//!     beta: "user@windows-vm:C:\\workspace\\agent-harbor"
//!     mode: "two-way-resolved"
//!     ignore:
//!       paths:
//!         - ".git/"
//!         - "target/"
//! ```
//!
//! # References
//!
//! - Mutagen project files: <https://mutagen.io/documentation/projects>
//! - Mutagen sync configuration: <https://mutagen.io/documentation/synchronization/configuration>

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{FleetSyncConfig, MutagenConfig, SyncEntry};
use crate::error::{MutagenSyncError, Result};

/// Represents the root structure of a mutagen.yml file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutagenYaml {
    /// Sync sessions configuration.
    pub sync: BTreeMap<String, SyncSessionYaml>,
}

/// Configuration for a single sync session in mutagen.yml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSessionYaml {
    /// Alpha (local) path.
    pub alpha: String,

    /// Beta (remote) URL.
    pub beta: String,

    /// Sync mode (e.g., "two-way-resolved").
    pub mode: String,

    /// Ignore configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore: Option<IgnoreConfig>,

    /// Watch configuration for performance tuning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchConfig>,

    /// Permissions configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PermissionsConfig>,
}

/// Ignore patterns configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IgnoreConfig {
    /// List of paths/patterns to ignore.
    pub paths: Vec<String>,
}

/// Watch configuration for filesystem monitoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchConfig {
    /// Watch polling interval in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polling_interval: Option<u64>,

    /// Probe mode for beta endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_mode: Option<String>,
}

/// Permissions configuration for synced files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionsConfig {
    /// Default file mode (e.g., "0644").
    #[serde(rename = "defaultFileMode", skip_serializing_if = "Option::is_none")]
    pub default_file_mode: Option<String>,

    /// Default directory mode (e.g., "0755").
    #[serde(rename = "defaultDirectoryMode", skip_serializing_if = "Option::is_none")]
    pub default_directory_mode: Option<String>,
}

/// Generate a mutagen.yml configuration from fleet sync configuration.
///
/// This function creates a complete Mutagen project configuration file
/// from the fleet sync configuration, including all sync entries with
/// their respective paths and ignore patterns.
///
/// # Arguments
///
/// * `config` - Fleet sync configuration containing entries and settings
///
/// # Returns
///
/// A `MutagenYaml` structure ready to be serialized to YAML.
///
/// # Errors
///
/// Returns `MutagenSyncError::NoSyncEntries` if no sync entries are configured.
pub fn generate_mutagen_yaml(config: &FleetSyncConfig) -> Result<MutagenYaml> {
    if config.entries.is_empty() {
        return Err(MutagenSyncError::NoSyncEntries);
    }

    let mut sync = BTreeMap::new();

    for entry in &config.entries {
        let session = generate_session_yaml(entry, &config.mutagen);
        sync.insert(entry.name.clone(), session);
    }

    Ok(MutagenYaml { sync })
}

/// Generate a single sync session configuration.
fn generate_session_yaml(entry: &SyncEntry, config: &MutagenConfig) -> SyncSessionYaml {
    // Get all ignores for this entry
    let ignores = config.ignores_for_entry(entry);

    let ignore = if ignores.is_empty() {
        None
    } else {
        Some(IgnoreConfig { paths: ignores })
    };

    SyncSessionYaml {
        alpha: ".".to_string(),
        beta: entry.beta_url(),
        mode: config.sync_mode.clone(),
        ignore,
        watch: None,
        permissions: None,
    }
}

/// Serialize a `MutagenYaml` structure to a YAML string.
///
/// # Arguments
///
/// * `yaml` - The Mutagen YAML configuration
///
/// # Returns
///
/// A formatted YAML string suitable for writing to a file.
pub fn serialize_yaml(yaml: &MutagenYaml) -> Result<String> {
    serde_yaml::to_string(yaml).map_err(MutagenSyncError::from)
}

/// Generate and serialize mutagen.yml content from fleet sync configuration.
///
/// This is a convenience function that combines generation and serialization.
///
/// # Arguments
///
/// * `config` - Fleet sync configuration
///
/// # Returns
///
/// A formatted YAML string ready to be written to mutagen.yml.
pub fn generate_yaml_string(config: &FleetSyncConfig) -> Result<String> {
    let yaml = generate_mutagen_yaml(config)?;
    serialize_yaml(&yaml)
}

/// Write a mutagen.yml file to the specified path.
///
/// # Arguments
///
/// * `config` - Fleet sync configuration
/// * `path` - Path where the mutagen.yml file should be written
///
/// # Errors
///
/// Returns an error if the YAML cannot be generated or the file cannot be written.
pub fn write_mutagen_yaml(config: &FleetSyncConfig, path: &Path) -> Result<()> {
    let yaml_content = generate_yaml_string(config)?;

    std::fs::write(path, yaml_content).map_err(|e| MutagenSyncError::ConfigWriteFailed {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;

    tracing::debug!("Wrote mutagen.yml to {}", path.display());
    Ok(())
}

/// Builder for creating mutagen.yml configurations.
///
/// This provides a fluent API for building complex Mutagen configurations.
#[derive(Debug, Default)]
pub struct MutagenYamlBuilder {
    sessions: BTreeMap<String, SyncSessionYaml>,
}

impl MutagenYamlBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a sync session.
    pub fn add_session(
        mut self,
        name: impl Into<String>,
        session: SyncSessionYaml,
    ) -> Self {
        self.sessions.insert(name.into(), session);
        self
    }

    /// Add a sync session from a SyncEntry with default settings.
    pub fn add_entry(mut self, entry: &SyncEntry, config: &MutagenConfig) -> Self {
        let session = generate_session_yaml(entry, config);
        self.sessions.insert(entry.name.clone(), session);
        self
    }

    /// Build the final MutagenYaml.
    pub fn build(self) -> Result<MutagenYaml> {
        if self.sessions.is_empty() {
            return Err(MutagenSyncError::NoSyncEntries);
        }
        Ok(MutagenYaml {
            sync: self.sessions,
        })
    }
}

/// Builder for creating individual sync session configurations.
#[derive(Debug)]
pub struct SyncSessionBuilder {
    alpha: String,
    beta: String,
    mode: String,
    ignores: Vec<String>,
    watch: Option<WatchConfig>,
    permissions: Option<PermissionsConfig>,
}

impl SyncSessionBuilder {
    /// Create a new session builder with required fields.
    pub fn new(beta: impl Into<String>) -> Self {
        Self {
            alpha: ".".to_string(),
            beta: beta.into(),
            mode: "two-way-resolved".to_string(),
            ignores: Vec::new(),
            watch: None,
            permissions: None,
        }
    }

    /// Set the alpha (local) path.
    pub fn alpha(mut self, alpha: impl Into<String>) -> Self {
        self.alpha = alpha.into();
        self
    }

    /// Set the sync mode.
    pub fn mode(mut self, mode: impl Into<String>) -> Self {
        self.mode = mode.into();
        self
    }

    /// Add ignore patterns.
    pub fn ignores(mut self, ignores: impl IntoIterator<Item = String>) -> Self {
        self.ignores.extend(ignores);
        self
    }

    /// Set watch configuration.
    pub fn watch(mut self, watch: WatchConfig) -> Self {
        self.watch = Some(watch);
        self
    }

    /// Set permissions configuration.
    pub fn permissions(mut self, permissions: PermissionsConfig) -> Self {
        self.permissions = Some(permissions);
        self
    }

    /// Build the final SyncSessionYaml.
    pub fn build(self) -> SyncSessionYaml {
        SyncSessionYaml {
            alpha: self.alpha,
            beta: self.beta,
            mode: self.mode,
            ignore: if self.ignores.is_empty() {
                None
            } else {
                Some(IgnoreConfig {
                    paths: self.ignores,
                })
            },
            watch: self.watch,
            permissions: self.permissions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SyncEntry;
    use ah_domain_types::OperatingSystem;

    #[test]
    fn test_generate_mutagen_yaml_single_entry() {
        let config = FleetSyncConfig::new("agent-harbor")
            .with_entry(SyncEntry::new(
                "linux-vm",
                "user@linux-vm",
                "~/workspace/agent-harbor",
                OperatingSystem::Linux,
            ));

        let yaml = generate_mutagen_yaml(&config).unwrap();

        assert_eq!(yaml.sync.len(), 1);
        assert!(yaml.sync.contains_key("linux-vm"));

        let session = &yaml.sync["linux-vm"];
        assert_eq!(session.alpha, ".");
        assert_eq!(session.beta, "user@linux-vm:~/workspace/agent-harbor");
        assert_eq!(session.mode, "two-way-resolved");
        assert!(session.ignore.is_some());
    }

    #[test]
    fn test_generate_mutagen_yaml_multiple_entries() {
        let config = FleetSyncConfig::new("agent-harbor")
            .with_entry(SyncEntry::with_default_path(
                "linux-vm",
                "user@linux-vm",
                "agent-harbor",
                OperatingSystem::Linux,
            ))
            .with_entry(SyncEntry::with_default_path(
                "macos-vm",
                "user@macos-vm",
                "agent-harbor",
                OperatingSystem::Macos,
            ))
            .with_entry(SyncEntry::with_default_path(
                "windows-vm",
                "user@windows-vm",
                "agent-harbor",
                OperatingSystem::Windows,
            ));

        let yaml = generate_mutagen_yaml(&config).unwrap();

        assert_eq!(yaml.sync.len(), 3);
        assert!(yaml.sync.contains_key("linux-vm"));
        assert!(yaml.sync.contains_key("macos-vm"));
        assert!(yaml.sync.contains_key("windows-vm"));

        // Check Windows path format
        let windows_session = &yaml.sync["windows-vm"];
        assert!(windows_session.beta.contains("C:\\workspace\\"));
    }

    #[test]
    fn test_generate_mutagen_yaml_no_entries() {
        let config = FleetSyncConfig::new("agent-harbor");
        let result = generate_mutagen_yaml(&config);

        assert!(matches!(result, Err(MutagenSyncError::NoSyncEntries)));
    }

    #[test]
    fn test_generate_yaml_with_extra_ignores() {
        let config = FleetSyncConfig::new("agent-harbor")
            .with_entry(
                SyncEntry::new(
                    "test-vm",
                    "user@host",
                    "~/workspace/project",
                    OperatingSystem::Linux,
                )
                .with_extra_ignores(vec!["*.log".to_string(), "tmp/".to_string()]),
            );

        let yaml = generate_mutagen_yaml(&config).unwrap();
        let session = &yaml.sync["test-vm"];
        let ignores = session.ignore.as_ref().unwrap();

        assert!(ignores.paths.contains(&".git/".to_string()));
        assert!(ignores.paths.contains(&"*.log".to_string()));
        assert!(ignores.paths.contains(&"tmp/".to_string()));
    }

    #[test]
    fn test_serialize_yaml() {
        let config = FleetSyncConfig::new("test-project")
            .with_entry(SyncEntry::new(
                "vm1",
                "user@vm1",
                "~/workspace/test",
                OperatingSystem::Linux,
            ));

        let yaml = generate_mutagen_yaml(&config).unwrap();
        let yaml_string = serialize_yaml(&yaml).unwrap();

        assert!(yaml_string.contains("sync:"));
        assert!(yaml_string.contains("vm1:"));
        assert!(yaml_string.contains("alpha:"));
        assert!(yaml_string.contains("beta:"));
        assert!(yaml_string.contains("mode:"));
    }

    #[test]
    fn test_yaml_serde_roundtrip() {
        let config = FleetSyncConfig::new("test-project")
            .with_entry(SyncEntry::new(
                "vm1",
                "user@vm1",
                "~/workspace/test",
                OperatingSystem::Linux,
            ))
            .with_entry(SyncEntry::new(
                "vm2",
                "admin@vm2",
                "C:\\workspace\\test",
                OperatingSystem::Windows,
            ));

        let yaml = generate_mutagen_yaml(&config).unwrap();
        let yaml_string = serialize_yaml(&yaml).unwrap();
        let parsed: MutagenYaml = serde_yaml::from_str(&yaml_string).unwrap();

        assert_eq!(yaml.sync.len(), parsed.sync.len());
        assert_eq!(yaml.sync["vm1"].beta, parsed.sync["vm1"].beta);
        assert_eq!(yaml.sync["vm2"].beta, parsed.sync["vm2"].beta);
    }

    #[test]
    fn test_sync_session_builder() {
        let session = SyncSessionBuilder::new("user@host:~/workspace")
            .alpha("/local/path")
            .mode("one-way-safe")
            .ignores(vec![".git/".to_string(), "target/".to_string()])
            .build();

        assert_eq!(session.alpha, "/local/path");
        assert_eq!(session.beta, "user@host:~/workspace");
        assert_eq!(session.mode, "one-way-safe");
        assert!(session.ignore.is_some());
        assert_eq!(session.ignore.as_ref().unwrap().paths.len(), 2);
    }

    #[test]
    fn test_mutagen_yaml_builder() {
        let session1 = SyncSessionBuilder::new("user@vm1:~/workspace")
            .ignores(vec![".git/".to_string()])
            .build();
        let session2 = SyncSessionBuilder::new("user@vm2:~/workspace")
            .mode("one-way-replica")
            .build();

        let yaml = MutagenYamlBuilder::new()
            .add_session("vm1", session1)
            .add_session("vm2", session2)
            .build()
            .unwrap();

        assert_eq!(yaml.sync.len(), 2);
        assert_eq!(yaml.sync["vm1"].mode, "two-way-resolved");
        assert_eq!(yaml.sync["vm2"].mode, "one-way-replica");
    }

    #[test]
    fn test_mutagen_yaml_builder_empty() {
        let result = MutagenYamlBuilder::new().build();
        assert!(matches!(result, Err(MutagenSyncError::NoSyncEntries)));
    }

    #[test]
    fn test_write_mutagen_yaml() {
        let temp_dir = tempfile::tempdir().unwrap();
        let yaml_path = temp_dir.path().join("mutagen.yml");

        let config = FleetSyncConfig::new("test-project")
            .with_entry(SyncEntry::new(
                "vm1",
                "user@vm1",
                "~/workspace/test",
                OperatingSystem::Linux,
            ));

        write_mutagen_yaml(&config, &yaml_path).unwrap();

        assert!(yaml_path.exists());
        let content = std::fs::read_to_string(&yaml_path).unwrap();
        assert!(content.contains("vm1:"));
        assert!(content.contains("user@vm1:~/workspace/test"));
    }
}
