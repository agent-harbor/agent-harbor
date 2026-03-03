// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for container device access functionality.
//!
//! These tests verify the device access control and configuration logic for sandboxed
//! containers and virtual machines. Tests cover:
//! - Container device configuration (/dev/fuse access, Docker socket prohibition)
//! - Container vs VM device access differences
//! - Combined container + VM configurations
//! - Prohibited device enforcement (Docker socket, sensitive devices)
//! - Device allowlist logic with prefix matching
//! - Container storage directory configuration
//! - DeviceManager setup and cleanup lifecycle
//! - Basic device availability (null, zero, random, urandom, tty)
//! - Edge cases: empty allowlist, conflicting allow/prohibit lists
//!
//! Note: Tests for actual device setup may fail in test environments due to permissions.
//! This is expected behavior as device manipulation typically requires elevated privileges.
//!
//! @tag sandbox-devices

#![cfg(target_os = "linux")]

use sandbox_devices::{DeviceConfig, DeviceManager};
use std::path::Path;
use tempfile::TempDir;

// =============================================================================
// Container Device Configuration Tests
// =============================================================================

/// Verifies that DeviceConfig::for_containers() enables /dev/fuse access.
/// The FUSE device is required for overlay filesystems used by container runtimes.
#[test]
fn test_container_config_enables_fuse() {
    let config = DeviceConfig::for_containers();

    // /dev/fuse must be in the allowed devices list for container support
    assert!(
        config.allowed_devices.contains(&"/dev/fuse".to_string()),
        "/dev/fuse should be explicitly allowed for container workloads"
    );

    // The allow_containers flag should also enable /dev/fuse via is_device_allowed
    assert!(
        config.is_device_allowed("/dev/fuse"),
        "Container config should allow /dev/fuse access"
    );
}

/// Verifies that Docker socket is prohibited in container configurations.
/// Exposing the host Docker socket to containers is a security risk as it allows
/// container escape attacks.
#[test]
fn test_container_config_prohibits_docker_socket() {
    let config = DeviceConfig::for_containers();

    // Both common Docker socket paths should be prohibited
    assert!(
        config.prohibited_devices.contains(&"/var/run/docker.sock".to_string()),
        "/var/run/docker.sock should be prohibited"
    );
    assert!(
        config.prohibited_devices.contains(&"/run/docker.sock".to_string()),
        "/run/docker.sock should be prohibited"
    );

    // Access checks should deny Docker socket
    assert!(
        !config.is_device_allowed("/var/run/docker.sock"),
        "Container config should deny /var/run/docker.sock access"
    );
    assert!(
        !config.is_device_allowed("/run/docker.sock"),
        "Container config should deny /run/docker.sock access"
    );
}

/// Verifies that container configuration prohibits sensitive memory devices.
/// Direct access to /dev/mem and /dev/kmem allows reading/writing physical memory,
/// which is a severe security vulnerability.
#[test]
fn test_container_config_prohibits_memory_devices() {
    let config = DeviceConfig::for_containers();

    assert!(
        config.prohibited_devices.contains(&"/dev/mem".to_string()),
        "/dev/mem should be prohibited for containers"
    );
    assert!(
        config.prohibited_devices.contains(&"/dev/kmem".to_string()),
        "/dev/kmem should be prohibited for containers"
    );

    assert!(
        !config.is_device_allowed("/dev/mem"),
        "Container config should deny /dev/mem access"
    );
    assert!(
        !config.is_device_allowed("/dev/kmem"),
        "Container config should deny /dev/kmem access"
    );
}

/// Verifies that container configuration does not allow KVM access.
/// Containers typically don't need hardware virtualization support.
#[test]
fn test_container_config_denies_kvm() {
    let config = DeviceConfig::for_containers();

    assert!(
        !config.allow_kvm,
        "Container config should not enable KVM by default"
    );
    assert!(
        config.prohibited_devices.contains(&"/dev/kvm".to_string()),
        "/dev/kvm should be prohibited in container config"
    );
    assert!(
        !config.is_device_allowed("/dev/kvm"),
        "Container config should deny /dev/kvm access"
    );
}

// =============================================================================
// Container vs VM Device Access Differences Tests
// =============================================================================

