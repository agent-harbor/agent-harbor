// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for Mutagen synchronization.
//!
//! This module provides configuration types for defining sync entries,
//! default ignores, and Mutagen binary settings. These types are designed
//! to work with fleet configurations and support per-OS path mapping.
//!
//! # Per-OS Path Mapping
//!
//! | OS      | Default Remote Path       |
//! |---------|---------------------------|
//! | Linux   | `~/workspace/<project>`   |
//! | macOS   | `~/workspace/<project>`   |
//! | Windows | `C:\workspace\<project>`  |
//!
//! # References
//!
//! - Mutagen configuration: <https://mutagen.io/documentation/synchronization>

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Default Mutagen binary name.
pub const DEFAULT_MUTAGEN_BINARY: &str = "mutagen";

/// Default sync mode for Mutagen sessions.
///
/// "two-way-resolved" means conflicts are automatically resolved in favor of
/// the alpha (local) side. This is the safest default for development workflows
/// where local changes should take precedence.
pub const DEFAULT_SYNC_MODE: &str = "two-way-resolved";

/// Configurable conflict-resolution policy for sync sessions.
///
/// The Mutagen sync mode encodes a fixed conflict policy; this enum
/// provides a layer above that for callers (e.g. M27 leader/followers)
/// that need to flip the policy without re-reasoning about Mutagen's
/// own mode taxonomy. Each variant maps to an exact Mutagen sync mode.
///
/// | Variant         | Mutagen sync mode      | Behaviour                                                  |
/// |-----------------|------------------------|------------------------------------------------------------|
/// | `Manual`        | `two-way-safe`         | Conflicts halt sync; operator resolves out-of-band.        |
/// | `PreferLocal`   | `two-way-resolved`     | Alpha (local) wins; remote conflicting changes overwritten.|
/// | `PreferRemote`  | `one-way-replica`      | Beta (remote) is read-only mirror of alpha.                |
///
/// See `mutagen sync create --help` and
/// <https://mutagen.io/documentation/synchronization/modes>.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ConflictResolution {
    /// Conflicts halt sync; operator resolves out-of-band.
    /// Maps to Mutagen's `two-way-safe`.
    Manual,
    /// Alpha (local) wins; remote conflicting changes are overwritten.
    /// Maps to Mutagen's `two-way-resolved`. This is the default.
    #[default]
    PreferLocal,
    /// Beta (remote) is treated as a read-only mirror of alpha.
    /// Maps to Mutagen's `one-way-replica`.
    PreferRemote,
}

impl ConflictResolution {
    /// Get the Mutagen sync mode string for this policy.
    pub fn as_mutagen_mode(self) -> &'static str {
        match self {
            ConflictResolution::Manual => "two-way-safe",
            ConflictResolution::PreferLocal => "two-way-resolved",
            ConflictResolution::PreferRemote => "one-way-replica",
        }
    }
}

/// Default flush timeout in seconds.
pub const DEFAULT_FLUSH_TIMEOUT_SECS: u64 = 120;

/// Default paths to ignore during synchronization.
///
/// These paths are commonly generated artifacts that should not be synchronized
/// to avoid unnecessary bandwidth usage and potential conflicts.
pub const DEFAULT_IGNORES: &[&str] = &[
    ".git/",
    "target/",
    "node_modules/",
    "result/",
    ".direnv/",
    "__pycache__/",
    "*.pyc",
    ".mypy_cache/",
    ".pytest_cache/",
    "dist/",
    "build/",
    ".DS_Store",
    "Thumbs.db",
];

/// Configuration for a single sync entry.
///
/// Each sync entry defines a synchronization session between the local
/// workspace (alpha) and a remote host (beta).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SyncEntry {
    /// Identifier for this sync entry (e.g., "linux-vm").
    ///
    /// This name is used in the generated mutagen.yml and for status queries.
    pub name: String,

    /// SSH host string (e.g., "user@vm-macbook-ubuntu").
    ///
    /// This should match an SSH config entry or be a full user@host specification.
    pub host: String,

    /// Remote workspace path.
    ///
    /// If not specified, a default path is computed based on the operating system.
    /// See [`default_remote_path`] for the default path per OS.
    pub remote_path: String,

    /// Operating system of the remote host.
    ///
    /// This affects the default remote path and any OS-specific handling.
    pub os: OperatingSystem,

    /// Additional ignore patterns specific to this entry.
    ///
    /// These are merged with the default ignores from [`MutagenConfig`].
    #[serde(default)]
    pub extra_ignores: Vec<String>,
}

