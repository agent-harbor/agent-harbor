// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for remote host management.
//!
//! This module provides the configuration types for defining remote hosts
//! and their authentication methods. These types are designed to work with
//! the config-core precedence chain and are serde-friendly for TOML/JSON
//! configuration files.
//!
//! # Example Configuration (TOML)
//!
//! ```toml
//! [[remote-hosts]]
//! host = "vm-macbook-ubuntu"
//! port = 22
//! username = "agent"
//! os = "linux"
//! auth = { type = "key-file", path = "/path/to/id_ed25519" }
//! tags = [{ key = "environment", value = "test" }]
//!
//! [[remote-hosts]]
//! host = "192.168.1.100"
//! port = 22
//! username = "admin"
//! os = "macos"
//! auth = { type = "password", password = "secret" }
//!
//! [[remote-hosts]]
//! host = "workstation"
//! port = 22
//! username = "user"
//! os = "linux"
//! auth = { type = "agent" }
//! ```

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::{OperatingSystem, Tag};
use serde::{Deserialize, Serialize};

/// Default SSH port.
pub const DEFAULT_SSH_PORT: u16 = 22;

/// Default connection timeout in seconds.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 30;

/// Default command timeout in seconds.
pub const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;

/// Default maximum retry attempts for transient errors.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;

/// Default retry backoff delay in milliseconds.
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 2000;

/// Authentication method for SSH connections.
///
/// This enum defines the supported authentication methods for SSH connections.
/// The method chosen depends on the target environment and security requirements.
///
/// # Security Considerations
///
/// - **KeyFile**: Recommended for most scenarios. Ensure the key file has
///   appropriate permissions (600).
/// - **Password**: Use only for legacy VMs or initial provisioning. Passwords
///   are passed via sshpass and may be visible in process listings.
/// - **Agent**: Recommended for interactive use. Uses the SSH_AUTH_SOCK
///   environment variable for agent forwarding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AuthMethod {
    /// SSH key file (identity file path).
    ///
    /// The key file should be in OpenSSH format (e.g., Ed25519, RSA).
    /// The corresponding public key must be in the remote host's
    /// authorized_keys file.
    #[serde(rename = "key-file")]
    KeyFile {
        /// Path to the SSH private key file.
        path: PathBuf,
    },

    /// Password via sshpass.
    ///
    /// This method uses the `sshpass` utility to provide password
    /// authentication. It's suitable for legacy VMs or initial provisioning
    /// where SSH keys haven't been configured yet.
    ///
    /// The SSH implementation passes the password over an inherited file
    /// descriptor so it is not placed in process argv or explicit environment
    /// overrides. Use SSH keys where possible.
    Password {
        /// The password for authentication.
        password: String,
    },

    /// SSH agent forwarding.
    ///
    /// Uses the SSH agent via the `SSH_AUTH_SOCK` environment variable.
    /// This is ideal for interactive use where keys are loaded into
    /// a running ssh-agent.
    Agent,
}

impl AuthMethod {
    /// Create a key file authentication method.
    pub fn key_file(path: impl Into<PathBuf>) -> Self {
        Self::KeyFile { path: path.into() }
    }

    /// Create a password authentication method.
    pub fn password(password: impl Into<String>) -> Self {
        Self::Password {
            password: password.into(),
        }
    }

    /// Create an agent authentication method.
    pub fn agent() -> Self {
        Self::Agent
    }

    /// Check if this authentication method requires sshpass.
    pub fn requires_sshpass(&self) -> bool {
        matches!(self, Self::Password { .. })
    }

    /// Get the key file path if this is a KeyFile authentication.
    pub fn key_path(&self) -> Option<&PathBuf> {
        match self {
            Self::KeyFile { path } => Some(path),
            _ => None,
        }
    }

    /// Get the password if this is a Password authentication.
    pub fn password_value(&self) -> Option<&str> {
        match self {
            Self::Password { password } => Some(password),
            _ => None,
        }
    }
}