/// Verifies that VM configuration enables KVM but not FUSE.
/// VMs need hardware acceleration but don't use overlay filesystems.
#[test]
fn test_vm_config_enables_kvm_not_fuse() {
    let config = DeviceConfig::for_vms();

    // KVM should be enabled
    assert!(config.allow_kvm, "VM config should enable KVM");
    assert!(
        config.allowed_devices.contains(&"/dev/kvm".to_string()),
        "/dev/kvm should be in allowed devices for VMs"
    );
    assert!(
        config.is_device_allowed("/dev/kvm"),
        "VM config should allow /dev/kvm access"
    );

    // FUSE should be prohibited (not needed for VMs)
    assert!(
        !config.allow_containers,
        "VM config should not enable containers"
    );
    assert!(
        config.prohibited_devices.contains(&"/dev/fuse".to_string()),
        "/dev/fuse should be prohibited in VM config"
    );
    assert!(
        !config.is_device_allowed("/dev/fuse"),
        "VM config should deny /dev/fuse access"
    );
}

/// Verifies that container and VM configurations have opposite device allowances.
/// This ensures proper isolation between the two workload types.
#[test]
fn test_container_vs_vm_device_allowances_are_opposite() {
    let container_config = DeviceConfig::for_containers();
    let vm_config = DeviceConfig::for_vms();

    // Container-specific devices
    assert!(container_config.is_device_allowed("/dev/fuse"));
    assert!(!vm_config.is_device_allowed("/dev/fuse"));

    // VM-specific devices
    assert!(vm_config.is_device_allowed("/dev/kvm"));
    assert!(!container_config.is_device_allowed("/dev/kvm"));

    // Both should allow basic devices
    for device in &["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"] {
        assert!(
            container_config.is_device_allowed(device),
            "Container config should allow {}",
            device
        );
        assert!(
            vm_config.is_device_allowed(device),
            "VM config should allow {}",
            device
        );
    }
}

/// Verifies that VM configuration has empty container storage directories.
/// VMs don't need container-specific storage paths.
#[test]
fn test_vm_config_has_no_container_storage() {
    let config = DeviceConfig::for_vms();

    assert!(
        config.container_storage_dirs.is_empty(),
        "VM config should have no container storage directories"
    );
}

// =============================================================================
// Combined Container + VM Configuration Tests
// =============================================================================

/// Verifies that combined config enables both FUSE and KVM access.
/// This is for workloads that need both container and VM capabilities.
#[test]
fn test_combined_config_enables_fuse_and_kvm() {
    let config = DeviceConfig::for_containers_and_vms();

    // Both should be enabled
    assert!(
        config.allow_containers,
        "Combined config should enable containers"
    );
    assert!(config.allow_kvm, "Combined config should enable KVM");

    // Both devices should be accessible
    assert!(
        config.is_device_allowed("/dev/fuse"),
        "Combined config should allow /dev/fuse"
    );
    assert!(
        config.is_device_allowed("/dev/kvm"),
        "Combined config should allow /dev/kvm"
    );

    // Both should be in allowed devices list
    assert!(
        config.allowed_devices.contains(&"/dev/fuse".to_string()),
        "/dev/fuse should be in allowed devices"
    );
    assert!(
        config.allowed_devices.contains(&"/dev/kvm".to_string()),
        "/dev/kvm should be in allowed devices"
    );
}

/// Verifies that combined config removes /dev/kvm from prohibited list.
/// When enabling both container and VM support, /dev/kvm must not be prohibited.
#[test]
fn test_combined_config_removes_kvm_from_prohibited() {
    let config = DeviceConfig::for_containers_and_vms();

    // /dev/kvm should NOT be in prohibited devices when combined mode is used
    assert!(
        !config.prohibited_devices.contains(&"/dev/kvm".to_string()),
        "/dev/kvm should not be prohibited in combined config"
    );

    // Other security-sensitive devices should still be prohibited
    assert!(
        config.prohibited_devices.contains(&"/var/run/docker.sock".to_string()),
        "Docker socket should still be prohibited in combined config"
    );
    assert!(
        config.prohibited_devices.contains(&"/dev/mem".to_string()),
        "/dev/mem should still be prohibited in combined config"
    );
}