impl SyncEntry {
    /// Create a new sync entry with the given parameters.
    ///
    /// # Arguments
    ///
    /// * `name` - Identifier for the sync entry
    /// * `host` - SSH host string
    /// * `remote_path` - Remote workspace path
    /// * `os` - Operating system of the remote host
    pub fn new(
        name: impl Into<String>,
        host: impl Into<String>,
        remote_path: impl Into<String>,
        os: OperatingSystem,
    ) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            remote_path: remote_path.into(),
            os,
            extra_ignores: Vec::new(),
        }
    }

    /// Create a new sync entry with a default remote path based on OS.
    ///
    /// # Arguments
    ///
    /// * `name` - Identifier for the sync entry
    /// * `host` - SSH host string
    /// * `project_name` - Name of the project for the default path
    /// * `os` - Operating system of the remote host
    pub fn with_default_path(
        name: impl Into<String>,
        host: impl Into<String>,
        project_name: &str,
        os: OperatingSystem,
    ) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            remote_path: default_remote_path(os, project_name),
            os,
            extra_ignores: Vec::new(),
        }
    }

    /// Add extra ignore patterns to this entry.
    pub fn with_extra_ignores(mut self, ignores: Vec<String>) -> Self {
        self.extra_ignores = ignores;
        self
    }

    /// Get the full beta URL for Mutagen configuration.
    ///
    /// Returns a string like "user@host:~/workspace/project" suitable for
    /// use in the mutagen.yml beta field.
    pub fn beta_url(&self) -> String {
        format!("{}:{}", self.host, self.remote_path)
    }
}

/// Get the default remote path for an operating system.
///
/// | OS      | Path                        |
/// |---------|-----------------------------|
/// | Linux   | `~/workspace/<project>`     |
/// | macOS   | `~/workspace/<project>`     |
/// | Windows | `C:\workspace\<project>`    |
///
/// # Arguments
///
/// * `os` - The target operating system
/// * `project_name` - Name of the project directory
pub fn default_remote_path(os: OperatingSystem, project_name: &str) -> String {
    match os {
        OperatingSystem::Linux | OperatingSystem::Macos => {
            format!("~/workspace/{}", project_name)
        }
        OperatingSystem::Windows => {
            format!("C:\\workspace\\{}", project_name)
        }
    }
}

/// Configuration for Mutagen synchronization behavior.
///
/// This struct provides fine-grained control over Mutagen settings,
/// including binary location, ignore patterns, and timeouts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct MutagenConfig {
    /// Path to the Mutagen binary.
    ///
    /// Defaults to "mutagen" (looked up in PATH).
    #[serde(default = "default_mutagen_path")]
    pub mutagen_path: PathBuf,

    /// Default ignore patterns applied to all sync entries.
    ///
    /// These are merged with any entry-specific ignores.
    #[serde(default = "default_ignores_vec")]
    pub default_ignores: Vec<String>,

    /// Sync mode for Mutagen sessions.
    ///
    /// Defaults to "two-way-resolved". Other options include:
    /// - "two-way-safe": Requires manual conflict resolution
    /// - "one-way-safe": Alpha to beta only
    /// - "one-way-replica": Alpha to beta, beta is read-only
    #[serde(default = "default_sync_mode")]
    pub sync_mode: String,

    /// Timeout for flush operations in seconds.
    ///
    /// The flush operation blocks until all pending changes are synchronized.
    /// This timeout prevents indefinite hangs.
    #[serde(default = "default_flush_timeout_secs")]
    pub flush_timeout_secs: u64,

    /// Whether to use JSON output format when invoking Mutagen CLI.
    ///
    /// JSON output is easier to parse reliably but may not be available
    /// in older Mutagen versions.
    #[serde(default = "default_use_json_output")]
    pub use_json_output: bool,

    /// Extra arguments to pass to Mutagen commands.
    ///
    /// These are appended to all Mutagen invocations.
    #[serde(default)]
    pub extra_args: Vec<String>,
}

fn default_mutagen_path() -> PathBuf {
    PathBuf::from(DEFAULT_MUTAGEN_BINARY)
}

fn default_ignores_vec() -> Vec<String> {
    DEFAULT_IGNORES.iter().map(|s| (*s).to_string()).collect()
}