/// Configuration for a remote host.
///
/// This struct contains all the information needed to connect to and
/// execute commands on a remote host via SSH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RemoteHost {
    /// Hostname or IP address (or SSH config alias like "vm-macbook-ubuntu").
    ///
    /// This can be:
    /// - A fully qualified domain name (e.g., "server.example.com")
    /// - An IP address (e.g., "192.168.1.100")
    /// - An SSH config alias from ~/.ssh/config (e.g., "vm-macbook-ubuntu")
    pub host: String,

    /// SSH port.
    ///
    /// Defaults to 22 if not specified.
    #[serde(default = "default_ssh_port")]
    pub port: u16,

    /// Username for SSH connections.
    pub username: String,

    /// Authentication method.
    pub auth: AuthMethod,

    /// Operating system of the remote host.
    ///
    /// This affects command dispatch (shell selection) and other
    /// OS-specific behaviors.
    pub os: OperatingSystem,

    /// Optional tags for selector matching.
    ///
    /// Tags can be used to select hosts by criteria other than name,
    /// such as environment, role, or capabilities.
    #[serde(default)]
    pub tags: Vec<Tag>,
}

fn default_ssh_port() -> u16 {
    DEFAULT_SSH_PORT
}

impl RemoteHost {
    /// Create a new remote host configuration with key file authentication.
    ///
    /// # Arguments
    ///
    /// * `host` - Hostname or IP address
    /// * `username` - SSH username
    /// * `key_path` - Path to the SSH private key
    /// * `os` - Operating system of the remote host
    pub fn with_key_file(
        host: impl Into<String>,
        username: impl Into<String>,
        key_path: impl Into<PathBuf>,
        os: OperatingSystem,
    ) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_SSH_PORT,
            username: username.into(),
            auth: AuthMethod::key_file(key_path),
            os,
            tags: Vec::new(),
        }
    }

    /// Create a new remote host configuration with password authentication.
    ///
    /// # Arguments
    ///
    /// * `host` - Hostname or IP address
    /// * `username` - SSH username
    /// * `password` - SSH password
    /// * `os` - Operating system of the remote host
    pub fn with_password(
        host: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        os: OperatingSystem,
    ) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_SSH_PORT,
            username: username.into(),
            auth: AuthMethod::password(password),
            os,
            tags: Vec::new(),
        }
    }

    /// Create a new remote host configuration with agent authentication.
    ///
    /// # Arguments
    ///
    /// * `host` - Hostname or IP address
    /// * `username` - SSH username
    /// * `os` - Operating system of the remote host
    pub fn with_agent(
        host: impl Into<String>,
        username: impl Into<String>,
        os: OperatingSystem,
    ) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_SSH_PORT,
            username: username.into(),
            auth: AuthMethod::agent(),
            os,
            tags: Vec::new(),
        }
    }

    /// Set the SSH port.
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Add a tag to the host configuration.
    pub fn with_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.push(Tag {
            key: key.into(),
            value: value.into(),
        });
        self
    }

    /// Add multiple tags to the host configuration.
    pub fn with_tags(mut self, tags: Vec<Tag>) -> Self {
        self.tags.extend(tags);
        self
    }

    /// Get the SSH connection string (user@host).
    pub fn connection_string(&self) -> String {
        format!("{}@{}", self.username, self.host)
    }

    /// Get the full SSH connection string with port (user@host:port).
    pub fn full_connection_string(&self) -> String {
        format!("{}@{}:{}", self.username, self.host, self.port)
    }

    /// Check if this host has a specific tag.
    pub fn has_tag(&self, key: &str, value: &str) -> bool {
        self.tags.iter().any(|t| t.key == key && t.value == value)
    }

    /// Get the value of a tag by key.
    pub fn get_tag(&self, key: &str) -> Option<&str> {
        self.tags.iter().find(|t| t.key == key).map(|t| t.value.as_str())
    }
}

