// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet assignment logic for multi-OS task execution.
//!
//! This module implements the host assignment algorithm that matches task
//! fleet requirements to available executor hosts.
//!
//! # Assignment Algorithm
//!
//! 1. **Required hosts** - Hosts explicitly named in `required_hosts` must all
//!    be available. If any are missing, the request fails with 409 Conflict.
//!
//! 2. **Shape requirements** - After assigning required hosts, fill remaining
//!    OS requirements from the shape. For each OS (Linux, macOS, Windows):
//!    - Count how many are already assigned from required hosts
//!    - Assign more hosts from the pool until the minimum is met
//!    - Do not exceed the maximum if specified
//!
//! 3. **Optional hosts** - Hosts named in `optional_hosts` are added if available.
//!    Missing optional hosts do not cause failures.
//!
//! # Leader Selection
//!
//! The leader is selected with the following priority:
//! 1. Explicit `leader.host` if specified and in the assignment
//! 2. First host matching `leader.os` preference
//! 3. First Linux host (best for CoW snapshots)
//! 4. First assigned host
//!
//! # References
//!
//! - specs/Multi-OS-Testing.md

use ah_domain_types::{FleetHost, OperatingSystem};
use ah_rest_api_contract::{
    AssignmentType, FleetAssignment, FleetConfig, FleetMode, FleetRequirementsError,
    HostAssignment, LeaderPreference,
};
use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use thiserror::Error;

// =============================================================================
// Error Types
// =============================================================================

/// Errors that can occur during fleet assignment.
#[derive(Debug, Clone, Error)]
pub enum FleetAssignmentError {
    /// Fleet requirements cannot be satisfied with available hosts.
    #[error("fleet requirements cannot be satisfied")]
    RequirementsUnmet(FleetRequirementsError),

    /// Invalid fleet configuration.
    #[error("invalid fleet configuration: {0}")]
    InvalidConfig(String),

    /// No hosts available.
    #[error("no hosts available in the registry")]
    NoHostsAvailable,
}

impl FleetAssignmentError {
    /// Convert to FleetRequirementsError for API response.
    pub fn to_requirements_error(&self) -> FleetRequirementsError {
        match self {
            FleetAssignmentError::RequirementsUnmet(err) => err.clone(),
            FleetAssignmentError::InvalidConfig(msg) => {
                let mut err = FleetRequirementsError::new();
                err.add_unmet("configuration", msg.clone());
                err
            }
            FleetAssignmentError::NoHostsAvailable => {
                let mut err = FleetRequirementsError::new();
                err.add_unmet("hosts", "no hosts available in the registry");
                err
            }
        }
    }
}

// =============================================================================
// Available Host (Registry Interface)
// =============================================================================

/// Information about an available host from the executor registry.
///
/// This is a simplified view of a host that provides the information
/// needed for fleet assignment decisions.
#[derive(Debug, Clone)]
pub struct AvailableHost {
    /// Host name (unique identifier).
    pub name: String,
    /// Operating system.
    pub os: OperatingSystem,
    /// Whether the host is currently available for assignment.
    pub available: bool,
    /// Tenant that owns this executor host.
    ///
    /// `None` is used for legacy single-user or unscoped test hosts. Multi-tenant
    /// API handlers must hide unscoped hosts rather than treating them as shared.
    pub org_id: Option<String>,
}

impl AvailableHost {
    /// Create a new available host.
    pub fn new(name: impl Into<String>, os: OperatingSystem) -> Self {
        Self {
            name: name.into(),
            os,
            available: true,
            org_id: None,
        }
    }

    /// Bind this host to a tenant.
    pub fn with_tenant_id(mut self, org_id: impl Into<String>) -> Self {
        self.org_id = Some(org_id.into());
        self
    }

    /// Create from a FleetHost.
    pub fn from_fleet_host(host: &FleetHost) -> Self {
        Self {
            name: host.name.clone(),
            os: host.os,
            available: true,
            org_id: None,
        }
    }
}

// =============================================================================
// Host Registry Trait
// =============================================================================

/// Trait for querying available hosts.
///
/// This trait abstracts the executor registry, allowing the assignment
/// algorithm to be tested with mock registries.
pub trait HostRegistry {
    /// Get all available hosts.
    fn get_available_hosts(&self) -> Vec<AvailableHost>;