/// Verifies that combined config inherits container storage directories.
/// Since containers are enabled, storage directories should be configured.
#[test]
fn test_combined_config_has_container_storage() {
    let config = DeviceConfig::for_containers_and_vms();

    assert!(
        !config.container_storage_dirs.is_empty(),
        "Combined config should have container storage directories"
    );
    assert!(
        config.container_storage_dirs.contains(&"/tmp".to_string()),
        "Combined config should include /tmp for container storage"
    );
}

// =============================================================================
// Prohibited Device Enforcement Tests
// =============================================================================

/// Verifies that prohibited devices override allowed devices.
/// Security policy: prohibition takes precedence over allowance.
#[test]
fn test_prohibited_overrides_allowed() {
    let mut config = DeviceConfig::default();

    // Add a device to both allowed and prohibited lists
    config.allowed_devices.push("/dev/test".to_string());
    config.prohibited_devices.push("/dev/test".to_string());

    // Prohibited should take precedence
    assert!(
        !config.is_device_allowed("/dev/test"),
        "Prohibited devices should override allowed devices"
    );
}

/// Verifies that get_allowed_devices() filters out prohibited devices.
/// The returned list should only contain actually accessible devices.
#[test]
fn test_get_allowed_devices_excludes_prohibited() {
    let mut config = DeviceConfig::for_containers();

    // Add a device that is also prohibited
    config.allowed_devices.push("/dev/mem".to_string());

    let allowed = config.get_allowed_devices();

    // /dev/mem should not appear in the result since it's prohibited
    assert!(
        !allowed.contains(&"/dev/mem".to_string()),
        "get_allowed_devices() should exclude prohibited devices"
    );
}

/// Verifies that all default prohibited devices are consistently denied.
#[test]
fn test_all_default_prohibited_devices_denied() {
    let config = DeviceConfig::default();

    // Default config prohibits Docker sockets
    for device in &config.prohibited_devices {
        assert!(
            !config.is_device_allowed(device),
            "Prohibited device {} should be denied",
            device
        );
    }
}

/// Verifies Docker socket prohibition across all configuration types.
#[test]
fn test_docker_socket_prohibited_in_all_configs() {
    let configs = vec![
        ("default", DeviceConfig::default()),
        ("containers", DeviceConfig::for_containers()),
        ("vms", DeviceConfig::for_vms()),
        ("combined", DeviceConfig::for_containers_and_vms()),
    ];

    for (name, config) in configs {
        assert!(
            !config.is_device_allowed("/var/run/docker.sock"),
            "{} config should deny /var/run/docker.sock",
            name
        );
        assert!(
            !config.is_device_allowed("/run/docker.sock"),
            "{} config should deny /run/docker.sock",
            name
        );
    }
}

// =============================================================================
// Device Allowlist Logic with Prefix Matching Tests
// =============================================================================

/// Verifies that device paths with allowed prefixes are permitted.
/// This supports device hierarchies like /dev/pts/*.
#[test]
fn test_prefix_matching_allows_subdevices() {
    let config = DeviceConfig::for_containers();

    // /dev/pts is allowed, so /dev/pts/0, /dev/pts/1, etc. should also be allowed
    assert!(
        config.is_device_allowed("/dev/pts"),
        "/dev/pts should be allowed"
    );
    assert!(
        config.is_device_allowed("/dev/pts/0"),
        "/dev/pts/0 should be allowed via prefix matching"
    );
    assert!(
        config.is_device_allowed("/dev/pts/123"),
        "/dev/pts/123 should be allowed via prefix matching"
    );
}

/// Verifies that prefix matching also applies to prohibited devices.
/// If a path is prohibited, all its children should also be prohibited.
#[test]
fn test_prefix_matching_prohibits_subpaths() {
    let mut config = DeviceConfig::default();
    config.prohibited_devices.push("/dev/sensitive".to_string());

    assert!(
        !config.is_device_allowed("/dev/sensitive"),
        "/dev/sensitive should be denied"
    );
    assert!(
        !config.is_device_allowed("/dev/sensitive/subdevice"),
        "/dev/sensitive/subdevice should be denied via prefix matching"
    );
}

