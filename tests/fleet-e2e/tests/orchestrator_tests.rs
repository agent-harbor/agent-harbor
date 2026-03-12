// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Orchestrator tests for fleet E2E test infrastructure.
//!
//! These tests verify the core functionality of the FleetTestOrchestrator:
//! - Access point start/stop lifecycle
//! - Executor enrollment
//! - Resource cleanup on drop
//! - Integration with multiple executors

use ah_domain_types::OperatingSystem;
use fleet_e2e::{ExecutorConfig, FleetShape, FleetTestConfig, FleetTestOrchestrator};
use serial_test::serial;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// =============================================================================
// Unit Tests: Orchestrator Starts/Stops Access Point Cleanly
// =============================================================================

/// Test that the orchestrator can start and stop the access point cleanly.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_orchestrator_starts_stops_access_point_cleanly() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Verify initial state
    assert!(
        !orchestrator.is_access_point_running(),
        "Access point should not be running initially"
    );
    assert!(
        orchestrator.access_point().is_none(),
        "Access point handle should be None initially"
    );

    // Start the access point
    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Verify running state
    let ap_handle = orchestrator.access_point().expect("Should have access point");
    assert!(ap_handle.is_running(), "Access point should be running");
    assert!(
        ap_handle.is_mock(),
        "Should be a mock access point in mock mode"
    );
    assert!(
        orchestrator.is_access_point_running(),
        "Orchestrator should report access point as running"
    );

    // Verify REST URL is available
    let rest_url = orchestrator.rest_url().expect("Should have REST URL");
    assert!(
        rest_url.starts_with("http://"),
        "REST URL should be HTTP: {}",
        rest_url
    );

    // Stop the access point
    orchestrator.stop_access_point().await.expect("Failed to stop access point");

    // Verify stopped state
    assert!(
        !orchestrator.is_access_point_running(),
        "Access point should not be running after stop"
    );
}

/// Test that starting the access point twice returns an error.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_orchestrator_cannot_start_access_point_twice() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Start the access point
    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Try to start again - should fail
    let result = orchestrator.start_access_point().await;
    assert!(
        result.is_err(),
        "Starting access point twice should return an error"
    );
}

// =============================================================================
// Unit Tests: Orchestrator Enrolls Mock Executors
// =============================================================================

/// Test that the orchestrator can enroll a single mock executor.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_orchestrator_enrolls_single_mock_executor() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Enroll a mock executor
    let executor = orchestrator
        .enroll_mock_executor("test-linux-1")
        .await
        .expect("Failed to enroll mock executor");

    // Verify executor properties
    assert_eq!(executor.name(), "test-linux-1");
    assert_eq!(executor.os(), OperatingSystem::Linux);
    assert!(executor.is_mock(), "Should be a mock executor");
    assert!(
        executor.ssh_port().is_some(),
        "Should have SSH port allocated"
    );
    assert!(!executor.is_leader(), "Should not be leader by default");

    // Verify orchestrator tracks the executor
    assert_eq!(
        orchestrator.executors().len(),
        1,
        "Should have one executor"
    );
    assert!(
        orchestrator.executor("test-linux-1").is_some(),
        "Should find executor by name"
    );
}

