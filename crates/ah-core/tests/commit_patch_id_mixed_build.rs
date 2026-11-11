// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mixed builds (Live-Upgrades.md, LU-AREQ7): build 9825f3f6, the first
//! pin-12 candidate, inserted the patch id into `SessionGitCommitAttributedEvent`
//! between the commit id and the parents. Every other build keeps the commit
//! event's pin-11 layout and carries the patch id in `SessionGitCommitPatchId`.
//! A runner of that build may still be recording when a daemon of the fixed
//! build takes over, so its commit frames must still decode, patch id
//! included.
//!
//! No mocks: the real wire payload and the real SSZ derives; the legacy
//! struct below is the 9825f3f6 layout, field for field.

use ah_core::task_manager_wire::SessionEventSeqPayload;
use ah_rest_api_contract::{
    SessionEvent, SessionGitCommitAttributedEvent, SessionGitCommitPatchIdEvent,
};
use ssz::Encode;
use ssz_derive::Encode as SszEncodeDerive;

/// The commit event as build 9825f3f6 encoded it.
#[derive(SszEncodeDerive)]
struct ReshapedCommitAttributedEvent {
    session_id: Vec<u8>,
    repo_fingerprint: Vec<u8>,
    project_fingerprint: Vec<u8>,
    commit_sha: Vec<u8>,
    patch_id_sha256: Vec<u8>,
    parent_shas: Vec<Vec<u8>>,
    authored_at: Vec<u8>,
    lines_added: u64,
    lines_removed: u64,
    doc_lines_delta: u64,
    timestamp: u64,
}

fn commit() -> SessionGitCommitAttributedEvent {
    SessionGitCommitAttributedEvent {
        session_id: b"ses-1".to_vec(),
        repo_fingerprint: "a".repeat(64).into_bytes(),
        project_fingerprint: "b".repeat(64).into_bytes(),
        commit_sha: "c".repeat(40).into_bytes(),
        parent_shas: vec!["d".repeat(40).into_bytes()],
        authored_at: b"2026-11-05T22:43:48+02:00".to_vec(),
        lines_added: 12,
        lines_removed: 3,
        doc_lines_delta: -4,
        timestamp: 1_700_000_000,
    }
}

/// The SSZ bytes of a `SessionEvent` build 9825f3f6 wrote: the union selector
/// of the commit variant, then the reshaped struct.
fn reshaped_bytes(patch_id: &[u8]) -> Vec<u8> {
    let current = commit();
    let selector = SessionEvent::SessionGitCommitAttributed(current.clone()).as_ssz_bytes()[0];
    let body = ReshapedCommitAttributedEvent {
        session_id: current.session_id,
        repo_fingerprint: current.repo_fingerprint,
        project_fingerprint: current.project_fingerprint,
        commit_sha: current.commit_sha,
        patch_id_sha256: patch_id.to_vec(),
        parent_shas: current.parent_shas,
        authored_at: current.authored_at,
        lines_added: current.lines_added,
        lines_removed: current.lines_removed,
        doc_lines_delta: current.doc_lines_delta as u64,
        timestamp: current.timestamp,
    }
    .as_ssz_bytes();
    let mut bytes = vec![selector];
    bytes.extend(body);
    bytes
}

#[test]
fn the_reshaped_commit_layout_does_not_decode_as_the_commit_event() {
    // Reproduction: what a fixed daemon would log for a 9825f3f6 runner's
    // commit without the fallback.
    let payload = SessionEventSeqPayload {
        seq: 1,
        event_bytes: reshaped_bytes(&"e".repeat(64).into_bytes()),
    };
    assert!(payload.decode_event().is_err());
}

#[test]
fn a_reshaped_commit_from_build_9825f3f6_decodes_into_the_commit_and_its_patch_id() {
    let patch_id = "e".repeat(64).into_bytes();
    let payload = SessionEventSeqPayload {
        seq: 1,
        event_bytes: reshaped_bytes(&patch_id),
    };
    let events = payload.decode_events().expect("the reshaped commit decodes");
    let expected = commit();
    assert_eq!(
        events,
        vec![
            SessionEvent::SessionGitCommitAttributed(expected.clone()),
            SessionEvent::SessionGitCommitPatchId(SessionGitCommitPatchIdEvent {
                session_id: expected.session_id,
                repo_fingerprint: expected.repo_fingerprint,
                commit_sha: expected.commit_sha,
                patch_id_sha256: patch_id,
                timestamp: expected.timestamp,
            }),
        ]
    );
}

#[test]
fn a_reshaped_commit_without_a_patch_decodes_into_the_commit_alone() {
    let payload = SessionEventSeqPayload {
        seq: 1,
        event_bytes: reshaped_bytes(b""),
    };
    assert_eq!(
        payload.decode_events().expect("the reshaped merge commit decodes"),
        vec![SessionEvent::SessionGitCommitAttributed(commit())]
    );
}

#[test]
fn current_commit_frames_still_decode_to_one_event() {
    let current = SessionEvent::SessionGitCommitAttributed(commit());
    let payload = SessionEventSeqPayload::new(2, &current);
    assert_eq!(
        payload.decode_events().expect("current frames decode"),
        vec![current]
    );
}
