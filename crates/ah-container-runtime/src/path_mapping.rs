// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path mapping configuration for container workspaces.
//!
//! This module provides types and utilities for mapping paths between the host filesystem
//! and container filesystem. It supports per-OS default paths following the conventions
//! established in `ah-mutagen-sync` and documented in `Sandbox-Profiles.md`.
//!
//! # Per-OS Path Conventions
//!
//! | OS      | Default Workspace Path      | Path Separator |
//! |---------|-----------------------------|----------------|
//! | Linux   | `~/workspace/<project>`     | `/`            |
//! | macOS   | `~/workspace/<project>`     | `/`            |
//! | Windows | `C:\workspace\<project>`    | `\`            |
//!
//! # Use Cases
//!
//! - **Sandbox Profiles**: Configure workspace mounts for isolated container execution
//! - **Sync Integration**: Align with Mutagen sync target paths
//! - **Devcontainers**: Map project directories into development containers
//! - **Fleet Testing**: Consistent path mapping across cross-OS test fleets
//!
//! # Example
//!
//! ```
//! use ah_container_runtime::path_mapping::{
//!     PathMappingConfig, ContainerOs, default_workspace_path,
//! };
//! use std::path::PathBuf;
//!
//! // Get default workspace path for Linux
//! let linux_path = default_workspace_path(ContainerOs::Linux, "my-project");
//! assert_eq!(linux_path, "~/workspace/my-project");
//!
//! // Build a path mapping configuration
//! let config = PathMappingConfig::builder()
//!     .project_name("my-project")
//!     .host_source(PathBuf::from("/home/user/projects/my-project"))
//!     .container_os(ContainerOs::Linux)
//!     .build();
//!
//! assert_eq!(config.container_workspace(), "~/workspace/my-project");
//! ```
//!
//! # References
//!
//! - Mutagen sync paths: `crates/ah-mutagen-sync/src/config.rs`
//! - Sandbox profiles spec: `specs/Public/Sandbox-Profiles.md`

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Container operating system for path mapping.
///
/// This is a container-specific OS enum that mirrors `ah_domain_types::OperatingSystem`
/// but is self-contained to avoid circular dependencies. It represents the OS running
/// inside the container, which determines the path conventions to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContainerOs {
    /// Linux container (uses POSIX paths: `/workspace/project`)
    #[default]
    Linux,
    /// macOS container (uses POSIX paths: `/workspace/project`)
    Macos,
    /// Windows container (uses Windows paths: `C:\workspace\project`)
    Windows,
}

impl ContainerOs {
    /// Returns the path separator for this OS.
    pub fn path_separator(self) -> char {
        match self {
            Self::Linux | Self::Macos => '/',
            Self::Windows => '\\',
        }
    }

    /// Returns whether this OS uses POSIX-style paths.
    pub fn is_posix(self) -> bool {
        matches!(self, Self::Linux | Self::Macos)
    }

    /// Try to parse from a string (case-insensitive).
    ///
    /// Returns `Some(ContainerOs)` if the string matches a known OS name,
    /// or `None` if unrecognized.
    pub fn try_from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "linux" => Some(Self::Linux),
            "macos" | "darwin" => Some(Self::Macos),
            "windows" | "win" => Some(Self::Windows),
            _ => None,
        }
    }
}

impl std::str::FromStr for ContainerOs {
    type Err = PathMappingError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from_str(s).ok_or_else(|| PathMappingError::InvalidOs(s.to_string()))
    }
}

impl std::fmt::Display for ContainerOs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Linux => write!(f, "linux"),
            Self::Macos => write!(f, "macos"),
            Self::Windows => write!(f, "windows"),
        }
    }
}

/// Default base path for workspaces per OS.
///
/// | OS      | Base Path          |
/// |---------|--------------------|
/// | Linux   | `~/workspace`      |
/// | macOS   | `~/workspace`      |
/// | Windows | `C:\workspace`     |
pub fn default_workspace_base(os: ContainerOs) -> &'static str {
    match os {
        ContainerOs::Linux | ContainerOs::Macos => "~/workspace",
        ContainerOs::Windows => r"C:\workspace",
    }
}

/// Get the default workspace path for an operating system.
///
/// This mirrors the `default_remote_path` function in `ah-mutagen-sync/src/config.rs`
/// to ensure consistent path conventions across sync and container execution.
///
/// | OS      | Path                        |
/// |---------|-----------------------------|
/// | Linux   | `~/workspace/<project>`     |
/// | macOS   | `~/workspace/<project>`     |
/// | Windows | `C:\workspace\<project>`    |
///
/// # Arguments
///
/// * `os` - The target container operating system
/// * `project_name` - Name of the project directory
///
/// # Example
///
/// ```
/// use ah_container_runtime::path_mapping::{default_workspace_path, ContainerOs};
///
/// assert_eq!(default_workspace_path(ContainerOs::Linux, "my-app"), "~/workspace/my-app");
/// assert_eq!(default_workspace_path(ContainerOs::Windows, "my-app"), r"C:\workspace\my-app");
/// ```
pub fn default_workspace_path(os: ContainerOs, project_name: &str) -> String {
    match os {
        ContainerOs::Linux | ContainerOs::Macos => {
            format!("~/workspace/{}", project_name)
        }
        ContainerOs::Windows => {
            format!(r"C:\workspace\{}", project_name)
        }
    }
}