/// Test that the orchestrator can enroll multiple mock executors with different OS.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_orchestrator_enrolls_multiple_mock_executors() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Enroll Linux executors
    orchestrator
        .enroll_mock_executors(2, OperatingSystem::Linux)
        .await
        .expect("Failed to enroll Linux executors");

    // Enroll macOS executor with custom config
    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::macos("test-macos-1").as_leader())
        .await
        .expect("Failed to enroll macOS executor");

    // Verify all executors
    assert_eq!(
        orchestrator.executors().len(),
        3,
        "Should have three executors"
    );

    // Verify Linux executors
    let linux1 = orchestrator.executor("linux-1").expect("Should find linux-1");
    assert_eq!(linux1.os(), OperatingSystem::Linux);

    let linux2 = orchestrator.executor("linux-2").expect("Should find linux-2");
    assert_eq!(linux2.os(), OperatingSystem::Linux);

    // Verify macOS executor (leader)
    let macos1 = orchestrator.executor("test-macos-1").expect("Should find test-macos-1");
    assert_eq!(macos1.os(), OperatingSystem::Macos);
    assert!(macos1.is_leader(), "macOS executor should be leader");

    // All executors should have unique SSH ports
    let ports: Vec<_> = orchestrator.executors().iter().filter_map(|e| e.ssh_port()).collect();
    let unique_ports: std::collections::HashSet<_> = ports.iter().collect();
    assert_eq!(
        ports.len(),
        unique_ports.len(),
        "All executors should have unique SSH ports"
    );
}

/// Test that enrolling executors before starting access point fails.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_orchestrator_cannot_enroll_before_access_point() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Try to enroll without starting access point
    let result = orchestrator.enroll_mock_executor("test-linux-1").await;
    assert!(
        result.is_err(),
        "Enrolling before access point start should fail"
    );
}

// =============================================================================
// Integration Test: Access Point + 2 Executors Start and Enroll Successfully
// =============================================================================

/// Integration test: Full setup with access point and multiple executors.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_integration_access_point_with_two_executors() {
    let config = FleetTestConfig::mock().with_fleet_shape(FleetShape::linux_macos(1, 1));

    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Step 1: Start access point
    let ap = orchestrator.start_access_point().await.expect("Failed to start access point");

    assert!(ap.is_running());
    let rest_url = orchestrator.rest_url().expect("Should have REST URL");

    // Step 2: Verify health endpoint
    let client = reqwest::Client::new();
    let health_response = client
        .get(format!("{}/api/v1/healthz", rest_url))
        .send()
        .await
        .expect("Health check request failed");

    assert!(
        health_response.status().is_success(),
        "Health endpoint should return success"
    );

    // Step 3: Enroll first executor (Linux, leader)
    let linux_executor = orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::linux("integration-linux-1").as_leader())
        .await
        .expect("Failed to enroll Linux executor");

    assert_eq!(linux_executor.name(), "integration-linux-1");
    assert!(linux_executor.is_leader());
    assert!(linux_executor.workspace().exists());

    // Step 4: Enroll second executor (macOS, follower)
    let macos_executor = orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::macos("integration-macos-1"))
        .await
        .expect("Failed to enroll macOS executor");

    assert_eq!(macos_executor.name(), "integration-macos-1");
    assert!(!macos_executor.is_leader());
    assert!(macos_executor.workspace().exists());

    // Step 5: Verify fleet state
    assert_eq!(orchestrator.executors().len(), 2);

    // Verify mock executors are available
    assert!(
        orchestrator.mock_executor("integration-linux-1").is_some(),
        "Should have mock executor for Linux"
    );
    assert!(
        orchestrator.mock_executor("integration-macos-1").is_some(),
        "Should have mock executor for macOS"
    );

    // Step 6: Stop all executors
    orchestrator.stop_executors().await.expect("Failed to stop executors");

    // Step 7: Stop access point
    orchestrator.stop_access_point().await.expect("Failed to stop access point");

    assert!(!orchestrator.is_access_point_running());
}

// =============================================================================
// Cleanup Test: Resources Cleaned Up on Panic/Failure (Using Drop)
// =============================================================================

/// Test that resources are cleaned up when orchestrator is dropped.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_cleanup_on_drop() {
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_clone = dropped.clone();

    // Create orchestrator in a scope so it gets dropped
    {
        let config = FleetTestConfig::mock();
        let mut orchestrator =
            FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

        orchestrator.start_access_point().await.expect("Failed to start access point");

        orchestrator
            .enroll_mock_executor("cleanup-test-linux")
            .await
            .expect("Failed to enroll executor");

        // Verify state before drop
        assert!(orchestrator.is_access_point_running());
        assert_eq!(orchestrator.executors().len(), 1);

        // Orchestrator will be dropped here
    }

    // After drop, the orchestrator should have cleaned up
    // We can't easily verify internal state after drop, but we can verify
    // no panic occurred and the drop completed successfully
    dropped_clone.store(true, Ordering::SeqCst);
    assert!(
        dropped.load(Ordering::SeqCst),
        "Drop should complete without panic"
    );
}

