// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The handle table answers which files are open under a path: in detail
//! for a daemon-scoped caller (`FsCore::open_file_handles_under`,
//! `FsCore::handles_list_detail_reply`) and as counts for every other caller
//! (`FsCore::count_open_file_handles`, `FsCore::handles_count_reply`), the
//! two replies of the `handles.list` control request
//! (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Operations).
//!
//! The shared filesystem suite checks with it, after each case, that every
//! open of a file the case made was closed. So it must report a handle until
//! its close and not after, under the path it was opened by even once that
//! path is gone, and whether or not the core tracks events (the paths were
//! once recorded only when it did). A count must cover only the branch and
//! path it is asked about, and its reply must name no file, handle or
//! process. No mocks: a real in-memory core.

use super::*;
use agentharborfs_proto::{HandlesCountResponse, HandlesListRequest, Response};
use std::path::{Path, PathBuf};

/// A core that tracks no events (the default, and what the interpose daemon
/// runs), with `/case/a`, `/case/sub/b` and `/casement/c` created and
/// closed.
fn core_with_files() -> (FsCore, PID) {
    let config = FsConfig::default();
    assert!(
        !config.track_events,
        "the paths must be recorded without events"
    );
    let core = FsCore::new(config).expect("core");
    let pid = core.register_process(4242, 1, 501, 20);
    for dir in ["/case", "/case/sub", "/casement"] {
        core.mkdir(&pid, Path::new(dir), 0o755).expect("mkdir");
    }
    for file in ["/case/a", "/case/sub/b", "/casement/c"] {
        let h = core.create(&pid, Path::new(file), &rw()).expect("create");
        core.close(&pid, h).expect("close after create");
    }
    (core, pid)
}

fn rw() -> OpenOptions {
    OpenOptions {
        read: true,
        write: true,
        ..OpenOptions::default()
    }
}

fn ro() -> OpenOptions {
    OpenOptions {
        read: true,
        ..OpenOptions::default()
    }
}

fn paths_under(core: &FsCore, prefix: &str) -> Vec<PathBuf> {
    core.open_file_handles_under(Path::new(prefix))
        .into_iter()
        .map(|h| h.path)
        .collect()
}

#[test]
fn an_open_is_reported_until_its_close() {
    let (core, pid) = core_with_files();
    assert!(
        paths_under(&core, "/").is_empty(),
        "nothing open after the creates"
    );

    let a = core.open(&pid, Path::new("/case/a"), &ro()).expect("open a");
    let b = core.open(&pid, Path::new("/case/sub/b"), &rw()).expect("open b");

    let open = core.open_file_handles_under(Path::new("/case"));
    assert_eq!(
        open,
        vec![
            OpenFileHandleInfo {
                id: a,
                owner: pid.0,
                branch: BranchId::DEFAULT,
                path: PathBuf::from("/case/a"),
                read: true,
                write: false,
            },
            OpenFileHandleInfo {
                id: b,
                owner: pid.0,
                branch: BranchId::DEFAULT,
                path: PathBuf::from("/case/sub/b"),
                read: true,
                write: true,
            },
        ],
        "both opens, in ascending handle id, with their modes and owner"
    );

    core.close(&pid, a).expect("close a");
    assert_eq!(
        paths_under(&core, "/case"),
        vec![PathBuf::from("/case/sub/b")]
    );
    core.close(&pid, b).expect("close b");
    assert!(paths_under(&core, "/case").is_empty());
}

#[test]
fn the_prefix_is_compared_by_component() {
    let (core, pid) = core_with_files();
    let c = core.open(&pid, Path::new("/casement/c"), &ro()).expect("open c");
    let a = core.open(&pid, Path::new("/case/a"), &ro()).expect("open a");

    assert_eq!(paths_under(&core, "/case"), vec![PathBuf::from("/case/a")]);
    assert_eq!(
        paths_under(&core, "/case/a"),
        vec![PathBuf::from("/case/a")]
    );
    assert!(paths_under(&core, "/case/sub").is_empty());
    assert_eq!(
        paths_under(&core, "/").len(),
        2,
        "`/` reports every open file"
    );

    core.close(&pid, a).unwrap();
    core.close(&pid, c).unwrap();
}

#[test]
fn directory_handles_are_not_reported() {
    let (core, pid) = core_with_files();
    let dir = core.opendir(&pid, Path::new("/case")).expect("opendir");
    assert!(paths_under(&core, "/").is_empty());
    core.closedir(&pid, dir).unwrap();
}

/// A file removed while open stays open (POSIX), and its open is reported
/// under the path it was opened by: a removed file whose open was never
/// closed is still found under the directory that held it.
#[test]
fn a_removed_open_file_is_reported_under_its_old_path() {
    let (core, pid) = core_with_files();
    let a = core.open(&pid, Path::new("/case/a"), &rw()).expect("open a");
    core.unlink(&pid, Path::new("/case/a")).expect("unlink while open");
    assert_eq!(paths_under(&core, "/case"), vec![PathBuf::from("/case/a")]);
    core.close(&pid, a).expect("close the removed file");
    assert!(paths_under(&core, "/case").is_empty());
}