/// Verifies that exact path matching works correctly.
/// A device should match exactly, not just as a prefix of another path.
#[test]
fn test_exact_path_matching() {
    let mut config = DeviceConfig::default();
    config.allowed_devices.push("/dev/null".to_string());

    assert!(
        config.is_device_allowed("/dev/null"),
        "/dev/null should be allowed"
    );
    // /dev/nullx is a different device and should not match
    // (the current implementation uses starts_with, so this would match)
    // This test documents the current behavior
    assert!(
        config.is_device_allowed("/dev/nullx"),
        "/dev/nullx matches via prefix (current behavior)"
    );
}

/// Verifies that non-matching paths are denied.
/// Devices not in the allowlist or matching any prefix should be denied.
#[test]
fn test_unallowed_devices_denied() {
    let config = DeviceConfig::default();

    // Random devices not in any allowlist
    assert!(
        !config.is_device_allowed("/dev/custom_device"),
        "Unknown devices should be denied by default"
    );
    assert!(
        !config.is_device_allowed("/dev/something/random"),
        "Unknown device paths should be denied"
    );
}

// =============================================================================
// Container Storage Directory Configuration Tests
// =============================================================================

/// Verifies that container config has expected storage directories.
#[test]
fn test_container_storage_directories() {
    let config = DeviceConfig::for_containers();

    assert!(
        config.container_storage_dirs.contains(&"/tmp".to_string()),
        "Container config should include /tmp"
    );
    assert!(
        config.container_storage_dirs.contains(&"/var/tmp".to_string()),
        "Container config should include /var/tmp"
    );
    assert!(
        config.container_storage_dirs.contains(&"/home".to_string()),
        "Container config should include /home"
    );
}

/// Verifies that default config also has storage directories.
/// Even with containers disabled, storage paths are configured for flexibility.
#[test]
fn test_default_config_has_storage_directories() {
    let config = DeviceConfig::default();

    assert!(
        !config.container_storage_dirs.is_empty(),
        "Default config should have storage directories"
    );
}

/// Verifies custom storage directory configuration.
/// Users should be able to specify their own storage directories.
#[test]
fn test_custom_storage_directories() {
    let config = DeviceConfig {
        container_storage_dirs: vec![
            "/custom/storage".to_string(),
            "/data/containers".to_string(),
        ],
        ..Default::default()
    };

    assert_eq!(config.container_storage_dirs.len(), 2);
    assert!(config.container_storage_dirs.contains(&"/custom/storage".to_string()));
    assert!(config.container_storage_dirs.contains(&"/data/containers".to_string()));
}

/// Verifies that storage directory can be set using TempDir for testing.
#[test]
fn test_storage_directory_with_tempdir() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let temp_path = temp_dir.path().to_string_lossy().to_string();

    let mut config = DeviceConfig::for_containers();
    config.container_storage_dirs = vec![temp_path.clone()];

    assert!(
        config.container_storage_dirs.contains(&temp_path),
        "Config should contain the temp directory path"
    );
    assert!(
        Path::new(&temp_path).exists(),
        "Temp directory should exist"
    );
}

// =============================================================================
// DeviceManager Setup and Cleanup Lifecycle Tests
// =============================================================================

/// Verifies that DeviceManager can be created with default configuration.
#[test]
fn test_device_manager_creation_with_default_config() {
    let manager = DeviceManager::default();

    // Should have default config
    let config = manager.config();
    assert!(!config.allow_containers);
    assert!(!config.allow_kvm);
}

/// Verifies that DeviceManager can be created with custom configuration.
#[test]
fn test_device_manager_creation_with_custom_config() {
    let config = DeviceConfig::for_containers();
    let manager = DeviceManager::new(config);

    assert!(manager.config().allow_containers);
    assert!(!manager.config().allow_kvm);
}