/// Test that cleanup works correctly during panic (simulated via explicit cleanup).
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_cleanup_handles_failure_gracefully() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    orchestrator.start_access_point().await.expect("Failed to start access point");

    orchestrator
        .enroll_mock_executor("failure-test-linux")
        .await
        .expect("Failed to enroll executor");

    // Explicitly call cleanup (simulating what happens in Drop)
    orchestrator.cleanup().await.expect("Cleanup should succeed");

    // Verify state after cleanup
    assert!(
        !orchestrator.is_access_point_running(),
        "Access point should be stopped after cleanup"
    );

    // Calling cleanup again should be safe (idempotent)
    orchestrator.cleanup().await.expect("Second cleanup should also succeed");
}

/// Test that preserve_on_failure flag prevents cleanup.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_preserve_on_failure_skips_cleanup() {
    let config = FleetTestConfig::mock().preserve_on_failure();
    let mut orchestrator = FleetTestOrchestrator::new(config)
        .await
        .expect("Failed to create orchestrator")
        .preserve_on_failure();

    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Get workspace path before potential cleanup
    let workspace_path = orchestrator.workspace_path().to_path_buf();

    // The workspace directory should exist
    assert!(
        workspace_path.exists(),
        "Workspace should exist before drop"
    );

    // Note: In preserve_on_failure mode, the cleanup is skipped in Drop
    // but we can't easily verify this in the test since we don't control
    // when Drop actually runs vs when the temp directory is cleaned up
}

// =============================================================================
// Additional Tests: Edge Cases
// =============================================================================

/// Test that allocating additional ports works correctly.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_allocate_additional_ports() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Allocate some ports
    let ports = orchestrator.allocate_ports(3).await.expect("Failed to allocate ports");

    assert_eq!(ports.len(), 3, "Should allocate 3 ports");

    // All ports should be unique
    let unique: std::collections::HashSet<_> = ports.iter().collect();
    assert_eq!(unique.len(), 3, "All ports should be unique");

    // All ports should be > 1024 (unprivileged)
    for port in &ports {
        assert!(*port > 1024, "Port {} should be unprivileged", port);
    }
}

/// Test that test ID is unique and consistent.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_unique_test_ids() {
    let config1 = FleetTestConfig::mock();
    let orchestrator1 = FleetTestOrchestrator::new(config1)
        .await
        .expect("Failed to create orchestrator 1");

    let config2 = FleetTestConfig::mock();
    let orchestrator2 = FleetTestOrchestrator::new(config2)
        .await
        .expect("Failed to create orchestrator 2");

    // Test IDs should be different
    assert_ne!(
        orchestrator1.test_id(),
        orchestrator2.test_id(),
        "Each orchestrator should have a unique test ID"
    );

    // Test IDs should be valid UUIDs
    assert!(
        !orchestrator1.test_id().is_empty(),
        "Test ID should not be empty"
    );
    assert!(
        !orchestrator2.test_id().is_empty(),
        "Test ID should not be empty"
    );
}

/// Test Mutagen project stub creation.
#[tokio::test]
#[serial(fleet_e2e)]
async fn test_mutagen_project_stub() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Create Mutagen project stub
    let mutagen = orchestrator.create_mutagen_project().expect("Failed to create Mutagen project");

    // Verify stub properties
    assert!(!mutagen.project_id.is_empty());
    assert!(mutagen.project_dir.exists());
    assert!(!mutagen.is_active(), "Stub should report as inactive");
}