    /// Get a specific host by name.
    fn get_host(&self, name: &str) -> Option<AvailableHost>;
}

/// Mock host registry for testing.
#[derive(Debug, Clone, Default)]
pub struct MockHostRegistry {
    hosts: Vec<AvailableHost>,
}

impl MockHostRegistry {
    /// Create a new mock registry with the given hosts.
    pub fn new(hosts: Vec<AvailableHost>) -> Self {
        Self { hosts }
    }

    /// Create a registry with a standard multi-OS setup for testing.
    pub fn standard_multi_os() -> Self {
        Self::new(vec![
            AvailableHost::new("linux-01", OperatingSystem::Linux),
            AvailableHost::new("linux-02", OperatingSystem::Linux),
            AvailableHost::new("macos-01", OperatingSystem::Macos),
            AvailableHost::new("windows-01", OperatingSystem::Windows),
        ])
    }
}

impl HostRegistry for MockHostRegistry {
    fn get_available_hosts(&self) -> Vec<AvailableHost> {
        self.hosts.iter().filter(|h| h.available).cloned().collect()
    }

    fn get_host(&self, name: &str) -> Option<AvailableHost> {
        self.hosts.iter().find(|h| h.name == name && h.available).cloned()
    }
}

// =============================================================================
// Dynamic Host Registry
// =============================================================================

/// A thread-safe host registry that can be updated at runtime.
///
/// This replaces the hardcoded `MockHostRegistry` usage in REST handlers,
/// allowing hosts to be registered/unregistered dynamically. Use cases:
///
/// - E2E tests register mock executors programmatically
/// - Future QUIC enrollment code registers real executors
/// - The REST API reflects actual registered executor state
#[derive(Debug, Clone)]
pub struct DynamicHostRegistry {
    hosts: Arc<RwLock<Vec<AvailableHost>>>,
}

