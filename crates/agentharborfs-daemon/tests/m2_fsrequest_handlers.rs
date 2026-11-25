// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! @tag fd-less-fs @tag remote-sessions @tag layer1
//! @spec specs/SSH-Remote-Sessions.md
//!
//! Layer-1 unit test for the FD-less filesystem forwarding path
//! (SSH-Remote-Sessions milestone M2, §4.4 / §5).
//!
//! Drives the handle-based `FsRequest::{Open,Create,Close,Read,Write,
//! GetAttr,Mkdir,Unlink,ReadDir}` handlers DIRECTLY against an in-memory
//! `FsCore` via [`agentharborfs_daemon::handle_fs_request`] — no interpose shim,
//! no Unix socket, no network. This pins the daemon-side semantics of the
//! remote protocol independently of the wire transport:
//!
//!   * `Create` returns an opaque handle id (NOT an OS fd);
//!   * `Write` then `Read` at an offset round-trips the exact bytes;
//!   * `GetAttr` reports the post-write length;
//!   * `Mkdir` + `Create` under it + `ReadDir` enumerate the child;
//!   * `Unlink` removes a file so a subsequent `GetAttr` returns ENOENT;
//!   * `Open` of a missing path and `Read`/`Write` on a bad handle return
//!     the correct POSIX errno via `FsResponse::Error`.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use agentharborfs_daemon::{AgentHarborFsDaemon, ConnectionOptions};
use agentharborfs_daemon::{handle_client_connection_with_options, handle_fs_request};
use agentharborfs_proto::Response;
use agentharborfs_proto::messages::{FsRequest, FsResponse};

/// Build an in-memory daemon rooted at a fresh temp lower_dir and register
/// the calling pid with the current uid/gid so permission checks pass.
fn build_daemon(lower: &std::path::Path) -> (Arc<Mutex<AgentHarborFsDaemon>>, u32) {
    let mut daemon = AgentHarborFsDaemon::new_with_overlay(Some(lower.to_path_buf()), None, None)
        .expect("daemon");
    let pid = std::process::id();
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    daemon.register_process(pid, 0, uid, gid).expect("register");
    (Arc::new(Mutex::new(daemon)), pid)
}

/// Unwrap a `Response::Fs(FsResponse)` or panic with the wrong variant.
fn fs(resp: Response) -> FsResponse {
    match resp {
        Response::Fs(inner) => inner,
        other => panic!("expected Response::Fs, got {:?}", other),
    }
}

#[test]
fn remote_socket_handshake_accepts_first_fsrequest() {
    let tmp = tempfile::tempdir().unwrap();
    let lower = tmp.path().join("lower");
    std::fs::create_dir(&lower).unwrap();
    let socket_path = tmp.path().join("agentharborfs.sock");

    let daemon =
        AgentHarborFsDaemon::new_with_overlay(Some(lower.clone()), None, None).expect("daemon");
    let daemon = Arc::new(Mutex::new(daemon));
    let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
    let server_daemon = Arc::clone(&daemon);
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept remote client");
        handle_client_connection_with_options(
            stream,
            server_daemon,
            ConnectionOptions {
                remote_mode: true,
                ..Default::default()
            },
        );
    });

    let config = ClientConfig::builder("remote-socket-test", env!("CARGO_PKG_VERSION"))
        .feature("remote")
        .read_timeout(Duration::from_secs(5))
        .write_timeout(Duration::from_secs(5))
        .build()
        .expect("client config");
    let mut client =
        AgentHarborFsClient::connect(&socket_path, &config).expect("connect remote client");
    assert_eq!(
        std::str::from_utf8(client.handshake_ack()).unwrap(),
        "OK remote fdless command-exec\n"
    );

    let file_path = lower.join("socket.txt").to_string_lossy().to_string();
    let stat_response = client
        .send_request(agentharborfs_proto::Request::stat(file_path.clone()))
        .expect("send stat before first FsRequest");
    match stat_response {
        Response::Stat(_) | Response::Error(_) => {}
        other => panic!("expected Stat/Error response before FsRequest, got {other:?}"),
    }

    let response = client
        .send_request(agentharborfs_proto::Request::fs(FsRequest::create(
            file_path, true, true,
        )))
        .expect("send first FsRequest after remote handshake");
    match fs(response) {
        FsResponse::Handle(handle) => assert_ne!(handle.handle, 0),
        other => panic!("expected Handle response, got {other:?}"),
    }

    drop(client);
    server.join().expect("server thread");
}

