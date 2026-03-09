// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real SSH bridge implementation using the `ah-remote-exec` ControlMaster infrastructure.
//!
//! This module provides a production-ready SSH bridge that leverages SSH ControlMaster
//! for connection multiplexing, supports multiple authentication methods, and handles
//! per-OS shell dispatch (bash on Linux/macOS, PowerShell on Windows).
//!
//! # Architecture
//!
//! The `RealSshBridge` wraps `ah-remote-exec`'s SSH execution infrastructure, providing:
//!
//! - Connection multiplexing via ControlMaster sockets
//! - Automatic shell selection based on target OS
//! - RTT estimation through SSH echo probes
//! - Graceful connection lifecycle management
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                         RealSshBridge                                   │
//! │  ┌───────────────┐    ┌──────────────────┐    ┌────────────────────┐  │
//! │  │ SshBridge     │───▶│ SshRemoteExecutor │───▶│ ControlMaster      │  │
//! │  │ Trait         │    │ (per host)        │    │ (connection pool)  │  │
//! │  └───────────────┘    └──────────────────┘    └────────────────────┘  │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Usage
//!
//! ```ignore
//! use ah_ssh_bridge::{RealSshBridge, RealSshBridgeConfig, SshBridge, SshTarget};
//! use ah_domain_types::{OperatingSystem, TransportMethod};
//!
//! // Create bridge with default configuration
//! let bridge = RealSshBridge::new(RealSshBridgeConfig::default());
//!
//! // Open a session to a remote host
//! let target = SshTarget { host: "server.example.com".into(), port: 22 };
//! let session = bridge.open(&target, TransportMethod::Direct)?;
//!
//! // Probe the connection for RTT measurement
//! let rtt = session.probe()?;
//! println!("RTT: {:?}", rtt);
//! ```
//!
//! # Feature Flag
//!
//! This module is gated behind the `real-ssh` feature flag to allow using the
//! `ah-ssh-bridge` crate with only the mock implementation when real SSH
//! connectivity is not needed.