/// Convert a POSIX path to the target OS path format.
///
/// This is useful when you have a path in POSIX format (e.g., from configuration)
/// and need to convert it to the appropriate format for the container OS.
///
/// # Arguments
///
/// * `posix_path` - A path in POSIX format (using `/` separators)
/// * `os` - The target container operating system
///
/// # Example
///
/// ```
/// use ah_container_runtime::path_mapping::{convert_path_to_os, ContainerOs};
///
/// assert_eq!(convert_path_to_os("/workspace/project/src", ContainerOs::Linux), "/workspace/project/src");
/// assert_eq!(convert_path_to_os("/workspace/project/src", ContainerOs::Windows), r"\workspace\project\src");
/// ```
pub fn convert_path_to_os(posix_path: &str, os: ContainerOs) -> String {
    if os.is_posix() {
        posix_path.to_string()
    } else {
        posix_path.replace('/', "\\")
    }
}

/// Mount mode for path mappings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PathMountMode {
    /// Read-only mount (container cannot modify files)
    #[default]
    ReadOnly,
    /// Read-write mount (container can modify files)
    ReadWrite,
}

/// A single path mapping entry.
///
/// Defines how a host path maps to a container path, with optional mode override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct PathMappingEntry {
    /// Source path on the host.
    pub host_path: PathBuf,
    /// Target path inside the container.
    pub container_path: String,
    /// Mount mode (read-only or read-write).
    #[serde(default)]
    pub mode: PathMountMode,
    /// Optional description of this mapping.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl PathMappingEntry {
    /// Create a new read-only path mapping.
    pub fn read_only(host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        Self {
            host_path: host.into(),
            container_path: container.into(),
            mode: PathMountMode::ReadOnly,
            description: None,
        }
    }

    /// Create a new read-write path mapping.
    pub fn read_write(host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        Self {
            host_path: host.into(),
            container_path: container.into(),
            mode: PathMountMode::ReadWrite,
            description: None,
        }
    }

    /// Add a description to this mapping.
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }
}

/// Configuration for path mappings in container execution.
///
/// This struct manages the mapping between host filesystem paths and container
/// filesystem paths. It supports:
///
/// - Per-OS default workspace paths
/// - Custom path mappings for specific directories
/// - Integration with sync profiles (Mutagen)
/// - Sandbox profile workspace configuration
///
/// # Example
///
/// ```
/// use ah_container_runtime::path_mapping::{
///     PathMappingConfig, ContainerOs, PathMappingEntry,
/// };
/// use std::path::PathBuf;
///
/// let config = PathMappingConfig::builder()
///     .project_name("my-project")
///     .host_source(PathBuf::from("/home/user/projects/my-project"))
///     .container_os(ContainerOs::Linux)
///     .add_mapping(PathMappingEntry::read_only(
///         "/nix/store",
///         "/nix/store",
///     ))
///     .build();
///
/// assert_eq!(config.project_name(), "my-project");
/// assert_eq!(config.container_workspace(), "~/workspace/my-project");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct PathMappingConfig {
    /// Name of the project (used for default path generation).
    project_name: String,
    /// Source path on the host filesystem.
    host_source: PathBuf,
    /// Target operating system for the container.
    container_os: ContainerOs,
    /// Custom workspace path override (if None, uses default for OS).
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_override: Option<String>,
    /// Additional path mappings beyond the workspace.
    #[serde(default)]
    additional_mappings: Vec<PathMappingEntry>,
    /// Per-OS workspace path overrides for multi-OS configurations.
    #[serde(default)]
    os_workspace_overrides: HashMap<ContainerOs, String>,
}

impl Default for PathMappingConfig {
    fn default() -> Self {
        Self {
            project_name: String::new(),
            host_source: PathBuf::new(),
            container_os: ContainerOs::Linux,
            workspace_override: None,
            additional_mappings: Vec::new(),
            os_workspace_overrides: HashMap::new(),
        }
    }
}

impl PathMappingConfig {
    /// Create a new builder for `PathMappingConfig`.
    pub fn builder() -> PathMappingConfigBuilder {
        PathMappingConfigBuilder::default()
    }

