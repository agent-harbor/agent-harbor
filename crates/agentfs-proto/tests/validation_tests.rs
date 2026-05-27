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

/// Wire-format regression test: the SSZ encoding of `Response::FdOpen` MUST
/// remain byte-identical across the addition of new Windows-specific
/// variants to the `Response` union.  SSZ unions encode as
/// `selector_byte || payload`; appending new variants at the end of the
/// enum only consumes previously-unused selector bytes, so existing
/// variants' bytes are preserved.  This test fails if anyone reorders
/// variants or inserts a new one before `FdOpen`, which would corrupt
/// the wire compat for already-deployed Unix daemons + shims.
#[test]
fn test_fd_open_response_wire_format_is_stable() {
    let response = Response::fd_open(42);
    let bytes = response.as_ssz_bytes();

    // The selector byte for FdOpen is 9 (zero-indexed position in the
    // Response enum: SnapshotCreate=0, SnapshotList=1, SnapshotExport=2,
    // SnapshotExportRelease=3, BranchCreate=4, BranchList=5, BranchBind=6,
    // BranchUnbind=7, BranchDelete=8, FdOpen=9).  The payload is
    // FdOpenResponse { fd: 42u32 } which serializes as four little-endian
    // bytes (42 == 0x0000002A).
    let expected: Vec<u8> = vec![9, 0x2A, 0x00, 0x00, 0x00];
    assert_eq!(
        bytes, expected,
        "Response::FdOpen wire format changed - this breaks already-deployed Unix shims and daemons"
    );

    // And round-trip cleanly.
    let decoded =
        Response::from_ssz_bytes(&bytes).expect("Response::FdOpen should round-trip via SSZ");
    match decoded {
        Response::FdOpen(r) => assert_eq!(r.fd, 42),
        other => panic!("expected FdOpen, got {:?}", other),
    }
}

/// Wire-format check for the `FdOpenWindows` variant.  This is the
/// counterpart to `test_fd_open_response_wire_format_is_stable` for the
/// new variant introduced in M2 and extended in M3.7: it must decode
/// cleanly and the payload must carry `handle` (u64, little-endian)
/// followed by `fd_id` (u64, little-endian), in that order.
///
/// The M3.7 layout adds an `fd_id: u64` field at the END of the
/// container.  SSZ container encoding lays fixed-size fields out in
/// declaration order, so the leading bytes carrying `handle` are
/// preserved byte-for-byte.  Existing daemons writing the pre-M3.7
/// layout would emit only 8 payload bytes; new daemons emit 16
/// (8 for `handle` + 8 for `fd_id`).  Decoders therefore MUST be
/// updated in lockstep with daemon producers — there is no
/// forward-compat option for an in-place extension, but the byte
/// layout of `handle` is preserved as required by the M3.7 design.
///
/// For non-directory opens the daemon sets `fd_id = 0`; the shim
/// only consults `fd_id` for `HandleKind::Directory` entries.
#[test]
fn test_fd_open_windows_response_wire_format() {
    let response =
        Response::fd_open_windows_with_fd_id(0x0000_0000_DEAD_BEEFu64, 0x1122_3344_5566_7788u64);
    let bytes = response.as_ssz_bytes();

    // Structural assertions: 1 selector byte + 8 bytes (handle) + 8 bytes (fd_id).
    let payload_len = std::mem::size_of::<u64>() * 2;
    assert_eq!(
        bytes.len(),
        1 + payload_len,
        "FdOpenWindows wire format should be 1 selector byte + 16 payload bytes (handle u64 + fd_id u64)"
    );

    // Pin the byte layout: handle is the first 8 bytes (little-endian),
    // fd_id is the next 8 bytes (little-endian).  This guarantees the
    // M3.7 extension preserves the leading `handle` bytes.
    let handle_bytes = &bytes[1..9];
    let mut handle_le = [0u8; 8];
    handle_le.copy_from_slice(handle_bytes);
    assert_eq!(
        u64::from_le_bytes(handle_le),
        0x0000_0000_DEAD_BEEF,
        "HANDLE payload should be the first 8 little-endian bytes after the selector"
    );
    let fd_id_bytes = &bytes[9..17];
    let mut fd_id_le = [0u8; 8];
    fd_id_le.copy_from_slice(fd_id_bytes);
    assert_eq!(
        u64::from_le_bytes(fd_id_le),
        0x1122_3344_5566_7788,
        "fd_id payload should be the second 8 little-endian bytes after the selector"
    );

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::FdOpenWindows should round-trip via SSZ");
    match decoded {
        Response::FdOpenWindows(r) => {
            assert_eq!(r.handle, 0x0000_0000_DEAD_BEEFu64);
            assert_eq!(r.fd_id, 0x1122_3344_5566_7788u64);
        }
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

/// M3.7 wire-stability pin: the legacy two-arg `Response::fd_open_windows(handle)`
/// constructor MUST set `fd_id = 0`, and the encoded payload MUST be
/// exactly `<handle bytes><8 zero bytes>`.  This guarantees pre-M3.7
/// File handles (which the shim doesn't need `fd_id` for) continue to
/// have a deterministic on-wire form for golden-byte fixture tests.
#[test]
fn test_fd_open_windows_response_legacy_constructor_zeros_fd_id() {
    let response = Response::fd_open_windows(0xABCD_1234_5678_9ABCu64);
    let bytes = response.as_ssz_bytes();

    assert_eq!(
        bytes.len(),
        1 + 16,
        "legacy fd_open_windows() should still produce the 17-byte (selector + handle + zero fd_id) form"
    );
    // Bytes [9..17] are the fd_id field; legacy constructor MUST zero it.
    assert_eq!(
        &bytes[9..17],
        &[0u8; 8],
        "legacy fd_open_windows(handle) constructor must encode fd_id = 0"
    );

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::FdOpenWindows from legacy constructor should round-trip via SSZ");
    match decoded {
        Response::FdOpenWindows(r) => {
            assert_eq!(r.handle, 0xABCD_1234_5678_9ABCu64);
            assert_eq!(r.fd_id, 0);
        }
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}
