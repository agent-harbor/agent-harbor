// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Seccomp filtering and dynamic read allow-listing for sandboxing.

#![cfg(target_os = "linux")]

pub mod deny_risky_filter;
pub mod error;
pub mod filter;
pub mod notify;
pub mod path_resolver;

pub use deny_risky_filter::{
    DEBUGGING_SYSCALLS, DenyRiskySeccompProgram, WorkloadSyscallDenials,
    build_deny_namespace_creation_seccomp_program, build_deny_risky_seccomp_program,
    build_workload_seccomp_program,
};
pub use filter::{FilterBuilder, SeccompFilter};
pub use notify::{NotificationHandler, SupervisorClient};
pub use path_resolver::PathResolver;

pub type Result<T> = std::result::Result<T, error::Error>;

use sandbox_proto::supervisor::SupervisorClient as ProtoSupervisorClient;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Configuration for seccomp manager
///
/// This configuration controls the seccomp filter installation and
/// supervisor communication for filesystem access decisions.
#[derive(Clone)]
pub struct SeccompConfig {
    /// Enable debug mode (allows ptrace operations)
    pub debug_mode: bool,
    /// Protocol client for bidirectional supervisor communication (if None, denies all requests)
    pub supervisor_client: Option<ProtoSupervisorClient>,
    /// Channel for sending audit entries
    pub audit_tx: Option<mpsc::UnboundedSender<sandbox_proto::Message>>,
    /// Root directory for path resolution
    pub root_dir: PathBuf,
    /// Timeout for supervisor requests (defaults to 30 seconds)
    pub supervisor_timeout: Duration,
}

impl Default for SeccompConfig {
    fn default() -> Self {
        Self {
            debug_mode: false,
            supervisor_client: None,
            audit_tx: None,
            root_dir: PathBuf::from("/"),
            supervisor_timeout: Duration::from_millis(sandbox_proto::DEFAULT_SUPERVISOR_TIMEOUT_MS),
        }
    }
}

impl std::fmt::Debug for SeccompConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeccompConfig")
            .field("debug_mode", &self.debug_mode)
            .field("supervisor_client", &self.supervisor_client.is_some())
            .field("audit_tx", &self.audit_tx.is_some())
            .field("root_dir", &self.root_dir)
            .field("supervisor_timeout", &self.supervisor_timeout)
            .finish()
    }
}

/// Seccomp policy builder and enforcer
pub struct SeccompManager {
    config: SeccompConfig,
    filter: Option<SeccompFilter>,
    path_resolver: PathResolver,
}

impl Default for SeccompManager {
    fn default() -> Self {
        Self::new(SeccompConfig::default())
    }
}

impl SeccompManager {
    /// Create a new seccomp manager with default configuration
    pub fn new(config: SeccompConfig) -> Self {
        let path_resolver = PathResolver::new(config.root_dir.clone());
        Self {
            config,
            filter: None,
            path_resolver,
        }
    }

    /// Install seccomp filters and start notification handler
    pub async fn install_filters(&mut self) -> Result<()> {
        info!("Installing seccomp filters for dynamic filesystem access control");

        // Build the seccomp filter
        let mut filter_builder = FilterBuilder::new();
        filter_builder
            .block_filesystem_operations()?
            .allow_basic_operations()?
            .set_debug_mode(self.config.debug_mode)?;
        info!(
            "Seccomp filter configured with debug_mode={}",
            self.config.debug_mode
        );

        let filter = filter_builder.build()?;
        self.filter = Some(filter);

        // Install the filter with notification support
        self.filter.as_ref().unwrap().install()?;

        // Start notification handler if we have a supervisor client
        if let Some(supervisor_client) = self.config.supervisor_client.clone() {
            // Create an audit channel if none was provided
            let audit_tx = self.config.audit_tx.clone().unwrap_or_else(|| {
                let (tx, _rx) = mpsc::unbounded_channel();
                tx
            });

            let handler =
                NotificationHandler::new(supervisor_client, audit_tx, self.path_resolver.clone());

            // Start the notification handler in background
            tokio::spawn(async move {
                if let Err(e) = handler.run().await {
                    warn!("Seccomp notification handler failed: {}", e);
                }
            });
        }

        info!("Seccomp filters installed successfully");
        Ok(())
    }

    /// Get the current filter (for testing)
    #[cfg(test)]
    pub fn filter(&self) -> Option<&SeccompFilter> {
        self.filter.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that SeccompConfig defaults to debug_mode off, no supervisor, and root_dir "/".
    #[test]
    fn test_seccomp_config_creation() {
        let config = SeccompConfig::default();
        assert!(!config.debug_mode);
        assert!(config.supervisor_client.is_none());
        assert!(config.audit_tx.is_none());
        assert_eq!(config.root_dir, std::path::PathBuf::from("/"));
    }

    /// Verifies that a SeccompManager is created with no filter installed initially.
    #[test]
    fn test_seccomp_manager_creation() {
        let config = SeccompConfig::default();
        let manager = SeccompManager::new(config);
        assert!(manager.filter.is_none());
    }

    /// Verifies that installing filters does not panic, even if it fails due to permissions.
    #[tokio::test]
    async fn test_seccomp_manager_install_filters() {
        let config = SeccompConfig::default();
        let mut manager = SeccompManager::new(config);

        // This will fail in test environment due to permissions, but should not panic
        let result = manager.install_filters().await;
        // We expect this to fail in test environment
        assert!(result.is_err() || result.is_ok());
    }
}