    /// Create a simple configuration for a project with default paths.
    ///
    /// # Arguments
    ///
    /// * `project_name` - Name of the project
    /// * `host_source` - Path to the project on the host
    /// * `container_os` - Target container operating system
    pub fn simple(
        project_name: impl Into<String>,
        host_source: impl Into<PathBuf>,
        container_os: ContainerOs,
    ) -> Self {
        Self {
            project_name: project_name.into(),
            host_source: host_source.into(),
            container_os,
            workspace_override: None,
            additional_mappings: Vec::new(),
            os_workspace_overrides: HashMap::new(),
        }
    }

    /// Get the project name.
    pub fn project_name(&self) -> &str {
        &self.project_name
    }

    /// Get the host source path.
    pub fn host_source(&self) -> &Path {
        &self.host_source
    }

    /// Get the container operating system.
    pub fn container_os(&self) -> ContainerOs {
        self.container_os
    }

    /// Get the container workspace path.
    ///
    /// Returns the workspace override if set, otherwise generates the default
    /// path based on the container OS and project name.
    pub fn container_workspace(&self) -> String {
        // First check for a specific OS override
        if let Some(override_path) = self.os_workspace_overrides.get(&self.container_os) {
            return override_path.clone();
        }
        // Then check for a general override
        if let Some(override_path) = &self.workspace_override {
            return override_path.clone();
        }
        // Fall back to default
        default_workspace_path(self.container_os, &self.project_name)
    }

    /// Get the container workspace path for a specific OS.
    ///
    /// Useful for multi-OS fleet configurations where different containers
    /// may have different target paths.
    pub fn container_workspace_for_os(&self, os: ContainerOs) -> String {
        // First check for a specific OS override
        if let Some(override_path) = self.os_workspace_overrides.get(&os) {
            return override_path.clone();
        }
        // Then check for a general override (only if same OS or no override)
        if let Some(override_path) = &self.workspace_override {
            // Convert the path to the target OS format
            return convert_path_to_os(override_path, os);
        }
        // Fall back to default
        default_workspace_path(os, &self.project_name)
    }

    /// Get additional path mappings.
    pub fn additional_mappings(&self) -> &[PathMappingEntry] {
        &self.additional_mappings
    }

    /// Set a workspace path override for a specific OS.
    pub fn set_os_workspace_override(&mut self, os: ContainerOs, path: impl Into<String>) {
        self.os_workspace_overrides.insert(os, path.into());
    }

    /// Convert this configuration to a list of mount specifications.
    ///
    /// Returns mount entries suitable for use with the container runtime's
    /// `MountSpec` type.
    pub fn to_mount_entries(&self) -> Vec<(PathBuf, String, PathMountMode)> {
        let mut entries = Vec::new();

        // Primary workspace mount
        entries.push((
            self.host_source.clone(),
            self.container_workspace(),
            PathMountMode::ReadWrite, // Workspace is typically writable
        ));

        // Additional mappings
        for mapping in &self.additional_mappings {
            entries.push((
                mapping.host_path.clone(),
                mapping.container_path.clone(),
                mapping.mode,
            ));
        }

        entries
    }
}

/// Builder for `PathMappingConfig`.
#[derive(Debug, Default)]
pub struct PathMappingConfigBuilder {
    project_name: Option<String>,
    host_source: Option<PathBuf>,
    container_os: ContainerOs,
    workspace_override: Option<String>,
    additional_mappings: Vec<PathMappingEntry>,
    os_workspace_overrides: HashMap<ContainerOs, String>,
}

impl PathMappingConfigBuilder {
    /// Set the project name.
    pub fn project_name(mut self, name: impl Into<String>) -> Self {
        self.project_name = Some(name.into());
        self
    }

    /// Set the host source path.
    pub fn host_source(mut self, path: impl Into<PathBuf>) -> Self {
        self.host_source = Some(path.into());
        self
    }

    /// Set the target container OS.
    pub fn container_os(mut self, os: ContainerOs) -> Self {
        self.container_os = os;
        self
    }

    /// Set a custom workspace path override.
    pub fn workspace_override(mut self, path: impl Into<String>) -> Self {
        self.workspace_override = Some(path.into());
        self
    }

    /// Add a path mapping entry.
    pub fn add_mapping(mut self, entry: PathMappingEntry) -> Self {
        self.additional_mappings.push(entry);
        self
    }

    /// Add a read-only path mapping.
    pub fn add_read_only(self, host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        self.add_mapping(PathMappingEntry::read_only(host, container))
    }

    /// Add a read-write path mapping.
    pub fn add_read_write(self, host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        self.add_mapping(PathMappingEntry::read_write(host, container))
    }

    /// Set a workspace path override for a specific OS.
    pub fn os_workspace_override(mut self, os: ContainerOs, path: impl Into<String>) -> Self {
        self.os_workspace_overrides.insert(os, path.into());
        self
    }

    /// Build the configuration.
    ///
    /// # Panics
    ///
    /// Panics if `project_name` or `host_source` are not set.
    pub fn build(self) -> PathMappingConfig {
        PathMappingConfig {
            project_name: self.project_name.expect("project_name is required"),
            host_source: self.host_source.expect("host_source is required"),
            container_os: self.container_os,
            workspace_override: self.workspace_override,
            additional_mappings: self.additional_mappings,
            os_workspace_overrides: self.os_workspace_overrides,
        }
    }