fn default_sync_mode() -> String {
    DEFAULT_SYNC_MODE.to_string()
}

fn default_flush_timeout_secs() -> u64 {
    DEFAULT_FLUSH_TIMEOUT_SECS
}

fn default_use_json_output() -> bool {
    true
}

impl Default for MutagenConfig {
    fn default() -> Self {
        Self {
            mutagen_path: default_mutagen_path(),
            default_ignores: default_ignores_vec(),
            sync_mode: default_sync_mode(),
            flush_timeout_secs: DEFAULT_FLUSH_TIMEOUT_SECS,
            use_json_output: true,
            extra_args: Vec::new(),
        }
    }
}

impl MutagenConfig {
    /// Create a configuration suitable for testing.
    ///
    /// Uses shorter timeouts and disables JSON output for simpler mocking.
    pub fn for_testing() -> Self {
        Self {
            flush_timeout_secs: 10,
            use_json_output: false,
            ..Default::default()
        }
    }

    /// Get the flush timeout as a Duration.
    pub fn flush_timeout(&self) -> Duration {
        Duration::from_secs(self.flush_timeout_secs)
    }

    /// Get all ignore patterns for a sync entry.
    ///
    /// Merges the default ignores with any entry-specific ignores.
    pub fn ignores_for_entry(&self, entry: &SyncEntry) -> Vec<String> {
        let mut ignores = self.default_ignores.clone();
        ignores.extend(entry.extra_ignores.iter().cloned());
        ignores
    }

    /// Set a custom Mutagen binary path.
    pub fn with_mutagen_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.mutagen_path = path.into();
        self
    }

    /// Add additional default ignores.
    pub fn with_extra_ignores(mut self, ignores: impl IntoIterator<Item = String>) -> Self {
        self.default_ignores.extend(ignores);
        self
    }

    /// Set the sync mode.
    pub fn with_sync_mode(mut self, mode: impl Into<String>) -> Self {
        self.sync_mode = mode.into();
        self
    }

    /// Set the flush timeout in seconds.
    pub fn with_flush_timeout_secs(mut self, secs: u64) -> Self {
        self.flush_timeout_secs = secs;
        self
    }

    /// Set the conflict-resolution policy.
    ///
    /// This is a structured wrapper that translates the policy into the
    /// corresponding Mutagen sync mode string. Equivalent to calling
    /// [`Self::with_sync_mode`] with [`ConflictResolution::as_mutagen_mode`].
    pub fn with_conflict_resolution(mut self, policy: ConflictResolution) -> Self {
        self.sync_mode = policy.as_mutagen_mode().to_string();
        self
    }

    /// Apply a [`ProjectSyncOverrides`] to this config.
    ///
    /// - If `overrides.replace_default_ignores` is true, the default
    ///   ignores are replaced with `overrides.extra_ignores`.
    /// - Otherwise, `overrides.extra_ignores` are appended to the
    ///   defaults.
    /// - If `overrides.conflict_resolution` is `Some`, the sync mode is
    ///   updated accordingly.
    pub fn apply_overrides(mut self, overrides: &ProjectSyncOverrides) -> Self {
        if overrides.replace_default_ignores {
            self.default_ignores = overrides.extra_ignores.clone();
        } else {
            self.default_ignores.extend(overrides.extra_ignores.iter().cloned());
        }
        if let Some(policy) = overrides.conflict_resolution {
            self.sync_mode = policy.as_mutagen_mode().to_string();
        }
        self
    }
}

/// Per-project sync-ignore + conflict-resolution overrides.
///
/// This struct is loaded from a per-project TOML file
/// (e.g. `.ah/sync-overrides.toml`) and applied on top of a
/// [`MutagenConfig`] via [`MutagenConfig::apply_overrides`]. It lets a
/// project drop or extend the hardcoded default ignores AND pick the
/// conflict-resolution policy without writing raw Mutagen mode strings.
///
/// # Example TOML
///
/// ```toml
/// extra_ignores = ["coverage/", "*.bak", ".turbo/"]
/// replace_default_ignores = false
/// conflict_resolution = "prefer-local"  # or "manual" / "prefer-remote"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSyncOverrides {
    /// Extra ignore patterns to append (or replace) the default list.
    pub extra_ignores: Vec<String>,

    /// If true, the default ignores are dropped and only
    /// `extra_ignores` is used.
    pub replace_default_ignores: bool,

    /// Optional conflict-resolution policy override. When `None`, the
    /// existing `sync_mode` on the config is left unchanged.
    pub conflict_resolution: Option<ConflictResolution>,
}

