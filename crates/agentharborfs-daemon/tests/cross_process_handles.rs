// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Daemon-side unit tests for the M3.10 cross-process Windows HANDLE
//! tracking surface.  These exercise `AgentHarborFsDaemon`'s
//! `announce_cross_process_handle`, `resolve_cross_process_handle`,
//! and `evict_cross_process_handles_for_pid` methods directly — they
//! do NOT spawn a real daemon process; they just construct an
//! `AgentHarborFsDaemon` in-memory.  The named-pipe dispatch glue is
//! covered separately by the integration test suite.

#![cfg(windows)]

use agentharborfs_daemon::AgentHarborFsDaemon;
use agentharborfs_daemon::daemon::CrossProcMeta;
use agentharborfs_proto::PassedHandleIdentity;

/// Helper: construct an in-memory daemon for unit testing.  No overlay,
/// no FsCore-backed storage — we're only testing the cross-process
/// map shape, not any filesystem semantics.
fn make_daemon() -> AgentHarborFsDaemon {
    AgentHarborFsDaemon::new().expect("AgentHarborFsDaemon::new failed for unit-test fixture")
}

/// What a shim announces for a passed HANDLE: `fd_id`, path, kind and no
/// identities.
fn meta(fd_id: u64, path: &str, kind: u8) -> CrossProcMeta {
    CrossProcMeta {
        fd_id,
        original_path: std::ffi::OsString::from(path),
        kind,
        identity: PassedHandleIdentity::default(),
    }
}

/// M3.10: announcing a cross-process duplication records the entry
/// keyed by `(target_pid, target_handle)`.  A subsequent
/// `resolve_cross_process_handle` from that PID with that handle
/// must return the source fd_id and the recorded path.
#[test]
fn test_announce_cross_process_handle_records_entry() {
    let mut d = make_daemon();
    assert_eq!(d.cross_process_handle_count(), 0);

    d.announce_cross_process_handle(
        0x4242, // target_pid
        0xCAFE_F00D,
        meta(0xDEAD_BEEF, "C:/ws/example.txt", 0), // File
    )
    .expect("announce_cross_process_handle should succeed");

    assert_eq!(d.cross_process_handle_count(), 1);
    let resolved = d
        .resolve_cross_process_handle(0x4242, 0xCAFE_F00D)
        .expect("resolution should HIT for the announced (pid, handle)");
    assert_eq!(resolved.fd_id, 0xDEAD_BEEF);
    assert_eq!(
        resolved.original_path,
        std::ffi::OsString::from("C:/ws/example.txt")
    );
    assert_eq!(resolved.kind, 0u8);
}

/// M3.10: a resolution HIT returns what was announced.
#[test]
fn test_resolve_unknown_handle_returns_metadata_on_hit() {
    let mut d = make_daemon();
    d.announce_cross_process_handle(200, 300, meta(100, "C:/ws/foo", 1)).unwrap();
    let resolved = d.resolve_cross_process_handle(200, 300).expect("HIT");
    assert_eq!(resolved.fd_id, 100);
    assert_eq!(
        resolved.original_path,
        std::ffi::OsString::from("C:/ws/foo")
    );
    assert_eq!(resolved.kind, 1);
}

/// § 5.8 "File identity": the object's identity and the HANDLE's own,
/// as the announcing shim reported them, come back unchanged — from a
/// resolution and from the per-PID list — so the receiving shim can report
/// the object's identity on the HANDLE and check that its HANDLE is the one
/// that was passed.
#[test]
fn test_a_passed_handles_identities_are_returned_to_its_receiver() {
    let mut d = make_daemon();
    let identity = PassedHandleIdentity {
        file_index: 0x6000_0000_0002_b617,
        handle_volume_serial: 0x108e_1fd6,
        handle_file_index: 0x0012_0000_0003_b618,
    };
    let mut announced = meta(0x8000_0000_0000_0010, "C:/ws/one.txt", 0);
    announced.identity = identity;
    d.announce_cross_process_handle(55, 0x1c4, announced).unwrap();
    assert_eq!(
        d.resolve_cross_process_handle(55, 0x1c4).expect("HIT").identity,
        identity
    );
    let listed = d.list_cross_process_handles_for_pid(55);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, 0x1c4);
    assert_eq!(listed[0].1.identity, identity);
}

/// M3.10: missing entry → returns None (caller converts to UnknownHandle).
#[test]
fn test_resolve_unknown_handle_returns_unknown_on_miss() {
    let d = make_daemon();
    let resolved = d.resolve_cross_process_handle(9999, 1);
    assert!(resolved.is_none());
}

/// M3.10: when a process's pipe disconnects, the daemon evicts every
/// `(disconnected_pid, *)` entry from the map.  Other PIDs' entries
/// are unaffected, and the per-fd_id refcount drops accordingly.
#[test]
fn test_pipe_disconnect_evicts_cross_process_entries_for_disconnected_pid() {
    let mut d = make_daemon();
    // Announce three duplications: two into pid=10, one into pid=20.
    // Both pid=10 entries refer to the same source fd_id (the same
    // file dup'd into the same target twice — refcount=2 for the fd_id);
    // pid=20 is a different fd_id.
    d.announce_cross_process_handle(10, 100, meta(1, "/a", 0)).unwrap();
    d.announce_cross_process_handle(10, 101, meta(1, "/a", 0)).unwrap();
    d.announce_cross_process_handle(20, 200, meta(2, "/b", 0)).unwrap();
    assert_eq!(d.cross_process_handle_count(), 3);

    // Disconnecting pid=10 evicts both of its entries.
    let zeroed = d.evict_cross_process_handles_for_pid(10);
    // fd_id=1's refcount dropped from 2 to 0 → it appears in
    // zeroed.  Note: both evictions were for the same fd_id, so we
    // expect one entry in the returned vec.
    assert!(zeroed.contains(&1));
    assert_eq!(d.cross_process_handle_count(), 1);

    // pid=20's entry is untouched.
    assert!(d.resolve_cross_process_handle(20, 200).is_some());
    // pid=10's entries are gone.
    assert!(d.resolve_cross_process_handle(10, 100).is_none());
    assert!(d.resolve_cross_process_handle(10, 101).is_none());
}

