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
use agentharborfs_proto::{OpenedObject, PassedHandleIdentity};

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
        share_id: 0,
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
        object: OpenedObject {
            file_index: 0x6000_0000_0002_b617,
            reparse_tag: 0xA000_0003,
        },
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

// ─── Shared opens: a delete pending on a passed HANDLE ────────────────────
//
// `Local-Sandboxing-on-Windows.md` § 5.8 "passed handles": NTFS deletes an
// object marked for deletion when its LAST handle anywhere is closed, so a
// workspace open whose HANDLE was passed to another process is a shared
// open in the daemon, held by every process that may hold one of its
// HANDLEs, and its delete is completed when the last hold ends
// (issue `2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost`, fixed in `918608689a`).

/// A pid no process has: Windows process ids are multiples of 4, so
/// `OpenProcess` refuses an odd one and the daemon cannot watch it.
const UNWATCHABLE_OWNER: u32 = 4_000_001;
const UNWATCHABLE_CHILD: u32 = 4_000_003;

fn share(
    share_id: u64,
    source_hold: u64,
    delete_pending: bool,
) -> agentharborfs_proto::PassedHandleShare {
    agentharborfs_proto::PassedHandleShare {
        share_id,
        source_hold,
        delete_pending,
    }
}

/// A daemon whose session has the directory `name` (an object a completed
/// delete removes), made as `pid`.
fn daemon_with_directory(name: &str, pid: u32) -> AgentHarborFsDaemon {
    let mut d = make_daemon();
    d.register_process(pid, 0, 0, 0).expect("register");
    let registered = d.registered_pid(pid).expect("registered");
    d.core()
        .lock()
        .unwrap()
        .mkdir(&registered, std::path::Path::new(name), 0o755)
        .expect("mkdir");
    d
}

fn exists(d: &AgentHarborFsDaemon, name: &str, pid: u32) -> bool {
    let registered = d.registered_pid(pid).expect("registered");
    d.core()
        .lock()
        .unwrap()
        .getattr(&registered, std::path::Path::new(name))
        .is_ok()
}

/// The owner closes first and the receiver holds the last HANDLE: the delete
/// is completed at the receiver's release, and only then; the receiver's
/// announcement goes with its hold.
#[test]
fn test_a_shared_delete_completes_at_the_last_hold_in_any_process() {
    let mut d = daemon_with_directory("/movedel", UNWATCHABLE_OWNER);
    d.register_process(UNWATCHABLE_CHILD, UNWATCHABLE_OWNER, 0, 0)
        .expect("register");
    let id = d.share_passed_handle(
        UNWATCHABLE_OWNER,
        share(0, 7 | (1 << 62), true),
        "/movedel".into(),
        1,
        UNWATCHABLE_CHILD,
        0x40,
    );
    assert_ne!(id, 0);
    let mut announced = meta(7, "/movedel", 1);
    announced.share_id = id;
    d.announce_cross_process_handle(UNWATCHABLE_CHILD, 0x40, announced).unwrap();
    assert_eq!(
        d.resolve_cross_process_handle(UNWATCHABLE_CHILD, 0x40).map(|m| m.share_id),
        Some(id),
        "the receiver learns the shared open with the HANDLE"
    );

    assert!(!d.release_shared_open(UNWATCHABLE_OWNER, id, 7 | (1 << 62), None));
    assert!(
        exists(&d, "/movedel", UNWATCHABLE_OWNER),
        "the child still holds it"
    );
    // A hold is ended only by its own process.
    assert!(!d.release_shared_open(UNWATCHABLE_OWNER, id, 0x40, None));
    assert!(d.shared_open(id).is_some());

    assert!(d.release_shared_open(UNWATCHABLE_CHILD, id, 0x40, None));
    assert!(
        !exists(&d, "/movedel", UNWATCHABLE_OWNER),
        "deleted at the last close"
    );
    assert!(d.shared_open(id).is_none());
    assert!(d.resolve_cross_process_handle(UNWATCHABLE_CHILD, 0x40).is_none());
    // Once only: a second release completes nothing.
    assert!(!d.release_shared_open(UNWATCHABLE_CHILD, id, 0x40, None));
}

/// A cancel through any HANDLE of the shared open reaches every process:
/// nothing is deleted at the last close.
#[test]
fn test_a_shared_delete_cancelled_in_the_receiver_deletes_nothing() {
    let mut d = daemon_with_directory("/kept", UNWATCHABLE_OWNER);
    let id = d.share_passed_handle(
        UNWATCHABLE_OWNER,
        share(0, 9 | (1 << 62), true),
        "/kept".into(),
        1,
        UNWATCHABLE_CHILD,
        0x44,
    );
    assert!(d.set_shared_delete(id, false, false));
    assert!(!d.release_shared_open(UNWATCHABLE_CHILD, id, 0x44, None));
    assert!(!d.release_shared_open(UNWATCHABLE_OWNER, id, 9 | (1 << 62), None));
    assert!(exists(&d, "/kept", UNWATCHABLE_OWNER));
    assert!(d.shared_open(id).is_none());
    assert!(!d.set_shared_delete(id, true, false), "no longer shared");
}