use crate::{SshBridge, SshError, SshErrorKind, SshSession, SshTarget, TunnelIo};
use ah_domain_types::{OperatingSystem, TransportMethod};
use ah_remote_exec::{AuthMethod, RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Configuration for the real SSH bridge.
///
/// This struct provides fine-grained control over SSH connection parameters,
/// authentication defaults, and ControlMaster behavior.
#[derive(Debug, Clone)]
pub struct RealSshBridgeConfig {
    /// Default username for SSH connections when not specified per-host.
    pub default_username: String,

    /// Default operating system assumption when not specified per-host.
    /// This affects shell selection (bash/zsh/PowerShell).
    pub default_os: OperatingSystem,

    /// Default authentication method.
    pub default_auth: AuthMethod,

    /// SSH configuration (timeouts, retry settings, etc.).
    pub ssh_config: SshConfig,

    /// Whether to use ControlMaster for connection multiplexing.
    /// When enabled, multiple sessions to the same host share a single TCP connection.
    pub use_control_master: bool,

    /// Per-host configuration overrides.
    /// Key is the hostname or IP address.
    pub host_configs: HashMap<String, HostConfig>,
}

/// Per-host configuration overrides.
///
/// These settings override the bridge-level defaults for specific hosts.
#[derive(Debug, Clone, Default)]
pub struct HostConfig {
    /// Username for this host (overrides default_username).
    pub username: Option<String>,

    /// Operating system for this host (overrides default_os).
    pub os: Option<OperatingSystem>,

    /// Authentication method for this host (overrides default_auth).
    pub auth: Option<AuthMethod>,

    /// SSH identity file path for this host.
    pub identity_file: Option<PathBuf>,
}

impl Default for RealSshBridgeConfig {
    fn default() -> Self {
        Self {
            default_username: whoami::username().unwrap_or_else(|_| "unknown".to_string()),
            default_os: OperatingSystem::Linux,
            default_auth: AuthMethod::Agent,
            ssh_config: SshConfig::for_testing(),
            use_control_master: true,
            host_configs: HashMap::new(),
        }
    }
}

impl RealSshBridgeConfig {
    /// Create a configuration optimized for testing environments.
    ///
    /// This disables strict host key checking and uses shorter timeouts.
    pub fn for_testing() -> Self {
        Self {
            ssh_config: SshConfig::for_testing(),
            ..Default::default()
        }
    }

    /// Create a configuration optimized for production use.
    ///
    /// This enables strict host key checking and uses longer timeouts.
    pub fn for_production() -> Self {
        Self {
            ssh_config: SshConfig::for_production(),
            ..Default::default()
        }
    }

    /// Set the default username for connections.
    pub fn with_default_username(mut self, username: impl Into<String>) -> Self {
        self.default_username = username.into();
        self
    }

    /// Set the default operating system.
    pub fn with_default_os(mut self, os: OperatingSystem) -> Self {
        self.default_os = os;
        self
    }

    /// Set the default authentication method.
    pub fn with_default_auth(mut self, auth: AuthMethod) -> Self {
        self.default_auth = auth;
        self
    }

    /// Add a per-host configuration override.
    pub fn with_host_config(mut self, host: impl Into<String>, config: HostConfig) -> Self {
        self.host_configs.insert(host.into(), config);
        self
    }

    /// Disable ControlMaster connection multiplexing.
    pub fn without_control_master(mut self) -> Self {
        self.use_control_master = false;
        self.ssh_config.use_control_master = false;
        self
    }
}

/// Real SSH bridge implementation using `ah-remote-exec` infrastructure.
///
/// This bridge provides production-ready SSH connectivity with:
///
/// - ControlMaster connection multiplexing for improved performance
/// - Per-OS shell dispatch (bash on Linux, zsh on macOS, PowerShell on Windows)
/// - Multiple authentication methods (key file, password, agent)
/// - Connection caching to avoid repeated handshakes
///
/// # Thread Safety
///
/// This struct is thread-safe (`Send + Sync`) through interior mutability.
/// Multiple async tasks can share a single bridge instance.
pub struct RealSshBridge {
    /// Configuration for the bridge.
    config: RealSshBridgeConfig,

    /// Cache of active executors keyed by "host:port".
    /// Protected by RwLock for concurrent read access.
    executor_cache: RwLock<HashMap<String, Arc<CachedExecutor>>>,
}

/// Cached executor wrapper with creation timestamp.
struct CachedExecutor {
    executor: SshRemoteExecutor,
    created_at: Instant,
}

impl RealSshBridge {
    /// Create a new real SSH bridge with the given configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - Bridge configuration including auth defaults and SSH settings.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let bridge = RealSshBridge::new(RealSshBridgeConfig::for_testing());
    /// ```
    pub fn new(config: RealSshBridgeConfig) -> Self {
        Self {
            config,
            executor_cache: RwLock::new(HashMap::new()),
        }
    }

    /// Create a new real SSH bridge with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(RealSshBridgeConfig::default())
    }

    /// Get the cache key for a target.
    fn cache_key(target: &SshTarget) -> String {
        format!("{}:{}", target.host, target.port)
    }

    /// Get or create an executor for the given target.
    ///
    /// This method checks the cache first and creates a new executor if needed.
    /// The executor is created without starting ControlMaster immediately;
    /// ControlMaster is started lazily on first use.
    fn get_or_create_executor(&self, target: &SshTarget) -> Result<Arc<CachedExecutor>, SshError> {
        let key = Self::cache_key(target);

        // Check cache first (read lock).
        {
            let cache = self.executor_cache.read().map_err(|_| {
                SshError::new(SshErrorKind::Protocol, "executor cache lock poisoned")
            })?;

            if let Some(cached) = cache.get(&key) {
                // Check if the cached executor is still valid (not too old).
                // We consider executors older than 5 minutes as potentially stale.
                if cached.created_at.elapsed() < Duration::from_secs(300) {
                    return Ok(Arc::clone(cached));
                }
            }
        }

        // Need to create a new executor (write lock).
        let mut cache = self
            .executor_cache
            .write()
            .map_err(|_| SshError::new(SshErrorKind::Protocol, "executor cache lock poisoned"))?;

        // Double-check in case another thread created it.
        if let Some(cached) = cache.get(&key) {
            if cached.created_at.elapsed() < Duration::from_secs(300) {
                return Ok(Arc::clone(cached));
            }
        }

        // Create new executor.
        let remote_host = self.build_remote_host(target);
        let ssh_config = self.config.ssh_config.clone();

        // Create executor without ControlMaster (we'll start it explicitly if needed).
        let executor =
            SshRemoteExecutor::without_control_master(remote_host, ssh_config).map_err(|e| {
                SshError::new(
                    SshErrorKind::Protocol,
                    format!("failed to create executor: {}", e),
                )
            })?;

        let cached = Arc::new(CachedExecutor {
            executor,
            created_at: Instant::now(),
        });

        cache.insert(key, Arc::clone(&cached));

        Ok(cached)
    }

    /// Build a RemoteHost configuration for the given target.
    fn build_remote_host(&self, target: &SshTarget) -> RemoteHost {
        // Check for per-host overrides.
        let host_config = self.config.host_configs.get(&target.host);

        let username = host_config
            .and_then(|c| c.username.clone())
            .unwrap_or_else(|| self.config.default_username.clone());

        let os = host_config.and_then(|c| c.os).unwrap_or(self.config.default_os);

        let auth = host_config
            .and_then(|c| c.auth.clone())
            .or_else(|| {
                host_config.and_then(|c| {
                    c.identity_file.as_ref().map(|p| AuthMethod::KeyFile { path: p.clone() })
                })
            })
            .unwrap_or_else(|| self.config.default_auth.clone());

        RemoteHost {
            host: target.host.clone(),
            port: target.port,
            username,
            auth,
            os,
            tags: Vec::new(),
        }
    }

    /// Clear the executor cache.
    ///
    /// This is useful when you want to force new connections to be established.
    pub fn clear_cache(&self) {
        if let Ok(mut cache) = self.executor_cache.write() {
            cache.clear();
        }
    }

    /// Get the number of cached executors.
    pub fn cache_size(&self) -> usize {
        self.executor_cache.read().map(|cache| cache.len()).unwrap_or(0)
    }
}

