// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enrollment integration for fleet orchestration.
//!
//! This module provides the integration layer between the fleet orchestrator and
//! the `ah-followerd` enrollment system. It enables provisioned VMs to be enrolled
//! as followers in the fleet, creating enrollment records that bind hosts to tenants.
//!
//! # Overview
//!
//! The enrollment flow works as follows:
//!
//! 1. The orchestrator provisions a VM with SSH access and tools
//! 2. The enrollment stage creates an [`EnrollmentRecord`] for the VM
//! 3. The enrollment record binds the VM to a tenant (default: single-user mode)
//! 4. Subsequent execution stages can use `ah-fleetctl` to run commands
//!
//! # Conversion
//!
//! This module provides conversion from orchestrator's [`VmConfig`] to the domain's
//! [`FleetHost`] type used by the enrollment system.
//!
//! ```ignore
//! use ah_fleet_orchestrator::{VmConfig, enrollment::vm_to_fleet_host};
//!
//! let vm_config = VmConfig::new("linux-vm", "192.168.1.100", "user", OperatingSystem::Linux, "/workspace");
//! let fleet_host = vm_to_fleet_host(&vm_config);
//! ```
//!
//! # References
//!
//! - Enrollment records: [`ah_followerd::EnrollmentRecord`]
//! - Fleet hosts: [`ah_domain_types::FleetHost`]

use ah_domain_types::{FleetHost, Tag, TransportMethod};
use ah_followerd::{EnrollmentRecord, enroll, enroll_default_tenant};

use crate::config::VmConfig;

/// Convert a VM configuration to a fleet host descriptor.
///
/// This function maps the orchestrator's [`VmConfig`] to the domain type [`FleetHost`]
/// used by the enrollment system. The conversion preserves:
///
/// - Name and operating system
/// - SSH connection details (hostname as address, port, username)
/// - Tags (converted from string format to Tag structs)
/// - Transport preferences (defaults to all methods in preference order)
///
/// # Arguments
///
/// * `vm` - The VM configuration from the orchestrator
///
/// # Returns
///
/// A [`FleetHost`] suitable for enrollment.
///
/// # Example
///
/// ```ignore
/// use ah_fleet_orchestrator::{VmConfig, enrollment::vm_to_fleet_host};
/// use ah_domain_types::OperatingSystem;
///
/// let vm = VmConfig::new("test-vm", "192.168.1.100", "admin", OperatingSystem::Linux, "/workspace");
/// let host = vm_to_fleet_host(&vm);
///
/// assert_eq!(host.name, "test-vm");
/// assert_eq!(host.ssh_address(), "192.168.1.100");
/// ```
pub fn vm_to_fleet_host(vm: &VmConfig) -> FleetHost {
    // Convert string tags to domain Tag type
    // The orchestrator uses simple string tags, which we convert to key=value format
    // where the key is "tag" for compatibility with the selector system.
    let tags: Vec<Tag> = vm
        .tags
        .iter()
        .map(|t| {
            // Check if the tag already has key=value format
            if t.contains('=') {
                let mut parts = t.splitn(2, '=');
                let key = parts.next().unwrap_or("tag").to_string();
                let value = parts.next().unwrap_or(t).to_string();
                Tag { key, value }
            } else {
                // Simple tag becomes tag=value
                Tag {
                    key: "tag".to_string(),
                    value: t.clone(),
                }
            }
        })
        .collect();

    FleetHost {
        name: vm.name.clone(),
        os: vm.os,
        tags,
        transports: TransportMethod::preference_order(),
        address: Some(vm.hostname.clone()),
        ssh_user: Some(vm.username.clone()),
        ssh_port: if vm.port != 22 { Some(vm.port) } else { None },
        ssh_identity: None, // Identity is handled by auth config, not stored in FleetHost
    }
}