#[test]
fn fsrequest_handlers_unit_against_fscore() {
    let tmp = tempfile::tempdir().unwrap();
    let lower = tmp.path();
    let (daemon, pid) = build_daemon(lower);
    let mut handles: HashSet<u64> = HashSet::new();

    let file_path = lower.join("hello.txt").to_string_lossy().to_string();

    // --- Create returns an opaque handle id (not an fd) ---
    let handle = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::create(file_path.clone(), true, true),
        &mut handles,
    )) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("create: expected Handle, got {:?}", other),
    };
    assert!(
        handles.contains(&handle),
        "create handle id must be recorded as live for disconnect cleanup"
    );

    // --- Write at offset 0 ---
    let payload = b"remote bytes \x00\x01\x02 end".to_vec();
    let written = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::write(handle, 0, payload.clone()),
        &mut handles,
    )) {
        FsResponse::Written(w) => w.len,
        other => panic!("write: expected Written, got {:?}", other),
    };
    assert_eq!(written, payload.len(), "short write");

    // --- Read it back at an offset ---
    let data = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::read(handle, 6, 7),
        &mut handles,
    )) {
        FsResponse::Data(d) => d.data,
        other => panic!("read: expected Data, got {:?}", other),
    };
    assert_eq!(&data, &payload[6..13], "offset read mismatch");

    // --- GetAttr reports the post-write length ---
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::getattr(file_path.clone()),
        &mut handles,
    )) {
        FsResponse::Attrs(a) => {
            assert_eq!(a.len, payload.len() as u64);
            assert!(!a.is_dir);
        }
        other => panic!("getattr: expected Attrs, got {:?}", other),
    }

    // --- Close drops the handle from the live set ---
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::close(handle),
        &mut handles,
    )) {
        FsResponse::Ok(_) => {}
        other => panic!("close: expected Ok, got {:?}", other),
    }
    assert!(
        !handles.contains(&handle),
        "close must drop the live handle"
    );

    // --- Mkdir + Create under it + ReadDir enumerates the child ---
    let dir_path = lower.join("sub").to_string_lossy().to_string();
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::mkdir(dir_path.clone()),
        &mut handles,
    )) {
        FsResponse::Ok(_) => {}
        other => panic!("mkdir: expected Ok, got {:?}", other),
    }
    let child = lower.join("sub").join("c.txt").to_string_lossy().to_string();
    let ch = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::create(child, true, true),
        &mut handles,
    )) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("create child: expected Handle, got {:?}", other),
    };
    let _ = fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::close(ch),
        &mut handles,
    ));
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::readdir(dir_path),
        &mut handles,
    )) {
        FsResponse::Entries(e) => {
            assert!(
                e.entries.iter().any(|x| x.name == b"c.txt"),
                "readdir should list the created child, got {:?}",
                e.entries
            );
        }
        other => panic!("readdir: expected Entries, got {:?}", other),
    }

    // --- Unlink removes the file; subsequent GetAttr returns ENOENT ---
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::unlink(file_path.clone()),
        &mut handles,
    )) {
        FsResponse::Ok(_) => {}
        other => panic!("unlink: expected Ok, got {:?}", other),
    }
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::getattr(file_path),
        &mut handles,
    )) {
        FsResponse::Error(err) => {
            assert_eq!(err.code, Some(libc::ENOENT as u32), "unlinked file errno");
        }
        other => panic!("getattr after unlink: expected Error, got {:?}", other),
    }
}