/// Configuration for SSH retry behavior.
///
/// This struct configures how transient errors are handled during
/// SSH operations. Transient errors (connection refused, reset, etc.)
/// are automatically retried with exponential backoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RetryConfig {
    /// Maximum number of retry attempts.
    ///
    /// Set to 1 to disable retries.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,

    /// Initial backoff delay between retries.
    ///
    /// This is the delay after the first failure. Subsequent retries
    /// may use exponential backoff if configured.
    #[serde(default = "default_retry_backoff")]
    pub backoff: Duration,

    /// Whether to use exponential backoff.
    ///
    /// If true, each retry doubles the backoff delay up to a maximum.
    #[serde(default)]
    pub exponential_backoff: bool,

    /// Maximum backoff delay when using exponential backoff.
    #[serde(default = "default_max_backoff")]
    pub max_backoff: Duration,
}

fn default_max_attempts() -> u32 {
    DEFAULT_MAX_ATTEMPTS
}

fn default_retry_backoff() -> Duration {
    Duration::from_millis(DEFAULT_RETRY_BACKOFF_MS)
}

fn default_max_backoff() -> Duration {
    Duration::from_secs(30)
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            backoff: Duration::from_millis(DEFAULT_RETRY_BACKOFF_MS),
            exponential_backoff: false,
            max_backoff: Duration::from_secs(30),
        }
    }
}

impl RetryConfig {
    /// Create a retry config with no retries (single attempt).
    pub fn no_retry() -> Self {
        Self {
            max_attempts: 1,
            ..Default::default()
        }
    }

    /// Create a retry config with the specified number of attempts.
    pub fn with_attempts(attempts: u32) -> Self {
        Self {
            max_attempts: attempts,
            ..Default::default()
        }
    }

    /// Enable exponential backoff.
    pub fn with_exponential_backoff(mut self) -> Self {
        self.exponential_backoff = true;
        self
    }

    /// Set the initial backoff delay.
    pub fn with_backoff(mut self, backoff: Duration) -> Self {
        self.backoff = backoff;
        self
    }

    /// Calculate the backoff delay for a given attempt number.
    ///
    /// # Arguments
    ///
    /// * `attempt` - The current attempt number (1-based).
    ///
    /// # Returns
    ///
    /// The delay to wait before the next retry.
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        if !self.exponential_backoff || attempt <= 1 {
            return self.backoff;
        }

        // Calculate exponential backoff: base * 2^(attempt-1)
        let multiplier = 2u64.saturating_pow(attempt.saturating_sub(1));
        let delay = self.backoff.saturating_mul(multiplier as u32);

        std::cmp::min(delay, self.max_backoff)
    }
}

/// Configuration for SSH execution behavior.
///
/// This struct provides fine-grained control over SSH connection and
/// execution parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SshConfig {
    /// Connection timeout.
    ///
    /// Maximum time to wait for the initial SSH connection.
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout: Duration,

    /// Default command timeout.
    ///
    /// Maximum time to wait for a command to complete.
    /// Can be overridden per-command.
    #[serde(default = "default_command_timeout")]
    pub command_timeout: Duration,

    /// Retry configuration for transient errors.
    #[serde(default)]
    pub retry: RetryConfig,

    /// Whether to use ControlMaster for connection multiplexing.
    ///
    /// When enabled, a persistent master connection is maintained
    /// and subsequent SSH sessions reuse it, avoiding repeated
    /// handshakes.
    #[serde(default = "default_use_control_master")]
    pub use_control_master: bool,

    /// ControlMaster persist time in seconds.
    ///
    /// How long to keep the master connection alive after the last
    /// session closes.
    #[serde(default = "default_control_master_persist")]
    pub control_master_persist: Duration,

    /// Whether to disable strict host key checking.
    ///
    /// **Security Warning**: This should only be enabled for test
    /// environments. In production, host key verification is critical
    /// for preventing MITM attacks.
    #[serde(default)]
    pub disable_host_key_check: bool,
}