impl DynamicHostRegistry {
    /// Create an empty dynamic registry.
    pub fn new() -> Self {
        Self {
            hosts: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Register a new host.
    pub fn register(&self, host: AvailableHost) {
        self.hosts.write().unwrap().push(host);
    }

    /// Remove a host by name. Returns `true` if the host was found and removed.
    pub fn unregister(&self, name: &str) -> bool {
        let mut hosts = self.hosts.write().unwrap();
        let before = hosts.len();
        hosts.retain(|h| h.name != name);
        hosts.len() < before
    }

    /// Get all registered hosts (including unavailable ones).
    ///
    /// Unlike `get_available_hosts()` from the `HostRegistry` trait, this
    /// returns every host regardless of availability status. Used by the
    /// executor summary endpoint to report accurate total counts.
    pub fn get_all_hosts(&self) -> Vec<AvailableHost> {
        self.hosts.read().unwrap().clone()
    }

    /// Pre-populate with the standard multi-OS hosts (for backwards compatibility).
    pub fn with_standard_hosts() -> Self {
        let registry = Self::new();
        for host in MockHostRegistry::standard_multi_os().get_available_hosts() {
            registry.register(host);
        }
        registry
    }
}

impl Default for DynamicHostRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl HostRegistry for DynamicHostRegistry {
    fn get_available_hosts(&self) -> Vec<AvailableHost> {
        self.hosts.read().unwrap().iter().filter(|h| h.available).cloned().collect()
    }

    fn get_host(&self, name: &str) -> Option<AvailableHost> {
        self.hosts
            .read()
            .unwrap()
            .iter()
            .find(|h| h.name == name && h.available)
            .cloned()
    }
}

// =============================================================================
// Fleet Assignment Builder
// =============================================================================

/// Builder for creating fleet assignments.
///
/// This struct accumulates host assignments and tracks which requirements
/// have been fulfilled.
#[derive(Debug)]
struct AssignmentBuilder {
    /// Hosts that have been assigned.
    assigned: Vec<HostAssignment>,
    /// Names of assigned hosts (for deduplication).
    assigned_names: HashSet<String>,
    /// Counts of assigned hosts by OS.
    os_counts: OsCounts,
}

#[derive(Debug, Default)]
struct OsCounts {
    linux: u32,
    macos: u32,
    windows: u32,
}

impl OsCounts {
    fn get(&self, os: OperatingSystem) -> u32 {
        match os {
            OperatingSystem::Linux => self.linux,
            OperatingSystem::Macos => self.macos,
            OperatingSystem::Windows => self.windows,
        }
    }

    fn increment(&mut self, os: OperatingSystem) {
        match os {
            OperatingSystem::Linux => self.linux += 1,
            OperatingSystem::Macos => self.macos += 1,
            OperatingSystem::Windows => self.windows += 1,
        }
    }
}

impl AssignmentBuilder {
    fn new() -> Self {
        Self {
            assigned: Vec::new(),
            assigned_names: HashSet::new(),
            os_counts: OsCounts::default(),
        }
    }

    /// Add a host assignment if not already assigned.
    fn add(&mut self, host: &AvailableHost, assignment_type: AssignmentType) -> bool {
        if self.assigned_names.contains(&host.name) {
            return false;
        }

        self.assigned.push(HostAssignment::new(
            host.name.clone(),
            host.os,
            assignment_type,
        ));
        self.assigned_names.insert(host.name.clone());
        self.os_counts.increment(host.os);
        true
    }

    /// Check if a host is already assigned.
    fn is_assigned(&self, name: &str) -> bool {
        self.assigned_names.contains(name)
    }

    /// Get the count for an OS.
    fn os_count(&self, os: OperatingSystem) -> u32 {
        self.os_counts.get(os)
    }

    /// Get all assignments.
    fn into_assignments(self) -> Vec<HostAssignment> {
        self.assigned
    }
}

// =============================================================================
// Fleet Assignment Algorithm
// =============================================================================

/// Perform fleet assignment given a configuration and available hosts.
///
/// # Arguments
///
/// * `config` - The fleet configuration specifying requirements.
/// * `registry` - The host registry to query for available hosts.
///
/// # Returns
///
/// A `FleetAssignment` on success, or a `FleetAssignmentError` if the
/// requirements cannot be satisfied.
///
/// # Algorithm
///
/// 1. Validate the fleet configuration.
/// 2. Assign required hosts (fail if any unavailable).
/// 3. Fill shape requirements by OS.
/// 4. Add optional hosts if available.
/// 5. Select the leader.
pub fn assign_fleet(
    config: &FleetConfig,
    registry: &dyn HostRegistry,
) -> Result<FleetAssignment, FleetAssignmentError> {
    // Validate configuration
    config
        .validate_config()
        .map_err(|e| FleetAssignmentError::InvalidConfig(e.to_string()))?;

    let available_hosts = registry.get_available_hosts();
    if available_hosts.is_empty() {
        return Err(FleetAssignmentError::NoHostsAvailable);
    }

    // Build host lookup for O(1) access
    let hosts_by_name: std::collections::HashMap<&str, &AvailableHost> =
        available_hosts.iter().map(|h| (h.name.as_str(), h)).collect();

    // Track available hosts by OS for shape assignment (using struct since OperatingSystem doesn't impl Hash)
    let mut hosts_linux: Vec<&AvailableHost> = Vec::new();
    let mut hosts_macos: Vec<&AvailableHost> = Vec::new();
    let mut hosts_windows: Vec<&AvailableHost> = Vec::new();
    for host in &available_hosts {
        match host.os {
            OperatingSystem::Linux => hosts_linux.push(host),
            OperatingSystem::Macos => hosts_macos.push(host),
            OperatingSystem::Windows => hosts_windows.push(host),
        }
    }
    let get_os_hosts = |os: OperatingSystem| -> &[&AvailableHost] {
        match os {
            OperatingSystem::Linux => &hosts_linux,
            OperatingSystem::Macos => &hosts_macos,
            OperatingSystem::Windows => &hosts_windows,
        }
    };

    let mut builder = AssignmentBuilder::new();
    let mut error = FleetRequirementsError::new();

    // Record available hosts for error reporting
    for host in &available_hosts {
        error.add_available_host(&host.name);
    }

    // Step 1: Assign required hosts
    for required_name in &config.required_hosts {
        if let Some(host) = hosts_by_name.get(required_name.as_str()) {
            builder.add(host, AssignmentType::Required);
        } else {
            error.add_unavailable_host(required_name);
            error.add_unmet(
                format!("required host '{}'", required_name),
                "host not available in registry",
            );
        }
    }

    // Check if required hosts constraint failed
    if !error.unavailable_hosts.is_empty() {
        return Err(FleetAssignmentError::RequirementsUnmet(error));
    }

    // Step 2: Fill shape requirements by OS
    if config.mode == FleetMode::MultiOs {
        for os in [
            OperatingSystem::Linux,
            OperatingSystem::Macos,
            OperatingSystem::Windows,
        ] {
            if let Some(req) = config.shape.get(os) {
                let current_count = builder.os_count(os);
                let needed = req.min.saturating_sub(current_count);

                // Find additional hosts of this OS
                let os_hosts = get_os_hosts(os);
                let mut assigned_for_os = 0u32;

                for host in os_hosts {
                    if builder.is_assigned(&host.name) {
                        continue;
                    }

                    // Check if we've met the minimum
                    if assigned_for_os >= needed {
                        // Check if we should add more (up to max)
                        if let Some(max) = req.max {
                            if builder.os_count(os) >= max {
                                break;
                            }
                        }
                        // Only add up to minimum unless there's room
                        break;
                    }

                    if builder.add(host, AssignmentType::Shape) {
                        assigned_for_os += 1;
                    }
                }

                // Check if minimum was satisfied
                let final_count = builder.os_count(os);
                if final_count < req.min {
                    error.add_unmet(
                        format!("{:?} >= {}", os, req.min),
                        format!(
                            "only {} {:?} host(s) available, need {}",
                            final_count, os, req.min
                        ),
                    );
                }
            }
        }

        // Check if shape requirements failed
        if !error.unmet.is_empty() {
            return Err(FleetAssignmentError::RequirementsUnmet(error));
        }
    }

    // Step 3: Add optional hosts
    for optional_name in &config.optional_hosts {
        if let Some(host) = hosts_by_name.get(optional_name.as_str()) {
            builder.add(host, AssignmentType::Optional);
        }
        // Optional hosts don't cause errors if unavailable
    }

    // Step 4: Select leader and build final assignment
    let assignments = builder.into_assignments();
    if assignments.is_empty() {
        return Err(FleetAssignmentError::NoHostsAvailable);
    }

    let leader_idx = select_leader_index(&assignments, config.leader.as_ref());
    let mut assignments = assignments;
    let leader = assignments.remove(leader_idx);
    let followers = assignments;

    Ok(FleetAssignment::with_followers(leader, followers))
}

/// Select the index of the leader host from assignments.
///
/// Priority:
/// 1. Explicit `leader.host` if specified and present
/// 2. First host matching `leader.os` preference
/// 3. First Linux host (best for CoW snapshots)
/// 4. First host
fn select_leader_index(
    assignments: &[HostAssignment],
    leader_pref: Option<&LeaderPreference>,
) -> usize {
    if assignments.is_empty() {
        return 0;
    }

    // Check explicit host preference
    if let Some(pref) = leader_pref {
        if let Some(ref host_name) = pref.host {
            if let Some(idx) = assignments.iter().position(|a| a.name == *host_name) {
                return idx;
            }
        }

        // Check OS preference
        if let Some(os) = pref.os {
            if let Some(idx) = assignments.iter().position(|a| a.os == os) {
                return idx;
            }
        }
    }

    // Default: prefer Linux (best for CoW snapshots)
    if let Some(idx) = assignments.iter().position(|a| a.os == OperatingSystem::Linux) {
        return idx;
    }

    // Fallback: first host
    0
}

/// Convenience function for single-host (non-fleet) execution.
///
/// Returns a single-host assignment using the first available Linux host,
/// or the first available host of any OS.
pub fn assign_single_host(
    registry: &dyn HostRegistry,
) -> Result<FleetAssignment, FleetAssignmentError> {
    let available_hosts = registry.get_available_hosts();

    // Prefer Linux
    let host = available_hosts
        .iter()
        .find(|h| h.os == OperatingSystem::Linux)
        .or_else(|| available_hosts.first())
        .ok_or(FleetAssignmentError::NoHostsAvailable)?;

    let leader = HostAssignment::new(host.name.clone(), host.os, AssignmentType::Shape);

    Ok(FleetAssignment::leader_only(leader))
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{FleetShape, OsRequirement};

    // =========================================================================
    // Unit Tests: Fleet Shape Parsing and Validation
    // =========================================================================

    /// Verifies that OsRequirement bounds validation works correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_os_requirement_validation() {
        // Valid: min <= max
        let valid = OsRequirement::new(1, Some(2));
        assert!(valid.validate_bounds().is_ok());

        // Valid: exact match
        let exact = OsRequirement::exact(3);
        assert!(exact.validate_bounds().is_ok());

        // Valid: no max
        let no_max = OsRequirement::at_least(1);
        assert!(no_max.validate_bounds().is_ok());

        // Invalid: min > max
        let invalid = OsRequirement::new(5, Some(2));
        assert!(invalid.validate_bounds().is_err());
    }

    /// Verifies that FleetShape can retrieve OS requirements.
    #[test]
    #[serial_test::parallel(env)]
    fn test_fleet_shape_get() {
        let shape = FleetShape::new()
            .with_linux(OsRequirement::exact(2))
            .with_macos(OsRequirement::exact(1));

        assert!(shape.get(OperatingSystem::Linux).is_some());
        assert!(shape.get(OperatingSystem::Macos).is_some());
        assert!(shape.get(OperatingSystem::Windows).is_none());
    }

    /// Verifies that FleetConfig validation catches empty shape in MultiOs mode.
    #[test]
    #[serial_test::parallel(env)]
    fn test_fleet_config_empty_shape_multi_os() {
        let config = FleetConfig {
            mode: FleetMode::MultiOs,
            shape: FleetShape::new(), // Empty
            ..Default::default()
        };

        assert!(config.validate_config().is_err());
    }

    /// Verifies that FleetConfig validation passes for valid configs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_fleet_config_valid() {
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_macos(OsRequirement::exact(1)),
        );