/// M3.10: when the last cross-process holder of an fd_id disconnects,
/// the daemon reports the fd_id as needing pending-delete handling
/// (so a future enhancement can drive the unlink server-side).  This
/// test pins the contract: `evict_cross_process_handles_for_pid`
/// returns the list of fd_ids whose refcount hit 0.
#[test]
fn test_disconnect_with_pending_delete_fires_unlink() {
    let mut d = make_daemon();
    d.announce_cross_process_handle(88, 99, meta(77, "/pending-delete", 0)).unwrap();
    let zeroed = d.evict_cross_process_handles_for_pid(88);
    assert_eq!(zeroed, vec![77]);
    assert_eq!(d.cross_process_handle_count(), 0);
}

/// Fix-2 (2026-05-27): `list_cross_process_handles_for_pid` MUST
/// return entries ONLY for the requested PID, even when the
/// daemon tracks entries for several different PIDs.  The shim's
/// init-time query uses this to populate its local HandleMap.
#[test]
fn test_list_cross_process_handles_returns_only_entries_for_caller_pid() {
    let mut d = make_daemon();
    // No entries → empty list.
    assert!(d.list_cross_process_handles_for_pid(10).is_empty());

    // Announce two entries for pid=10, one entry for pid=20.  Both
    // pid=10 entries refer to the same source fd_id (e.g. the same
    // file dup'd into the same target twice).
    d.announce_cross_process_handle(10, 100, meta(1, "/a", 0)).unwrap();
    d.announce_cross_process_handle(10, 101, meta(1, "/a", 0)).unwrap();
    d.announce_cross_process_handle(20, 200, meta(2, "/b", 1)).unwrap();

    let mut for_10 = d.list_cross_process_handles_for_pid(10);
    // Sort by handle for deterministic comparison.
    for_10.sort_by_key(|(h, _)| *h);
    assert_eq!(for_10.len(), 2);
    assert_eq!(for_10[0].0, 100);
    assert_eq!(for_10[0].1.fd_id, 1);
    assert_eq!(for_10[0].1.original_path, std::ffi::OsString::from("/a"));
    assert_eq!(for_10[0].1.kind, 0u8); // kind=File
    assert_eq!(for_10[1].0, 101);
    assert_eq!(for_10[1].1.fd_id, 1);

    let for_20 = d.list_cross_process_handles_for_pid(20);
    assert_eq!(for_20.len(), 1);
    assert_eq!(for_20[0].0, 200);
    assert_eq!(for_20[0].1.fd_id, 2);
    assert_eq!(for_20[0].1.original_path, std::ffi::OsString::from("/b"));
    assert_eq!(for_20[0].1.kind, 1u8); // kind=Directory

    // A PID with no entries returns an empty vec.
    assert!(d.list_cross_process_handles_for_pid(999).is_empty());
}

/// M3.10 idempotency: announcing the same (pid, handle) twice keeps one
/// entry and does NOT double-increment the refcount.  Real shims may
/// legitimately re-announce on transient daemon-side disconnect.
#[test]
fn test_announce_cross_process_handle_idempotent() {
    let mut d = make_daemon();
    d.announce_cross_process_handle(10, 100, meta(1, "/x", 0)).unwrap();
    d.announce_cross_process_handle(10, 100, meta(1, "/x", 0)).unwrap();
    assert_eq!(d.cross_process_handle_count(), 1);
    // After one eviction the refcount should hit 0 (not 1 — i.e. we
    // did NOT double-increment on the re-announce).
    let zeroed = d.evict_cross_process_handles_for_pid(10);
    assert_eq!(zeroed, vec![1]);
}

/// A value the target has closed and been passed again names what was
/// passed last: a re-announce of the same `(pid, handle)` for another
/// HANDLE replaces the entry (the receiver checks its HANDLE against the
/// recorded identity, so a stale entry would never be adopted), and the
/// first HANDLE's fd_id loses its reference.
#[test]
fn test_a_value_announced_again_names_the_handle_passed_last() {
    let mut d = make_daemon();
    d.announce_cross_process_handle(10, 100, meta(1, "/first", 0)).unwrap();
    let mut second = meta(2, "/second", 0);
    second.identity.handle_file_index = 0x42;
    d.announce_cross_process_handle(10, 100, second.clone()).unwrap();
    assert_eq!(d.cross_process_handle_count(), 1);
    let resolved = d.resolve_cross_process_handle(10, 100).expect("HIT");
    assert_eq!(resolved.fd_id, 2);
    assert_eq!(resolved.original_path, std::ffi::OsString::from("/second"));
    assert_eq!(resolved.identity, second.identity);
    // fd_id 1 has no holder left; fd_id 2 has the one.
    assert_eq!(d.evict_cross_process_handles_for_pid(10), vec![2]);
}
