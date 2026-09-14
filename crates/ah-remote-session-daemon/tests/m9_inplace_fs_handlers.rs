// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! @tag ah-remote-session-daemon ssh-remote-sessions m9 inplace layer1
//! @spec specs/Public/SSH-Remote-Sessions.md
//!
//! Layer-1 unit tests for the **in-place** server backend (SSH-Remote-Sessions
//! milestone M9, §1.1). These drive the handle-based `FsRequest::{Open,Create,
//! Read,Write,Close,GetAttr,Mkdir,Unlink,ReadDir,Truncate}` handlers DIRECTLY
//! against a real tempdir via [`handle_inplace_fs_request`] — no overlay, no
//! `FsCore`, no Unix socket, no network. They pin the in-place daemon-side
//! semantics: real bytes land on the real disk, the handle table maps to real
//! `std::fs::File`s, and POSIX errno is propagated faithfully.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::PathBuf;
use std::sync::Arc;

use agentharborfs_proto::messages::{FsRequest, FsResponse};
use ah_remote_session_daemon::inplace::{InPlaceConfig, InPlaceHandles, handle_inplace_fs_request};

fn config(workdir: &std::path::Path) -> Arc<InPlaceConfig> {
    Arc::new(InPlaceConfig {
        workdir: workdir.canonicalize().unwrap(),
        confine: true,
    })
}

fn err_code(resp: &FsResponse) -> Option<u32> {
    match resp {
        FsResponse::Error(e) => e.code,
        other => panic!("expected Error, got {other:?}"),
    }
}

/// Drive the full verb set against a real tempdir and assert bytes + errno.
#[test]
fn inplace_fs_handlers_unit_against_tmpdir() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let mut handles = InPlaceHandles::new();

    // --- Create returns an opaque handle (not an OS fd) ---
    let handle = match handle_inplace_fs_request(
        &cfg,
        FsRequest::create("/hello.txt".to_string(), true, true),
        &mut handles,
    ) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("create: expected Handle, got {other:?}"),
    };
    assert_eq!(handles.len(), 1, "create records a live handle");

    // --- Write at offset 0 ---
    let payload = b"remote bytes \x00\x01\x02 end".to_vec();
    let written = match handle_inplace_fs_request(
        &cfg,
        FsRequest::write(handle, 0, payload.clone()),
        &mut handles,
    ) {
        FsResponse::Written(w) => w.len,
        other => panic!("write: expected Written, got {other:?}"),
    };
    assert_eq!(written, payload.len(), "short write");

    // --- The bytes really landed on the real disk (independent probe) ---
    let on_disk = std::fs::read(tmp.path().join("hello.txt")).unwrap();
    assert_eq!(on_disk, payload, "in-place write must hit the real disk");

    // --- Positional read (pread) at an offset returns the exact slice ---
    let data = match handle_inplace_fs_request(&cfg, FsRequest::read(handle, 6, 7), &mut handles) {
        FsResponse::Data(d) => d.data,
        other => panic!("read: expected Data, got {other:?}"),
    };
    assert_eq!(&data, &payload[6..13], "offset read mismatch");

    // --- A positional read past EOF returns a short (empty) buffer, not an error ---
    let tail = match handle_inplace_fs_request(
        &cfg,
        FsRequest::read(handle, payload.len() as u64, 16),
        &mut handles,
    ) {
        FsResponse::Data(d) => d.data,
        other => panic!("read past EOF: expected Data, got {other:?}"),
    };
    assert!(tail.is_empty(), "read past EOF should be empty");

    // --- GetAttr reports the post-write length, not a dir ---
    match handle_inplace_fs_request(
        &cfg,
        FsRequest::getattr("/hello.txt".to_string()),
        &mut handles,
    ) {
        FsResponse::Attrs(a) => {
            assert_eq!(a.len, payload.len() as u64);
            assert!(!a.is_dir);
            assert!(!a.is_symlink);
        }
        other => panic!("getattr: expected Attrs, got {other:?}"),
    }

    // --- Truncate the handle to a shorter length and confirm on disk ---
    match handle_inplace_fs_request(&cfg, FsRequest::truncate(handle, 5), &mut handles) {
        FsResponse::Ok(_) => {}
        other => panic!("truncate: expected Ok, got {other:?}"),
    }
    let after_trunc = std::fs::read(tmp.path().join("hello.txt")).unwrap();
    assert_eq!(
        after_trunc,
        &payload[..5],
        "ftruncate must shorten the real file"
    );

    // --- Close drops the handle from the live table ---
    match handle_inplace_fs_request(&cfg, FsRequest::close(handle), &mut handles) {
        FsResponse::Ok(_) => {}
        other => panic!("close: expected Ok, got {other:?}"),
    }
    assert_eq!(handles.len(), 0, "close drops the handle");

    // --- Read/Write/Truncate on a stale handle now return EBADF ---
    let bad = handle_inplace_fs_request(&cfg, FsRequest::read(handle, 0, 4), &mut handles);
    assert_eq!(
        err_code(&bad),
        Some(libc::EBADF as u32),
        "stale read → EBADF"
    );
    let bad_w = handle_inplace_fs_request(
        &cfg,
        FsRequest::write(handle, 0, b"x".to_vec()),
        &mut handles,
    );
    assert_eq!(
        err_code(&bad_w),
        Some(libc::EBADF as u32),
        "stale write → EBADF"
    );

    // --- Mkdir + Create under it + ReadDir enumerate the child ---
    match handle_inplace_fs_request(&cfg, FsRequest::mkdir("/sub".to_string()), &mut handles) {
        FsResponse::Ok(_) => {}
        other => panic!("mkdir: expected Ok, got {other:?}"),
    }
    assert!(tmp.path().join("sub").is_dir(), "mkdir creates a real dir");

    let child = match handle_inplace_fs_request(
        &cfg,
        FsRequest::create("/sub/child.txt".to_string(), true, true),
        &mut handles,
    ) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("create child: expected Handle, got {other:?}"),
    };
    let _ = handle_inplace_fs_request(&cfg, FsRequest::close(child), &mut handles);

    match handle_inplace_fs_request(&cfg, FsRequest::readdir("/sub".to_string()), &mut handles) {
        FsResponse::Entries(e) => {
            let names: Vec<String> = e
                .entries
                .iter()
                .map(|d| String::from_utf8_lossy(&d.name).into_owned())
                .collect();
            assert!(
                names.contains(&"child.txt".to_string()),
                "readdir should enumerate the child: {names:?}"
            );
        }
        other => panic!("readdir: expected Entries, got {other:?}"),
    }

    // --- Unlink removes the file; a subsequent GetAttr returns ENOENT ---
    match handle_inplace_fs_request(
        &cfg,
        FsRequest::unlink("/sub/child.txt".to_string()),
        &mut handles,
    ) {
        FsResponse::Ok(_) => {}
        other => panic!("unlink: expected Ok, got {other:?}"),
    }
    assert!(
        !tmp.path().join("sub/child.txt").exists(),
        "unlink removes the file"
    );
    let gone = handle_inplace_fs_request(
        &cfg,
        FsRequest::getattr("/sub/child.txt".to_string()),
        &mut handles,
    );
    assert_eq!(
        err_code(&gone),
        Some(libc::ENOENT as u32),
        "getattr of a removed path → ENOENT"
    );

    // --- Open of a missing path returns ENOENT ---
    let missing = handle_inplace_fs_request(
        &cfg,
        FsRequest::open("/nope.txt".to_string(), true, false, false),
        &mut handles,
    );
    assert_eq!(
        err_code(&missing),
        Some(libc::ENOENT as u32),
        "open missing → ENOENT"
    );
}

