// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The control messages stay byte-compatible across a daemon/client skew
//! (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Versioning).
//!
//! An interpose daemon is long-lived: a newer `ah` meets an older daemon, and
//! an older shim or `ah` meets a newer daemon. SSZ containers have no room
//! for an unknown field, so a field added to an existing container changes
//! its layout for both directions. The spec's rule is that new fields are
//! additive and an incompatible change bumps the version: the genesis facts
//! WA3b D1 reports (a branch's parent, a snapshot's source branch and its
//! orphan flag) are therefore served only to a `version = "2"` request, in
//! reply variants appended at the end of the `Response` union, and the
//! version-1 replies keep the layout they had before.
//!
//! The legacy structs below are copies of the pre-WA3b definitions, written
//! out here so a change to the live types cannot silently change what this
//! test compares against. No mocks: the real SSZ encoders on both sides.

use agentharborfs_proto::*;
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};

/// `BranchInfo` as every daemon before WA3b D1 encodes it.
#[derive(Clone, Debug, PartialEq, SszEncode, SszDecode)]
struct LegacyBranchInfo {
    id: Vec<u8>,
    name: Option<Vec<u8>>,
    parent: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, SszEncode, SszDecode)]
struct LegacyBranchListResponse {
    branches: Vec<LegacyBranchInfo>,
}

#[derive(Clone, Debug, PartialEq, SszEncode, SszDecode)]
struct LegacyBranchCreateResponse {
    branch: LegacyBranchInfo,
    cleanup_token: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, SszEncode, SszDecode)]
struct LegacySnapshotInfo {
    id: Vec<u8>,
    name: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, SszEncode, SszDecode)]
struct LegacySnapshotListResponse {
    snapshots: Vec<LegacySnapshotInfo>,
}

/// The union selectors of the pre-WA3b `Response` variants this test covers.
const SELECTOR_SNAPSHOT_LIST: u8 = 1;
const SELECTOR_BRANCH_CREATE: u8 = 4;
const SELECTOR_BRANCH_LIST: u8 = 5;

fn with_selector(selector: u8, payload: &impl Encode) -> Vec<u8> {
    let mut bytes = vec![selector];
    bytes.extend(payload.as_ssz_bytes());
    bytes
}

fn legacy_branch(id: &str, parent: &str) -> LegacyBranchInfo {
    LegacyBranchInfo {
        id: id.as_bytes().to_vec(),
        name: Some(b"work".to_vec()),
        parent: parent.as_bytes().to_vec(),
    }
}

/// A version-1 `branch.list` reply is byte-identical to what a pre-WA3b
/// daemon sent, in both directions: an older client decodes a newer daemon's
/// reply, and a newer client decodes an older daemon's.
#[test]
fn v1_branch_list_reply_keeps_the_pre_wa3b_layout() {
    let legacy = LegacyBranchListResponse {
        branches: vec![legacy_branch("1111222233334444", "aaaa")],
    };
    let legacy_bytes = with_selector(SELECTOR_BRANCH_LIST, &legacy);

    let current = Response::branch_list(vec![BranchInfo {
        id: b"1111222233334444".to_vec(),
        name: Some(b"work".to_vec()),
        parent: b"aaaa".to_vec(),
    }]);
    assert_eq!(
        current.as_ssz_bytes(),
        legacy_bytes,
        "new daemon -> old client"
    );

    let decoded = Response::from_ssz_bytes(&legacy_bytes).expect("old daemon -> new client");
    assert_eq!(decoded, current);
}

/// The same for the `branch.create` reply, which carries a `BranchInfo` too.
#[test]
fn branch_create_reply_keeps_the_pre_wa3b_layout() {
    let legacy = LegacyBranchCreateResponse {
        branch: legacy_branch("5555666677778888", "bbbb"),
        cleanup_token: Some(b"agentharborfs-session:x".to_vec()),
    };
    let legacy_bytes = with_selector(SELECTOR_BRANCH_CREATE, &legacy);

    let current = Response::branch_create_with_cleanup_token(
        BranchInfo {
            id: b"5555666677778888".to_vec(),
            name: Some(b"work".to_vec()),
            parent: b"bbbb".to_vec(),
        },
        b"agentharborfs-session:x".to_vec(),
    );
    assert_eq!(current.as_ssz_bytes(), legacy_bytes);
    assert_eq!(Response::from_ssz_bytes(&legacy_bytes).unwrap(), current);
}