/// Create an enrollment record for a VM using the default tenant.
///
/// This is a convenience function for single-user mode where tenant isolation
/// is not required. The enrollment record binds the VM to the default tenant
/// (nil UUID: `00000000-0000-0000-0000-000000000000`).
///
/// # Arguments
///
/// * `vm` - The VM configuration to enroll
///
/// # Returns
///
/// An [`EnrollmentRecord`] binding the VM to the default tenant.
///
/// # Example
///
/// ```ignore
/// use ah_fleet_orchestrator::{VmConfig, enrollment::enroll_vm_default_tenant};
/// use ah_domain_types::OperatingSystem;
///
/// let vm = VmConfig::new("linux-vm", "192.168.1.100", "user", OperatingSystem::Linux, "/workspace");
/// let record = enroll_vm_default_tenant(&vm);
///
/// assert_eq!(record.host.name, "linux-vm");
/// assert_eq!(record.tenant_id, "00000000-0000-0000-0000-000000000000");
/// ```
pub fn enroll_vm_default_tenant(vm: &VmConfig) -> EnrollmentRecord {
    let host = vm_to_fleet_host(vm);
    enroll_default_tenant(host)
}

/// Create an enrollment record for a VM with a specific tenant.
///
/// This function is used in multi-tenant deployments where VMs must be bound
/// to specific tenants. The tenant_id should be validated from an enrollment
/// token (JWT) before being passed here.
///
/// # Arguments
///
/// * `vm` - The VM configuration to enroll
/// * `tenant_id` - The tenant UUID to bind the VM to
///
/// # Returns
///
/// An [`EnrollmentRecord`] binding the VM to the specified tenant.
///
/// # Security
///
/// The caller is responsible for validating the tenant_id. In production,
/// this should come from a validated JWT claim, not user input.
pub fn enroll_vm(vm: &VmConfig, tenant_id: impl Into<String>) -> EnrollmentRecord {
    let host = vm_to_fleet_host(vm);
    enroll(host, tenant_id.into())
}

/// Batch enroll multiple VMs with the default tenant.
///
/// This is a convenience function for enrolling all VMs in a fleet at once.
/// Each VM is assigned to the default tenant.
///
/// # Arguments
///
/// * `vms` - Slice of VM configurations to enroll
///
/// # Returns
///
/// A vector of [`EnrollmentRecord`]s, one for each VM.
pub fn enroll_fleet_default_tenant(vms: &[VmConfig]) -> Vec<EnrollmentRecord> {
    vms.iter().map(enroll_vm_default_tenant).collect()
}