    /// Try to build the configuration, returning an error if required fields are missing.
    pub fn try_build(self) -> Result<PathMappingConfig, PathMappingError> {
        let project_name =
            self.project_name.ok_or(PathMappingError::MissingField("project_name"))?;
        let host_source = self.host_source.ok_or(PathMappingError::MissingField("host_source"))?;

        Ok(PathMappingConfig {
            project_name,
            host_source,
            container_os: self.container_os,
            workspace_override: self.workspace_override,
            additional_mappings: self.additional_mappings,
            os_workspace_overrides: self.os_workspace_overrides,
        })
    }
}

/// Errors that can occur when building path mapping configurations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathMappingError {
    /// A required field is missing.
    MissingField(&'static str),
    /// An invalid path was provided.
    InvalidPath(String),
    /// An invalid OS was specified.
    InvalidOs(String),
}

impl std::fmt::Display for PathMappingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingField(field) => write!(f, "missing required field: {}", field),
            Self::InvalidPath(path) => write!(f, "invalid path: {}", path),
            Self::InvalidOs(os) => write!(f, "invalid operating system: {}", os),
        }
    }
}

impl std::error::Error for PathMappingError {}

/// Multi-OS path mapping configuration for fleet scenarios.
///
/// This struct holds path mapping configurations for multiple operating systems,
/// allowing a single source project to be mapped to different container paths
/// based on the target OS.
///
/// # Example
///
/// ```
/// use ah_container_runtime::path_mapping::{
///     MultiOsPathMapping, ContainerOs,
/// };
/// use std::path::PathBuf;
///
/// let config = MultiOsPathMapping::new("my-project", PathBuf::from("/host/project"))
///     .with_custom_path(ContainerOs::Windows, r"D:\projects\my-project");
///
/// assert_eq!(config.workspace_for(ContainerOs::Linux), "~/workspace/my-project");
/// assert_eq!(config.workspace_for(ContainerOs::Windows), r"D:\projects\my-project");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct MultiOsPathMapping {
    /// Project name for default path generation.
    project_name: String,
    /// Source path on the host.
    host_source: PathBuf,
    /// Per-OS workspace path overrides.
    #[serde(default)]
    os_paths: HashMap<ContainerOs, String>,
}

impl MultiOsPathMapping {
    /// Create a new multi-OS path mapping configuration.
    pub fn new(project_name: impl Into<String>, host_source: impl Into<PathBuf>) -> Self {
        Self {
            project_name: project_name.into(),
            host_source: host_source.into(),
            os_paths: HashMap::new(),
        }
    }

    /// Add a custom workspace path for a specific OS.
    pub fn with_custom_path(mut self, os: ContainerOs, path: impl Into<String>) -> Self {
        self.os_paths.insert(os, path.into());
        self
    }

    /// Get the project name.
    pub fn project_name(&self) -> &str {
        &self.project_name
    }

    /// Get the host source path.
    pub fn host_source(&self) -> &Path {
        &self.host_source
    }

    /// Get the workspace path for a specific OS.
    ///
    /// Returns the custom path if set, otherwise the default path for that OS.
    pub fn workspace_for(&self, os: ContainerOs) -> String {
        self.os_paths
            .get(&os)
            .cloned()
            .unwrap_or_else(|| default_workspace_path(os, &self.project_name))
    }

    /// Convert to a `PathMappingConfig` for a specific OS.
    pub fn to_config_for(&self, os: ContainerOs) -> PathMappingConfig {
        let mut config = PathMappingConfig::simple(&self.project_name, &self.host_source, os);

        // Apply all OS overrides
        for (os, path) in &self.os_paths {
            config.set_os_workspace_override(*os, path.clone());
        }

        config
    }

    /// Get all configured OS-specific paths.
    pub fn os_paths(&self) -> &HashMap<ContainerOs, String> {
        &self.os_paths
    }
}

// ============================================================================
// Integration with MountSpec
// ============================================================================

use crate::MountSpec;