fn default_connect_timeout() -> Duration {
    Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS)
}

fn default_command_timeout() -> Duration {
    Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS)
}

fn default_use_control_master() -> bool {
    true
}

fn default_control_master_persist() -> Duration {
    Duration::from_secs(60)
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            command_timeout: Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
            retry: RetryConfig::default(),
            use_control_master: true,
            control_master_persist: Duration::from_secs(60),
            disable_host_key_check: false,
        }
    }
}

impl SshConfig {
    /// Create a configuration suitable for test environments.
    ///
    /// This disables host key checking and uses shorter timeouts.
    pub fn for_testing() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            command_timeout: Duration::from_secs(60),
            retry: RetryConfig::with_attempts(3),
            use_control_master: true,
            control_master_persist: Duration::from_secs(30),
            disable_host_key_check: true,
        }
    }

    /// Create a strict configuration for production use.
    ///
    /// This enforces host key checking and uses longer timeouts.
    pub fn for_production() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
            command_timeout: Duration::from_secs(300),
            retry: RetryConfig::with_attempts(3).with_exponential_backoff(),
            use_control_master: true,
            control_master_persist: Duration::from_secs(120),
            disable_host_key_check: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auth_method_serde_roundtrip() {
        // Test KeyFile
        let key_auth = AuthMethod::key_file("/path/to/key");
        let json = serde_json::to_string(&key_auth).unwrap();
        let parsed: AuthMethod = serde_json::from_str(&json).unwrap();
        assert_eq!(key_auth, parsed);

        // Test Password
        let pwd_auth = AuthMethod::password("secret123");
        let json = serde_json::to_string(&pwd_auth).unwrap();
        let parsed: AuthMethod = serde_json::from_str(&json).unwrap();
        assert_eq!(pwd_auth, parsed);

        // Test Agent
        let agent_auth = AuthMethod::agent();
        let json = serde_json::to_string(&agent_auth).unwrap();
        let parsed: AuthMethod = serde_json::from_str(&json).unwrap();
        assert_eq!(agent_auth, parsed);
    }

    #[test]
    fn test_auth_method_json_format() {
        let key_auth = AuthMethod::key_file("/path/to/key");
        let json = serde_json::to_string(&key_auth).unwrap();
        assert!(json.contains("\"type\":\"key-file\""));
        assert!(json.contains("\"path\":\"/path/to/key\""));

        let pwd_auth = AuthMethod::password("secret");
        let json = serde_json::to_string(&pwd_auth).unwrap();
        assert!(json.contains("\"type\":\"password\""));
        assert!(json.contains("\"password\":\"secret\""));

        let agent_auth = AuthMethod::agent();
        let json = serde_json::to_string(&agent_auth).unwrap();
        assert!(json.contains("\"type\":\"agent\""));
    }

    #[test]
    fn test_auth_method_helpers() {
        let key_auth = AuthMethod::key_file("/path/to/key");
        assert!(!key_auth.requires_sshpass());
        assert_eq!(key_auth.key_path(), Some(&PathBuf::from("/path/to/key")));
        assert_eq!(key_auth.password_value(), None);

        let pwd_auth = AuthMethod::password("secret");
        assert!(pwd_auth.requires_sshpass());
        assert_eq!(pwd_auth.key_path(), None);
        assert_eq!(pwd_auth.password_value(), Some("secret"));

        let agent_auth = AuthMethod::agent();
        assert!(!agent_auth.requires_sshpass());
        assert_eq!(agent_auth.key_path(), None);
        assert_eq!(agent_auth.password_value(), None);
    }

    #[test]
    fn test_remote_host_serde_roundtrip() {
        let host = RemoteHost::with_key_file(
            "server.example.com",
            "admin",
            "/home/admin/.ssh/id_ed25519",
            OperatingSystem::Linux,
        )
        .with_port(2222)
        .with_tag("env", "production")
        .with_tag("role", "web");

        let json = serde_json::to_string(&host).unwrap();
        let parsed: RemoteHost = serde_json::from_str(&json).unwrap();

        assert_eq!(host.host, parsed.host);
        assert_eq!(host.port, parsed.port);
        assert_eq!(host.username, parsed.username);
        assert_eq!(host.auth, parsed.auth);
        assert_eq!(host.os, parsed.os);
        assert_eq!(host.tags.len(), parsed.tags.len());
    }

    #[test]
    fn test_remote_host_connection_strings() {
        let host = RemoteHost::with_key_file(
            "server.example.com",
            "admin",
            "/path/to/key",
            OperatingSystem::Linux,
        )
        .with_port(2222);

        assert_eq!(host.connection_string(), "admin@server.example.com");
        assert_eq!(
            host.full_connection_string(),
            "admin@server.example.com:2222"
        );
    }

    #[test]
    fn test_remote_host_tags() {
        let host = RemoteHost::with_agent("localhost", "user", OperatingSystem::Linux)
            .with_tag("env", "test")
            .with_tag("role", "worker");

        assert!(host.has_tag("env", "test"));
        assert!(host.has_tag("role", "worker"));
        assert!(!host.has_tag("env", "prod"));
        assert!(!host.has_tag("unknown", "value"));

        assert_eq!(host.get_tag("env"), Some("test"));
        assert_eq!(host.get_tag("role"), Some("worker"));
        assert_eq!(host.get_tag("unknown"), None);
    }

    #[test]
    fn test_remote_host_default_port() {
        let host = RemoteHost::with_agent("localhost", "user", OperatingSystem::Linux);
        assert_eq!(host.port, 22);
    }

    #[test]
    fn test_retry_config_defaults() {
        let config = RetryConfig::default();
        assert_eq!(config.max_attempts, DEFAULT_MAX_ATTEMPTS);
        assert_eq!(
            config.backoff,
            Duration::from_millis(DEFAULT_RETRY_BACKOFF_MS)
        );
        assert!(!config.exponential_backoff);
    }

    #[test]
    fn test_retry_config_delay_calculation() {
        let config = RetryConfig {
            max_attempts: 5,
            backoff: Duration::from_secs(1),
            exponential_backoff: true,
            max_backoff: Duration::from_secs(16),
        };

        // Without exponential backoff for first attempt
        assert_eq!(config.delay_for_attempt(1), Duration::from_secs(1));

        // Exponential backoff: 1, 2, 4, 8, 16 seconds
        assert_eq!(config.delay_for_attempt(2), Duration::from_secs(2));
        assert_eq!(config.delay_for_attempt(3), Duration::from_secs(4));
        assert_eq!(config.delay_for_attempt(4), Duration::from_secs(8));
        assert_eq!(config.delay_for_attempt(5), Duration::from_secs(16));

        // Should be capped at max_backoff
        assert_eq!(config.delay_for_attempt(6), Duration::from_secs(16));
    }

    #[test]
    fn test_retry_config_no_exponential() {
        let config = RetryConfig {
            max_attempts: 5,
            backoff: Duration::from_secs(2),
            exponential_backoff: false,
            max_backoff: Duration::from_secs(60),
        };

        // All attempts should use the same delay
        assert_eq!(config.delay_for_attempt(1), Duration::from_secs(2));
        assert_eq!(config.delay_for_attempt(2), Duration::from_secs(2));
        assert_eq!(config.delay_for_attempt(5), Duration::from_secs(2));
    }

    #[test]
    fn test_ssh_config_presets() {
        let test_config = SshConfig::for_testing();
        assert!(test_config.disable_host_key_check);
        assert_eq!(test_config.connect_timeout, Duration::from_secs(10));

        let prod_config = SshConfig::for_production();
        assert!(!prod_config.disable_host_key_check);
        assert!(prod_config.retry.exponential_backoff);
    }
}