/// O_TRUNC on open of an existing file zeroes it (matches `open(O_WRONLY|O_TRUNC)`).
#[test]
fn inplace_open_truncate_zeroes_existing() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let mut handles = InPlaceHandles::new();

    std::fs::write(tmp.path().join("f.txt"), b"0123456789").unwrap();

    let h = match handle_inplace_fs_request(
        &cfg,
        FsRequest::open("/f.txt".to_string(), false, true, true),
        &mut handles,
    ) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("open trunc: expected Handle, got {other:?}"),
    };
    // After O_TRUNC the file is empty; a fresh write at 0 is the only content.
    match handle_inplace_fs_request(&cfg, FsRequest::write(h, 0, b"abc".to_vec()), &mut handles) {
        FsResponse::Written(_) => {}
        other => panic!("write: expected Written, got {other:?}"),
    }
    let _ = handle_inplace_fs_request(&cfg, FsRequest::close(h), &mut handles);
    assert_eq!(
        std::fs::read(tmp.path().join("f.txt")).unwrap(),
        b"abc",
        "O_TRUNC must have zeroed the file before the write"
    );
}

/// A forwarded `FsRequest` path escaping `--workdir` is rejected with EACCES,
/// and nothing is created/read outside the root.
#[test]
fn inplace_path_confinement_rejects_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("work");
    std::fs::create_dir(&workdir).unwrap();
    // A secret file OUTSIDE the workdir (a sibling under the same tmp root).
    let secret = tmp.path().join("secret.txt");
    std::fs::write(&secret, b"top secret").unwrap();

    let cfg = config(&workdir);
    let mut handles = InPlaceHandles::new();

    // `..` climb-out to the sibling secret is rejected with EACCES.
    let resp = handle_inplace_fs_request(
        &cfg,
        FsRequest::open("/../secret.txt".to_string(), true, false, false),
        &mut handles,
    );
    assert_eq!(
        err_code(&resp),
        Some(libc::EACCES as u32),
        "a `..` escape must be rejected with EACCES, not silently served"
    );
    assert_eq!(handles.len(), 0, "no handle opened on a rejected escape");

    // A GetAttr escape is likewise rejected (and does not leak the secret len).
    let attr = handle_inplace_fs_request(
        &cfg,
        FsRequest::getattr("/../secret.txt".to_string()),
        &mut handles,
    );
    assert_eq!(
        err_code(&attr),
        Some(libc::EACCES as u32),
        "getattr escape rejected"
    );

    // A symlink planted inside the workdir that points outside is also rejected.
    std::os::unix::fs::symlink(tmp.path(), workdir.join("escape")).unwrap();
    let via_symlink = handle_inplace_fs_request(
        &cfg,
        FsRequest::open("/escape/secret.txt".to_string(), true, false, false),
        &mut handles,
    );
    assert_eq!(
        err_code(&via_symlink),
        Some(libc::EACCES as u32),
        "a symlink escape must be rejected with EACCES"
    );

    // Sanity: a legitimate in-workdir path still works.
    let _ = PathBuf::from("/ok.txt");
    let ok = handle_inplace_fs_request(
        &cfg,
        FsRequest::create("/ok.txt".to_string(), true, true),
        &mut handles,
    );
    assert!(
        matches!(ok, FsResponse::Handle(_)),
        "in-workdir create still works"
    );
    assert!(workdir.join("ok.txt").exists());
}