impl PathMappingConfig {
    /// Convert this path mapping configuration to container runtime MountSpec entries.
    ///
    /// This method generates `MountSpec` entries that can be passed directly to
    /// `Runtime::start_container()`. The workspace mount is always read-write to
    /// allow code execution and modification.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_container_runtime::path_mapping::{PathMappingConfig, ContainerOs};
    /// use std::path::PathBuf;
    ///
    /// let config = PathMappingConfig::builder()
    ///     .project_name("my-project")
    ///     .host_source(PathBuf::from("/home/user/project"))
    ///     .container_os(ContainerOs::Linux)
    ///     .add_read_only("/nix/store", "/nix/store")
    ///     .build();
    ///
    /// let mounts = config.to_mount_specs();
    /// assert_eq!(mounts.len(), 2);
    /// ```
    pub fn to_mount_specs(&self) -> Vec<MountSpec> {
        let mut mounts = Vec::new();

        // Primary workspace mount (read-write for code execution)
        mounts.push(MountSpec::read_write(
            &self.host_source,
            PathBuf::from(self.container_workspace()),
        ));

        // Additional mappings
        for mapping in &self.additional_mappings {
            let mount = match mapping.mode {
                PathMountMode::ReadOnly => {
                    MountSpec::read_only(&mapping.host_path, PathBuf::from(&mapping.container_path))
                }
                PathMountMode::ReadWrite => MountSpec::read_write(
                    &mapping.host_path,
                    PathBuf::from(&mapping.container_path),
                ),
            };
            mounts.push(mount);
        }

        mounts
    }

    /// Convert this configuration to MountSpec entries for a specific OS.
    ///
    /// Similar to `to_mount_specs()` but uses the workspace path appropriate
    /// for the specified operating system.
    pub fn to_mount_specs_for_os(&self, os: ContainerOs) -> Vec<MountSpec> {
        let mut mounts = Vec::new();

        // Primary workspace mount for the specified OS
        mounts.push(MountSpec::read_write(
            &self.host_source,
            PathBuf::from(self.container_workspace_for_os(os)),
        ));

        // Additional mappings (path conversion if needed)
        for mapping in &self.additional_mappings {
            let container_path = if os.is_posix() {
                mapping.container_path.clone()
            } else {
                convert_path_to_os(&mapping.container_path, os)
            };

            let mount = match mapping.mode {
                PathMountMode::ReadOnly => {
                    MountSpec::read_only(&mapping.host_path, PathBuf::from(container_path))
                }
                PathMountMode::ReadWrite => {
                    MountSpec::read_write(&mapping.host_path, PathBuf::from(container_path))
                }
            };
            mounts.push(mount);
        }

        mounts
    }
}

impl MultiOsPathMapping {
    /// Convert to MountSpec entries for a specific OS.
    ///
    /// Returns a vector of mount specifications with the workspace path
    /// appropriate for the specified operating system.
    pub fn to_mount_specs_for(&self, os: ContainerOs) -> Vec<MountSpec> {
        vec![MountSpec::read_write(
            &self.host_source,
            PathBuf::from(self.workspace_for(os)),
        )]
    }
}

impl PathMappingEntry {
    /// Convert this entry to a MountSpec.
    pub fn to_mount_spec(&self) -> MountSpec {
        match self.mode {
            PathMountMode::ReadOnly => {
                MountSpec::read_only(&self.host_path, PathBuf::from(&self.container_path))
            }
            PathMountMode::ReadWrite => {
                MountSpec::read_write(&self.host_path, PathBuf::from(&self.container_path))
            }
        }
    }
}

/// Create standard Nix store passthrough mount.
///
/// Returns a read-only mount for `/nix/store` that allows Nix-built binaries
/// to be executed inside containers without copying the store.
///
/// # Example
///
/// ```
/// use ah_container_runtime::path_mapping::nix_store_passthrough;
///
/// let mount = nix_store_passthrough();
/// assert_eq!(mount.host_path.to_str(), Some("/nix/store"));
/// assert_eq!(mount.container_path, "/nix/store");
/// ```
pub fn nix_store_passthrough() -> PathMappingEntry {
    PathMappingEntry::read_only("/nix/store", "/nix/store")
        .with_description("Nix store passthrough for reproducible builds")
}

