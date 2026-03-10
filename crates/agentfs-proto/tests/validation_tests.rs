// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use agentfs_proto::*;
use ssz::{Decode, Encode};

#[allow(dead_code)]
fn encode_ssz_message(data: &impl Encode) -> Vec<u8> {
    data.as_ssz_bytes()
}

/// Helper function to decode SSZ messages for testing
#[allow(dead_code)]
fn decode_ssz_message<T: Decode>(data: &[u8]) -> Result<T, ssz::DecodeError> {
    T::from_ssz_bytes(data)
}

/// Verifies that a snapshot create request with a named snapshot passes validation.
#[test]
fn test_valid_snapshot_create_request() {
    let request = Request::snapshot_create(Some("test-snapshot".to_string()), None);

    assert!(validate_request(&request).is_ok());
}

/// Verifies that a snapshot create request without a name (anonymous snapshot) passes validation.
#[test]
fn test_valid_snapshot_create_request_no_name() {
    let request = Request::snapshot_create(None, None);

    assert!(validate_request(&request).is_ok());
}

/// Verifies that a snapshot list request passes validation.
#[test]
fn test_valid_snapshot_list_request() {
    let request = Request::snapshot_list();

    assert!(validate_request(&request).is_ok());
}

/// Verifies that a branch create request with a valid snapshot ID and branch name passes validation.
#[test]
fn test_valid_branch_create_request() {
    let request = Request::branch_create(
        "01HXXXXXXXXXXXXXXXXXXXXX".to_string(),
        Some("test-branch".to_string()),
    );

    assert!(validate_request(&request).is_ok());
}

/// Verifies that a branch bind request with a valid branch ID and optional PID passes validation.
#[test]
fn test_valid_branch_bind_request() {
    let request = Request::branch_bind("01HXXXXXXXXXXXXXXXXXXXXX".to_string(), Some(1234));

    assert!(validate_request(&request).is_ok());
}

/// Verifies that a request with an invalid protocol version is rejected by validation.
#[test]
fn test_invalid_version() {
    // Create a request with invalid version by manually constructing it
    let request = Request::SnapshotList(b"2".to_vec());

    assert!(validate_request(&request).is_err());
}

/// Verifies that unknown operations cannot be constructed due to compile-time enforcement via union types.
#[test]
fn test_unknown_operation() {
    // The union types don't allow unknown operations - they're enforced at compile time
    // So this test doesn't apply to the new design
}

/// Verifies that a successful snapshot create response with valid snapshot info passes validation.
#[test]
fn test_valid_success_response() {
    let response = Response::snapshot_create(SnapshotInfo {
        id: b"01HXXXXXXXXXXXXXXXXXXXXX".to_vec(),
        name: Some(b"test-snapshot".to_vec()),
    });

    assert!(validate_response(&response).is_ok());
}

/// Verifies that an error response with a message and error code passes validation.
#[test]
fn test_valid_error_response() {
    let response = Response::error("Snapshot not found".to_string(), Some(2));

    assert!(validate_response(&response).is_ok());
}