/// Layer-1 unit for the O_TRUNC-on-open path (SSH-Remote-Sessions M2, Gap A)
/// and the truncate-by-handle verb (Gap B): both must zero the backing
/// content via `FsCore` on the FD-less path, so a shorter rewrite leaves no
/// stale tail bytes.
#[test]
fn fsrequest_open_truncate_and_truncate_by_handle_unit() {
    let tmp = tempfile::tempdir().unwrap();
    let lower = tmp.path();
    let (daemon, pid) = build_daemon(lower);
    let mut handles: HashSet<u64> = HashSet::new();

    let file_path = lower.join("trunc.txt").to_string_lossy().to_string();

    // Create a file with a long payload.
    let h0 = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::create(file_path.clone(), true, true),
        &mut handles,
    )) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("create: expected Handle, got {:?}", other),
    };
    let long = b"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_vec(); // 32 bytes
    let _ = fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::write(h0, 0, long.clone()),
        &mut handles,
    ));
    let _ = fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::close(h0),
        &mut handles,
    ));

    // --- Gap A: Open with truncate=true must zero the content ---
    let h1 = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::open(file_path.clone(), true, true, true),
        &mut handles,
    )) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("open trunc: expected Handle, got {:?}", other),
    };
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::getattr(file_path.clone()),
        &mut handles,
    )) {
        FsResponse::Attrs(a) => assert_eq!(a.len, 0, "O_TRUNC open must zero the file"),
        other => panic!("getattr after trunc-open: expected Attrs, got {:?}", other),
    }

    // Write a shorter payload, then verify no stale tail remains.
    let short = b"short".to_vec();
    let _ = fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::write(h1, 0, short.clone()),
        &mut handles,
    ));
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::getattr(file_path.clone()),
        &mut handles,
    )) {
        FsResponse::Attrs(a) => {
            assert_eq!(a.len, short.len() as u64, "no stale tail after rewrite")
        }
        other => panic!("getattr after short write: expected Attrs, got {:?}", other),
    }
    let data = match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::read(h1, 0, 64),
        &mut handles,
    )) {
        FsResponse::Data(d) => d.data,
        other => panic!("read: expected Data, got {:?}", other),
    };
    assert_eq!(data, short, "content must equal the short rewrite, no tail");

    // --- Gap B: truncate-by-handle grows/shrinks the open handle ---
    // Grow back to 10, then verify length and zero-fill.
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::truncate(h1, 10),
        &mut handles,
    )) {
        FsResponse::Ok(_) => {}
        other => panic!("truncate-by-handle grow: expected Ok, got {:?}", other),
    }
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::getattr(file_path.clone()),
        &mut handles,
    )) {
        FsResponse::Attrs(a) => assert_eq!(a.len, 10, "ftruncate(handle, 10) must set length"),
        other => panic!("getattr after grow: expected Attrs, got {:?}", other),
    }
    // Shrink to 2.
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::truncate(h1, 2),
        &mut handles,
    )) {
        FsResponse::Ok(_) => {}
        other => panic!("truncate-by-handle shrink: expected Ok, got {:?}", other),
    }
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::getattr(file_path.clone()),
        &mut handles,
    )) {
        FsResponse::Attrs(a) => assert_eq!(a.len, 2, "ftruncate(handle, 2) must shrink"),
        other => panic!("getattr after shrink: expected Attrs, got {:?}", other),
    }

    let _ = fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::close(h1),
        &mut handles,
    ));

    // truncate-by-handle on a bad handle must carry an errno.
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::truncate(123_456_789, 0),
        &mut handles,
    )) {
        FsResponse::Error(err) => {
            let code = err.code.expect("bad-handle truncate must carry an errno");
            assert!(
                code == libc::EBADF as u32 || code == libc::EINVAL as u32,
                "bad-handle truncate errno should be EBADF/EINVAL, got {}",
                code
            );
        }
        other => panic!("truncate bad handle: expected Error, got {:?}", other),
    }
}

#[test]
fn fsrequest_errno_propagation_unit() {
    let tmp = tempfile::tempdir().unwrap();
    let lower = tmp.path();
    let (daemon, pid) = build_daemon(lower);
    let mut handles: HashSet<u64> = HashSet::new();

    // Open of a missing path -> ENOENT.
    let missing = lower.join("nope.txt").to_string_lossy().to_string();
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::open(missing, true, false, false),
        &mut handles,
    )) {
        FsResponse::Error(err) => {
            assert_eq!(err.code, Some(libc::ENOENT as u32), "missing-open errno");
        }
        other => panic!("open missing: expected Error, got {:?}", other),
    }

    // Read on a never-allocated handle -> EBADF/EINVAL family (bad handle).
    match fs(handle_fs_request(
        &daemon,
        pid,
        FsRequest::read(987_654_321, 0, 16),
        &mut handles,
    )) {
        FsResponse::Error(err) => {
            let code = err.code.expect("bad-handle read must carry an errno");
            assert!(
                code == libc::EBADF as u32 || code == libc::EINVAL as u32,
                "bad-handle read errno should be EBADF/EINVAL, got {}",
                code
            );
        }
        other => panic!("read bad handle: expected Error, got {:?}", other),
    }
}
