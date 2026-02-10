// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for M5: QUIC control connection tenant context propagation.
//!
//! These tests verify that:
//! 1. Control messages include tenant_id from AuthzContext
//! 2. Control messages can be validated against expected tenant_id
//! 3. Mismatched tenant_ids are detected and rejected
//! 4. Control message serialization/deserialization works correctly

use ah_connectivity::control_messages::*;
use anyhow::Result;

/// Test that AuthzContext can be created and validated.
#[test]
fn test_authz_context_creation_and_validation() {
    let ctx = AuthzContext::new("tenant-123")
        .with_project("project-456")
        .with_role("executor");

    assert_eq!(ctx.tenant_id, "tenant-123");
    assert_eq!(ctx.project_id, Some("project-456".to_string()));
    assert_eq!(ctx.role, Some("executor".to_string()));

    // Test tenant matching
    assert!(ctx.matches_tenant("tenant-123"));
    assert!(!ctx.matches_tenant("tenant-456"));
}

/// Test that Hello messages include and validate tenant_id.
#[test]
fn test_hello_message_tenant_validation() {
    let authz = AuthzContext::new("tenant-123");
    let hello = Hello::new("executor-1", authz.clone())
        .with_resource("cpu", "4")
        .with_label("os", "linux");

    assert_eq!(hello.executor_id, "executor-1");
    assert_eq!(hello.authz_context.tenant_id, "tenant-123");

    // Validation should succeed for correct tenant
    assert!(hello.validate_tenant("tenant-123").is_ok());

    // Validation should fail for wrong tenant
    let result = hello.validate_tenant("tenant-456");
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, TenantValidationError::Mismatch { .. }));
    assert_eq!(
        err.to_string(),
        "tenant mismatch: expected tenant-456, got tenant-123"
    );
}

/// Test that HelloAck messages carry tenant_id.
#[test]
fn test_hello_ack_includes_tenant() {
    let ack = HelloAck {
        tenant_id: "tenant-789".to_string(),
        authorized: true,
        message: Some("Welcome".to_string()),
        authorized_at: chrono::Utc::now(),
    };

    assert_eq!(ack.tenant_id, "tenant-789");
    assert!(ack.authorized);
}

/// Test that Heartbeat messages include and validate tenant_id.
#[test]
fn test_heartbeat_tenant_validation() {
    let authz = AuthzContext::new("tenant-abc");
    let heartbeat = Heartbeat::new(authz, 2, 8).with_load(0.5);

    assert_eq!(heartbeat.authz_context.tenant_id, "tenant-abc");
    assert_eq!(heartbeat.running_tasks, 2);
    assert_eq!(heartbeat.free_slots, 8);
    assert_eq!(heartbeat.load, Some(0.5));

    // Validation should succeed for correct tenant
    assert!(heartbeat.validate_tenant("tenant-abc").is_ok());

    // Validation should fail for wrong tenant
    let result = heartbeat.validate_tenant("tenant-xyz");
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        TenantValidationError::Mismatch { .. }
    ));
}

/// Test that Goodbye messages include tenant context.
#[test]
fn test_goodbye_includes_tenant() {
    let authz = AuthzContext::new("tenant-final");
    let goodbye = Goodbye::new(authz, "shutdown");

    assert_eq!(goodbye.authz_context.tenant_id, "tenant-final");
    assert_eq!(goodbye.reason, "shutdown");
}

/// Test ControlMessage enum tenant_id extraction.
#[test]
fn test_control_message_tenant_extraction() {
    let authz = AuthzContext::new("tenant-test");

    let hello = ControlMessage::Hello(Hello::new("exec-1", authz.clone()));
    assert_eq!(hello.tenant_id(), Some("tenant-test"));

    let ack = ControlMessage::HelloAck(HelloAck {
        tenant_id: "tenant-test".to_string(),
        authorized: true,
        message: None,
        authorized_at: chrono::Utc::now(),
    });
    assert_eq!(ack.tenant_id(), Some("tenant-test"));

    let heartbeat = ControlMessage::Heartbeat(Heartbeat::new(authz.clone(), 0, 10));
    assert_eq!(heartbeat.tenant_id(), Some("tenant-test"));

    let goodbye = ControlMessage::Goodbye(Goodbye::new(authz, "done"));
    assert_eq!(goodbye.tenant_id(), Some("tenant-test"));
}

/// Test ControlMessage tenant validation.
#[test]
fn test_control_message_tenant_validation() {
    let authz = AuthzContext::new("tenant-123");
    let hello = ControlMessage::Hello(Hello::new("executor-1", authz.clone()));

    // Should pass for correct tenant
    assert!(hello.validate_tenant("tenant-123").is_ok());

    // Should fail for wrong tenant
    let err = hello.validate_tenant("tenant-456").unwrap_err();
    assert!(matches!(err, TenantValidationError::Mismatch { .. }));
    assert_eq!(
        err.to_string(),
        "tenant mismatch: expected tenant-456, got tenant-123"
    );
}