/// A version-1 `snapshot.list` reply keeps its layout as well.
#[test]
fn v1_snapshot_list_reply_keeps_the_pre_wa3b_layout() {
    let legacy = LegacySnapshotListResponse {
        snapshots: vec![LegacySnapshotInfo {
            id: b"cccc".to_vec(),
            name: None,
        }],
    };
    let legacy_bytes = with_selector(SELECTOR_SNAPSHOT_LIST, &legacy);
    let current = Response::snapshot_list(vec![SnapshotInfo {
        id: b"cccc".to_vec(),
        name: None,
    }]);
    assert_eq!(current.as_ssz_bytes(), legacy_bytes);
    assert_eq!(Response::from_ssz_bytes(&legacy_bytes).unwrap(), current);
}

/// The genesis facts travel only on version 2: the request carries
/// `version = "2"`, which the schema accepts for these two requests only,
/// and the replies are new variants, so their selectors are ones no older
/// daemon sends and no older client misreads as a version-1 list.
#[test]
fn v2_lists_carry_the_genesis_facts_in_new_variants() {
    let request = Request::branch_list_with_genesis();
    assert_eq!(request, Request::BranchList(b"2".to_vec()));
    validate_request(&request).expect("branch.list v2 validates");
    let request = Request::snapshot_list_with_genesis();
    assert_eq!(request, Request::SnapshotList(b"2".to_vec()));
    validate_request(&request).expect("snapshot.list v2 validates");
    assert!(validate_request(&Request::BranchList(b"3".to_vec())).is_err());
    assert!(validate_request(&Request::SnapshotList(b"3".to_vec())).is_err());
    // Version 2 exists only where it adds something.
    assert!(validate_request(&Request::HostIdentity(b"2".to_vec())).is_err());

    let branches = Response::branch_list_with_genesis(vec![BranchGenesisInfo {
        id: b"1111222233334444".to_vec(),
        name: None,
        parent: b"aaaa".to_vec(),
        parent_branch: b"9999000099990000".to_vec(),
    }]);
    let bytes = branches.as_ssz_bytes();
    assert!(
        ![SELECTOR_BRANCH_LIST, SELECTOR_BRANCH_CREATE].contains(&bytes[0]),
        "a v2 list must not reuse a v1 selector"
    );
    assert_eq!(Response::from_ssz_bytes(&bytes).unwrap(), branches);

    let snapshots = Response::snapshot_list_with_genesis(vec![SnapshotGenesisInfo {
        id: b"cccc".to_vec(),
        name: Some(b"s1".to_vec()),
        source_branch: b"1111222233334444".to_vec(),
        orphaned: true,
    }]);
    let bytes = snapshots.as_ssz_bytes();
    assert_ne!(bytes[0], SELECTOR_SNAPSHOT_LIST);
    assert_eq!(Response::from_ssz_bytes(&bytes).unwrap(), snapshots);
}

/// `snapshot.delete` is additive (§ Versioning): its request and reply are
/// variants appended after every existing one, so no earlier selector moves
/// (the pre-WA3b `branch.delete` request keeps its selector 8, its reply its
/// layout), and both round-trip.
#[test]
fn snapshot_delete_is_appended_to_both_unions() {
    const SELECTOR_BRANCH_DELETE_REQUEST: u8 = 8;
    let delete = Request::branch_delete("1111222233334444".to_string(), false);
    assert_eq!(delete.as_ssz_bytes()[0], SELECTOR_BRANCH_DELETE_REQUEST);

    let request = Request::snapshot_delete("abcdef".to_string());
    let bytes = request.as_ssz_bytes();
    let endpoint = Request::branch_endpoint("1111222233334444".to_string()).as_ssz_bytes();
    assert_eq!(
        bytes[0],
        endpoint[0] + 1,
        "the request variant follows branch.endpoint"
    );
    assert_eq!(Request::from_ssz_bytes(&bytes).unwrap(), request);

    let reply = Response::snapshot_delete(b"abcdef".to_vec(), 42);
    let reply_bytes = reply.as_ssz_bytes();
    let last_before = Response::snapshot_list_reply(true, Vec::new()).as_ssz_bytes();
    assert_eq!(
        reply_bytes[0],
        last_before[0] + 1,
        "the reply follows snapshot.list v2"
    );
    assert_eq!(Response::from_ssz_bytes(&reply_bytes).unwrap(), reply);
}