        assert!(config.validate_config().is_ok());
    }

    // =========================================================================
    // Unit Tests: Host Assignment Algorithm
    // =========================================================================

    /// Verifies that required hosts are assigned first.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_required_hosts() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::single()
            .with_required_hosts(vec!["linux-01".to_string(), "macos-01".to_string()]);

        let result = assign_fleet(&config, &registry).unwrap();

        // Both required hosts should be assigned
        assert_eq!(result.total_hosts(), 2);

        // Check that they have Required assignment type
        let all_hosts: Vec<_> =
            std::iter::once(&result.leader).chain(result.followers.iter()).collect();

        assert!(all_hosts.iter().any(|h| h.name == "linux-01"));
        assert!(all_hosts.iter().any(|h| h.name == "macos-01"));
    }

    /// Verifies that missing required hosts cause failure.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_missing_required_host() {
        let registry = MockHostRegistry::standard_multi_os();
        let config =
            FleetConfig::single().with_required_hosts(vec!["nonexistent-host".to_string()]);

        let result = assign_fleet(&config, &registry);

        assert!(result.is_err());
        if let Err(FleetAssignmentError::RequirementsUnmet(err)) = result {
            assert!(err.unavailable_hosts.contains(&"nonexistent-host".to_string()));
        } else {
            panic!("Expected RequirementsUnmet error");
        }
    }

    /// Verifies that shape requirements are filled after required hosts.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_shape_requirements() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(2))
                .with_macos(OsRequirement::exact(1)),
        );

        let result = assign_fleet(&config, &registry).unwrap();

        // Should have 2 Linux + 1 macOS = 3 hosts
        assert_eq!(result.total_hosts(), 3);

        let by_os = result.hosts_by_os();
        assert_eq!(by_os.get(OperatingSystem::Linux).len(), 2);
        assert_eq!(by_os.get(OperatingSystem::Macos).len(), 1);
    }

    /// Verifies that insufficient hosts for shape cause failure.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_insufficient_hosts_for_shape() {
        let registry =
            MockHostRegistry::new(vec![AvailableHost::new("linux-01", OperatingSystem::Linux)]);

        let config = FleetConfig::multi_os(
            FleetShape::new().with_linux(OsRequirement::exact(3)), // Need 3, only have 1
        );

        let result = assign_fleet(&config, &registry);

        assert!(result.is_err());
        if let Err(FleetAssignmentError::RequirementsUnmet(err)) = result {
            assert!(!err.unmet.is_empty());
        } else {
            panic!("Expected RequirementsUnmet error");
        }
    }

    /// Verifies that optional hosts are added when available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_optional_hosts() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::exact(1)))
            .with_optional_hosts(vec!["windows-01".to_string()]);

        let result = assign_fleet(&config, &registry).unwrap();

        // Should have 1 Linux (required) + 1 Windows (optional) = 2 hosts
        assert_eq!(result.total_hosts(), 2);

        let all_hosts: Vec<_> =
            std::iter::once(&result.leader).chain(result.followers.iter()).collect();

        assert!(all_hosts.iter().any(|h| h.name == "windows-01"));
    }

    /// Verifies that missing optional hosts don't cause failure.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_missing_optional_host_ok() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::exact(1)))
            .with_optional_hosts(vec!["nonexistent-host".to_string()]);

        let result = assign_fleet(&config, &registry);

        // Should succeed - optional hosts don't cause failures
        assert!(result.is_ok());
        assert_eq!(result.unwrap().total_hosts(), 1);
    }

    // =========================================================================
    // Unit Tests: Leader Selection
    // =========================================================================

    /// Verifies that explicit host preference takes priority.
    #[test]
    #[serial_test::parallel(env)]
    fn test_leader_selection_explicit_host() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_macos(OsRequirement::exact(1)),
        )
        .with_leader(LeaderPreference::new().with_host("macos-01"));

        let result = assign_fleet(&config, &registry).unwrap();

        // Leader should be macos-01 despite Linux being default
        assert_eq!(result.leader.name, "macos-01");
        assert_eq!(result.leader.os, OperatingSystem::Macos);
    }

    /// Verifies that OS preference works when no explicit host is set.
    #[test]
    #[serial_test::parallel(env)]
    fn test_leader_selection_os_preference() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_macos(OsRequirement::exact(1)),
        )
        .with_leader(LeaderPreference::new().with_os(OperatingSystem::Macos));

        let result = assign_fleet(&config, &registry).unwrap();

        // Leader should be a macOS host
        assert_eq!(result.leader.os, OperatingSystem::Macos);
    }

    /// Verifies that Linux is preferred by default.
    #[test]
    #[serial_test::parallel(env)]
    fn test_leader_selection_default_linux() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_macos(OsRequirement::exact(1)),
        );

        let result = assign_fleet(&config, &registry).unwrap();

        // Leader should be Linux by default (best for CoW snapshots)
        assert_eq!(result.leader.os, OperatingSystem::Linux);
    }

    /// Verifies that first host is used when no Linux available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_leader_selection_fallback_first() {
        let registry = MockHostRegistry::new(vec![
            AvailableHost::new("macos-01", OperatingSystem::Macos),
            AvailableHost::new("windows-01", OperatingSystem::Windows),
        ]);

        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_macos(OsRequirement::exact(1))
                .with_windows(OsRequirement::exact(1)),
        );

        let result = assign_fleet(&config, &registry).unwrap();

        // Should use first available host (macos-01)
        assert_eq!(result.leader.name, "macos-01");
    }

    // =========================================================================
    // Unit Tests: Single Host Assignment
    // =========================================================================

    /// Verifies single host assignment prefers Linux.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_single_host_prefers_linux() {
        let registry = MockHostRegistry::standard_multi_os();
        let result = assign_single_host(&registry).unwrap();

        assert_eq!(result.total_hosts(), 1);
        assert_eq!(result.leader.os, OperatingSystem::Linux);
    }

    /// Verifies single host assignment falls back to other OS.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_single_host_fallback() {
        let registry =
            MockHostRegistry::new(vec![AvailableHost::new("macos-01", OperatingSystem::Macos)]);

        let result = assign_single_host(&registry).unwrap();

        assert_eq!(result.total_hosts(), 1);
        assert_eq!(result.leader.os, OperatingSystem::Macos);
    }

    /// Verifies error when no hosts available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_assign_no_hosts_available() {
        let registry = MockHostRegistry::new(vec![]);
        let result = assign_single_host(&registry);

        assert!(matches!(
            result,
            Err(FleetAssignmentError::NoHostsAvailable)
        ));
    }

    // =========================================================================
    // Unit Tests: Edge Cases
    // =========================================================================

    /// Verifies that duplicate hosts in required_hosts are handled.
    #[test]
    #[serial_test::parallel(env)]
    fn test_duplicate_required_hosts() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::single().with_required_hosts(vec![
            "linux-01".to_string(),
            "linux-01".to_string(), // Duplicate
        ]);

        let result = assign_fleet(&config, &registry).unwrap();

        // Should deduplicate
        assert_eq!(result.total_hosts(), 1);
    }

    /// Verifies that required and optional hosts don't double-count.
    #[test]
    #[serial_test::parallel(env)]
    fn test_required_and_optional_same_host() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::single()
            .with_required_hosts(vec!["linux-01".to_string()])
            .with_optional_hosts(vec!["linux-01".to_string()]);

        let result = assign_fleet(&config, &registry).unwrap();

        // Should only appear once
        assert_eq!(result.total_hosts(), 1);
    }

    /// Verifies handling of zero minimum requirement.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zero_minimum_requirement() {
        let registry =
            MockHostRegistry::new(vec![AvailableHost::new("linux-01", OperatingSystem::Linux)]);

        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_windows(OsRequirement::optional(1)), // min=0, max=1
        );

        let result = assign_fleet(&config, &registry).unwrap();

        // Should succeed with just Linux (Windows is optional with min=0)
        assert_eq!(result.total_hosts(), 1);
        assert_eq!(result.leader.os, OperatingSystem::Linux);
    }

    // =========================================================================
    // Unit Tests: DynamicHostRegistry
    // =========================================================================

    /// Verifies that DynamicHostRegistry starts empty.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dynamic_registry_empty() {
        let registry = DynamicHostRegistry::new();
        assert!(registry.get_available_hosts().is_empty());
        assert!(registry.get_host("nonexistent").is_none());
    }

    /// Verifies register and get_available_hosts.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dynamic_registry_register() {
        let registry = DynamicHostRegistry::new();
        registry.register(AvailableHost::new("linux-01", OperatingSystem::Linux));
        registry.register(AvailableHost::new("macos-01", OperatingSystem::Macos));

        let hosts = registry.get_available_hosts();
        assert_eq!(hosts.len(), 2);
        assert!(registry.get_host("linux-01").is_some());
        assert!(registry.get_host("macos-01").is_some());
    }

    /// Verifies unregister removes hosts and returns correct bool.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dynamic_registry_unregister() {
        let registry = DynamicHostRegistry::new();
        registry.register(AvailableHost::new("linux-01", OperatingSystem::Linux));
        registry.register(AvailableHost::new("macos-01", OperatingSystem::Macos));

        // Unregister existing host
        assert!(registry.unregister("linux-01"));
        assert_eq!(registry.get_available_hosts().len(), 1);
        assert!(registry.get_host("linux-01").is_none());

        // Unregister non-existing host
        assert!(!registry.unregister("nonexistent"));
        assert_eq!(registry.get_available_hosts().len(), 1);
    }

    /// Verifies with_standard_hosts pre-populates correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dynamic_registry_with_standard_hosts() {
        let registry = DynamicHostRegistry::with_standard_hosts();
        let hosts = registry.get_available_hosts();

        // Should match MockHostRegistry::standard_multi_os()
        assert_eq!(hosts.len(), 4);
        assert!(registry.get_host("linux-01").is_some());
        assert!(registry.get_host("linux-02").is_some());
        assert!(registry.get_host("macos-01").is_some());
        assert!(registry.get_host("windows-01").is_some());
    }

    /// Verifies DynamicHostRegistry works with assign_fleet.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dynamic_registry_with_fleet_assignment() {
        let registry = DynamicHostRegistry::new();
        registry.register(AvailableHost::new("linux-01", OperatingSystem::Linux));
        registry.register(AvailableHost::new("macos-01", OperatingSystem::Macos));

        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_macos(OsRequirement::exact(1)),
        );

        let result = assign_fleet(&config, &registry);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().total_hosts(), 2);
    }

    /// Verifies unavailable hosts are filtered out.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dynamic_registry_filters_unavailable() {
        let registry = DynamicHostRegistry::new();

        let mut unavailable = AvailableHost::new("linux-01", OperatingSystem::Linux);
        unavailable.available = false;
        registry.register(unavailable);
        registry.register(AvailableHost::new("linux-02", OperatingSystem::Linux));

        let hosts = registry.get_available_hosts();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "linux-02");
        assert!(registry.get_host("linux-01").is_none());
    }
}