/// Test that control messages can be serialized and deserialized with tenant context.
#[test]
fn test_control_message_serialization() -> Result<()> {
    let authz = AuthzContext::new("tenant-serial").with_project("project-1").with_role("worker");

    let hello = ControlMessage::Hello(
        Hello::new("executor-serial", authz.clone())
            .with_resource("memory", "16GB")
            .with_label("region", "us-west"),
    );

    // Serialize to JSON
    let json = serde_json::to_string(&hello)?;
    assert!(json.contains("tenant-serial"));
    assert!(json.contains("executor-serial"));
    assert!(json.contains("project-1"));
    assert!(json.contains("worker"));

    // Deserialize back
    let deserialized: ControlMessage = serde_json::from_str(&json)?;
    assert_eq!(deserialized, hello);
    assert_eq!(deserialized.tenant_id(), Some("tenant-serial"));

    // Verify tenant validation still works
    assert!(deserialized.validate_tenant("tenant-serial").is_ok());
    assert!(deserialized.validate_tenant("tenant-wrong").is_err());

    Ok(())
}

/// Test that Heartbeat serialization handles f64 load values correctly.
#[test]
fn test_heartbeat_serialization_with_load() -> Result<()> {
    let authz = AuthzContext::new("tenant-load");
    let heartbeat = ControlMessage::Heartbeat(Heartbeat::new(authz, 5, 10).with_load(0.73));

    let json = serde_json::to_string(&heartbeat)?;
    assert!(json.contains("tenant-load"));
    assert!(json.contains("0.73"));

    let deserialized: ControlMessage = serde_json::from_str(&json)?;
    if let ControlMessage::Heartbeat(hb) = deserialized {
        assert_eq!(hb.authz_context.tenant_id, "tenant-load");
        assert_eq!(hb.load, Some(0.73));
        assert_eq!(hb.running_tasks, 5);
        assert_eq!(hb.free_slots, 10);
    } else {
        panic!("Expected Heartbeat message");
    }

    Ok(())
}

/// Test tenant validation error types.
#[test]
fn test_tenant_validation_errors() {
    // Test Mismatch error
    let mismatch = TenantValidationError::Mismatch {
        expected: "tenant-a".to_string(),
        actual: "tenant-b".to_string(),
    };
    assert_eq!(
        mismatch.to_string(),
        "tenant mismatch: expected tenant-a, got tenant-b"
    );

    // Test Missing error
    let missing = TenantValidationError::Missing;
    assert_eq!(
        missing.to_string(),
        "tenant_id missing from control message"
    );
}

/// Test that Hello messages with different tenants are not equal.
#[test]
fn test_hello_inequality_by_tenant() {
    let authz1 = AuthzContext::new("tenant-1");
    let authz2 = AuthzContext::new("tenant-2");

    let hello1 = Hello::new("executor-1", authz1);
    let hello2 = Hello::new("executor-1", authz2);

    assert_ne!(hello1, hello2);
    assert_ne!(
        hello1.authz_context.tenant_id,
        hello2.authz_context.tenant_id
    );
}

/// Test complex Hello message with full metadata.
#[test]
fn test_hello_with_full_metadata() {
    let authz = AuthzContext::new("tenant-complex")
        .with_project("ml-training")
        .with_role("gpu-executor");

    let hello = Hello::new("gpu-node-7", authz)
        .with_resource("cpu", "32")
        .with_resource("memory", "128GB")
        .with_resource("gpu", "4xA100")
        .with_label("os", "linux")
        .with_label("region", "us-central")
        .with_label("zone", "us-central1-a");

    assert_eq!(hello.executor_id, "gpu-node-7");
    assert_eq!(hello.authz_context.tenant_id, "tenant-complex");
    assert_eq!(
        hello.authz_context.project_id,
        Some("ml-training".to_string())
    );
    assert_eq!(hello.authz_context.role, Some("gpu-executor".to_string()));
    assert_eq!(hello.resources.len(), 3);
    assert_eq!(hello.labels.len(), 3);
    assert_eq!(hello.resources.get("gpu"), Some(&"4xA100".to_string()));
    assert_eq!(hello.labels.get("zone"), Some(&"us-central1-a".to_string()));

    // Validate tenant
    assert!(hello.validate_tenant("tenant-complex").is_ok());
}

/// Test that control messages can round-trip through JSON.
#[test]
fn test_all_control_messages_round_trip() -> Result<()> {
    let authz = AuthzContext::new("tenant-round-trip");

    // Test Hello
    let hello = ControlMessage::Hello(Hello::new("exec-rt", authz.clone()));
    let json = serde_json::to_string(&hello)?;
    let deserialized: ControlMessage = serde_json::from_str(&json)?;
    assert_eq!(deserialized, hello);

    // Test HelloAck
    let ack = ControlMessage::HelloAck(HelloAck {
        tenant_id: "tenant-round-trip".to_string(),
        authorized: true,
        message: Some("OK".to_string()),
        authorized_at: chrono::Utc::now(),
    });
    let json = serde_json::to_string(&ack)?;
    let deserialized: ControlMessage = serde_json::from_str(&json)?;
    assert_eq!(deserialized.tenant_id(), Some("tenant-round-trip"));

    // Test Heartbeat
    let heartbeat = ControlMessage::Heartbeat(Heartbeat::new(authz.clone(), 3, 7));
    let json = serde_json::to_string(&heartbeat)?;
    let deserialized: ControlMessage = serde_json::from_str(&json)?;
    assert_eq!(deserialized.tenant_id(), Some("tenant-round-trip"));

    // Test Goodbye
    let goodbye = ControlMessage::Goodbye(Goodbye::new(authz, "test complete"));
    let json = serde_json::to_string(&goodbye)?;
    let deserialized: ControlMessage = serde_json::from_str(&json)?;
    assert_eq!(deserialized.tenant_id(), Some("tenant-round-trip"));

    Ok(())
}
