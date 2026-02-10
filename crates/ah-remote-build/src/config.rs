// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for remote build execution.
//!
//! This module provides configuration types for defining build profiles
//! per operating system and host-specific overrides. Profiles specify
//! the build commands and environment for each target OS.
//!
//! # Per-OS Build Profiles
//!
//! | OS      | Default Build Command                        |
//! |---------|----------------------------------------------|
//! | Linux   | `nix develop --command cargo build`          |
//! | macOS   | `nix develop --command cargo build`          |
//! | Windows | `cargo build`                                |
//!
//! # Configuration Example (TOML)
//!
//! ```toml
//! [profiles.linux]
//! build-command = "nix develop --command cargo build"
//! test-command = "nix develop --command cargo test"
//! env = { RUST_BACKTRACE = "1" }
//!
//! [profiles.macos]
//! build-command = "nix develop --command cargo build"
//! test-command = "nix develop --command cargo test"
//!
//! [profiles.windows]
//! build-command = "cargo build"
//! test-command = "cargo test"
//!
//! [[host-overrides]]
//! host = "special-linux-vm"
//! build-command = "make build"
//! ```
//!
//! # References
//!
//! - Nix flakes: <https://nixos.wiki/wiki/Flakes>
//! - Cargo build: <https://doc.rust-lang.org/cargo/commands/cargo-build.html>

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use serde::{Deserialize, Serialize};

/// Default build command for Linux (uses Nix dev shell).
pub const DEFAULT_BUILD_COMMAND_LINUX: &str = "nix develop --command cargo build";

/// Default build command for macOS (uses Nix dev shell).
pub const DEFAULT_BUILD_COMMAND_MACOS: &str = "nix develop --command cargo build";

/// Default build command for Windows (direct cargo, assumes rustup toolchain).
pub const DEFAULT_BUILD_COMMAND_WINDOWS: &str = "cargo build";

/// Default test command for Linux.
pub const DEFAULT_TEST_COMMAND_LINUX: &str = "nix develop --command cargo test";

/// Default test command for macOS.
pub const DEFAULT_TEST_COMMAND_MACOS: &str = "nix develop --command cargo test";

/// Default test command for Windows.
pub const DEFAULT_TEST_COMMAND_WINDOWS: &str = "cargo test";

/// Default build timeout in seconds.
pub const DEFAULT_BUILD_TIMEOUT_SECS: u64 = 600;

/// Default test timeout in seconds.
pub const DEFAULT_TEST_TIMEOUT_SECS: u64 = 600;

/// Default flush timeout in seconds.
pub const DEFAULT_FLUSH_TIMEOUT_SECS: u64 = 120;

/// Build profile configuration for a specific operating system.
///
/// Each profile defines the commands to run for building and testing,
/// along with optional environment variables to forward to the remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct BuildProfile {
    /// Command to execute for building.
    ///
    /// This is the shell command that will be run on the remote host.
    /// For Linux/macOS, this typically uses `nix develop --command`.
    /// For Windows, this is usually `cargo build` directly.
    pub build_command: String,

    /// Command to execute for testing.
    ///
    /// Similar to build_command but for running tests.
    pub test_command: String,

    /// Environment variables to forward to the remote build.
    ///
    /// These are set in the shell before executing the build command.
    /// Useful for passing RUST_BACKTRACE, feature flags, etc.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Additional arguments to append to the build command.
    #[serde(default)]
    pub extra_build_args: Vec<String>,

    /// Additional arguments to append to the test command.
    #[serde(default)]
    pub extra_test_args: Vec<String>,

    /// Working directory relative to the synced workspace root.
    ///
    /// If not specified, commands run from the workspace root.
    #[serde(default)]
    pub working_dir: Option<String>,
}

impl BuildProfile {
    /// Create a new build profile with the given commands.
    pub fn new(build_command: impl Into<String>, test_command: impl Into<String>) -> Self {
        Self {
            build_command: build_command.into(),
            test_command: test_command.into(),
            env: HashMap::new(),
            extra_build_args: Vec::new(),
            extra_test_args: Vec::new(),
            working_dir: None,
        }
    }