/// A delete set through the receiver's HANDLE after the pass completes at
/// the owner's close when the owner holds last; a pass onward joins the
/// same open.
#[test]
fn test_a_shared_delete_set_after_the_pass_completes_at_the_owners_close() {
    let mut d = daemon_with_directory("/later", UNWATCHABLE_OWNER);
    let owner = 11 | (1 << 62);
    let id = d.share_passed_handle(
        UNWATCHABLE_OWNER,
        share(0, owner, false),
        "/later".into(),
        1,
        UNWATCHABLE_CHILD,
        0x48,
    );
    let grandchild = 4_000_005;
    let again = d.share_passed_handle(
        UNWATCHABLE_CHILD,
        share(id, 0x48, false),
        "/later".into(),
        1,
        grandchild,
        0x4c,
    );
    assert_eq!(again, id);
    assert!(d.set_shared_delete(id, true, false));
    assert!(!d.release_shared_open(UNWATCHABLE_CHILD, id, 0x48, None));
    assert!(!d.release_shared_open(grandchild, id, 0x4c, None));
    assert!(d.release_shared_open(UNWATCHABLE_OWNER, id, owner, None));
    assert!(!exists(&d, "/later", UNWATCHABLE_OWNER));
}

/// A holder that exits without closing its HANDLE — the kernel closes it,
/// and no shim hook runs — ends its hold as soon as the daemon serves a
/// request after the exit, completing the delete it held last.
#[test]
fn test_a_holder_that_exits_without_closing_ends_its_hold() {
    let mut d = daemon_with_directory("/exited", UNWATCHABLE_OWNER);
    let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
    let mut child = std::process::Command::new(comspec)
        .args(["/d", "/c", "ping -n 60 127.0.0.1 >nul"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start a holder");
    let holder = child.id();
    let owner = 13 | (1 << 62);
    let id = d.share_passed_handle(
        UNWATCHABLE_OWNER,
        share(0, owner, true),
        "/exited".into(),
        1,
        holder,
        0x50,
    );
    assert!(!d.release_shared_open(UNWATCHABLE_OWNER, id, owner, None));
    // Alive: the sweep leaves its hold.
    d.sweep_exited_share_holders();
    assert!(d.shared_open(id).is_some());
    assert!(exists(&d, "/exited", UNWATCHABLE_OWNER));
    // Its connection dropping while it lives does not end the hold.
    d.unregister_connection(holder);
    assert!(d.shared_open(id).is_some());

    child.kill().expect("kill the holder");
    child.wait().expect("wait for the holder");
    d.sweep_exited_share_holders();
    assert!(
        d.shared_open(id).is_none(),
        "the exited holder's hold ended"
    );
    assert!(
        !exists(&d, "/exited", UNWATCHABLE_OWNER),
        "deleted at its exit"
    );
}

/// A process that cannot be watched ends its holds when its connection
/// drops.
#[test]
fn test_an_unwatched_holder_ends_its_holds_when_its_connection_drops() {
    let mut d = daemon_with_directory("/dropped", UNWATCHABLE_OWNER);
    let owner = 15 | (1 << 62);
    let id = d.share_passed_handle(
        UNWATCHABLE_OWNER,
        share(0, owner, true),
        "/dropped".into(),
        1,
        UNWATCHABLE_CHILD,
        0x54,
    );
    d.unregister_connection(UNWATCHABLE_OWNER);
    assert!(d.shared_open(id).is_some(), "the child still holds it");
    assert!(exists(&d, "/dropped", UNWATCHABLE_OWNER));
    d.unregister_connection(UNWATCHABLE_CHILD);
    assert!(d.shared_open(id).is_none());
    assert!(!exists(&d, "/dropped", UNWATCHABLE_OWNER));
}

// ─── A delete pending reads as one by name ────────────────────────────────
//
// `Local-Sandboxing-on-Windows.md` § 5.8 "A delete pending": on NTFS an
// object whose delete disposition is set stays in its directory until its
// last handle is closed, and every open of it by name — and of a name inside
// it — fails `STATUS_DELETE_PENDING`, in the process that set it and every
// other (issue `2026-10-07-a-delete-pending-workspace-object-reads-as-present`, fixed in `e8fa7e4284`).

use agentharborfs_proto::messages::{Request, Response};

/// The daemon's reply to `request` from `pid` when a delete is pending on
/// what it names: `Some(errno)`.
fn refused(d: &AgentHarborFsDaemon, pid: u32, request: &Request) -> Option<u32> {
    d.delete_pending_reply(pid, request).map(|response| match response {
        Response::Error(e) => e.code.expect("an errno"),
        other => panic!("expected an error, got {other:?}"),
    })
}

/// Every request a program makes by name on `path`, and the ones that are
/// not by name.
fn by_name(path: &str) -> Vec<Request> {
    vec![
        Request::lstat(path.to_string()),
        Request::stat(path.to_string()),
        Request::fd_open(path.to_string(), 0, 0),
        Request::mkdir(path.to_string(), 0o755),
        Request::unlink(path.to_string()),
        Request::rmdir(path.to_string()),
        Request::rename(path.to_string(), "/elsewhere".to_string()),
        Request::rename("/elsewhere".to_string(), path.to_string()),
        Request::link(path.to_string(), "/elsewhere".to_string()),
        Request::dir_open(path.to_string()),
    ]
}

/// A disposition set through the only handle of an open makes its name, and
/// every name inside it, delete-pending to every process — the one that set
/// it and any other — until the last close completes the delete; the
/// requests a handle makes by its path (a listing restarted through it, the
/// close's removal, the directory check of a disposition) are not refused.
#[test]
fn test_a_disposition_makes_the_name_delete_pending_for_every_process() {
    use agentharborfs_proto::DELETE_PENDING_ERRNO;
    let mut d = daemon_with_directory("/pend", UNWATCHABLE_OWNER);
    d.register_process(UNWATCHABLE_CHILD, UNWATCHABLE_OWNER, 0, 0)
        .expect("register");
    let hold = 21 | (1 << 62);
    for request in by_name("/pend") {
        assert_eq!(
            refused(&d, UNWATCHABLE_OWNER, &request),
            None,
            "{request:?}"
        );
    }
    let id = d.share_open(UNWATCHABLE_OWNER, "/pend".into(), 1, hold, true);
    assert_ne!(id, 0);
    for pid in [UNWATCHABLE_OWNER, UNWATCHABLE_CHILD] {
        for path in ["/pend", "/PEND", "/pend/x.txt"] {
            for request in by_name(path) {
                assert_eq!(
                    refused(&d, pid, &request),
                    Some(DELETE_PENDING_ERRNO),
                    "{pid} {request:?}"
                );
            }
        }
        for request in [
            Request::dir_reopen("/pend".to_string()),
            Request::remove("/pend".to_string()),
            Request::rmdir_check("/pend".to_string()),
            Request::lstat("/pending".to_string()),
            Request::lstat("/".to_string()),
        ] {
            assert_eq!(refused(&d, pid, &request), None, "{pid} {request:?}");
        }
    }
    assert!(
        exists(&d, "/pend", UNWATCHABLE_OWNER),
        "listed until the last close"
    );
    assert!(d.release_shared_open(UNWATCHABLE_OWNER, id, hold, None));
    assert!(
        !exists(&d, "/pend", UNWATCHABLE_OWNER),
        "deleted at the last close"
    );
    for request in by_name("/pend") {
        assert_eq!(
            refused(&d, UNWATCHABLE_CHILD, &request),
            None,
            "{request:?}"
        );
    }
}

/// A cancel makes the name an ordinary one again, and nothing is deleted at
/// the close; a delete-on-close open passed on is not delete-pending by
/// name until a disposition is set through it.
#[test]
fn test_a_cancelled_or_delete_on_close_open_is_not_delete_pending_by_name() {
    let mut d = daemon_with_directory("/kept", UNWATCHABLE_OWNER);
    let hold = 23 | (1 << 62);
    let id = d.share_open(UNWATCHABLE_OWNER, "/kept".into(), 1, hold, true);
    assert!(refused(&d, UNWATCHABLE_OWNER, &Request::lstat("/kept".to_string())).is_some());
    assert!(d.set_shared_delete(id, false, false));
    assert_eq!(
        refused(&d, UNWATCHABLE_OWNER, &Request::lstat("/kept".to_string())),
        None
    );
    assert!(!d.release_shared_open(UNWATCHABLE_OWNER, id, hold, None));
    assert!(exists(&d, "/kept", UNWATCHABLE_OWNER));

    let doc = d.share_passed_handle(
        UNWATCHABLE_OWNER,
        share(0, 25 | (1 << 62), true),
        "/kept".into(),
        1,
        UNWATCHABLE_CHILD,
        0x58,
    );
    assert_eq!(
        refused(&d, UNWATCHABLE_OWNER, &Request::lstat("/kept".to_string())),
        None
    );
    assert!(d.set_shared_delete(doc, true, false));
    assert!(refused(&d, UNWATCHABLE_OWNER, &Request::lstat("/kept".to_string())).is_some());
}

/// A process that set a disposition and exits holding the handle — the
/// kernel closes it, no hook runs — completes the delete, as on the host,
/// and the name is free again.
#[test]
fn test_a_process_that_exits_holding_a_disposition_completes_its_delete() {
    let mut d = daemon_with_directory("/gone", UNWATCHABLE_OWNER);
    let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
    let mut child = std::process::Command::new(comspec)
        .args(["/d", "/c", "ping -n 60 127.0.0.1 >nul"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start a holder");
    let holder = child.id();
    // It connected to the daemon to set the disposition.
    d.register_process(holder, UNWATCHABLE_OWNER, 0, 0).expect("register");
    let id = d.share_open(holder, "/gone".into(), 1, 27 | (1 << 62), true);
    d.sweep_exited_share_holders();
    assert!(d.shared_open(id).is_some(), "alive: it still holds it");
    assert!(refused(&d, UNWATCHABLE_OWNER, &Request::lstat("/gone".to_string())).is_some());

    child.kill().expect("kill the holder");
    child.wait().expect("wait for the holder");
    d.sweep_exited_share_holders();
    assert!(d.shared_open(id).is_none());
    assert!(
        !exists(&d, "/gone", UNWATCHABLE_OWNER),
        "deleted at its exit"
    );
    assert_eq!(
        refused(&d, UNWATCHABLE_OWNER, &Request::lstat("/gone".to_string())),
        None
    );
}

/// A Windows rename onto a delete-pending name is judged as the workspace's
/// file system judges it (measured on the host, `rename_probe`'s `DPF`
/// cases). The fixture has no lower layer, so it is judged as NTFS judges
/// it: one that neither replaces nor has POSIX semantics collides (`EEXIST`:
/// `ERROR_ALREADY_EXISTS`, `STATUS_OBJECT_NAME_COLLISION`), every other is
/// `STATUS_DELETE_PENDING`. A rename from it, and a POSIX rename onto it,
/// stay delete-pending
/// (issue `2026-10-07-a-rename-that-may-not-replace-replaces-an-existing-workspace-object`, fixed in `aab5cb9cc3`).
#[test]
fn test_a_windows_rename_onto_a_delete_pending_name_is_judged_as_the_file_system_judges_it() {
    use agentharborfs_proto::DELETE_PENDING_ERRNO;
    use agentharborfs_proto::messages::WindowsRename;
    const EEXIST: u32 = 17;
    let mut d = daemon_with_directory("/pend", UNWATCHABLE_OWNER);
    assert!(!d.core().lock().unwrap().lower_volume_is_refs());
    let registered = d.registered_pid(UNWATCHABLE_OWNER).expect("registered");
    d.core()
        .lock()
        .unwrap()
        .mkdir(&registered, std::path::Path::new("/srcdir"), 0o755)
        .expect("mkdir");
    let hold = 29 | (1 << 62);
    let id = d.share_open(UNWATCHABLE_OWNER, "/pend".into(), 1, hold, true);
    assert_ne!(id, 0);
    let onto = |from: &str, flags: u32| {
        Request::rename_windows(
            from.to_string(),
            "/PEND".to_string(),
            WindowsRename::with_flags(flags),
        )
    };
    let r = WindowsRename::REPLACE_IF_EXISTS;
    let p = WindowsRename::POSIX_SEMANTICS;
    for (request, want) in [
        (onto("/file.txt", 0), EEXIST),
        (onto("/srcdir", 0), EEXIST),
        (onto("/file.txt", p), DELETE_PENDING_ERRNO),
        (onto("/file.txt", r), DELETE_PENDING_ERRNO),
        (onto("/file.txt", r | p), DELETE_PENDING_ERRNO),
        (onto("/srcdir", r | p), DELETE_PENDING_ERRNO),
        (
            Request::rename("/file.txt".to_string(), "/pend".to_string()),
            DELETE_PENDING_ERRNO,
        ),
        (
            Request::rename_windows(
                "/pend".to_string(),
                "/elsewhere".to_string(),
                WindowsRename::default(),
            ),
            DELETE_PENDING_ERRNO,
        ),
    ] {
        assert_eq!(
            refused(&d, UNWATCHABLE_OWNER, &request),
            Some(want),
            "{request:?}"
        );
    }
    assert!(d.release_shared_open(UNWATCHABLE_OWNER, id, hold, None));
}