#[test]
fn the_detail_reply_echoes_the_prefix_and_lists_the_handles() {
    let (core, pid) = core_with_files();
    let a = core.open(&pid, Path::new("/case/a"), &ro()).expect("open a");
    let reply = core.handles_list_detail_reply(&HandlesListRequest {
        path_prefix: b"/case".to_vec(),
    });
    let Response::HandlesList(reply) = reply else {
        panic!("expected a handles.list detail reply, got {reply:?}");
    };
    assert_eq!(reply.path_prefix, b"/case");
    assert_eq!(reply.total, 1);
    assert_eq!(reply.handles.len(), 1);
    assert_eq!(reply.handles[0].handle, a.0);
    assert_eq!(reply.handles[0].owner, pid.0);
    assert_eq!(reply.handles[0].path, b"/case/a");
    assert!(reply.handles[0].read && !reply.handles[0].write);
    core.close(&pid, a).unwrap();
}

/// Both replies refuse a prefix that is relative, not UTF-8 or longer than
/// `HANDLES_LIST_MAX_PREFIX_BYTES`, with `EINVAL`.
#[test]
fn a_relative_non_utf8_or_overlong_prefix_is_refused() {
    let (core, _pid) = core_with_files();
    let overlong = format!(
        "/{}",
        "p".repeat(agentharborfs_proto::HANDLES_LIST_MAX_PREFIX_BYTES)
    );
    for prefix in [
        b"case".to_vec(),
        Vec::new(),
        vec![b'/', 0xff],
        overlong.into_bytes(),
    ] {
        let request = HandlesListRequest {
            path_prefix: prefix.clone(),
        };
        let replies = [
            core.handles_list_detail_reply(&request),
            core.handles_count_reply(&request, |_| OpenHandleScope::Every),
        ];
        for reply in replies {
            match reply {
                Response::Error(err) => assert_eq!(err.code, Some(22), "{prefix:?}"),
                other => panic!("{prefix:?} must be refused, got {other:?}"),
            }
        }
    }
}

/// A count covers its scope and nothing else: a path in one branch never
/// counts another branch's opens of the same path, and the modes are
/// counted per handle.
#[test]
fn a_count_covers_its_scope_in_its_branch_only() {
    let (core, pid) = core_with_files();
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let other = core.branch_create_from_snapshot(snapshot, None).expect("branch");

    let a = core.open(&pid, Path::new("/case/a"), &ro()).expect("open a");
    let b = core.open(&pid, Path::new("/case/sub/b"), &rw()).expect("open b");
    let a_other = core
        .open_in_branch(other, &pid, Path::new("/case/a"), &rw())
        .expect("open a in the other branch");
    let c_other = core
        .open_in_branch(other, &pid, Path::new("/casement/c"), &ro())
        .expect("open c in the other branch");
    let count = |scope: OpenHandleScope| core.count_open_file_handles(&scope);
    let counts = |total, read, write| OpenFileHandleCounts { total, read, write };

    assert_eq!(
        count(OpenHandleScope::Under(BranchId::DEFAULT, "/case".into())),
        counts(2, 2, 1)
    );
    assert_eq!(
        count(OpenHandleScope::Under(other, "/case".into())),
        counts(1, 1, 1)
    );
    assert_eq!(
        count(OpenHandleScope::Under(other, "/case/sub".into())),
        counts(0, 0, 0)
    );
    assert_eq!(
        count(OpenHandleScope::Under(BranchId::DEFAULT, "/cas".into())),
        counts(0, 0, 0),
        "compared by component"
    );
    assert_eq!(count(OpenHandleScope::Branch(other)), counts(2, 2, 1));
    assert_eq!(count(OpenHandleScope::Every), counts(4, 4, 2));
    assert_eq!(count(OpenHandleScope::Nothing), counts(0, 0, 0));

    let dir = core.opendir(&pid, Path::new("/case")).expect("opendir");
    assert_eq!(
        count(OpenHandleScope::Every).total,
        4,
        "a directory handle does not count"
    );
    core.closedir(&pid, dir).unwrap();

    for (handle, what) in [
        (a, "a"),
        (b, "b"),
        (a_other, "a other"),
        (c_other, "c other"),
    ] {
        core.close(&pid, handle).unwrap_or_else(|e| panic!("close {what}: {e:?}"));
    }
    assert_eq!(count(OpenHandleScope::Every), counts(0, 0, 0));
}

/// The count reply echoes the prefix, gives the counts of the scope the
/// server resolved it to, and nothing else: it has no field that could name
/// a file, a handle or a process (the destructuring below lists every
/// field, so a field added to the reply fails to compile here until it is
/// reviewed against that rule). The FFI's test of the control path checks
/// the encoded bytes.
#[test]
fn the_count_reply_carries_counts_only() {
    let (core, pid) = core_with_files();
    let a = core.open(&pid, Path::new("/case/a"), &rw()).expect("open a");
    let mut resolved = None;
    let reply = core.handles_count_reply(
        &HandlesListRequest {
            path_prefix: b"/case".to_vec(),
        },
        |prefix| {
            resolved = Some(prefix.to_string());
            OpenHandleScope::Under(BranchId::DEFAULT, PathBuf::from(prefix))
        },
    );
    assert_eq!(
        resolved.as_deref(),
        Some("/case"),
        "the server resolves the prefix"
    );
    let Response::HandlesCount(HandlesCountResponse {
        path_prefix,
        total,
        read,
        write,
    }) = reply
    else {
        panic!("expected a handles.list count reply, got {reply:?}");
    };
    assert_eq!(path_prefix, b"/case");
    assert_eq!((total, read, write), (1, 1, 1));
    core.close(&pid, a).unwrap();
}