    /// Create the default profile for an operating system.
    pub fn for_os(os: OperatingSystem) -> Self {
        match os {
            OperatingSystem::Linux => {
                Self::new(DEFAULT_BUILD_COMMAND_LINUX, DEFAULT_TEST_COMMAND_LINUX)
            }
            OperatingSystem::Macos => {
                Self::new(DEFAULT_BUILD_COMMAND_MACOS, DEFAULT_TEST_COMMAND_MACOS)
            }
            OperatingSystem::Windows => {
                Self::new(DEFAULT_BUILD_COMMAND_WINDOWS, DEFAULT_TEST_COMMAND_WINDOWS)
            }
        }
    }

    /// Add an environment variable to the profile.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Add multiple environment variables.
    pub fn with_envs(mut self, envs: impl IntoIterator<Item = (String, String)>) -> Self {
        self.env.extend(envs);
        self
    }

    /// Set extra build arguments.
    pub fn with_extra_build_args(mut self, args: Vec<String>) -> Self {
        self.extra_build_args = args;
        self
    }

    /// Set extra test arguments.
    pub fn with_extra_test_args(mut self, args: Vec<String>) -> Self {
        self.extra_test_args = args;
        self
    }

    /// Set the working directory.
    pub fn with_working_dir(mut self, dir: impl Into<String>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Generate the full build command including environment variables and extra args.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - The remote workspace path to cd into.
    ///
    /// # Returns
    ///
    /// The complete shell command to execute.
    pub fn generate_build_command(&self, workspace_path: &str) -> String {
        self.generate_command(workspace_path, &self.build_command, &self.extra_build_args)
    }

    /// Generate the full test command including environment variables and extra args.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - The remote workspace path to cd into.
    /// * `test_name` - Optional test name filter.
    ///
    /// # Returns
    ///
    /// The complete shell command to execute.
    pub fn generate_test_command(&self, workspace_path: &str, test_name: Option<&str>) -> String {
        let mut args = self.extra_test_args.clone();

        // Add test name filter if specified
        if let Some(name) = test_name {
            // For cargo test, we can add the test name directly
            // The exact format depends on the test command
            if self.test_command.contains("cargo test") {
                args.push(name.to_string());
            } else {
                // For other test runners, pass as an argument
                args.push(format!("--test={}", name));
            }
        }

        self.generate_command(workspace_path, &self.test_command, &args)
    }

    /// Generate a command with environment setup and working directory.
    fn generate_command(
        &self,
        workspace_path: &str,
        base_command: &str,
        extra_args: &[String],
    ) -> String {
        let mut parts = Vec::new();

        // Change to the workspace directory
        let work_dir = if let Some(ref subdir) = self.working_dir {
            format!("{}/{}", workspace_path, subdir)
        } else {
            workspace_path.to_string()
        };
        parts.push(format!("cd {}", shell_escape(&work_dir)));

        // Set environment variables
        for (key, value) in &self.env {
            parts.push(format!("export {}={}", key, shell_escape(value)));
        }

        // Build the command with extra args
        let mut command = base_command.to_string();
        if !extra_args.is_empty() {
            command.push(' ');
            command.push_str(&extra_args.join(" "));
        }
        parts.push(command);

        // Join all parts with && for sequential execution
        parts.join(" && ")
    }
}

/// Escape a string for use in a shell command.
fn shell_escape(s: &str) -> String {
    // Simple escaping: wrap in single quotes and escape any single quotes within
    if s.contains('\'') {
        format!("'{}'", s.replace('\'', "'\\''"))
    } else {
        format!("'{}'", s)
    }
}

/// Host-specific build configuration override.
///
/// This allows overriding the default profile for specific hosts
/// that may have different build requirements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HostOverride {
    /// Host name or pattern to match.
    pub host: String,

    /// Override build command (if specified).
    #[serde(default)]
    pub build_command: Option<String>,

    /// Override test command (if specified).
    #[serde(default)]
    pub test_command: Option<String>,

    /// Additional environment variables for this host.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Remote workspace path override.
    #[serde(default)]
    pub workspace_path: Option<String>,
}