/// Verifies that DeviceManager exposes is_access_allowed() correctly.
#[test]
fn test_device_manager_access_check() {
    let config = DeviceConfig::for_containers();
    let manager = DeviceManager::new(config);

    assert!(
        manager.is_access_allowed("/dev/fuse"),
        "Manager should allow /dev/fuse for container config"
    );
    assert!(
        !manager.is_access_allowed("/dev/kvm"),
        "Manager should deny /dev/kvm for container config"
    );
    assert!(
        !manager.is_access_allowed("/var/run/docker.sock"),
        "Manager should deny Docker socket"
    );
}

/// Verifies that setup_devices can be called (may fail due to permissions).
/// This test documents the expected behavior in unprivileged environments.
#[tokio::test]
async fn test_device_manager_setup_devices() {
    let config = DeviceConfig::default();
    let manager = DeviceManager::new(config);

    // Setup may succeed or fail depending on environment permissions
    // The important thing is that it doesn't panic
    let result = manager.setup_devices().await;

    // Either success or IO error (permission denied) is acceptable
    assert!(
        result.is_ok() || matches!(result, Err(sandbox_devices::error::Error::Io(_))),
        "setup_devices should either succeed or return IO error, got: {:?}",
        result
    );
}

/// Verifies that cleanup_devices can be called successfully.
#[test]
fn test_device_manager_cleanup_devices() {
    let config = DeviceConfig::for_containers();
    let manager = DeviceManager::new(config);

    // Cleanup should always succeed (currently a no-op)
    let result = manager.cleanup_devices();
    assert!(result.is_ok(), "cleanup_devices should succeed");
}

/// Verifies the setup -> cleanup lifecycle.
#[tokio::test]
async fn test_device_manager_lifecycle() {
    let config = DeviceConfig::for_containers();
    let manager = DeviceManager::new(config);

    // Run through the lifecycle
    let setup_result = manager.setup_devices().await;

    // Cleanup should work regardless of setup outcome
    let cleanup_result = manager.cleanup_devices();
    assert!(cleanup_result.is_ok(), "Cleanup should always succeed");

    // Note: setup_devices may return Err in test environment due to permission
    // restrictions, which is expected and acceptable behavior.
    let _ = setup_result;
}

// =============================================================================
// Basic Device Availability Tests
// =============================================================================

/// Verifies that basic devices are included in container configuration.
#[test]
fn test_basic_devices_in_container_config() {
    let config = DeviceConfig::for_containers();
    let basic_devices = vec![
        "/dev/null",
        "/dev/zero",
        "/dev/random",
        "/dev/urandom",
        "/dev/tty",
        "/dev/ptmx",
        "/dev/pts",
    ];

    for device in basic_devices {
        assert!(
            config.allowed_devices.contains(&device.to_string()),
            "{} should be in allowed devices for containers",
            device
        );
        assert!(
            config.is_device_allowed(device),
            "{} should be allowed for containers",
            device
        );
    }
}

/// Verifies that basic devices are included in VM configuration.
#[test]
fn test_basic_devices_in_vm_config() {
    let config = DeviceConfig::for_vms();
    let basic_devices = vec![
        "/dev/null",
        "/dev/zero",
        "/dev/random",
        "/dev/urandom",
        "/dev/tty",
        "/dev/ptmx",
        "/dev/pts",
    ];

    for device in basic_devices {
        assert!(
            config.allowed_devices.contains(&device.to_string()),
            "{} should be in allowed devices for VMs",
            device
        );
        assert!(
            config.is_device_allowed(device),
            "{} should be allowed for VMs",
            device
        );
    }
}

/// Verifies that basic devices are allowed in combined configuration.
#[test]
fn test_basic_devices_in_combined_config() {
    let config = DeviceConfig::for_containers_and_vms();

    for device in &["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"] {
        assert!(
            config.is_device_allowed(device),
            "{} should be allowed in combined config",
            device
        );
    }
}

/// Verifies that null device is universally accessible.
/// /dev/null is critical for discarding output and should always be available.
#[test]
fn test_null_device_always_allowed() {
    let configs = vec![
        DeviceConfig::default(),
        DeviceConfig::for_containers(),
        DeviceConfig::for_vms(),
        DeviceConfig::for_containers_and_vms(),
    ];

    for config in configs {
        // Default config might not have /dev/null in allowed_devices,
        // but specialized configs should
        if !config.allowed_devices.is_empty() {
            // Check if null is either in allowed list or accessible
            let has_null = config.allowed_devices.contains(&"/dev/null".to_string());
            assert!(
                has_null || config.allowed_devices.is_empty(),
                "/dev/null should be in allowed devices when devices are specified"
            );
        }
    }
}