/// Create standard /tmp tmpfs overlay.
///
/// Returns a path mapping entry for a tmpfs mount at /tmp, which provides
/// isolated temporary storage for each container.
///
/// Note: This returns a PathMappingEntry but tmpfs mounts require special
/// handling via MountMode::Tmpfs. Use this for documentation/planning purposes.
pub fn tmp_tmpfs_overlay() -> PathMappingEntry {
    PathMappingEntry::read_write("/tmp", "/tmp").with_description("Isolated tmpfs for /tmp")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MountMode;

    // -------------------------------------------------------------------------
    // ContainerOs tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_container_os_path_separator() {
        assert_eq!(ContainerOs::Linux.path_separator(), '/');
        assert_eq!(ContainerOs::Macos.path_separator(), '/');
        assert_eq!(ContainerOs::Windows.path_separator(), '\\');
    }

    #[test]
    fn test_container_os_is_posix() {
        assert!(ContainerOs::Linux.is_posix());
        assert!(ContainerOs::Macos.is_posix());
        assert!(!ContainerOs::Windows.is_posix());
    }

    #[test]
    fn test_container_os_try_from_str() {
        assert_eq!(ContainerOs::try_from_str("linux"), Some(ContainerOs::Linux));
        assert_eq!(ContainerOs::try_from_str("LINUX"), Some(ContainerOs::Linux));
        assert_eq!(ContainerOs::try_from_str("macos"), Some(ContainerOs::Macos));
        assert_eq!(
            ContainerOs::try_from_str("darwin"),
            Some(ContainerOs::Macos)
        );
        assert_eq!(
            ContainerOs::try_from_str("windows"),
            Some(ContainerOs::Windows)
        );
        assert_eq!(ContainerOs::try_from_str("win"), Some(ContainerOs::Windows));
        assert_eq!(ContainerOs::try_from_str("unknown"), None);
    }

    #[test]
    fn test_container_os_from_str_trait() {
        use std::str::FromStr;

        assert_eq!(ContainerOs::from_str("linux").unwrap(), ContainerOs::Linux);
        assert_eq!(
            ContainerOs::from_str("windows").unwrap(),
            ContainerOs::Windows
        );
        assert!(ContainerOs::from_str("unknown").is_err());
    }

    #[test]
    fn test_container_os_display() {
        assert_eq!(ContainerOs::Linux.to_string(), "linux");
        assert_eq!(ContainerOs::Macos.to_string(), "macos");
        assert_eq!(ContainerOs::Windows.to_string(), "windows");
    }

    // -------------------------------------------------------------------------
    // default_workspace_path tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_default_workspace_path_linux() {
        let path = default_workspace_path(ContainerOs::Linux, "agent-harbor");
        assert_eq!(path, "~/workspace/agent-harbor");
    }

    #[test]
    fn test_default_workspace_path_macos() {
        let path = default_workspace_path(ContainerOs::Macos, "agent-harbor");
        assert_eq!(path, "~/workspace/agent-harbor");
    }

    #[test]
    fn test_default_workspace_path_windows() {
        let path = default_workspace_path(ContainerOs::Windows, "agent-harbor");
        assert_eq!(path, r"C:\workspace\agent-harbor");
    }

    // -------------------------------------------------------------------------
    // convert_path_to_os tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_convert_path_to_os_posix() {
        let path = "/workspace/project/src";
        assert_eq!(convert_path_to_os(path, ContainerOs::Linux), path);
        assert_eq!(convert_path_to_os(path, ContainerOs::Macos), path);
    }

    #[test]
    fn test_convert_path_to_os_windows() {
        let path = "/workspace/project/src";
        assert_eq!(
            convert_path_to_os(path, ContainerOs::Windows),
            r"\workspace\project\src"
        );
    }

    // -------------------------------------------------------------------------
    // PathMappingEntry tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_path_mapping_entry_read_only() {
        let entry = PathMappingEntry::read_only("/nix/store", "/nix/store");
        assert_eq!(entry.host_path, PathBuf::from("/nix/store"));
        assert_eq!(entry.container_path, "/nix/store");
        assert_eq!(entry.mode, PathMountMode::ReadOnly);
        assert!(entry.description.is_none());
    }

    #[test]
    fn test_path_mapping_entry_read_write() {
        let entry = PathMappingEntry::read_write("/home/user/data", "/data");
        assert_eq!(entry.mode, PathMountMode::ReadWrite);
    }

    #[test]
    fn test_path_mapping_entry_with_description() {
        let entry = PathMappingEntry::read_only("/nix/store", "/nix/store")
            .with_description("Nix store passthrough");
        assert_eq!(entry.description, Some("Nix store passthrough".to_string()));
    }

    // -------------------------------------------------------------------------
    // PathMappingConfig tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_path_mapping_config_builder() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/projects/my-project"))
            .container_os(ContainerOs::Linux)
            .build();

        assert_eq!(config.project_name(), "my-project");
        assert_eq!(
            config.host_source(),
            Path::new("/home/user/projects/my-project")
        );
        assert_eq!(config.container_os(), ContainerOs::Linux);
        assert_eq!(config.container_workspace(), "~/workspace/my-project");
    }

    #[test]
    fn test_path_mapping_config_workspace_override() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/projects/my-project"))
            .container_os(ContainerOs::Linux)
            .workspace_override("/custom/workspace")
            .build();

        assert_eq!(config.container_workspace(), "/custom/workspace");
    }

    #[test]
    fn test_path_mapping_config_os_workspace_override() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/projects"))
            .container_os(ContainerOs::Linux)
            .os_workspace_override(ContainerOs::Windows, r"D:\projects\my-project")
            .build();

        // Default OS uses default path
        assert_eq!(config.container_workspace(), "~/workspace/my-project");

        // Windows has override
        assert_eq!(
            config.container_workspace_for_os(ContainerOs::Windows),
            r"D:\projects\my-project"
        );
    }

    #[test]
    fn test_path_mapping_config_simple() {
        let config = PathMappingConfig::simple(
            "test-project",
            PathBuf::from("/host/path"),
            ContainerOs::Macos,
        );

        assert_eq!(config.project_name(), "test-project");
        assert_eq!(config.container_os(), ContainerOs::Macos);
        assert_eq!(config.container_workspace(), "~/workspace/test-project");
    }

    #[test]
    fn test_path_mapping_config_additional_mappings() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/project"))
            .container_os(ContainerOs::Linux)
            .add_read_only("/nix/store", "/nix/store")
            .add_read_write("/tmp/cache", "/cache")
            .build();

        let mappings = config.additional_mappings();
        assert_eq!(mappings.len(), 2);
        assert_eq!(mappings[0].mode, PathMountMode::ReadOnly);
        assert_eq!(mappings[1].mode, PathMountMode::ReadWrite);
    }

    #[test]
    fn test_path_mapping_config_to_mount_entries() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/project"))
            .container_os(ContainerOs::Linux)
            .add_read_only("/nix/store", "/nix/store")
            .build();

        let entries = config.to_mount_entries();
        assert_eq!(entries.len(), 2);

        // First entry is the workspace
        assert_eq!(entries[0].0, PathBuf::from("/home/user/project"));
        assert_eq!(entries[0].1, "~/workspace/my-project");
        assert_eq!(entries[0].2, PathMountMode::ReadWrite);

        // Second entry is the additional mapping
        assert_eq!(entries[1].0, PathBuf::from("/nix/store"));
        assert_eq!(entries[1].1, "/nix/store");
        assert_eq!(entries[1].2, PathMountMode::ReadOnly);
    }

    #[test]
    fn test_path_mapping_config_try_build_missing_project_name() {
        let result = PathMappingConfig::builder().host_source(PathBuf::from("/path")).try_build();

        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            PathMappingError::MissingField("project_name")
        );
    }

    #[test]
    fn test_path_mapping_config_try_build_missing_host_source() {
        let result = PathMappingConfig::builder().project_name("test").try_build();

        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            PathMappingError::MissingField("host_source")
        );
    }

    // -------------------------------------------------------------------------
    // MultiOsPathMapping tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_multi_os_path_mapping_default() {
        let config = MultiOsPathMapping::new("my-project", PathBuf::from("/host/project"));

        assert_eq!(
            config.workspace_for(ContainerOs::Linux),
            "~/workspace/my-project"
        );
        assert_eq!(
            config.workspace_for(ContainerOs::Macos),
            "~/workspace/my-project"
        );
        assert_eq!(
            config.workspace_for(ContainerOs::Windows),
            r"C:\workspace\my-project"
        );
    }

    #[test]
    fn test_multi_os_path_mapping_custom_paths() {
        let config = MultiOsPathMapping::new("my-project", PathBuf::from("/host/project"))
            .with_custom_path(ContainerOs::Windows, r"D:\projects\my-project")
            .with_custom_path(ContainerOs::Macos, "/Users/Shared/projects/my-project");

        assert_eq!(
            config.workspace_for(ContainerOs::Linux),
            "~/workspace/my-project"
        );
        assert_eq!(
            config.workspace_for(ContainerOs::Macos),
            "/Users/Shared/projects/my-project"
        );
        assert_eq!(
            config.workspace_for(ContainerOs::Windows),
            r"D:\projects\my-project"
        );
    }

    #[test]
    fn test_multi_os_path_mapping_to_config() {
        let multi_config = MultiOsPathMapping::new("my-project", PathBuf::from("/host/project"))
            .with_custom_path(ContainerOs::Windows, r"D:\projects\my-project");

        let linux_config = multi_config.to_config_for(ContainerOs::Linux);
        assert_eq!(linux_config.container_os(), ContainerOs::Linux);
        assert_eq!(linux_config.container_workspace(), "~/workspace/my-project");

        let windows_config = multi_config.to_config_for(ContainerOs::Windows);
        assert_eq!(windows_config.container_os(), ContainerOs::Windows);
        assert_eq!(
            windows_config.container_workspace(),
            r"D:\projects\my-project"
        );
    }

    // -------------------------------------------------------------------------
    // Serde tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_path_mapping_config_serde_roundtrip() {
        let config = PathMappingConfig::builder()
            .project_name("test-project")
            .host_source(PathBuf::from("/home/user/project"))
            .container_os(ContainerOs::Linux)
            .add_read_only("/nix/store", "/nix/store")
            .build();

        let json = serde_json::to_string(&config).expect("serialize");
        let parsed: PathMappingConfig = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(config.project_name(), parsed.project_name());
        assert_eq!(config.host_source(), parsed.host_source());
        assert_eq!(config.container_os(), parsed.container_os());
        assert_eq!(
            config.additional_mappings().len(),
            parsed.additional_mappings().len()
        );
    }

    #[test]
    fn test_multi_os_path_mapping_serde_roundtrip() {
        let config = MultiOsPathMapping::new("my-project", PathBuf::from("/host/project"))
            .with_custom_path(ContainerOs::Windows, r"D:\projects\my-project");

        let yaml = serde_yaml::to_string(&config).expect("serialize");
        let parsed: MultiOsPathMapping = serde_yaml::from_str(&yaml).expect("deserialize");

        assert_eq!(config.project_name(), parsed.project_name());
        assert_eq!(config.host_source(), parsed.host_source());
        assert_eq!(
            config.workspace_for(ContainerOs::Windows),
            parsed.workspace_for(ContainerOs::Windows)
        );
    }

    #[test]
    fn test_container_os_serde() {
        let linux = ContainerOs::Linux;
        let json = serde_json::to_string(&linux).expect("serialize");
        assert_eq!(json, "\"linux\"");

        let parsed: ContainerOs = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, ContainerOs::Linux);
    }

    #[test]
    fn test_path_mount_mode_serde() {
        let ro = PathMountMode::ReadOnly;
        let json = serde_json::to_string(&ro).expect("serialize");
        assert_eq!(json, "\"readonly\"");

        let parsed: PathMountMode = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, PathMountMode::ReadOnly);
    }

    // -------------------------------------------------------------------------
    // PathMappingError tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_path_mapping_error_display() {
        let err = PathMappingError::MissingField("test_field");
        assert_eq!(err.to_string(), "missing required field: test_field");

        let err = PathMappingError::InvalidPath("/bad/path".to_string());
        assert_eq!(err.to_string(), "invalid path: /bad/path");

        let err = PathMappingError::InvalidOs("unknown".to_string());
        assert_eq!(err.to_string(), "invalid operating system: unknown");
    }

    // -------------------------------------------------------------------------
    // MountSpec integration tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_path_mapping_config_to_mount_specs() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/project"))
            .container_os(ContainerOs::Linux)
            .add_read_only("/nix/store", "/nix/store")
            .build();

        let mounts = config.to_mount_specs();
        assert_eq!(mounts.len(), 2);

        // First mount is the workspace (read-write)
        assert_eq!(mounts[0].source, PathBuf::from("/home/user/project"));
        assert_eq!(mounts[0].target, PathBuf::from("~/workspace/my-project"));
        assert_eq!(mounts[0].mode, MountMode::ReadWrite);

        // Second mount is /nix/store (read-only)
        assert_eq!(mounts[1].source, PathBuf::from("/nix/store"));
        assert_eq!(mounts[1].target, PathBuf::from("/nix/store"));
        assert_eq!(mounts[1].mode, MountMode::ReadOnly);
    }

    #[test]
    fn test_path_mapping_config_to_mount_specs_for_os() {
        let config = PathMappingConfig::builder()
            .project_name("my-project")
            .host_source(PathBuf::from("/home/user/project"))
            .container_os(ContainerOs::Linux)
            .os_workspace_override(ContainerOs::Windows, r"D:\projects\my-project")
            .build();

        let linux_mounts = config.to_mount_specs_for_os(ContainerOs::Linux);
        assert_eq!(
            linux_mounts[0].target,
            PathBuf::from("~/workspace/my-project")
        );

        let windows_mounts = config.to_mount_specs_for_os(ContainerOs::Windows);
        assert_eq!(
            windows_mounts[0].target,
            PathBuf::from(r"D:\projects\my-project")
        );
    }

    #[test]
    fn test_multi_os_path_mapping_to_mount_specs() {
        let config = MultiOsPathMapping::new("my-project", PathBuf::from("/host/project"))
            .with_custom_path(ContainerOs::Windows, r"D:\work\my-project");

        let linux_mounts = config.to_mount_specs_for(ContainerOs::Linux);
        assert_eq!(linux_mounts.len(), 1);
        assert_eq!(
            linux_mounts[0].target,
            PathBuf::from("~/workspace/my-project")
        );

        let windows_mounts = config.to_mount_specs_for(ContainerOs::Windows);
        assert_eq!(
            windows_mounts[0].target,
            PathBuf::from(r"D:\work\my-project")
        );
    }

    #[test]
    fn test_path_mapping_entry_to_mount_spec() {
        let entry = PathMappingEntry::read_only("/host/data", "/container/data");
        let mount = entry.to_mount_spec();

        assert_eq!(mount.source, PathBuf::from("/host/data"));
        assert_eq!(mount.target, PathBuf::from("/container/data"));
        assert_eq!(mount.mode, MountMode::ReadOnly);
    }

    #[test]
    fn test_nix_store_passthrough() {
        let entry = nix_store_passthrough();
        assert_eq!(entry.host_path, PathBuf::from("/nix/store"));
        assert_eq!(entry.container_path, "/nix/store");
        assert_eq!(entry.mode, PathMountMode::ReadOnly);
        assert!(entry.description.is_some());
    }

    #[test]
    fn test_tmp_tmpfs_overlay() {
        let entry = tmp_tmpfs_overlay();
        assert_eq!(entry.host_path, PathBuf::from("/tmp"));
        assert_eq!(entry.container_path, "/tmp");
        assert!(entry.description.is_some());
    }
}