impl HostOverride {
    /// Create a new host override.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            build_command: None,
            test_command: None,
            env: HashMap::new(),
            workspace_path: None,
        }
    }

    /// Set the build command override.
    pub fn with_build_command(mut self, cmd: impl Into<String>) -> Self {
        self.build_command = Some(cmd.into());
        self
    }

    /// Set the test command override.
    pub fn with_test_command(mut self, cmd: impl Into<String>) -> Self {
        self.test_command = Some(cmd.into());
        self
    }

    /// Set the workspace path override.
    pub fn with_workspace_path(mut self, path: impl Into<String>) -> Self {
        self.workspace_path = Some(path.into());
        self
    }

    /// Apply this override to a base profile.
    pub fn apply_to(&self, mut profile: BuildProfile) -> BuildProfile {
        if let Some(ref cmd) = self.build_command {
            profile.build_command = cmd.clone();
        }
        if let Some(ref cmd) = self.test_command {
            profile.test_command = cmd.clone();
        }
        // Merge environment variables (override takes precedence)
        for (key, value) in &self.env {
            profile.env.insert(key.clone(), value.clone());
        }
        profile
    }

    /// Check if this override matches the given host.
    pub fn matches(&self, host: &str) -> bool {
        // Simple exact match for now; could add glob/regex support later
        self.host == host
    }
}

/// Complete configuration for remote build execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RemoteBuildConfig {
    /// Project name (used for log file naming).
    #[serde(default = "default_project_name")]
    pub project_name: String,

    /// Directory for storing build logs.
    #[serde(default = "default_log_dir")]
    pub log_dir: PathBuf,

    /// Per-OS build profiles.
    ///
    /// Keys are OS names: "linux", "macos", "windows".
    #[serde(default = "default_profiles")]
    pub profiles: HashMap<String, BuildProfile>,

    /// Host-specific overrides.
    #[serde(default)]
    pub host_overrides: Vec<HostOverride>,

    /// Default build timeout in seconds.
    #[serde(default = "default_build_timeout_secs")]
    pub build_timeout_secs: u64,

    /// Default test timeout in seconds.
    #[serde(default = "default_test_timeout_secs")]
    pub test_timeout_secs: u64,

    /// Mutagen flush timeout in seconds.
    #[serde(default = "default_flush_timeout_secs")]
    pub flush_timeout_secs: u64,

    /// Whether to skip Mutagen flush before build.
    ///
    /// Useful for debugging or when sync is managed externally.
    #[serde(default)]
    pub skip_flush: bool,

    /// Environment variables to forward to all builds.
    ///
    /// These are merged with profile-specific env vars.
    #[serde(default)]
    pub global_env: HashMap<String, String>,
}

fn default_project_name() -> String {
    "project".to_string()
}

fn default_log_dir() -> PathBuf {
    PathBuf::from("logs/remote-builds")
}

fn default_profiles() -> HashMap<String, BuildProfile> {
    let mut profiles = HashMap::new();
    profiles.insert(
        "linux".to_string(),
        BuildProfile::for_os(OperatingSystem::Linux),
    );
    profiles.insert(
        "macos".to_string(),
        BuildProfile::for_os(OperatingSystem::Macos),
    );
    profiles.insert(
        "windows".to_string(),
        BuildProfile::for_os(OperatingSystem::Windows),
    );
    profiles
}

fn default_build_timeout_secs() -> u64 {
    DEFAULT_BUILD_TIMEOUT_SECS
}

fn default_test_timeout_secs() -> u64 {
    DEFAULT_TEST_TIMEOUT_SECS
}

fn default_flush_timeout_secs() -> u64 {
    DEFAULT_FLUSH_TIMEOUT_SECS
}

impl Default for RemoteBuildConfig {
    fn default() -> Self {
        Self {
            project_name: default_project_name(),
            log_dir: default_log_dir(),
            profiles: default_profiles(),
            host_overrides: Vec::new(),
            build_timeout_secs: DEFAULT_BUILD_TIMEOUT_SECS,
            test_timeout_secs: DEFAULT_TEST_TIMEOUT_SECS,
            flush_timeout_secs: DEFAULT_FLUSH_TIMEOUT_SECS,
            skip_flush: false,
            global_env: HashMap::new(),
        }
    }
}