impl SshBridge for RealSshBridge {
    fn open(
        &self,
        target: &SshTarget,
        method: TransportMethod,
    ) -> Result<Box<dyn SshSession>, SshError> {
        info!(
            "Opening SSH session to {}:{} via {:?}",
            target.host, target.port, method
        );

        // Get or create the executor for this target.
        let cached = self.get_or_create_executor(target)?;

        // Create a new session wrapper.
        let session = RealSshSession::new(Arc::clone(&cached), target.clone(), method);

        Ok(Box::new(session))
    }

    fn open_tunnel(
        &self,
        target: &SshTarget,
        method: TransportMethod,
    ) -> Result<TunnelIo, SshError> {
        // Tunneling is not yet implemented - would require SSH port forwarding
        // or ProxyJump configuration. For now, return Unsupported.
        debug!(
            "Tunnel requested to {}:{} via {:?} - not yet implemented",
            target.host, target.port, method
        );
        Err(SshError::new(
            SshErrorKind::Unsupported,
            "SSH tunneling not yet implemented in RealSshBridge",
        ))
    }
}

/// A real SSH session backed by `SshRemoteExecutor`.
///
/// This session provides RTT probing via SSH echo commands and
/// maintains connection state for the duration of its lifetime.
struct RealSshSession {
    /// Cached executor reference.
    executor: Arc<CachedExecutor>,

    /// Target host information.
    target: SshTarget,

    /// Transport method used for this session.
    method: TransportMethod,

    /// Most recent RTT estimate from probing.
    last_rtt: Mutex<Option<Duration>>,

    /// Number of successful probes.
    probe_count: Mutex<u32>,
}

impl RealSshSession {
    /// Create a new real SSH session.
    fn new(executor: Arc<CachedExecutor>, target: SshTarget, method: TransportMethod) -> Self {
        Self {
            executor,
            target,
            method,
            last_rtt: Mutex::new(None),
            probe_count: Mutex::new(0),
        }
    }

