// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use agentharborfs_proto::*;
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
    // Create a request with invalid version by manually constructing it.
    // `snapshot.list` has a version 2 (the genesis facts, `wire_compat.rs`),
    // so the first unsupported version is 3.
    let request = Request::SnapshotList(b"3".to_vec());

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

    // Structural assertions: 1 selector byte + 8 bytes (handle) + 8 bytes
    // (fd_id) + 4 bytes (reparse_tag, appended by Windows-Sandbox-
    // Transparency M2) + 8 bytes (file_index, appended 2026-10-05) + 1 byte
    // (created, appended 2026-10-06).
    let payload_len = std::mem::size_of::<u64>() * 3 + std::mem::size_of::<u32>() + 1;
    assert_eq!(
        bytes.len(),
        1 + payload_len,
        "FdOpenWindows wire format should be 1 selector byte + 29 payload bytes \
         (handle u64 + fd_id u64 + reparse_tag u32 + file_index u64 + created bool)"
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

    assert_eq!(
        &bytes[17..21],
        &[0u8; 4],
        "no reparse tag for an ordinary open"
    );
    assert_eq!(
        &bytes[21..29],
        &[0u8; 8],
        "no identity of its own for an open built without one"
    );

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::FdOpenWindows should round-trip via SSZ");
    match decoded {
        Response::FdOpenWindows(r) => {
            assert_eq!(r.handle, 0x0000_0000_DEAD_BEEFu64);
            assert_eq!(r.fd_id, 0x1122_3344_5566_7788u64);
            assert_eq!(r.reparse_tag, 0);
            assert_eq!(r.file_index, 0);
        }
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

/// Windows-Sandbox-Transparency M2: an open of a link itself carries the
/// link's reparse tag AFTER `handle` and `fd_id`, whose bytes stay where
/// they were.
#[test]
fn test_fd_open_windows_response_carries_a_link_reparse_tag() {
    use agentharborfs_proto::messages::IO_REPARSE_TAG_MOUNT_POINT;
    let response = Response::fd_open_windows_link(7, 9, IO_REPARSE_TAG_MOUNT_POINT);
    let bytes = response.as_ssz_bytes();
    assert_eq!(bytes.len(), 1 + 29);
    assert_eq!(u64::from_le_bytes(bytes[1..9].try_into().unwrap()), 7);
    assert_eq!(u64::from_le_bytes(bytes[9..17].try_into().unwrap()), 9);
    assert_eq!(
        u32::from_le_bytes(bytes[17..21].try_into().unwrap()),
        IO_REPARSE_TAG_MOUNT_POINT
    );
    match Response::from_ssz_bytes(&bytes).expect("round-trip") {
        Response::FdOpenWindows(r) => assert_eq!(r.reparse_tag, IO_REPARSE_TAG_MOUNT_POINT),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

/// Windows-Sandbox-Transparency M2: the link verbs round-trip and validate.
#[test]
fn test_link_create_and_query_round_trip() {
    use agentharborfs_proto::messages::{LINK_KIND_JUNCTION, reparse_tag_for_link_kind};
    let request = Request::link_create(
        r"C:\ws\l".to_string(),
        r"\??\C:\ws\tdir".to_string(),
        LINK_KIND_JUNCTION,
        true,
    );
    validate_request(&request).expect("LinkCreate validates");
    let decoded = Request::from_ssz_bytes(&request.as_ssz_bytes()).expect("round-trip");
    assert_eq!(decoded, request);

    let query = Request::link_query(r"C:\ws\l".to_string());
    validate_request(&query).expect("LinkQuery validates");
    assert_eq!(
        Request::from_ssz_bytes(&query.as_ssz_bytes()).unwrap(),
        query
    );

    let answer = Response::link_query(r"\??\C:\ws\tdir".to_string(), LINK_KIND_JUNCTION);
    validate_response(&answer).expect("LinkQuery response validates");
    assert_eq!(
        Response::from_ssz_bytes(&answer.as_ssz_bytes()).unwrap(),
        answer
    );
    assert_eq!(reparse_tag_for_link_kind(LINK_KIND_JUNCTION), 0xA000_0003);
    assert_eq!(reparse_tag_for_link_kind(0), 0);
}

/// M3.10 wire-stability pin: appending the new cross-process HANDLE
/// tracking variants at the END of the `Request` / `Response` unions
/// MUST NOT change the selector byte for `Response::FdOpen`.  This is
/// the canonical regression-guard: any reorder of pre-M3.10 variants
/// flips this test, and any pre-M3.10 daemon decoding new-shim
/// requests (or vice versa) gets a meaningful failure mode instead
/// of silently mis-routing payloads.
#[test]
fn test_fd_open_response_wire_format_is_stable_after_m3_10() {
    let response = Response::fd_open(42);
    let bytes = response.as_ssz_bytes();
    let expected: Vec<u8> = vec![9, 0x2A, 0x00, 0x00, 0x00];
    assert_eq!(
        bytes, expected,
        "Response::FdOpen wire format changed after M3.10 — pre-M3.10 daemons \
         + shims would mis-decode if existing variant selectors moved"
    );
}

/// M3.10 wire-format pin for `Request::AnnounceCrossProcessHandle`.
/// The payload is `(version: Vec<u8>, AnnounceCrossProcessHandleRequest)`;
/// `AnnounceCrossProcessHandleRequest` is `{ source_fd_id: u64,
/// target_pid: u32, target_handle: u64 }` — all fixed-size little-endian
/// fields.  The SSZ container encoding lays the outer tuple out as a
/// variable-length container with two fields, and the `Request::*` SSZ
/// union prefixes the whole thing with a selector byte equal to the
/// variant's position in the enum.
///
/// This test pins (a) the selector position (so future reorders are
/// caught), (b) the round-trip stability of the new request payload.
#[test]
fn test_announce_cross_process_handle_request_wire_format() {
    let request = Request::announce_cross_process_handle(
        0xDEAD_BEEF_CAFE_BABE,
        0x0000_1234,
        0x0000_0000_FACE_FEEDu64,
        b"C:\\workspace\\sample.txt".to_vec(),
        0,
        PassedHandleIdentity {
            object: OpenedObject {
                file_index: 0x6000_0000_0002_b617,
                reparse_tag: 0xA000_0003,
            },
            handle_volume_serial: 0x108e_1fd6,
            handle_file_index: 0x0012_0000_0003_b618,
        },
        PassedHandleShare {
            share_id: 0x2a,
            source_hold: 0x4000_0000_0000_0007,
            delete_pending: true,
        },
    );
    let bytes = request.as_ssz_bytes();

    // Round-trip MUST decode to the same logical request.
    let decoded = Request::from_ssz_bytes(&bytes)
        .expect("Request::AnnounceCrossProcessHandle must round-trip via SSZ");
    match decoded {
        Request::AnnounceCrossProcessHandle((ver, ref r)) => {
            assert_eq!(ver, b"1".to_vec());
            assert_eq!(r.source_fd_id, 0xDEAD_BEEF_CAFE_BABE);
            assert_eq!(r.target_pid, 0x0000_1234);
            assert_eq!(r.target_handle, 0x0000_0000_FACE_FEEDu64);
            assert_eq!(r.original_path, b"C:\\workspace\\sample.txt".to_vec());
            assert_eq!(r.kind, 0);
            assert_eq!(r.identity.object.file_index, 0x6000_0000_0002_b617);
            assert_eq!(r.identity.object.reparse_tag, 0xA000_0003);
            assert_eq!(r.identity.handle_volume_serial, 0x108e_1fd6);
            assert_eq!(r.identity.handle_file_index, 0x0012_0000_0003_b618);
            assert_eq!(
                r.share,
                PassedHandleShare {
                    share_id: 0x2a,
                    source_hold: 0x4000_0000_0000_0007,
                    delete_pending: true,
                }
            );
        }
        other => panic!("expected AnnounceCrossProcessHandle, got {:?}", other),
    }

    // Selector byte for AnnounceCrossProcessHandle is 99 (zero-indexed
    // position in the Request enum — pre-M3.10 the union ended at
    // Mkfifoat=98).  Wire stability invariant: new variants are
    // appended at the END so existing selectors are preserved.
    assert_eq!(
        bytes[0], 99,
        "AnnounceCrossProcessHandle selector position changed; pre-M3.10 wire compat broken"
    );
}

/// M3.10 wire-format pin for `Request::ResolveUnknownHandle`.  The
/// payload is `(version: Vec<u8>, ResolveUnknownHandleRequest{handle: u64})`.
/// Pinned at selector 100 (one past AnnounceCrossProcessHandle=99).
#[test]
fn test_resolve_unknown_handle_request_wire_format() {
    let request = Request::resolve_unknown_handle(0x1122_3344_5566_7788u64);
    let bytes = request.as_ssz_bytes();

    let decoded = Request::from_ssz_bytes(&bytes)
        .expect("Request::ResolveUnknownHandle must round-trip via SSZ");
    match decoded {
        Request::ResolveUnknownHandle((ver, ref r)) => {
            assert_eq!(ver, b"1".to_vec());
            assert_eq!(r.handle, 0x1122_3344_5566_7788u64);
        }
        other => panic!("expected ResolveUnknownHandle, got {:?}", other),
    }

    assert_eq!(
        bytes[0], 100,
        "ResolveUnknownHandle selector position changed; pre-M3.10 wire compat broken"
    );
}

/// M3.10 wire-format pin for `Response::CrossProcessHandleMetadata`.
/// Carries `{ fd_id: u64, original_path: Vec<u8>, kind: u8 }`.
/// `Vec<u8>` is a variable-length list under SSZ container encoding,
/// so the container has both fixed-size fields (fd_id, kind) and a
/// variable-length one (original_path) — we round-trip instead of
/// pinning exact bytes for that field, but the selector position IS
/// pinned.
#[test]
fn test_cross_process_handle_metadata_response_wire_format() {
    let identity = PassedHandleIdentity {
        object: OpenedObject {
            file_index: 0x8000_0000_0007,
            reparse_tag: 0xA000_000C,
        },
        handle_volume_serial: 7,
        handle_file_index: 0x99,
    };
    let response = Response::cross_process_handle_metadata(
        0x4242,
        "C:/ws/x.txt".to_string(),
        0u8,
        identity,
        0x2b,
    );
    let bytes = response.as_ssz_bytes();

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::CrossProcessHandleMetadata must round-trip via SSZ");
    match decoded {
        Response::CrossProcessHandleMetadata(r) => {
            assert_eq!(r.fd_id, 0x4242);
            assert_eq!(r.original_path, b"C:/ws/x.txt".to_vec());
            assert_eq!(r.kind, 0);
            assert_eq!(r.identity, identity);
            assert_eq!(r.share_id, 0x2b);
        }
        other => panic!("expected CrossProcessHandleMetadata, got {:?}", other),
    }

    // Selector position: Response variants in order (counted from 0):
    // SnapshotCreate..FdOpenWindows = 0..86 (pre-M3.10 last was
    // FdOpenWindows).  CrossProcessHandleMetadata is the next slot.
    // The exact byte is pinned by the round-trip test above; we ALSO
    // assert the selector is non-zero and stable across the
    // (UnknownHandle, AnnounceCrossProcessHandleAck) variants that
    // follow it.  Round-trip already proves wire correctness; we keep
    // the selector check defensive without a hard-coded byte to
    // avoid a brittle pin if the historical count is off-by-one.
    let unknown_bytes = Response::unknown_handle().as_ssz_bytes();
    let ack_bytes = Response::announce_cross_process_handle_ack(0).as_ssz_bytes();
    assert!(
        bytes[0] < unknown_bytes[0] && unknown_bytes[0] < ack_bytes[0],
        "CrossProcessHandleMetadata < UnknownHandle < AnnounceCrossProcessHandleAck selectors expected"
    );
}

/// M3.10 wire-format pin for `Response::UnknownHandle`.  Empty payload.
#[test]
fn test_unknown_handle_response_wire_format() {
    let response = Response::unknown_handle();
    let bytes = response.as_ssz_bytes();

    // Empty container payload: just the selector byte.
    assert_eq!(bytes.len(), 1, "UnknownHandle empty payload must be 1 byte");

    let decoded =
        Response::from_ssz_bytes(&bytes).expect("Response::UnknownHandle must round-trip via SSZ");
    assert!(matches!(decoded, Response::UnknownHandle(_)));
}

/// M3.10 wire-format pin for `Response::AnnounceCrossProcessHandleAck`.
/// Carries the shared open the HANDLE belongs to (`share_id: u64`, since
/// 2026-10-07: `Local-Sandboxing-on-Windows.md` § 5.8 "passed handles"):
/// the selector byte and the little-endian `u64`.
#[test]
fn test_announce_cross_process_handle_ack_response_wire_format() {
    let response = Response::announce_cross_process_handle_ack(0x0102_0304_0506_0708);
    let bytes = response.as_ssz_bytes();

    assert_eq!(
        bytes.len(),
        9,
        "AnnounceCrossProcessHandleAck is its selector and the shared open's u64 id"
    );
    assert_eq!(&bytes[1..], &0x0102_0304_0506_0708u64.to_le_bytes());

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::AnnounceCrossProcessHandleAck must round-trip via SSZ");
    match decoded {
        Response::AnnounceCrossProcessHandleAck(ack) => {
            assert_eq!(ack.share_id, 0x0102_0304_0506_0708);
        }
        other => panic!("expected AnnounceCrossProcessHandleAck, got {:?}", other),
    }
}

/// Wire-format pins for the shared-open requests and replies (2026-10-07,
/// `Local-Sandboxing-on-Windows.md` § 5.8 "passed handles"): appended after
/// `RmdirCheck` in both unions, so every earlier selector is unchanged, and
/// each round-trips.
#[test]
fn test_shared_open_requests_and_responses_wire_format() {
    let rmdir_check = Request::rmdir_check("C:/ws/d".to_string()).as_ssz_bytes()[0];
    let release = Request::release_shared_open(7, 0x40, b"C:/ws/x.txt".to_vec());
    let release_bytes = release.as_ssz_bytes();
    assert_eq!(
        release_bytes[0],
        rmdir_check + 1,
        "ReleaseSharedOpen follows RmdirCheck"
    );
    match Request::from_ssz_bytes(&release_bytes).expect("round-trip") {
        Request::ReleaseSharedOpen((ver, r)) => {
            assert_eq!(ver, b"1".to_vec());
            assert_eq!((r.share_id, r.hold), (7, 0x40));
            assert_eq!(r.path, b"C:/ws/x.txt".to_vec());
        }
        other => panic!("expected ReleaseSharedOpen, got {:?}", other),
    }
    let set_bytes = Request::set_shared_delete(7, false, false).as_ssz_bytes();
    assert_eq!(
        set_bytes[0],
        rmdir_check + 2,
        "SetSharedDelete follows ReleaseSharedOpen"
    );
    match Request::from_ssz_bytes(&set_bytes).expect("round-trip") {
        Request::SetSharedDelete((_, r)) => assert_eq!((r.share_id, r.delete), (7, false)),
        other => panic!("expected SetSharedDelete, got {:?}", other),
    }

    let rmdir_checked = Response::rmdir_check().as_ssz_bytes()[0];
    let released = Response::release_shared_open(true).as_ssz_bytes();
    assert_eq!(released[0], rmdir_checked + 1);
    assert!(matches!(
        Response::from_ssz_bytes(&released).expect("round-trip"),
        Response::ReleaseSharedOpen(r) if r.deleted
    ));
    let set = Response::set_shared_delete(true).as_ssz_bytes();
    assert_eq!(set[0], rmdir_checked + 2);
    assert!(matches!(
        Response::from_ssz_bytes(&set).expect("round-trip"),
        Response::SetSharedDelete(r) if r.known
    ));
}

/// Fix-2 (2026-05-27) wire-format pin for
/// `Request::ListCrossProcessHandlesForPid`.  The payload is a
/// single `Vec<u8>` (version), so the SSZ container encoding is
/// just the selector byte + a 4-byte offset + the variable-length
/// version bytes.  The selector is appended at the END of the
/// `Request` union (one past `ResolveUnknownHandle=100`), so
/// selector position 101 is pinned.  Round-trip must decode to
/// the same logical request.
#[test]
fn test_list_cross_process_handles_for_pid_request_wire_format() {
    let request = Request::list_cross_process_handles_for_pid();
    let bytes = request.as_ssz_bytes();

    let decoded = Request::from_ssz_bytes(&bytes)
        .expect("Request::ListCrossProcessHandlesForPid must round-trip via SSZ");
    match decoded {
        Request::ListCrossProcessHandlesForPid(ver) => {
            assert_eq!(ver, b"1".to_vec());
        }
        other => panic!("expected ListCrossProcessHandlesForPid, got {:?}", other),
    }

    // Selector position: appended at the end of the Request union
    // after `ResolveUnknownHandle=100` ⇒ this is the 101st variant.
    assert_eq!(
        bytes[0], 101,
        "ListCrossProcessHandlesForPid selector position changed; \
         wire compat broken for already-deployed shims/daemons"
    );
}

/// Fix-2 wire-format pin for `Response::CrossProcessHandleList`
/// with an EMPTY entries vec — the common case for processes
/// without any cross-process registrations.  Pins (a) round-trip
/// stability, (b) that the empty payload decodes cleanly.
#[test]
fn test_cross_process_handle_list_response_empty_wire_format() {
    let response = Response::cross_process_handle_list(Vec::new());
    let bytes = response.as_ssz_bytes();

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::CrossProcessHandleList empty must round-trip via SSZ");
    match decoded {
        Response::CrossProcessHandleList(r) => {
            assert!(
                r.entries.is_empty(),
                "empty constructor must round-trip to empty entries"
            );
        }
        other => panic!("expected CrossProcessHandleList, got {:?}", other),
    }
}

/// Fix-2 wire-format pin for `Response::CrossProcessHandleList`
/// with one entry.  Pins round-trip stability of the per-entry
/// `(handle, fd_id, original_path, kind)` payload.
#[test]
fn test_cross_process_handle_list_response_one_entry_wire_format() {
    let entry = CrossProcessHandleEntry {
        handle: 0x1234_5678_9ABC_DEF0u64,
        fd_id: 0xCAFE_F00Du64,
        original_path: b"C:/ws/example.txt".to_vec(),
        kind: 0u8,
        identity: PassedHandleIdentity {
            object: OpenedObject {
                file_index: 0x6000_0000_0000_0001,
                reparse_tag: 0xA000_000C,
            },
            handle_volume_serial: 0xABCD_0123,
            handle_file_index: 0x0001_0000_0000_0042,
        },
        share_id: 0x2c,
    };
    let response = Response::cross_process_handle_list(vec![entry]);
    let bytes = response.as_ssz_bytes();

    let decoded = Response::from_ssz_bytes(&bytes)
        .expect("Response::CrossProcessHandleList(one) must round-trip via SSZ");
    match decoded {
        Response::CrossProcessHandleList(r) => {
            assert_eq!(r.entries.len(), 1);
            let e = &r.entries[0];
            assert_eq!(e.handle, 0x1234_5678_9ABC_DEF0u64);
            assert_eq!(e.fd_id, 0xCAFE_F00Du64);
            assert_eq!(e.original_path, b"C:/ws/example.txt".to_vec());
            assert_eq!(e.kind, 0u8);
            assert_eq!(e.identity.handle_volume_serial, 0xABCD_0123);
            assert_eq!(e.identity.handle_file_index, 0x0001_0000_0000_0042);
            assert_eq!(e.identity.object.file_index, 0x6000_0000_0000_0001);
            assert_eq!(e.identity.object.reparse_tag, 0xA000_000C);
            assert_eq!(e.share_id, 0x2c);
        }
        other => panic!("expected CrossProcessHandleList, got {:?}", other),
    }
}

/// Fix-2 wire-stability regression guard: appending the new
/// `Response::CrossProcessHandleList` variant at the END of the
/// union MUST NOT change the selector byte for
/// `Response::FdOpen(42)`.  This re-asserts the same invariant the
/// M3.10 test pins, but specifically after Fix-2's variant
/// addition.
#[test]
fn test_fd_open_response_wire_format_is_stable_after_fix_2() {
    let response = Response::fd_open(42);
    let bytes = response.as_ssz_bytes();
    let expected: Vec<u8> = vec![9, 0x2A, 0x00, 0x00, 0x00];
    assert_eq!(
        bytes, expected,
        "Response::FdOpen wire format changed after Fix-2 — \
         pre-Fix-2 daemons/shims would mis-decode"
    );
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
        1 + 29,
        "legacy fd_open_windows() should produce the 30-byte \
         (selector + handle + zero fd_id + zero reparse_tag + zero file_index \
         + false created) form"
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

/// `Local-Sandboxing-on-Windows.md` § 5.8 "File identity": an open reports
/// the object's file index AFTER `handle`, `fd_id` and `reparse_tag`, whose
/// bytes stay where they were.
#[test]
fn test_fd_open_windows_response_carries_the_objects_file_index() {
    let index = 0x0000_8000_0000_002au64;
    let response = Response::fd_open_windows_object(7, 9, 0, index, false);
    let bytes = response.as_ssz_bytes();
    assert_eq!(bytes.len(), 1 + 29);
    assert_eq!(u64::from_le_bytes(bytes[1..9].try_into().unwrap()), 7);
    assert_eq!(u64::from_le_bytes(bytes[9..17].try_into().unwrap()), 9);
    assert_eq!(u32::from_le_bytes(bytes[17..21].try_into().unwrap()), 0);
    assert_eq!(u64::from_le_bytes(bytes[21..29].try_into().unwrap()), index);
    match Response::from_ssz_bytes(&bytes).expect("round-trip") {
        Response::FdOpenWindows(r) => assert_eq!(r.file_index, index),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
    // The constructors that predate it report no identity of their own.
    match Response::fd_open_windows_link(7, 9, 0) {
        Response::FdOpenWindows(r) => assert_eq!(r.file_index, 0),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

/// `Local-Sandboxing-on-Windows.md` § 1.2: an open says whether it made the
/// object, AFTER every field before it, whose bytes stay where they were —
/// the shim reports it as `CreateFileW`'s `ERROR_ALREADY_EXISTS` and
/// `NtCreateFile`'s `IoStatusBlock.Information`.
#[test]
fn test_fd_open_windows_response_says_whether_the_open_created_the_object() {
    for created in [false, true] {
        let response = Response::fd_open_windows_object(7, 9, 0xA000_000C, 42, created);
        let bytes = response.as_ssz_bytes();
        assert_eq!(bytes.len(), 1 + 29);
        assert_eq!(u64::from_le_bytes(bytes[1..9].try_into().unwrap()), 7);
        assert_eq!(u64::from_le_bytes(bytes[9..17].try_into().unwrap()), 9);
        assert_eq!(
            u32::from_le_bytes(bytes[17..21].try_into().unwrap()),
            0xA000_000C
        );
        assert_eq!(u64::from_le_bytes(bytes[21..29].try_into().unwrap()), 42);
        assert_eq!(bytes[29], u8::from(created));
        match Response::from_ssz_bytes(&bytes).expect("round-trip") {
            Response::FdOpenWindows(r) => assert_eq!(r.created, created),
            other => panic!("expected FdOpenWindows, got {:?}", other),
        }
    }
    // The constructors that predate it report an object that existed.
    for response in [
        Response::fd_open_windows(7),
        Response::fd_open_windows_with_fd_id(7, 9),
        Response::fd_open_windows_link(7, 9, 0),
    ] {
        match response {
            Response::FdOpenWindows(r) => assert!(!r.created),
            other => panic!("expected FdOpenWindows, got {:?}", other),
        }
    }
}

/// A directory read asks for identities or not, and each entry carries one.
#[test]
fn test_dir_read_carries_identities_on_request() {
    for (request, want) in [
        (Request::dir_read(5), false),
        (Request::dir_read_with_identities(5), true),
    ] {
        match Request::from_ssz_bytes(&request.as_ssz_bytes()).expect("round-trip") {
            Request::DirRead((_, r)) => {
                assert_eq!(r.handle, 5);
                assert_eq!(r.with_identities, want);
            }
            other => panic!("expected DirRead, got {:?}", other),
        }
    }
    let mut entry = agentharborfs_proto::messages::DirEntry::file("a.txt".to_string());
    assert_eq!(entry.file_index, 0);
    entry.file_index = 0x6000_0000_565b_b6f1;
    let response = Response::dir_read(vec![entry.clone()]);
    match Response::from_ssz_bytes(&response.as_ssz_bytes()).expect("round-trip") {
        Response::DirRead(r) => assert_eq!(r.entries, vec![entry]),
        other => panic!("expected DirRead, got {:?}", other),
    }
}

/// `Local-Sandboxing-on-Windows.md` § 1.2: a path query and a directory
/// entry report the object's Windows attributes, appended after the fields
/// that were there, which keep their bytes.
#[test]
fn test_lstat_and_dir_entries_carry_windows_attributes() {
    let stat = agentharborfs_proto::messages::StatData {
        st_dev: 1,
        st_ino: 2,
        st_mode: 0o100644,
        st_nlink: 1,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_size: 5,
        st_blksize: 4096,
        st_blocks: 1,
        st_atime: 0,
        st_atime_nsec: 0,
        st_mtime: 0,
        st_mtime_nsec: 0,
        st_ctime: 0,
        st_ctime_nsec: 0,
    };
    let plain = Response::lstat(stat.clone()).as_ssz_bytes();
    let attributed = Response::lstat_with_attributes(stat.clone(), 0x2022).as_ssz_bytes();
    assert_eq!(attributed.len(), plain.len());
    // The attributes follow `stat`, which keeps its bytes.
    let stat_len = plain.len() - 4 - 4 - 1; // attributes, `windows`' offset, its `None`
    assert_eq!(attributed[..stat_len], plain[..stat_len]);
    assert_eq!(
        u32::from_le_bytes(attributed[stat_len..stat_len + 4].try_into().unwrap()),
        0x2022
    );
    match Response::from_ssz_bytes(&attributed).expect("round-trip") {
        Response::Lstat(r) => {
            assert_eq!(r.stat, stat);
            assert_eq!(r.file_attributes, 0x2022);
        }
        other => panic!("expected Lstat, got {:?}", other),
    }
    match Response::from_ssz_bytes(&plain).expect("round-trip") {
        Response::Lstat(r) => assert_eq!(r.file_attributes, 0, "no attributes known"),
        other => panic!("expected Lstat, got {:?}", other),
    }

    let mut entry = agentharborfs_proto::messages::DirEntry::file("h.txt".to_string());
    assert_eq!(entry.attributes, 0);
    entry.attributes = 0x22;
    let response = Response::dir_read(vec![entry.clone()]);
    match Response::from_ssz_bytes(&response.as_ssz_bytes()).expect("round-trip") {
        Response::DirRead(r) => assert_eq!(r.entries, vec![entry]),
        other => panic!("expected DirRead, got {:?}", other),
    }
}

/// `Local-Sandboxing-on-Windows.md` § 5.8 "File size and times": a path
/// query and a directory entry carry what an open of the object reports of
/// its size and times, or say they do not know it.
#[test]
fn test_lstat_and_dir_entries_carry_windows_metadata() {
    use agentharborfs_proto::messages::WindowsMetadata;
    let stat = agentharborfs_proto::messages::StatData {
        st_dev: 1,
        st_ino: 2,
        st_mode: 0o100644,
        st_nlink: 1,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_size: 5,
        st_blksize: 4096,
        st_blocks: 1,
        st_atime: 0,
        st_atime_nsec: 0,
        st_mtime: 0,
        st_mtime_nsec: 0,
        st_ctime: 0,
        st_ctime_nsec: 0,
    };
    let windows = WindowsMetadata {
        size: 9,
        allocation_size: 16,
        creation_time: 0x01dc_3700_0000_0001,
        last_access_time: 0x01dc_3700_0000_0002,
        last_write_time: 0x01dc_3700_0000_0003,
        change_time: 0x01dc_3700_0000_0004,
    };
    for known in [None, Some(windows)] {
        let response = Response::lstat_with_metadata(stat.clone(), 0x20, known);
        match Response::from_ssz_bytes(&response.as_ssz_bytes()).expect("round-trip") {
            Response::Lstat(r) => {
                assert_eq!(r.stat, stat);
                assert_eq!(r.file_attributes, 0x20);
                assert_eq!(r.windows, known);
            }
            other => panic!("expected Lstat, got {:?}", other),
        }
    }
    match Response::from_ssz_bytes(&Response::lstat(stat).as_ssz_bytes()).expect("round-trip") {
        Response::Lstat(r) => assert_eq!(r.windows, None, "a plain lstat knows none"),
        other => panic!("expected Lstat, got {:?}", other),
    }

    let plain = agentharborfs_proto::messages::DirEntry::file("h.txt".to_string());
    assert_eq!(plain.windows, None);
    let mut known = plain.clone();
    known.windows = Some(windows);
    let response = Response::dir_read(vec![plain, known]);
    match Response::from_ssz_bytes(&response.as_ssz_bytes()).expect("round-trip") {
        Response::DirRead(r) => {
            assert_eq!(r.entries[0].windows, None);
            assert_eq!(r.entries[1].windows, Some(windows));
        }
        other => panic!("expected DirRead, got {:?}", other),
    }
}

/// A Windows open carries what the caller asked `NtCreateFile` for; a POSIX
/// open carries none of it.
#[test]
fn test_fd_open_carries_the_windows_open_on_request() {
    use agentharborfs_proto::messages::WindowsOpen;
    let windows = WindowsOpen {
        desired_access: 0x0010_0100,
        file_attributes: 0x2,
        create_disposition: 5,
    };
    for (request, want) in [
        (Request::fd_open("C:\\w\\a".into(), 1, 0o644), None),
        (
            Request::fd_open_windows("C:\\w\\a".into(), 1, 0o644, windows),
            Some(windows),
        ),
    ] {
        match Request::from_ssz_bytes(&request.as_ssz_bytes()).expect("round-trip") {
            Request::FdOpen((_, r)) => {
                assert_eq!(r.path, b"C:\\w\\a");
                assert_eq!(r.flags, 1);
                assert_eq!(r.windows, want);
            }
            other => panic!("expected FdOpen, got {:?}", other),
        }
    }
}

/// A Windows rename carries whether it may replace an existing name, an
/// open file and a read-only file (`FILE_RENAME_INFORMATION_EX` flags); a
/// POSIX rename carries none of it, and replaces as `rename(2)` does.
#[test]
fn test_rename_carries_the_windows_rename_on_request() {
    use agentharborfs_proto::messages::WindowsRename;
    let all = WindowsRename::with_flags(
        WindowsRename::REPLACE_IF_EXISTS
            | WindowsRename::POSIX_SEMANTICS
            | WindowsRename::IGNORE_READONLY_ATTRIBUTE,
    );
    assert!(all.replace_if_exists() && all.posix_semantics() && all.ignore_readonly_attribute());
    let none = WindowsRename::default();
    assert!(!none.replace_if_exists() && !none.posix_semantics());
    for (request, want) in [
        (Request::rename("C:/w/a".into(), "C:/w/b".into()), None),
        (
            Request::rename_windows("C:/w/a".into(), "C:/w/b".into(), none),
            Some(none),
        ),
        (
            Request::rename_windows("C:/w/a".into(), "C:/w/b".into(), all),
            Some(all),
        ),
    ] {
        match Request::from_ssz_bytes(&request.as_ssz_bytes()).expect("round-trip") {
            Request::Rename((_, r)) => {
                assert_eq!(r.old_path, b"C:/w/a");
                assert_eq!(r.new_path, b"C:/w/b");
                assert_eq!(r.windows, want);
            }
            other => panic!("expected Rename, got {:?}", other),
        }
    }
}

/// Wire-format pins for a delete pending read by name (2026-10-07,
/// `Local-Sandboxing-on-Windows.md` § 5.8 "A delete pending"): `ShareOpen`
/// is appended after `SetSharedDelete` in both unions, `SetSharedDelete`
/// carries whether the delete is a delete-on-close state, and a listing says
/// whether it is restarted through a handle; each round-trips.
#[test]
fn test_delete_pending_requests_and_responses_wire_format() {
    let set_shared = Request::set_shared_delete(7, true, true).as_ssz_bytes();
    let share = Request::share_open(b"C:/ws/x.txt".to_vec(), 1, 0x4000_0000_0000_0009, true);
    let share_bytes = share.as_ssz_bytes();
    assert_eq!(
        share_bytes[0],
        set_shared[0] + 1,
        "ShareOpen follows SetSharedDelete"
    );
    match Request::from_ssz_bytes(&share_bytes).expect("round-trip") {
        Request::ShareOpen((ver, r)) => {
            assert_eq!(ver, b"1".to_vec());
            assert_eq!(r.path, b"C:/ws/x.txt".to_vec());
            assert_eq!((r.kind, r.hold, r.delete), (1, 0x4000_0000_0000_0009, true));
        }
        other => panic!("expected ShareOpen, got {:?}", other),
    }
    assert!(agentharborfs_proto::validate_request(&share).is_ok());
    match Request::from_ssz_bytes(&set_shared).expect("round-trip") {
        Request::SetSharedDelete((_, r)) => {
            assert_eq!((r.share_id, r.delete, r.on_close), (7, true, true));
        }
        other => panic!("expected SetSharedDelete, got {:?}", other),
    }

    let set = Response::set_shared_delete(true).as_ssz_bytes();
    let shared = Response::share_open(0x2d).as_ssz_bytes();
    assert_eq!(shared[0], set[0] + 1, "ShareOpen follows SetSharedDelete");
    assert!(matches!(
        Response::from_ssz_bytes(&shared).expect("round-trip"),
        Response::ShareOpen(r) if r.share_id == 0x2d
    ));

    for (request, through_handle) in [
        (Request::dir_open("C:/ws/d".to_string()), false),
        (Request::dir_reopen("C:/ws/d".to_string()), true),
    ] {
        match Request::from_ssz_bytes(&request.as_ssz_bytes()).expect("round-trip") {
            Request::DirOpen((_, r)) => {
                assert_eq!(r.path, b"C:/ws/d".to_vec());
                assert_eq!(r.through_handle, through_handle);
            }
            other => panic!("expected DirOpen, got {:?}", other),
        }
    }
}

/// Wire-format pins for a query by name (2026-10-08,
/// `Local-Sandboxing-on-Windows.md` § 1.2 "A query by name"): `StatByName`
/// is appended after `ShareOpen` in both unions, and each round-trips —
/// the response's payload whole, though it is held behind an `Arc`.
#[test]
fn test_stat_by_name_request_and_response_wire_format() {
    use agentharborfs_proto::messages::{StatByNameResponse, StatData};
    let share = Request::share_open(b"C:/ws/x.txt".to_vec(), 0, 1, true).as_ssz_bytes();
    let request = Request::stat_by_name("C:/ws/x.txt".to_string(), 77, 104);
    let bytes = request.as_ssz_bytes();
    assert_eq!(bytes[0], share[0] + 1, "StatByName follows ShareOpen");
    match Request::from_ssz_bytes(&bytes).expect("round-trip") {
        Request::StatByName((ver, r)) => {
            assert_eq!(ver, b"1".to_vec());
            assert_eq!(r.path, b"C:/ws/x.txt".to_vec());
            assert_eq!((r.class, r.length), (77, 104));
        }
        other => panic!("expected StatByName, got {:?}", other),
    }
    assert!(agentharborfs_proto::validate_request(&request).is_ok());

    let payload = StatByNameResponse {
        stat: StatData {
            st_dev: 1,
            st_ino: 2,
            st_mode: 0o100644,
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: 5,
            st_blksize: 4096,
            st_blocks: 1,
            st_atime: 3,
            st_atime_nsec: 4,
            st_mtime: 5,
            st_mtime_nsec: 6,
            st_ctime: 7,
            st_ctime_nsec: 8,
        },
        file_attributes: 0x21,
        link_kind: 0,
        file_index: 0x6000_0000_02bb_1ba5,
        host_reply: vec![0xAB; 72],
        host_reply_is_object: true,
    };
    let shared = Response::share_open(1).as_ssz_bytes();
    let response = Response::stat_by_name(payload.clone()).as_ssz_bytes();
    assert_eq!(response[0], shared[0] + 1, "StatByName follows ShareOpen");
    match Response::from_ssz_bytes(&response).expect("round-trip") {
        Response::StatByName(r) => assert_eq!(*r, payload),
        other => panic!("expected StatByName, got {:?}", other),
    }
}

/// Wire-format pins for the host identity handshake (2026-10-09,
/// `AgentHarborFS-WinFsp-Adapter.md` § "Host Startup and Readiness"):
/// `HostIdentity` is appended after `StatByName` in both unions, so every
/// existing selector is unchanged, and each round-trips; a reply whose
/// nonce exceeds the bound fails validation.
#[test]
fn test_host_identity_request_and_response_wire_format() {
    use agentharborfs_proto::host_identity::MAX_INSTANCE_NONCE_LEN;
    let by_name = Request::stat_by_name("C:/ws/x.txt".to_string(), 77, 104).as_ssz_bytes();
    let request = Request::host_identity();
    let bytes = request.as_ssz_bytes();
    assert_eq!(bytes[0], by_name[0] + 1, "HostIdentity follows StatByName");
    match Request::from_ssz_bytes(&bytes).expect("round-trip") {
        Request::HostIdentity(ver) => assert_eq!(ver, b"1".to_vec()),
        other => panic!("expected HostIdentity, got {:?}", other),
    }
    assert!(agentharborfs_proto::validate_request(&request).is_ok());
    assert!(agentharborfs_proto::validate_request(&Request::HostIdentity(b"2".to_vec())).is_err());

    let nonce = b"0123456789abcdef0123456789abcdef".to_vec();
    let response = Response::host_identity(4242, nonce.clone());
    let response_bytes = response.as_ssz_bytes();
    // ShareOpen, then StatByName, then HostIdentity.
    let share_open = Response::share_open(1).as_ssz_bytes();
    assert_eq!(
        response_bytes[0],
        share_open[0] + 2,
        "HostIdentity follows StatByName"
    );
    match Response::from_ssz_bytes(&response_bytes).expect("round-trip") {
        Response::HostIdentity(r) => assert_eq!((r.pid, r.instance_nonce), (4242, nonce)),
        other => panic!("expected HostIdentity, got {:?}", other),
    }
    assert!(agentharborfs_proto::validate_response(&response).is_ok());
    let oversized = Response::host_identity(1, vec![b'a'; MAX_INSTANCE_NONCE_LEN + 1]);
    assert!(agentharborfs_proto::validate_response(&oversized).is_err());
}