/// Batch enroll multiple VMs with a specific tenant.
///
/// # Arguments
///
/// * `vms` - Slice of VM configurations to enroll
/// * `tenant_id` - The tenant UUID to bind all VMs to
///
/// # Returns
///
/// A vector of [`EnrollmentRecord`]s, one for each VM.
pub fn enroll_fleet(vms: &[VmConfig], tenant_id: &str) -> Vec<EnrollmentRecord> {
    vms.iter().map(|vm| enroll_vm(vm, tenant_id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    /// Create a test VM configuration.
    fn test_vm(name: &str, os: OperatingSystem) -> VmConfig {
        VmConfig::new(name, "192.168.1.100", "testuser", os, "/workspace")
    }

    /// Create a test VM with tags.
    fn test_vm_with_tags(name: &str, tags: Vec<String>) -> VmConfig {
        VmConfig::new(
            name,
            "192.168.1.100",
            "testuser",
            OperatingSystem::Linux,
            "/workspace",
        )
        .with_tags(tags)
    }

    // =========================================================================
    // vm_to_fleet_host Tests
    // =========================================================================

    #[test]
    fn test_vm_to_fleet_host_basic() {
        let vm = test_vm("linux-vm", OperatingSystem::Linux);
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.name, "linux-vm");
        assert_eq!(host.os, OperatingSystem::Linux);
        assert_eq!(host.ssh_address(), "192.168.1.100");
        assert_eq!(host.ssh_user, Some("testuser".to_string()));
        assert!(host.ssh_port.is_none()); // Default port (22) is not stored
    }

    #[test]
    fn test_vm_to_fleet_host_with_custom_port() {
        let vm = test_vm("linux-vm", OperatingSystem::Linux).with_port(2222);
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.ssh_port, Some(2222));
        assert_eq!(host.effective_ssh_port(), 2222);
    }

    #[test]
    fn test_vm_to_fleet_host_with_simple_tags() {
        let vm = test_vm_with_tags("linux-vm", vec!["primary".to_string(), "build".to_string()]);
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.tags.len(), 2);
        assert!(host.tags.iter().any(|t| t.key == "tag" && t.value == "primary"));
        assert!(host.tags.iter().any(|t| t.key == "tag" && t.value == "build"));
    }

    #[test]
    fn test_vm_to_fleet_host_with_keyvalue_tags() {
        let vm = test_vm_with_tags(
            "linux-vm",
            vec!["env=production".to_string(), "region=us-west".to_string()],
        );
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.tags.len(), 2);
        assert!(host.tags.iter().any(|t| t.key == "env" && t.value == "production"));
        assert!(host.tags.iter().any(|t| t.key == "region" && t.value == "us-west"));
    }

    #[test]
    fn test_vm_to_fleet_host_windows() {
        let vm = test_vm("windows-vm", OperatingSystem::Windows);
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.os, OperatingSystem::Windows);
        assert!(!host.transports.is_empty());
    }

    #[test]
    fn test_vm_to_fleet_host_macos() {
        let vm = test_vm("macos-vm", OperatingSystem::Macos);
        let host = vm_to_fleet_host(&vm);

        assert_eq!(host.os, OperatingSystem::Macos);
    }

    // =========================================================================
    // Enrollment Tests
    // =========================================================================

    #[test]
    fn test_enroll_vm_default_tenant() {
        let vm = test_vm("linux-vm", OperatingSystem::Linux);
        let record = enroll_vm_default_tenant(&vm);

        assert_eq!(record.host.name, "linux-vm");
        assert_eq!(record.tenant_id, "00000000-0000-0000-0000-000000000000");
    }

    #[test]
    fn test_enroll_vm_with_tenant() {
        let vm = test_vm("linux-vm", OperatingSystem::Linux);
        let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
        let record = enroll_vm(&vm, tenant_id);

        assert_eq!(record.host.name, "linux-vm");
        assert_eq!(record.tenant_id, tenant_id);
    }

    #[test]
    fn test_enroll_fleet_default_tenant() {
        let vms = vec![
            test_vm("linux-vm", OperatingSystem::Linux),
            test_vm("macos-vm", OperatingSystem::Macos),
            test_vm("windows-vm", OperatingSystem::Windows),
        ];

        let records = enroll_fleet_default_tenant(&vms);

        assert_eq!(records.len(), 3);
        for record in &records {
            assert_eq!(record.tenant_id, "00000000-0000-0000-0000-000000000000");
        }

        // Verify each VM was enrolled
        let names: Vec<_> = records.iter().map(|r| r.host.name.as_str()).collect();
        assert!(names.contains(&"linux-vm"));
        assert!(names.contains(&"macos-vm"));
        assert!(names.contains(&"windows-vm"));
    }

    #[test]
    fn test_enroll_fleet_with_tenant() {
        let vms = vec![
            test_vm("vm1", OperatingSystem::Linux),
            test_vm("vm2", OperatingSystem::Linux),
        ];

        let tenant_id = "tenant-123";
        let records = enroll_fleet(&vms, tenant_id);

        assert_eq!(records.len(), 2);
        for record in &records {
            assert_eq!(record.tenant_id, tenant_id);
        }
    }

    #[test]
    fn test_enrollment_preserves_host_details() {
        let vm = test_vm_with_tags("complex-vm", vec!["env=prod".to_string()]).with_port(2222);
        let record = enroll_vm_default_tenant(&vm);

        // Verify host details are preserved
        assert_eq!(record.host.name, "complex-vm");
        assert_eq!(record.host.ssh_address(), "192.168.1.100");
        assert_eq!(record.host.ssh_user, Some("testuser".to_string()));
        assert_eq!(record.host.ssh_port, Some(2222));
        assert_eq!(record.host.tags.len(), 1);
        assert!(record.host.tags.iter().any(|t| t.key == "env" && t.value == "prod"));
    }

    #[test]
    fn test_enrollment_sets_timestamp() {
        let vm = test_vm("linux-vm", OperatingSystem::Linux);
        let before = chrono::Utc::now();
        let record = enroll_vm_default_tenant(&vm);
        let after = chrono::Utc::now();

        assert!(record.enrolled_at >= before);
        assert!(record.enrolled_at <= after);
    }
}