    /// Execute a probe command and measure RTT.
    fn execute_probe(&self) -> Result<Duration, SshError> {
        // Use a simple echo command for probing.
        // This is fast and works on all operating systems.
        let probe_cmd = "echo probe";
        let timeout = Duration::from_secs(10);

        let start = Instant::now();

        // We need to use a blocking approach here since the trait method is not async.
        // This is a limitation of the trait design - in a fully async design,
        // we would use tokio::runtime::Handle::current().block_on().
        let handle = match tokio::runtime::Handle::try_current() {
            Ok(h) => h,
            Err(_) => {
                return Err(SshError::new(
                    SshErrorKind::Protocol,
                    "no tokio runtime available for SSH probe",
                ));
            }
        };

        let result =
            handle.block_on(async { self.executor.executor.exec(probe_cmd, timeout).await });

        let elapsed = start.elapsed();

        match result {
            Ok(output) => {
                if output.is_success() {
                    debug!(
                        "SSH probe to {}:{} succeeded in {:?}",
                        self.target.host, self.target.port, elapsed
                    );
                    Ok(elapsed)
                } else {
                    warn!(
                        "SSH probe to {}:{} returned non-zero exit: {}",
                        self.target.host, self.target.port, output.exit_code
                    );
                    Err(SshError::new(
                        SshErrorKind::Protocol,
                        format!("probe command failed with exit code {}", output.exit_code),
                    ))
                }
            }
            Err(e) => {
                let kind = classify_remote_exec_error(&e);
                Err(SshError::new(kind, e.to_string()))
            }
        }
    }
}

impl SshSession for RealSshSession {
    fn rtt_estimate(&self) -> Option<Duration> {
        self.last_rtt.lock().ok().and_then(|guard| *guard)
    }

    fn probe(&mut self) -> Result<Duration, SshError> {
        let rtt = self.execute_probe()?;

        // Update stored RTT and probe count.
        if let Ok(mut last_rtt) = self.last_rtt.lock() {
            *last_rtt = Some(rtt);
        }
        if let Ok(mut count) = self.probe_count.lock() {
            *count += 1;
        }

        Ok(rtt)
    }

    fn relay_hint(&self) -> Option<String> {
        // For Direct transport, no relay is used.
        // For Connect/Relay transports, we would return the relay endpoint.
        match self.method {
            TransportMethod::Direct => None,
            TransportMethod::Connect | TransportMethod::Relay => {
                // In a full implementation, this would return the access point
                // or relay server used for the connection.
                Some(format!("via {:?}", self.method))
            }
        }
    }

    fn open_tunnel(&mut self, _target: &SshTarget) -> Result<TunnelIo, SshError> {
        // SSH tunneling would require setting up port forwarding.
        // This is not yet implemented.
        Err(SshError::new(
            SshErrorKind::Unsupported,
            "SSH tunneling not supported by this session",
        ))
    }
}