impl ProjectSyncOverrides {
    /// Load overrides from a TOML file. Returns a default (no-op)
    /// overrides struct if the file does not exist (so projects can
    /// opt in by simply creating the file).
    pub fn load_or_default(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let p = path.as_ref();
        if !p.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(p).map_err(|e| {
            crate::error::MutagenSyncError::ConfigWriteFailed {
                path: p.to_path_buf(),
                message: format!("read failed: {e}"),
            }
        })?;
        Self::from_toml(&content)
    }

    /// Parse overrides from a TOML string.
    pub fn from_toml(content: &str) -> Result<Self> {
        toml::from_str(content).map_err(|e| {
            crate::error::MutagenSyncError::ConfigWriteFailed {
                path: std::path::PathBuf::from("<toml>"),
                message: format!("parse failed: {e}"),
            }
        })
    }
}

/// Fleet configuration for Mutagen sync.
///
/// This is a simplified configuration format that can be used to define
/// multiple sync entries for a fleet of VMs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FleetSyncConfig {
    /// Name of the project (used for default remote paths).
    pub project_name: String,

    /// Path to the local workspace root (alpha).
    ///
    /// If not specified, the current directory is used.
    #[serde(default)]
    pub local_path: Option<PathBuf>,

    /// Mutagen configuration settings.
    #[serde(default)]
    pub mutagen: MutagenConfig,

    /// Sync entries for each remote host.
    #[serde(default)]
    pub entries: Vec<SyncEntry>,
}

impl FleetSyncConfig {
    /// Create a new fleet sync configuration.
    pub fn new(project_name: impl Into<String>) -> Self {
        Self {
            project_name: project_name.into(),
            local_path: None,
            mutagen: MutagenConfig::default(),
            entries: Vec::new(),
        }
    }