impl RemoteBuildConfig {
    /// Create a new configuration with the given project name.
    pub fn new(project_name: impl Into<String>) -> Self {
        Self {
            project_name: project_name.into(),
            ..Default::default()
        }
    }

    /// Load configuration from a TOML file.
    pub fn from_file(path: &std::path::Path) -> crate::error::Result<Self> {
        let content = std::fs::read_to_string(path)?;
        let config: Self = toml::from_str(&content)?;
        Ok(config)
    }

    /// Get the build profile for an operating system.
    ///
    /// Returns the configured profile or a default one if not found.
    pub fn profile_for_os(&self, os: OperatingSystem) -> BuildProfile {
        let key = os_to_key(os);
        self.profiles.get(&key).cloned().unwrap_or_else(|| BuildProfile::for_os(os))
    }

    /// Get the effective profile for a specific host and OS.
    ///
    /// This applies any host-specific overrides to the base OS profile.
    pub fn profile_for_host(&self, host: &str, os: OperatingSystem) -> BuildProfile {
        let mut profile = self.profile_for_os(os);

        // Apply global environment variables
        for (key, value) in &self.global_env {
            profile.env.entry(key.clone()).or_insert_with(|| value.clone());
        }

        // Apply host-specific overrides
        for override_config in &self.host_overrides {
            if override_config.matches(host) {
                profile = override_config.apply_to(profile);
            }
        }

        profile
    }

    /// Get the build timeout as a Duration.
    pub fn build_timeout(&self) -> Duration {
        Duration::from_secs(self.build_timeout_secs)
    }

    /// Get the test timeout as a Duration.
    pub fn test_timeout(&self) -> Duration {
        Duration::from_secs(self.test_timeout_secs)
    }

    /// Get the flush timeout as a Duration.
    pub fn flush_timeout(&self) -> Duration {
        Duration::from_secs(self.flush_timeout_secs)
    }

    /// Set the log directory.
    pub fn with_log_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.log_dir = dir.into();
        self
    }

    /// Add a host override.
    pub fn with_host_override(mut self, override_config: HostOverride) -> Self {
        self.host_overrides.push(override_config);
        self
    }

    /// Add a global environment variable.
    pub fn with_global_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.global_env.insert(key.into(), value.into());
        self
    }

    /// Set the build timeout.
    pub fn with_build_timeout_secs(mut self, secs: u64) -> Self {
        self.build_timeout_secs = secs;
        self
    }

    /// Set the test timeout.
    pub fn with_test_timeout_secs(mut self, secs: u64) -> Self {
        self.test_timeout_secs = secs;
        self
    }

    /// Set the flush timeout.
    pub fn with_flush_timeout_secs(mut self, secs: u64) -> Self {
        self.flush_timeout_secs = secs;
        self
    }

    /// Skip Mutagen flush before builds.
    pub fn with_skip_flush(mut self, skip: bool) -> Self {
        self.skip_flush = skip;
        self
    }

    /// Create a test-friendly configuration with shorter timeouts.
    pub fn for_testing() -> Self {
        Self {
            project_name: "test-project".to_string(),
            build_timeout_secs: 60,
            test_timeout_secs: 60,
            flush_timeout_secs: 10,
            ..Default::default()
        }
    }
}

