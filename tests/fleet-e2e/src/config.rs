// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for fleet E2E testing.

use ah_domain_types::OperatingSystem;
use std::time::Duration;

/// Execution mode for fleet E2E tests.
///
/// Determines how executors are spawned and managed during tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionMode {
    /// Use mock executors that respond locally.
    /// Fast execution, suitable for CI/quick iteration.
    #[default]
    Mock,

    /// Use Docker containers as executors.
    /// More realistic execution, tests real SSH.
    Container,

    /// Use real VMs as executors.
    /// Full fidelity testing with actual cross-OS behavior.
    Vm,
}

impl std::fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecutionMode::Mock => write!(f, "mock"),
            ExecutionMode::Container => write!(f, "container"),
            ExecutionMode::Vm => write!(f, "vm"),
        }
    }
}

/// Fleet shape configuration specifying host requirements per OS.
#[derive(Debug, Clone, Default)]
pub struct FleetShape {
    /// Number of Linux hosts (min, max).
    pub linux: Option<(usize, usize)>,
    /// Number of macOS hosts (min, max).
    pub macos: Option<(usize, usize)>,
    /// Number of Windows hosts (min, max).
    pub windows: Option<(usize, usize)>,
}

impl FleetShape {
    /// Create a fleet shape with specified Linux and macOS counts.
    pub fn linux_macos(linux: usize, macos: usize) -> Self {
        Self {
            linux: Some((linux, linux)),
            macos: Some((macos, macos)),
            windows: None,
        }
    }

    /// Create a fleet shape with only Linux hosts.
    pub fn linux_only(count: usize) -> Self {
        Self {
            linux: Some((count, count)),
            macos: None,
            windows: None,
        }
    }

    /// Get the total number of hosts required.
    pub fn total_hosts(&self) -> usize {
        let mut total = 0;
        if let Some((min, _)) = self.linux {
            total += min;
        }
        if let Some((min, _)) = self.macos {
            total += min;
        }
        if let Some((min, _)) = self.windows {
            total += min;
        }
        total
    }
}

/// Port configuration for test isolation.
#[derive(Debug, Clone, Default)]
pub struct PortConfig {
    /// REST API port (None = auto-allocate).
    pub rest_port: Option<u16>,
    /// QUIC listener port for fleet services (None = auto-allocate).
    pub fleet_port: Option<u16>,
    /// SSH port base for executors (None = auto-allocate).
    pub ssh_port_base: Option<u16>,
}

impl PortConfig {
    /// Create config with all ports auto-allocated.
    pub fn auto() -> Self {
        Self::default()
    }

    /// Create config with specific REST port.
    pub fn with_rest_port(port: u16) -> Self {
        Self {
            rest_port: Some(port),
            ..Default::default()
        }
    }
}

/// Configuration for a single executor in the test.
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// Unique name for this executor.
    pub name: String,
    /// Operating system for this executor.
    pub os: OperatingSystem,
    /// Whether this executor is the leader.
    pub is_leader: bool,
    /// Tags applied to this executor.
    pub tags: Vec<(String, String)>,
    /// Local SSH port (for SSH-over-CONNECT).
    pub ssh_port: Option<u16>,
}

impl ExecutorConfig {
    /// Create a new executor config with defaults.
    pub fn new(name: impl Into<String>, os: OperatingSystem) -> Self {
        Self {
            name: name.into(),
            os,
            is_leader: false,
            tags: Vec::new(),
            ssh_port: None,
        }
    }

    /// Create a Linux executor config.
    pub fn linux(name: impl Into<String>) -> Self {
        Self::new(name, OperatingSystem::Linux)
    }

    /// Create a macOS executor config.
    pub fn macos(name: impl Into<String>) -> Self {
        Self::new(name, OperatingSystem::Macos)
    }

    /// Create a Windows executor config.
    pub fn windows(name: impl Into<String>) -> Self {
        Self::new(name, OperatingSystem::Windows)
    }

    /// Mark this executor as the leader.
    pub fn as_leader(mut self) -> Self {
        self.is_leader = true;
        self
    }