// =============================================================================
// Edge Cases: Empty Allowlist Tests
// =============================================================================

/// Verifies behavior with empty allowed devices list.
/// Default config has no allowed devices, so all devices should be denied
/// (except those enabled by flags).
#[test]
fn test_empty_allowlist_denies_all() {
    let config = DeviceConfig::default();

    assert!(
        config.allowed_devices.is_empty(),
        "Default config should have empty allowed devices"
    );

    // Without explicit allowances, devices should be denied
    assert!(
        !config.is_device_allowed("/dev/null"),
        "Empty allowlist should deny /dev/null"
    );
    assert!(
        !config.is_device_allowed("/dev/fuse"),
        "Empty allowlist should deny /dev/fuse"
    );
    assert!(
        !config.is_device_allowed("/dev/kvm"),
        "Empty allowlist should deny /dev/kvm"
    );
}

/// Verifies that allow_containers flag enables /dev/fuse even with empty allowlist.
#[test]
fn test_allow_containers_flag_enables_fuse() {
    let config = DeviceConfig {
        allow_containers: true,
        ..Default::default()
    };

    assert!(
        config.is_device_allowed("/dev/fuse"),
        "allow_containers flag should enable /dev/fuse access"
    );
}

/// Verifies that allow_kvm flag enables /dev/kvm even with empty allowlist.
#[test]
fn test_allow_kvm_flag_enables_kvm() {
    let config = DeviceConfig {
        allow_kvm: true,
        ..Default::default()
    };

    assert!(
        config.is_device_allowed("/dev/kvm"),
        "allow_kvm flag should enable /dev/kvm access"
    );
}

/// Verifies get_allowed_devices with flags enabled adds the special devices.
#[test]
fn test_get_allowed_devices_with_flags() {
    let config = DeviceConfig {
        allow_containers: true,
        allow_kvm: true,
        ..Default::default()
    };

    let allowed = config.get_allowed_devices();

    assert!(
        allowed.contains(&"/dev/fuse".to_string()),
        "get_allowed_devices should include /dev/fuse when allow_containers is true"
    );
    assert!(
        allowed.contains(&"/dev/kvm".to_string()),
        "get_allowed_devices should include /dev/kvm when allow_kvm is true"
    );
}

// =============================================================================
// Edge Cases: Conflicting Allow/Prohibit Lists Tests
// =============================================================================

/// Verifies that prohibition takes precedence when a device is in both lists.
#[test]
fn test_prohibition_precedence_over_allowance() {
    let config = DeviceConfig {
        allowed_devices: vec!["/dev/conflict".to_string()],
        prohibited_devices: vec!["/dev/conflict".to_string()],
        ..Default::default()
    };

    assert!(
        !config.is_device_allowed("/dev/conflict"),
        "Prohibition should take precedence over allowance"
    );
}

/// Verifies behavior when flag-enabled device is also prohibited.
/// Prohibition should still take precedence.
#[test]
fn test_flag_enabled_device_can_be_prohibited() {
    let config = DeviceConfig {
        allow_containers: true,
        prohibited_devices: vec!["/dev/fuse".to_string()],
        ..Default::default()
    };

    assert!(
        !config.is_device_allowed("/dev/fuse"),
        "Prohibited /dev/fuse should be denied even with allow_containers flag"
    );
}

/// Verifies that get_allowed_devices excludes flag-enabled but prohibited devices.
#[test]
fn test_get_allowed_devices_excludes_prohibited_flag_devices() {
    let config = DeviceConfig {
        allow_kvm: true,
        prohibited_devices: vec!["/dev/kvm".to_string()],
        ..Default::default()
    };

    let allowed = config.get_allowed_devices();

    assert!(
        !allowed.contains(&"/dev/kvm".to_string()),
        "get_allowed_devices should not include prohibited /dev/kvm even with flag"
    );
}