/// Convert an OperatingSystem to its configuration key.
fn os_to_key(os: OperatingSystem) -> String {
    match os {
        OperatingSystem::Linux => "linux".to_string(),
        OperatingSystem::Macos => "macos".to_string(),
        OperatingSystem::Windows => "windows".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_profile_for_os() {
        let linux = BuildProfile::for_os(OperatingSystem::Linux);
        assert!(linux.build_command.contains("nix develop"));
        assert!(linux.build_command.contains("cargo build"));

        let macos = BuildProfile::for_os(OperatingSystem::Macos);
        assert!(macos.build_command.contains("nix develop"));

        let windows = BuildProfile::for_os(OperatingSystem::Windows);
        assert_eq!(windows.build_command, "cargo build");
        assert!(!windows.build_command.contains("nix"));
    }

    #[test]
    fn test_build_profile_generate_command() {
        let profile = BuildProfile::for_os(OperatingSystem::Linux)
            .with_env("RUST_BACKTRACE", "1")
            .with_env("RUST_LOG", "debug");

        let cmd = profile.generate_build_command("/home/user/workspace/project");

        assert!(cmd.contains("cd '/home/user/workspace/project'"));
        assert!(cmd.contains("export RUST_BACKTRACE='1'"));
        assert!(cmd.contains("export RUST_LOG='debug'"));
        assert!(cmd.contains("cargo build"));
    }

    #[test]
    fn test_build_profile_generate_test_command() {
        let profile = BuildProfile::for_os(OperatingSystem::Linux);

        // Without test name filter
        let cmd = profile.generate_test_command("/workspace", None);
        assert!(cmd.contains("cargo test"));
        assert!(!cmd.contains("--test="));

        // With test name filter
        let cmd = profile.generate_test_command("/workspace", Some("my_test"));
        assert!(cmd.contains("my_test"));
    }

    #[test]
    fn test_build_profile_with_working_dir() {
        let profile =
            BuildProfile::for_os(OperatingSystem::Linux).with_working_dir("crates/my-crate");

        let cmd = profile.generate_build_command("/workspace");
        assert!(cmd.contains("cd '/workspace/crates/my-crate'"));
    }

    #[test]
    fn test_host_override_apply() {
        let override_config = HostOverride::new("special-host")
            .with_build_command("make build")
            .with_test_command("make test");

        let base_profile = BuildProfile::for_os(OperatingSystem::Linux);
        let modified = override_config.apply_to(base_profile);

        assert_eq!(modified.build_command, "make build");
        assert_eq!(modified.test_command, "make test");
    }

    #[test]
    fn test_host_override_matches() {
        let override_config = HostOverride::new("my-linux-vm");

        assert!(override_config.matches("my-linux-vm"));
        assert!(!override_config.matches("other-vm"));
    }

    #[test]
    fn test_remote_build_config_default() {
        let config = RemoteBuildConfig::default();

        assert!(!config.profiles.is_empty());
        assert!(config.profiles.contains_key("linux"));
        assert!(config.profiles.contains_key("macos"));
        assert!(config.profiles.contains_key("windows"));
        assert_eq!(config.build_timeout_secs, DEFAULT_BUILD_TIMEOUT_SECS);
    }

    #[test]
    fn test_remote_build_config_profile_for_host() {
        let config = RemoteBuildConfig::default()
            .with_global_env("GLOBAL_VAR", "global_value")
            .with_host_override(
                HostOverride::new("special-vm").with_build_command("special build command"),
            );

        // Regular host should use default profile with global env
        let profile = config.profile_for_host("regular-vm", OperatingSystem::Linux);
        assert!(profile.build_command.contains("nix develop"));
        assert_eq!(
            profile.env.get("GLOBAL_VAR"),
            Some(&"global_value".to_string())
        );

        // Special host should have overridden command
        let profile = config.profile_for_host("special-vm", OperatingSystem::Linux);
        assert_eq!(profile.build_command, "special build command");
    }

    #[test]
    fn test_remote_build_config_serde_roundtrip() {
        let config = RemoteBuildConfig::new("my-project")
            .with_build_timeout_secs(300)
            .with_global_env("RUST_BACKTRACE", "1");

        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: RemoteBuildConfig = toml::from_str(&toml_str).unwrap();

        assert_eq!(config.project_name, parsed.project_name);
        assert_eq!(config.build_timeout_secs, parsed.build_timeout_secs);
        assert_eq!(config.global_env, parsed.global_env);
    }

    #[test]
    fn test_shell_escape() {
        assert_eq!(shell_escape("simple"), "'simple'");
        assert_eq!(shell_escape("with space"), "'with space'");
        assert_eq!(shell_escape("it's"), "'it'\\''s'");
    }

    #[test]
    fn test_env_var_forwarding() {
        let profile = BuildProfile::for_os(OperatingSystem::Linux)
            .with_env("CARGO_TARGET_DIR", "/tmp/target")
            .with_env("FEATURES", "feature1,feature2");

        let cmd = profile.generate_build_command("/workspace");

        assert!(cmd.contains("export CARGO_TARGET_DIR='/tmp/target'"));
        assert!(cmd.contains("export FEATURES='feature1,feature2'"));
    }
}