    /// Add a tag to this executor.
    pub fn with_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.push((key.into(), value.into()));
        self
    }

    /// Set the SSH port for this executor.
    pub fn with_ssh_port(mut self, port: u16) -> Self {
        self.ssh_port = Some(port);
        self
    }
}

/// Main configuration for fleet E2E tests.
#[derive(Debug, Clone)]
pub struct FleetTestConfig {
    /// Execution mode (mock, container, vm).
    pub mode: ExecutionMode,
    /// Fleet shape requirements.
    pub fleet_shape: FleetShape,
    /// Test timeout.
    pub timeout: Duration,
    /// Whether to preserve temp dirs on failure for debugging.
    pub preserve_on_failure: bool,
    /// Port configuration (None = auto-allocate).
    pub ports: PortConfig,
    /// Whether to enable verbose logging.
    pub verbose: bool,
    /// Test identifier for isolation.
    pub test_id: Option<String>,
}

impl Default for FleetTestConfig {
    fn default() -> Self {
        Self {
            mode: ExecutionMode::Mock,
            fleet_shape: FleetShape::linux_macos(1, 1),
            timeout: Duration::from_secs(60),
            preserve_on_failure: false,
            ports: PortConfig::auto(),
            verbose: false,
            test_id: None,
        }
    }
}

impl FleetTestConfig {
    /// Create a new config with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a config for mock mode testing.
    pub fn mock() -> Self {
        Self {
            mode: ExecutionMode::Mock,
            ..Default::default()
        }
    }

    /// Create a config for container mode testing.
    pub fn container() -> Self {
        Self {
            mode: ExecutionMode::Container,
            ..Default::default()
        }
    }

    /// Create a config for VM mode testing.
    pub fn vm() -> Self {
        Self {
            mode: ExecutionMode::Vm,
            ..Default::default()
        }
    }

    /// Set the fleet shape.
    pub fn with_fleet_shape(mut self, shape: FleetShape) -> Self {
        self.fleet_shape = shape;
        self
    }

    /// Set the test timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Enable preserving temp directories on failure.
    pub fn preserve_on_failure(mut self) -> Self {
        self.preserve_on_failure = true;
        self
    }

    /// Set port configuration.
    pub fn with_ports(mut self, ports: PortConfig) -> Self {
        self.ports = ports;
        self
    }

    /// Enable verbose logging.
    pub fn verbose(mut self) -> Self {
        self.verbose = true;
        self
    }

    /// Set a specific test ID for isolation.
    pub fn with_test_id(mut self, id: impl Into<String>) -> Self {
        self.test_id = Some(id.into());
        self
    }

    /// Generate a unique test ID if not already set.
    pub fn ensure_test_id(&mut self) -> &str {
        if self.test_id.is_none() {
            self.test_id = Some(uuid::Uuid::new_v4().to_string());
        }
        self.test_id.as_ref().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fleet_shape_total() {
        let shape = FleetShape::linux_macos(2, 1);
        assert_eq!(shape.total_hosts(), 3);

        let shape = FleetShape::linux_only(3);
        assert_eq!(shape.total_hosts(), 3);

        let shape = FleetShape::default();
        assert_eq!(shape.total_hosts(), 0);
    }

    #[test]
    fn test_executor_config_builder() {
        let config = ExecutorConfig::linux("test-linux")
            .as_leader()
            .with_tag("env", "test")
            .with_ssh_port(2222);

        assert_eq!(config.name, "test-linux");
        assert_eq!(config.os, OperatingSystem::Linux);
        assert!(config.is_leader);
        assert_eq!(config.tags.len(), 1);
        assert_eq!(config.ssh_port, Some(2222));
    }

    #[test]
    fn test_config_builder() {
        let config = FleetTestConfig::mock()
            .with_fleet_shape(FleetShape::linux_only(2))
            .with_timeout(Duration::from_secs(30))
            .preserve_on_failure()
            .verbose();

        assert_eq!(config.mode, ExecutionMode::Mock);
        assert_eq!(config.timeout.as_secs(), 30);
        assert!(config.preserve_on_failure);
        assert!(config.verbose);
    }
}