    /// Set the local workspace path.
    pub fn with_local_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.local_path = Some(path.into());
        self
    }

    /// Set the Mutagen configuration.
    pub fn with_mutagen_config(mut self, config: MutagenConfig) -> Self {
        self.mutagen = config;
        self
    }

    /// Add a sync entry.
    pub fn with_entry(mut self, entry: SyncEntry) -> Self {
        self.entries.push(entry);
        self
    }

    /// Add multiple sync entries.
    pub fn with_entries(mut self, entries: impl IntoIterator<Item = SyncEntry>) -> Self {
        self.entries.extend(entries);
        self
    }

    /// Add a sync entry with default path based on OS.
    pub fn add_host(&mut self, name: &str, host: &str, os: OperatingSystem) {
        self.entries.push(SyncEntry::with_default_path(
            name,
            host,
            &self.project_name,
            os,
        ));
    }

    /// Get the local path, defaulting to current directory.
    pub fn local_path_or_current(&self) -> PathBuf {
        self.local_path.clone().unwrap_or_else(|| PathBuf::from("."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_remote_path_linux() {
        let path = default_remote_path(OperatingSystem::Linux, "agent-harbor");
        assert_eq!(path, "~/workspace/agent-harbor");
    }

    #[test]
    fn test_default_remote_path_macos() {
        let path = default_remote_path(OperatingSystem::Macos, "agent-harbor");
        assert_eq!(path, "~/workspace/agent-harbor");
    }

    #[test]
    fn test_default_remote_path_windows() {
        let path = default_remote_path(OperatingSystem::Windows, "agent-harbor");
        assert_eq!(path, "C:\\workspace\\agent-harbor");
    }

    #[test]
    fn test_sync_entry_new() {
        let entry = SyncEntry::new(
            "linux-vm",
            "user@192.168.1.100",
            "~/workspace/project",
            OperatingSystem::Linux,
        );

        assert_eq!(entry.name, "linux-vm");
        assert_eq!(entry.host, "user@192.168.1.100");
        assert_eq!(entry.remote_path, "~/workspace/project");
        assert_eq!(entry.os, OperatingSystem::Linux);
        assert!(entry.extra_ignores.is_empty());
    }

    #[test]
    fn test_sync_entry_with_default_path() {
        let entry = SyncEntry::with_default_path(
            "win-vm",
            "admin@win-server",
            "my-project",
            OperatingSystem::Windows,
        );

        assert_eq!(entry.name, "win-vm");
        assert_eq!(entry.remote_path, "C:\\workspace\\my-project");
    }

    #[test]
    fn test_sync_entry_beta_url() {
        let entry = SyncEntry::new(
            "test",
            "user@host.example.com",
            "~/workspace/project",
            OperatingSystem::Linux,
        );

        assert_eq!(
            entry.beta_url(),
            "user@host.example.com:~/workspace/project"
        );
    }

    #[test]
    fn test_mutagen_config_default() {
        let config = MutagenConfig::default();

        assert_eq!(config.mutagen_path, PathBuf::from("mutagen"));
        assert_eq!(config.sync_mode, "two-way-resolved");
        assert_eq!(config.flush_timeout_secs, 120);
        assert!(config.use_json_output);
        assert!(!config.default_ignores.is_empty());
        assert!(config.default_ignores.contains(&".git/".to_string()));
        assert!(config.default_ignores.contains(&"target/".to_string()));
    }

    #[test]
    fn test_mutagen_config_for_testing() {
        let config = MutagenConfig::for_testing();

        assert_eq!(config.flush_timeout_secs, 10);
        assert!(!config.use_json_output);
    }

    #[test]
    fn test_mutagen_config_ignores_for_entry() {
        let config = MutagenConfig::default();
        let entry = SyncEntry::new("test", "user@host", "~/workspace", OperatingSystem::Linux)
            .with_extra_ignores(vec!["*.log".to_string(), "tmp/".to_string()]);

        let ignores = config.ignores_for_entry(&entry);

        // Should contain both default and extra ignores
        assert!(ignores.contains(&".git/".to_string()));
        assert!(ignores.contains(&"*.log".to_string()));
        assert!(ignores.contains(&"tmp/".to_string()));
    }

    #[test]
    fn test_fleet_sync_config() {
        let config = FleetSyncConfig::new("agent-harbor")
            .with_local_path("/home/user/projects/agent-harbor")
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
            ));

        assert_eq!(config.project_name, "agent-harbor");
        assert_eq!(config.entries.len(), 2);
        assert_eq!(config.entries[0].name, "linux-vm");
        assert_eq!(config.entries[1].name, "macos-vm");
    }

    #[test]
    fn test_fleet_sync_config_add_host() {
        let mut config = FleetSyncConfig::new("my-project");
        config.add_host("win-vm", "admin@windows-host", OperatingSystem::Windows);

        assert_eq!(config.entries.len(), 1);
        assert_eq!(config.entries[0].name, "win-vm");
        assert_eq!(config.entries[0].remote_path, "C:\\workspace\\my-project");
    }

    #[test]
    fn test_mutagen_config_serde_roundtrip() {
        let config = MutagenConfig::default()
            .with_mutagen_path("/usr/local/bin/mutagen")
            .with_sync_mode("one-way-safe")
            .with_flush_timeout_secs(60);

        let yaml = serde_yaml::to_string(&config).unwrap();
        let parsed: MutagenConfig = serde_yaml::from_str(&yaml).unwrap();

        assert_eq!(config.mutagen_path, parsed.mutagen_path);
        assert_eq!(config.sync_mode, parsed.sync_mode);
        assert_eq!(config.flush_timeout_secs, parsed.flush_timeout_secs);
    }

    #[test]
    fn test_conflict_resolution_maps_to_mutagen_modes() {
        assert_eq!(ConflictResolution::Manual.as_mutagen_mode(), "two-way-safe");
        assert_eq!(
            ConflictResolution::PreferLocal.as_mutagen_mode(),
            "two-way-resolved"
        );
        assert_eq!(
            ConflictResolution::PreferRemote.as_mutagen_mode(),
            "one-way-replica"
        );
    }

    #[test]
    fn test_conflict_resolution_default_prefer_local() {
        assert_eq!(ConflictResolution::default(), ConflictResolution::PreferLocal);
    }

    #[test]
    fn test_with_conflict_resolution_sets_sync_mode() {
        let cfg = MutagenConfig::default().with_conflict_resolution(ConflictResolution::Manual);
        assert_eq!(cfg.sync_mode, "two-way-safe");

        let cfg = MutagenConfig::default()
            .with_conflict_resolution(ConflictResolution::PreferRemote);
        assert_eq!(cfg.sync_mode, "one-way-replica");
    }

    #[test]
    fn test_project_sync_overrides_default_is_noop() {
        let overrides = ProjectSyncOverrides::default();
        assert!(overrides.extra_ignores.is_empty());
        assert!(!overrides.replace_default_ignores);
        assert!(overrides.conflict_resolution.is_none());

        let base = MutagenConfig::default();
        let base_ignores = base.default_ignores.clone();
        let base_mode = base.sync_mode.clone();
        let applied = base.apply_overrides(&overrides);
        assert_eq!(applied.default_ignores, base_ignores);
        assert_eq!(applied.sync_mode, base_mode);
    }

    #[test]
    fn test_project_sync_overrides_appends_ignores() {
        let overrides = ProjectSyncOverrides {
            extra_ignores: vec!["*.log".to_string(), "coverage/".to_string()],
            replace_default_ignores: false,
            conflict_resolution: None,
        };
        let applied = MutagenConfig::default().apply_overrides(&overrides);
        assert!(applied.default_ignores.contains(&".git/".to_string()));
        assert!(applied.default_ignores.contains(&"*.log".to_string()));
        assert!(applied.default_ignores.contains(&"coverage/".to_string()));
    }

    #[test]
    fn test_project_sync_overrides_replaces_ignores() {
        let overrides = ProjectSyncOverrides {
            extra_ignores: vec!["only-me/".to_string()],
            replace_default_ignores: true,
            conflict_resolution: None,
        };
        let applied = MutagenConfig::default().apply_overrides(&overrides);
        assert_eq!(applied.default_ignores, vec!["only-me/".to_string()]);
    }

    #[test]
    fn test_project_sync_overrides_sets_conflict_policy() {
        let overrides = ProjectSyncOverrides {
            conflict_resolution: Some(ConflictResolution::Manual),
            ..Default::default()
        };
        let applied = MutagenConfig::default().apply_overrides(&overrides);
        assert_eq!(applied.sync_mode, "two-way-safe");
    }

    #[test]
    fn test_project_sync_overrides_from_toml() {
        let toml = r#"
extra_ignores = ["coverage/", "*.bak"]
replace_default_ignores = false
conflict_resolution = "prefer-remote"
"#;
        let overrides = ProjectSyncOverrides::from_toml(toml).unwrap();
        assert_eq!(overrides.extra_ignores.len(), 2);
        assert_eq!(
            overrides.conflict_resolution,
            Some(ConflictResolution::PreferRemote)
        );
    }

    #[test]
    fn test_project_sync_overrides_load_or_default_missing_file() {
        let path = std::env::temp_dir().join(format!(
            "ah-mutagen-sync-overrides-{}.toml",
            uuid::Uuid::new_v4()
        ));
        // Ensure path doesn't exist.
        let _ = std::fs::remove_file(&path);
        let overrides = ProjectSyncOverrides::load_or_default(&path).unwrap();
        assert_eq!(overrides, ProjectSyncOverrides::default());
    }

    #[test]
    fn test_project_sync_overrides_load_or_default_existing_file() {
        let path = std::env::temp_dir().join(format!(
            "ah-mutagen-sync-overrides-{}.toml",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &path,
            r#"extra_ignores = ["x/"]
conflict_resolution = "manual"
"#,
        )
        .unwrap();
        let overrides = ProjectSyncOverrides::load_or_default(&path).unwrap();
        assert_eq!(overrides.extra_ignores, vec!["x/".to_string()]);
        assert_eq!(
            overrides.conflict_resolution,
            Some(ConflictResolution::Manual)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_sync_entry_serde_roundtrip() {
        let entry = SyncEntry::new(
            "test-vm",
            "user@test-host",
            "~/workspace/project",
            OperatingSystem::Linux,
        )
        .with_extra_ignores(vec!["*.tmp".to_string()]);

        let yaml = serde_yaml::to_string(&entry).unwrap();
        let parsed: SyncEntry = serde_yaml::from_str(&yaml).unwrap();

        assert_eq!(entry.name, parsed.name);
        assert_eq!(entry.host, parsed.host);
        assert_eq!(entry.remote_path, parsed.remote_path);
        assert_eq!(entry.os, parsed.os);
        assert_eq!(entry.extra_ignores, parsed.extra_ignores);
    }
}