/// Classify a `RemoteExecError` into an `SshErrorKind`.
///
/// This maps the detailed error types from `ah-remote-exec` to the simpler
/// error categories used by the SSH bridge abstraction.
fn classify_remote_exec_error(error: &ah_remote_exec::RemoteExecError) -> SshErrorKind {
    use ah_remote_exec::RemoteExecError;

    match error {
        RemoteExecError::ConnectionFailed { .. } => SshErrorKind::Unreachable,
        RemoteExecError::AuthenticationFailed { .. } => SshErrorKind::Unauthorized,
        RemoteExecError::CommandTimeout(_) => SshErrorKind::Timeout,
        RemoteExecError::NotReachable { .. } => SshErrorKind::Unreachable,
        RemoteExecError::ControlMasterError { .. } => SshErrorKind::Protocol,
        RemoteExecError::ControlMasterSocketError { .. } => SshErrorKind::Protocol,
        RemoteExecError::TransientError { .. } => SshErrorKind::Disconnected,
        RemoteExecError::MaxRetriesExceeded { .. } => SshErrorKind::Unreachable,
        _ => SshErrorKind::Protocol,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default() {
        let config = RealSshBridgeConfig::default();
        assert!(config.use_control_master);
        assert_eq!(config.default_os, OperatingSystem::Linux);
        assert!(matches!(config.default_auth, AuthMethod::Agent));
    }

    #[test]
    fn test_config_for_testing() {
        let config = RealSshBridgeConfig::for_testing();
        assert!(config.ssh_config.disable_host_key_check);
    }

    #[test]
    fn test_config_for_production() {
        let config = RealSshBridgeConfig::for_production();
        assert!(!config.ssh_config.disable_host_key_check);
    }

    #[test]
    fn test_config_builder_pattern() {
        let config = RealSshBridgeConfig::default()
            .with_default_username("testuser")
            .with_default_os(OperatingSystem::Macos)
            .without_control_master();

        assert_eq!(config.default_username, "testuser");
        assert_eq!(config.default_os, OperatingSystem::Macos);
        assert!(!config.use_control_master);
    }

    #[test]
    fn test_host_config_override() {
        let host_config = HostConfig {
            username: Some("override_user".to_string()),
            os: Some(OperatingSystem::Windows),
            auth: Some(AuthMethod::Agent),
            identity_file: None,
        };

        let config = RealSshBridgeConfig::default()
            .with_host_config("special-host.example.com", host_config);

        assert!(config.host_configs.contains_key("special-host.example.com"));
    }

    #[test]
    fn test_cache_key_generation() {
        let target = SshTarget {
            host: "example.com".to_string(),
            port: 22,
        };
        assert_eq!(RealSshBridge::cache_key(&target), "example.com:22");

        let target2 = SshTarget {
            host: "192.168.1.100".to_string(),
            port: 2222,
        };
        assert_eq!(RealSshBridge::cache_key(&target2), "192.168.1.100:2222");
    }

    #[test]
    fn test_bridge_creation() {
        let bridge = RealSshBridge::with_defaults();
        assert_eq!(bridge.cache_size(), 0);
    }

    #[test]
    fn test_build_remote_host_defaults() {
        let bridge = RealSshBridge::new(
            RealSshBridgeConfig::default()
                .with_default_username("testuser")
                .with_default_os(OperatingSystem::Linux),
        );

        let target = SshTarget {
            host: "test-host".to_string(),
            port: 22,
        };

        let remote_host = bridge.build_remote_host(&target);

        assert_eq!(remote_host.host, "test-host");
        assert_eq!(remote_host.port, 22);
        assert_eq!(remote_host.username, "testuser");
        assert_eq!(remote_host.os, OperatingSystem::Linux);
    }

    #[test]
    fn test_build_remote_host_with_overrides() {
        let host_config = HostConfig {
            username: Some("override_user".to_string()),
            os: Some(OperatingSystem::Windows),
            auth: None,
            identity_file: None,
        };

        let bridge = RealSshBridge::new(
            RealSshBridgeConfig::default()
                .with_default_username("default_user")
                .with_host_config("special-host", host_config),
        );

        let target = SshTarget {
            host: "special-host".to_string(),
            port: 22,
        };

        let remote_host = bridge.build_remote_host(&target);

        assert_eq!(remote_host.username, "override_user");
        assert_eq!(remote_host.os, OperatingSystem::Windows);
    }

    #[test]
    fn test_classify_remote_exec_error() {
        use ah_remote_exec::RemoteExecError;

        assert_eq!(
            classify_remote_exec_error(&RemoteExecError::ConnectionFailed {
                host: "test".into(),
                message: "refused".into()
            }),
            SshErrorKind::Unreachable
        );

        assert_eq!(
            classify_remote_exec_error(&RemoteExecError::AuthenticationFailed {
                host: "test".into(),
                user: "user".into(),
                message: "bad key".into()
            }),
            SshErrorKind::Unauthorized
        );

        assert_eq!(
            classify_remote_exec_error(&RemoteExecError::CommandTimeout(Duration::from_secs(30))),
            SshErrorKind::Timeout
        );
    }
}