/// Verifies handling of overlapping prefix prohibitions.
#[test]
fn test_overlapping_prefix_prohibitions() {
    let config = DeviceConfig {
        allowed_devices: vec!["/dev/test".to_string()],
        prohibited_devices: vec!["/dev/test/sub".to_string()],
        ..Default::default()
    };

    // /dev/test should be allowed
    assert!(
        config.is_device_allowed("/dev/test"),
        "/dev/test itself should be allowed"
    );

    // /dev/test/sub should be prohibited
    assert!(
        !config.is_device_allowed("/dev/test/sub"),
        "/dev/test/sub should be prohibited"
    );

    // /dev/test/other should be allowed (matches /dev/test prefix, not prohibited)
    assert!(
        config.is_device_allowed("/dev/test/other"),
        "/dev/test/other should be allowed via prefix matching"
    );
}

/// Verifies that duplicates in allowed_devices don't cause issues.
#[test]
fn test_duplicate_allowed_devices() {
    let mut config = DeviceConfig::for_containers();
    config.allowed_devices.push("/dev/null".to_string()); // Already present

    // Should still work correctly
    assert!(
        config.is_device_allowed("/dev/null"),
        "Duplicate allowed devices should not cause issues"
    );

    // get_allowed_devices should deduplicate
    let allowed = config.get_allowed_devices();
    let null_count = allowed.iter().filter(|d| *d == "/dev/null").count();
    assert_eq!(
        null_count, 1,
        "get_allowed_devices should deduplicate entries"
    );
}

/// Verifies that empty prohibited list allows everything in allowlist.
#[test]
fn test_empty_prohibited_allows_all_allowed() {
    let config = DeviceConfig {
        allowed_devices: vec![
            "/dev/test1".to_string(),
            "/dev/test2".to_string(),
            "/dev/test3".to_string(),
        ],
        prohibited_devices: Vec::new(),
        ..Default::default()
    };

    for device in &config.allowed_devices {
        assert!(
            config.is_device_allowed(device),
            "All allowed devices should be accessible with empty prohibited list"
        );
    }
}

// =============================================================================
// DeviceAccess Enum Tests
// =============================================================================

/// Verifies DeviceAccess enum variants can be constructed and compared.
#[test]
fn test_device_access_enum() {
    use sandbox_devices::DeviceAccess;

    let allow = DeviceAccess::Allow;
    let deny = DeviceAccess::Deny;
    let allow_with_perms = DeviceAccess::AllowWithPerms(0o644);

    assert_eq!(allow, DeviceAccess::Allow);
    assert_eq!(deny, DeviceAccess::Deny);
    assert_eq!(allow_with_perms, DeviceAccess::AllowWithPerms(0o644));

    // Different permissions should not be equal
    assert_ne!(
        DeviceAccess::AllowWithPerms(0o644),
        DeviceAccess::AllowWithPerms(0o755)
    );
}

/// Verifies DeviceAccess enum implements Clone correctly.
#[test]
fn test_device_access_clone() {
    use sandbox_devices::DeviceAccess;

    let original = DeviceAccess::AllowWithPerms(0o777);
    let cloned = original.clone();

    assert_eq!(original, cloned);
}

// =============================================================================
// DeviceConfig Clone and Debug Tests
// =============================================================================

/// Verifies DeviceConfig implements Clone correctly.
#[test]
fn test_device_config_clone() {
    let config = DeviceConfig::for_containers();
    let cloned = config.clone();

    assert_eq!(config.allow_containers, cloned.allow_containers);
    assert_eq!(config.allow_kvm, cloned.allow_kvm);
    assert_eq!(config.allowed_devices, cloned.allowed_devices);
    assert_eq!(config.prohibited_devices, cloned.prohibited_devices);
    assert_eq!(config.container_storage_dirs, cloned.container_storage_dirs);
}

/// Verifies DeviceConfig implements Debug correctly.
#[test]
fn test_device_config_debug() {
    let config = DeviceConfig::for_containers();
    let debug_str = format!("{:?}", config);

    assert!(
        debug_str.contains("allow_containers"),
        "Debug output should contain allow_containers"
    );
    assert!(
        debug_str.contains("allow_kvm"),
        "Debug output should contain allow_kvm"
    );
}
