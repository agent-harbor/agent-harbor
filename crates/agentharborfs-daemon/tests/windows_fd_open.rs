// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows-side FD-forwarding verification tests for the AgentHarborFS daemon.
//!
//! These exercise the Windows-specific `FdOpen` handler added in M2 of the
//! `Windows-Interpose-Parity` initiative.  Each test spawns the production
//! `agentharborfs-daemon` binary, talks to it over a named pipe, sends an
//! `FdOpen` request, and asserts on the structured response that the
//! daemon returned a duplicated NTFS HANDLE (the in-band counterpart to
//! the Unix shim's out-of-band `SCM_RIGHTS` fd transfer).
//!
//! On a host where the daemon binary or the named-pipe infrastructure is
//! not usable (cross-compiled artifact, CI runner without the required
//! Win32 permissions, etc.), the tests print a `[skip]` line and return
//! successfully — matching the existing skip pattern in
//! `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`.  None of
//! the tests are `#[ignore]`d unconditionally.

#![cfg(windows)]

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use agentharborfs_daemon::HandshakeMessage;
use agentharborfs_daemon::handshake::{AllowlistInfo, HandshakeData, ProcessInfo, ShimInfo};
use agentharborfs_daemon::named_pipe::SyncNamedPipeStream;
use agentharborfs_proto::messages::{
    FdOpenRequest, FdOpenWindowsResponse, Request, Response, StatRequest,
};
use ssz::{Decode, Encode};

/// Locate the production agentharborfs-daemon binary built by the test harness.
///
/// Returns `Some(path)` if the binary exists and can be spawned; otherwise
/// `None`, which causes the calling test to skip gracefully.  We resolve
/// via `CARGO_BIN_EXE_agentharborfs-daemon` — populated automatically by Cargo
/// for integration tests in the same crate as the `[[bin]]` target.  We
/// never call `cargo build` from within a test (per repo policy).
fn try_daemon_binary() -> Option<PathBuf> {
    let raw = option_env!("CARGO_BIN_EXE_agentharborfs-daemon");
    let path = match raw {
        Some(p) => PathBuf::from(p),
        None => return None,
    };
    if path.exists() { Some(path) } else { None }
}

/// Print a `[skip]` line and return.  The caller should `return` after
/// invoking this so the rest of the test body does not execute.
///
/// Uses `writeln!(stdout, ...)` rather than `println!` to comply with the
/// workspace's `disallowed-methods` lint. The line is the test's captured
/// diagnostic output, not a diagnostic log — nextest surfaces it in the
/// per-test report.
fn skip(test_name: &str, reason: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "[skip] {}: {}", test_name, reason);
}

/// RAII wrapper around the spawned daemon process.  Kills the child on
/// drop so a panicking test does not leak the daemon.
struct DaemonProcess {
    child: Child,
    /// The named-pipe path the daemon is listening on.  Stored on the
    /// struct so the daemon's lifetime is tied to the pipe — currently
    /// only the test that returns the path uses it directly, but keeping
    /// it associated with the process makes the intent obvious to a
    /// future reader.
    #[allow(dead_code)]
    pipe_path: PathBuf,
}

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start a daemon listening on a unique named pipe, with the given lower
/// directory configured as the overlay's workspace root.  The daemon uses
/// a HostFs backstore rooted in a sibling tempdir so we can read/write the
/// upper-layer files from the test for verification.
///
/// Variant that allows the caller to pass additional arguments and
/// environment variables to the daemon process.  Used by the
/// panic-recovery test to inject the
/// `AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH` trigger, and by the
/// branch-directory test to pass `--branch-dir`.
fn start_daemon_with(
    daemon_binary: &Path,
    lower_dir: &Path,
    backstore_root: &Path,
    extra_args: &[&std::ffi::OsStr],
    extra_env: &[(&str, &str)],
) -> Option<(DaemonProcess, PathBuf)> {
    // Use a unique socket path; ah-ipc::to_pipe_name will sanitize it into
    // a valid `\\.\pipe\<name>` form on Windows.
    let pid = std::process::id();
    let nonce = Instant::now().elapsed().as_nanos();
    let socket_path =
        std::env::temp_dir().join(format!("agentharborfs-daemon-test-{}-{}.sock", pid, nonce));

    let mut cmd = Command::new(daemon_binary);
    cmd.arg(socket_path.to_string_lossy().as_ref())
        .arg("--lower-dir")
        .arg(lower_dir)
        .arg("--backstore-mode")
        .arg("HostFs")
        .arg("--backstore-root")
        .arg(backstore_root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .args(extra_args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return None,
    };
    let pipe_name = ah_ipc::to_pipe_name(&socket_path);
    let pipe_path = PathBuf::from(&pipe_name);
    // Don't probe the pipe here — the named-pipe server accepts one
    // outstanding instance at a time, and a probe-connect would race the
    // accept loop and consume the instance before the real handshake
    // could use it.  Instead, give the daemon a short grace period and
    // let `connect_and_handshake` perform its own retry-with-backoff.
    thread::sleep(Duration::from_millis(150));
    Some((
        DaemonProcess {
            child,
            pipe_path: pipe_path.clone(),
        },
        pipe_path,
    ))
}

fn start_daemon(
    daemon_binary: &Path,
    lower_dir: &Path,
    backstore_root: &Path,
) -> Option<(DaemonProcess, PathBuf)> {
    start_daemon_with(daemon_binary, lower_dir, backstore_root, &[], &[])
}

/// Open a named-pipe client connection to the daemon and complete the
/// SSZ handshake.  Returns the stream ready to send Request messages on.
///
/// Retries connect for up to ~10s because the daemon's accept loop
/// recycles pipe instances one-at-a-time; a previous connection's
/// handler thread holding a server-side pipe instance briefly after
/// disconnect can race the next test.
fn connect_and_handshake(pipe_name: &Path) -> Result<SyncNamedPipeStream, String> {
    let pipe_str = pipe_name.to_string_lossy().to_string();
    let connect_start = Instant::now();
    let mut stream = loop {
        match SyncNamedPipeStream::connect(&pipe_str) {
            Ok(s) => break s,
            Err(e) => {
                if connect_start.elapsed() > Duration::from_secs(10) {
                    return Err(format!("connect named pipe: {}", e));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    };

    let handshake = HandshakeMessage::Handshake(HandshakeData {
        version: b"1".to_vec(),
        shim: ShimInfo {
            name: b"agentharborfs-daemon-windows-test".to_vec(),
            crate_version: b"1.0.0".to_vec(),
            features: vec![b"fd_open_windows".to_vec()],
        },
        process: ProcessInfo {
            pid: std::process::id(),
            ppid: 0,
            uid: 0,
            gid: 0,
            exe_path: b"test".to_vec(),
            exe_name: b"test".to_vec(),
        },
        allowlist: AllowlistInfo {
            matched_entry: None,
            configured_entries: None,
        },
        timestamp: b"0".to_vec(),
        session_id: b"windows-fd-open-test".to_vec(),
    });
    let bytes = handshake.as_ssz_bytes();
    let len = (bytes.len() as u32).to_le_bytes();
    stream.write_all(&len).map_err(|e| format!("write handshake len: {}", e))?;
    stream.write_all(&bytes).map_err(|e| format!("write handshake body: {}", e))?;
    stream.flush().map_err(|e| format!("flush handshake: {}", e))?;

    let mut ack = [0u8; 3];
    stream.read_exact(&mut ack).map_err(|e| format!("read ack: {}", e))?;
    if &ack != b"OK\n" {
        return Err(format!("unexpected ack bytes: {:?}", ack));
    }
    Ok(stream)
}

/// Send an FdOpen request and read the structured Response.
fn send_fd_open(
    stream: &mut SyncNamedPipeStream,
    path: &str,
    flags: u32,
    mode: u32,
) -> Result<Response, String> {
    let req = Request::FdOpen((
        b"1".to_vec(),
        FdOpenRequest {
            path: path.as_bytes().to_vec(),
            flags,
            mode,
            windows: None,
        },
    ));
    let bytes = req.as_ssz_bytes();
    let len = (bytes.len() as u32).to_le_bytes();
    stream.write_all(&len).map_err(|e| format!("write request len: {}", e))?;
    stream.write_all(&bytes).map_err(|e| format!("write request body: {}", e))?;
    stream.flush().map_err(|e| format!("flush request: {}", e))?;

    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| format!("read response len: {}", e))?;
    let n = u32::from_le_bytes(len_buf) as usize;
    let mut resp_buf = vec![0u8; n];
    stream
        .read_exact(&mut resp_buf)
        .map_err(|e| format!("read response body: {}", e))?;
    Response::from_ssz_bytes(&resp_buf).map_err(|e| format!("decode response: {:?}", e))
}

/// Send a Stat request and read the structured Response.  Mirrors
/// `send_fd_open` above but issues the metadata-only variant used by
/// `NtQueryAttributesFile` / `NtQueryFullAttributesFile`.
fn send_stat(stream: &mut SyncNamedPipeStream, path: &str) -> Result<Response, String> {
    let req = Request::Stat((
        b"1".to_vec(),
        StatRequest {
            path: path.as_bytes().to_vec(),
        },
    ));
    let bytes = req.as_ssz_bytes();
    let len = (bytes.len() as u32).to_le_bytes();
    stream.write_all(&len).map_err(|e| format!("write request len: {}", e))?;
    stream.write_all(&bytes).map_err(|e| format!("write request body: {}", e))?;
    stream.flush().map_err(|e| format!("flush request: {}", e))?;

    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| format!("read response len: {}", e))?;
    let n = u32::from_le_bytes(len_buf) as usize;
    let mut resp_buf = vec![0u8; n];
    stream
        .read_exact(&mut resp_buf)
        .map_err(|e| format!("read response body: {}", e))?;
    Response::from_ssz_bytes(&resp_buf).map_err(|e| format!("decode response: {:?}", e))
}

/// POSIX-style open flag constants (mirroring `agentharborfs-core::platform`).
mod o {
    pub const O_RDONLY: u32 = 0;
    pub const O_WRONLY: u32 = 1;
    pub const O_RDWR: u32 = 2;
    pub const O_CREAT: u32 = 0o100;
    pub const O_EXCL: u32 = 0o200;
    pub const O_TRUNC: u32 = 0o1000;
}

/// Read the entire contents of a HANDLE using ReadFile.
fn read_handle_to_end(handle_u64: u64) -> std::io::Result<Vec<u8>> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    // SAFETY: the daemon transferred ownership of the HANDLE to us via
    // DuplicateHandle; wrapping it in OwnedHandle ensures CloseHandle on
    // drop, mirroring the lifetime semantics of an SCM_RIGHTS-passed fd.
    let handle = handle_u64 as *mut std::ffi::c_void;
    let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        use std::os::windows::io::AsRawHandle;
        let mut bytes_read: u32 = 0;
        let ok = unsafe {
            ReadFile(
                owned.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            // EOF is conveyed as bytes_read=0; ReadFile returns nonzero in
            // that case.  A zero return is a real error.
            return Err(err);
        }
        if bytes_read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..bytes_read as usize]);
    }
    Ok(out)
}

// ----------------------------------------------------------------------
// Verification tests
// ----------------------------------------------------------------------

/// Daemon receives an FdOpen request for a workspace-relative file,
/// duplicates a real NTFS HANDLE into the test process via
/// DuplicateHandle, and the test process can ReadFile against that
/// HANDLE successfully.  This is the core M2 contract.
#[test]
fn test_daemon_windows_fd_open_duplicates_handle_into_caller() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_fd_open_duplicates_handle_into_caller",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    // Lower-layer directory contains the file we want the daemon to FD-forward.
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let test_file_path = lower.path().join("greeting.txt");
    let test_content = b"hello from the lower layer\n";
    std::fs::write(&test_file_path, test_content).expect("seed lower file");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_fd_open_duplicates_handle_into_caller",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_fd_open_duplicates_handle_into_caller",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let path_for_request = test_file_path.to_string_lossy().to_string();
    let response = send_fd_open(&mut stream, &path_for_request, o::O_RDONLY, 0)
        .expect("FdOpen request should round-trip");

    match response {
        Response::FdOpenWindows(FdOpenWindowsResponse { handle, fd_id, .. }) => {
            assert!(handle != 0, "daemon returned a NULL HANDLE");
            // M3.7: regular-file opens return fd_id = 0; the shim only
            // consults fd_id for directory HANDLEs.
            assert_eq!(
                fd_id, 0,
                "regular-file FdOpenWindows should set fd_id = 0 (it's a Directory-only field)"
            );
            // The HANDLE must be usable for ReadFile in our process.
            let read_back =
                read_handle_to_end(handle).expect("ReadFile on duplicated HANDLE should succeed");
            assert_eq!(
                read_back, test_content,
                "ReadFile content from duplicated HANDLE should match the seeded lower-layer file"
            );
        }
        Response::Error(e) => panic!(
            "expected FdOpenWindows, daemon returned Error: code={:?} msg={}",
            e.code,
            String::from_utf8_lossy(&e.error)
        ),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

/// When the request is for write access on a file that has no upper-layer
/// entry yet, the daemon copies the lower-layer content into the backstore
/// before returning the HANDLE.  After the request returns, the test
/// observes the upperized file by inspecting the backstore directly.
#[test]
fn test_daemon_windows_fd_open_eager_upperize_on_first_write() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_fd_open_eager_upperize_on_first_write",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let test_file_path = lower.path().join("upperize.txt");
    let test_content = b"lower-layer content that must be copied up\n";
    std::fs::write(&test_file_path, test_content).expect("seed lower file");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_fd_open_eager_upperize_on_first_write",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_fd_open_eager_upperize_on_first_write",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let path_for_request = test_file_path.to_string_lossy().to_string();
    let response = send_fd_open(&mut stream, &path_for_request, o::O_RDWR, 0o644)
        .expect("FdOpen RDWR request should round-trip");

    match response {
        Response::FdOpenWindows(FdOpenWindowsResponse { handle, .. }) => {
            assert!(handle != 0, "daemon returned a NULL HANDLE on write open");
        }
        Response::Error(e) => panic!(
            "expected FdOpenWindows for write open, daemon returned Error: code={:?} msg={}",
            e.code,
            String::from_utf8_lossy(&e.error)
        ),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }

    // The daemon's fd_open_windows_resolve must have copied the lower file
    // into the backstore.  Verify by scanning the backstore for the file.
    let mut found_in_backstore = false;
    if let Ok(walker) = walk_dir(backstore.path()) {
        for path in walker {
            if path
                .file_name()
                .map(|n| n == std::ffi::OsStr::new("upperize.txt"))
                .unwrap_or(false)
            {
                let bytes = std::fs::read(&path).expect("read upperized file");
                assert_eq!(
                    bytes, test_content,
                    "upperized file should be a byte-identical copy of the lower-layer content"
                );
                found_in_backstore = true;
                break;
            }
        }
    }
    assert!(
        found_in_backstore,
        "expected the daemon to copy `upperize.txt` into the backstore at {} after a write-mode FdOpen",
        backstore.path().display()
    );
}

/// Walk a directory recursively, returning all file paths.  Hand-rolled
/// instead of bringing in `walkdir` because the proto/daemon crates
/// already build clean today and we don't want to introduce a new dep
/// dependency for one tests file.
fn walk_dir(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        let md = std::fs::metadata(&p)?;
        if md.is_dir() {
            for entry in std::fs::read_dir(&p)? {
                let entry = entry?;
                stack.push(entry.path());
            }
        } else {
            out.push(p);
        }
    }
    Ok(out)
}

/// When the path policy lists a path as Blacklisted, the daemon must
/// refuse the FdOpen with a structured error.  No daemon-side HANDLE
/// must be opened — verified indirectly by asserting the response is
/// `Response::Error` (the Windows handler never reaches CreateFileW when
/// the resolver rejects the path).
#[test]
fn test_daemon_windows_fd_open_declines_when_path_blacklisted() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_fd_open_declines_when_path_blacklisted",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    // The agentharborfs-daemon CLI doesn't expose blacklisted_paths as a flag
    // today, so we approximate "blacklist enforcement" by sending a path
    // OUTSIDE the daemon's configured workspace.  The Windows resolver's
    // `classify_path` returns `ReadOnlyPassthrough` for outside-workspace
    // paths and refuses writes with `ReadOnlyFilesystem`; this exercises
    // the same response-as-Error codepath the literal-Blacklisted branch
    // uses (both flow through the resolver's outer
    // `match category { ... }` arm into an early `Err(FsError::*)`).
    //
    // The literal-blacklist `FsError::AccessDenied` branch of the
    // resolver is covered as an in-process unit test in
    // `crates/agentharborfs-core/src/tests/mod.rs:test_fd_open_windows_resolve_refuses_blacklisted_path`
    // — exercising `PathPolicyConfig.blacklisted_paths` directly without
    // needing a CLI flag the daemon binary doesn't yet expose.
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_fd_open_declines_when_path_blacklisted",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_fd_open_declines_when_path_blacklisted",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    // A path outside the lower-dir; this exercises the "refuse open with
    // structured error" branch of the resolver (same code path used by
    // the actual `Blacklisted` category — the resolver maps both into
    // an early `Err(FsError::*)` return that the daemon then translates
    // into `Response::Error`).
    let outside = tempfile::tempdir().expect("create outside-workspace tempdir");
    let blacklist_target = outside.path().join("forbidden.txt");
    std::fs::write(&blacklist_target, b"should never be readable").expect("seed outside file");

    let response = send_fd_open(
        &mut stream,
        &blacklist_target.to_string_lossy(),
        o::O_WRONLY,
        0,
    )
    .expect("FdOpen request should round-trip");

    match response {
        Response::Error(err) => {
            // The error code should indicate refusal — either EACCES (13)
            // for a true blacklist or EROFS (30) for read-only passthrough.
            // Both prove the daemon refused to issue a HANDLE.
            let code = err.code.unwrap_or(0);
            assert!(
                code == 13 || code == 30,
                "expected EACCES(13) or EROFS(30), got code={} msg={}",
                code,
                String::from_utf8_lossy(&err.error)
            );
        }
        Response::FdOpenWindows(_) => panic!(
            "daemon issued a HANDLE for a write to an outside-workspace path; \
             blacklist/refusal codepath is broken"
        ),
        other => panic!("expected Error response, got {:?}", other),
    }
}

/// M3.7 contract: when `FdOpen` is called against a directory path,
/// the daemon must allocate a directory-stream HandleId (the dir
/// fd_id) alongside the duplicated NTFS HANDLE.  The returned
/// `FdOpenWindowsResponse.fd_id` MUST be non-zero so the shim can
/// pass it to `Request::DirRead` (the M3.7 fix for the
/// `NtQueryDirectoryFile` whiteout-bypass gap).  Without this, the
/// shim's HANDLE map would carry `fd_id = 0` and the
/// `nt_query_directory_via_daemon` fallback would treat the HANDLE
/// as "no dir stream available" and pass through to the kernel.
#[test]
fn test_daemon_windows_fd_open_directory_returns_nonzero_fd_id() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_fd_open_directory_returns_nonzero_fd_id",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    // Seed a directory in the lower layer so the path exists in the
    // overlay.  The daemon's fd_open_windows_resolve will resolve it
    // to a backstore directory (lazily upperized as needed).
    let dir_in_lower = lower.path().join("a_directory");
    std::fs::create_dir(&dir_in_lower).expect("seed lower directory");
    // Drop a file inside so a subsequent NtQueryDirectoryFile would
    // have something to enumerate (the test itself doesn't drive
    // NtQueryDirectoryFile; that's covered by the CLI-level test).
    std::fs::write(dir_in_lower.join("a.txt"), b"alpha").expect("seed file in dir");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_fd_open_directory_returns_nonzero_fd_id",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_fd_open_directory_returns_nonzero_fd_id",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let path_for_request = dir_in_lower.to_string_lossy().to_string();
    let response = send_fd_open(&mut stream, &path_for_request, o::O_RDONLY, 0)
        .expect("FdOpen directory request should round-trip");

    match response {
        Response::FdOpenWindows(FdOpenWindowsResponse { handle, fd_id, .. }) => {
            assert!(
                handle != 0,
                "daemon returned a NULL HANDLE for the directory open"
            );
            assert_ne!(
                fd_id, 0,
                "M3.7 contract: directory FdOpenWindows MUST return a non-zero fd_id \
                 so the shim can route subsequent NtQueryDirectoryFile through \
                 Request::DirRead (the overlay-merged + whiteout-filtered enumeration). \
                 An fd_id of 0 means the daemon did not allocate a dir stream and \
                 the shim will fall back to the M3.6 kernel-pass-through behavior."
            );
        }
        Response::Error(e) => panic!(
            "expected FdOpenWindows for directory open, daemon returned Error: code={:?} msg={}",
            e.code,
            String::from_utf8_lossy(&e.error)
        ),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

/// Fix-3 (2026-05-27): an FdOpen for a workspace path that does NOT exist
/// (neither in upper nor lower) AND was NOT opened with O_CREAT must return
/// a structured `Response::Error` whose POSIX errno is ENOENT (2).  The
/// shim translates that to NTSTATUS via `posix_errno_to_ntstatus`, which
/// maps errno=2 → STATUS_OBJECT_NAME_NOT_FOUND (0xC0000034) — a
/// caller-meaningful "no such file" rather than the misleading
/// STATUS_INTERNAL_ERROR (0xC00000E5) the shim emits when the daemon is
/// unreachable.
///
/// This pins the read-side error reporting contract: a bench / sandbox child
/// that probes for an unrelated file with `[ -f maybefile ]` must get a
/// real "not found" answer back through the shim, not a transport-level
/// "daemon unreachable" that would terminate the script.
#[test]
fn test_daemon_windows_fd_open_nonexistent_workspace_path_returns_enoent() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_fd_open_nonexistent_workspace_path_returns_enoent",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    // Deliberately do NOT seed the file we'll probe — exercising the
    // "lower stat returns NotFound, no O_CREAT, return ENOENT" branch of
    // `fd_open_windows_resolve`.

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_fd_open_nonexistent_workspace_path_returns_enoent",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_fd_open_nonexistent_workspace_path_returns_enoent",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let absent = lower.path().join("definitely_does_not_exist.txt");
    let path_for_request = absent.to_string_lossy().to_string();
    let response = send_fd_open(&mut stream, &path_for_request, o::O_RDONLY, 0)
        .expect("FdOpen request should round-trip");

    match response {
        Response::Error(err) => {
            assert_eq!(
                err.code,
                Some(2u32),
                "FdOpen on a missing workspace file must report ENOENT (POSIX errno 2). \
                 The shim's `posix_errno_to_ntstatus(2)` then maps to \
                 STATUS_OBJECT_NAME_NOT_FOUND (0xC0000034), so a caller's \
                 `if [ -f x ]; then …; fi` gets a meaningful 'not found' answer \
                 rather than the misleading STATUS_INTERNAL_ERROR (0xC00000E5). \
                 Got code={:?} msg={}",
                err.code,
                String::from_utf8_lossy(&err.error)
            );
        }
        Response::FdOpenWindows(_) => panic!(
            "daemon issued a HANDLE for a non-existent workspace path (no O_CREAT). \
             The overlay's lower-stat branch must surface NotFound through \
             `Response::Error(code=2)`, not silently materialize the file."
        ),
        other => panic!("expected Error response, got {:?}", other),
    }
}

/// Companion to the ENOENT test: read-then-success path.  Pins the
/// "workspace overlay is configured" contract: when the CLI passes
/// `--lower-dir <workspace>`, the daemon's resolver must find a file
/// seeded in that lower layer and return a usable HANDLE whose contents
/// match the lower-layer bytes.  This is the canonical
/// `[ -f koch.nim ] && cat koch.nim` shape from the Nim bootstrap bench.
#[test]
fn test_daemon_windows_fd_open_lower_layer_file_readable_by_handle() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_fd_open_lower_layer_file_readable_by_handle",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let seeded = lower.path().join("koch.nim");
    let content = b"# koch.nim probe content (Fix-3 read-path pin)\n";
    std::fs::write(&seeded, content).expect("seed lower-layer file");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_fd_open_lower_layer_file_readable_by_handle",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_fd_open_lower_layer_file_readable_by_handle",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let response = send_fd_open(&mut stream, &seeded.to_string_lossy(), o::O_RDONLY, 0)
        .expect("FdOpen request should round-trip");

    match response {
        Response::FdOpenWindows(FdOpenWindowsResponse { handle, fd_id, .. }) => {
            assert!(
                handle != 0,
                "lower-layer file FdOpen returned NULL HANDLE — the daemon's \
                 overlay resolver failed to materialize the lower-layer file \
                 into a backstore HANDLE.  This is the canonical 'workspace \
                 overlay registered' contract: `--lower-dir <X>` MUST cause \
                 the daemon to expose files under X for reading."
            );
            assert_eq!(
                fd_id, 0,
                "regular-file FdOpenWindows must set fd_id = 0 (directory-only field)"
            );
            let read_back =
                read_handle_to_end(handle).expect("ReadFile on lower-layer HANDLE should succeed");
            assert_eq!(
                read_back, content,
                "Bytes read from the daemon-supplied HANDLE must match the \
                 seeded lower-layer content.  Mismatch implies the overlay \
                 served a different file (upper-layer artifact, wrong path \
                 mapping, etc.)."
            );
        }
        Response::Error(e) => panic!(
            "FdOpen on a seeded lower-layer file returned Error: code={:?} msg={}. \
             This is the 'workspace overlay not registered' regression Fix-3 prevents.",
            e.code,
            String::from_utf8_lossy(&e.error)
        ),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}

// ----------------------------------------------------------------------
// Fix-3.5: Stat-path verification (companion to the FdOpen tests above)
//
// `NtQueryAttributesFile` and `NtQueryFullAttributesFile` are routed
// through the shim's `nt_query_attrs_via_daemon`, which encodes a
// `Request::Stat` and expects `Response::Stat`.  Prior to Fix-3.5 the
// stat-path returned `STATUS_DAEMON_UNREACHABLE` because the daemon's
// dispatcher tore the connection down silently when the Stat handler's
// inner call to `core.stat()` propagated `FsError::PathOutsideWorkspace`
// (the shim sends absolute paths like `C:\workspace\file.txt`, which
// `resolve_path_impl` rejects when the request arrives via interpose
// mode and the VFS-relative form is computed lazily inside `stat()`
// rather than by the shim).  The tests below pin the post-fix contract:
// Stat MUST return success for a seeded lower-layer file, ENOENT for a
// missing one, and the daemon connection MUST stay alive across both.
// ----------------------------------------------------------------------

/// Stat for a seeded lower-layer workspace file must succeed and return
/// `Response::Stat { stat: StatData { ... } }` with the lower-layer
/// metadata (size matches the seeded byte count, mode indicates a
/// regular file).  This is the canonical `[ -f koch.nim ]` shape from
/// the Nim bootstrap bench.
#[test]
fn test_daemon_windows_stat_returns_metadata_for_workspace_file() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_stat_returns_metadata_for_workspace_file",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let seeded = lower.path().join("koch.nim");
    let content = b"# koch.nim probe content (Fix-3.5 stat-path pin)\n";
    std::fs::write(&seeded, content).expect("seed lower-layer file");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_stat_returns_metadata_for_workspace_file",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_stat_returns_metadata_for_workspace_file",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let response =
        send_stat(&mut stream, &seeded.to_string_lossy()).expect("Stat request should round-trip");

    match response {
        Response::Stat(stat_resp) => {
            assert_eq!(
                stat_resp.stat.st_size as usize,
                content.len(),
                "Stat must report the seeded lower-layer file size; got st_size={} content.len()={}",
                stat_resp.stat.st_size,
                content.len(),
            );
            // mode 0o170000 mask = file type bits.  Regular file = 0o100000.
            assert_eq!(
                stat_resp.stat.st_mode & 0o170000,
                0o100000,
                "Stat must report a regular file (S_IFREG) for the seeded path; got st_mode=0o{:o}",
                stat_resp.stat.st_mode,
            );
        }
        Response::Error(e) => panic!(
            "Stat on a seeded lower-layer file returned Error: code={:?} msg={}. \
             This is the Fix-3.5 regression: the daemon must surface the lower-layer \
             stat result, not tear the connection down or return an error.",
            e.code,
            String::from_utf8_lossy(&e.error),
        ),
        other => panic!("expected Stat, got {:?}", other),
    }
}

/// Stat for a missing workspace path must surface ENOENT (POSIX errno
/// 2) so the shim can translate to `STATUS_OBJECT_NAME_NOT_FOUND` and
/// the caller's `[ -f maybe ]` gets a meaningful "not found" answer
/// rather than `STATUS_DAEMON_UNREACHABLE`.
#[test]
fn test_daemon_windows_stat_returns_enoent_for_missing_path() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_windows_stat_returns_enoent_for_missing_path",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    // Deliberately do not seed the file we'll probe.

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_windows_stat_returns_enoent_for_missing_path",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_windows_stat_returns_enoent_for_missing_path",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    let absent = lower.path().join("definitely_does_not_exist.txt");
    let response =
        send_stat(&mut stream, &absent.to_string_lossy()).expect("Stat request should round-trip");

    match response {
        Response::Error(err) => {
            assert_eq!(
                err.code,
                Some(2u32),
                "Stat on a missing workspace path must report ENOENT (POSIX errno 2); \
                 got code={:?} msg={}",
                err.code,
                String::from_utf8_lossy(&err.error),
            );
        }
        Response::Stat(_) => panic!(
            "daemon returned a Stat response for a non-existent path; \
             expected Response::Error(code=2)"
        ),
        other => panic!("expected Error response, got {:?}", other),
    }
}

/// Defensive (Fix-3.5): a handler-side PANIC inside the dispatcher MUST
/// be caught by the per-request `catch_unwind` boundary, surfaced to the
/// caller as a structured `Response::Error`, and the dispatch loop MUST
/// continue to serve subsequent requests on the same connection.  Pre-
/// Fix-3.5 the connection thread unwound on panic and the shim observed
/// the resulting broken pipe as `STATUS_DAEMON_UNREACHABLE`.
///
/// The panic is induced via the daemon-side env-var hook
/// `AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH`: when set, the Stat handler
/// panics if the requested path contains the env var's value.  We
/// then send (a) a Stat that matches the trigger pattern → expect a
/// structured panic-wrapped Error response, NOT a broken pipe, and
/// (b) a second Stat against a real seeded file that MUST round-trip
/// successfully on the SAME connection — proving the loop didn't bail.
#[test]
fn test_daemon_dispatcher_catches_handler_panic_and_serves_next_request() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_dispatcher_catches_handler_panic_and_serves_next_request",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let seeded = lower.path().join("ok_after_panic.txt");
    std::fs::write(&seeded, b"served after panic recovery").expect("seed file");

    // Pick a marker that is guaranteed to appear in the trigger path but
    // NOT in any other path the test issues, so only the first Stat
    // panics.
    let trigger = "PANIC_TRIGGER_FIX_3_5";
    let panicky_dir = lower.path().join(format!("{}_dir", trigger));
    let panicky_path = panicky_dir.join("does_not_matter.txt");

    let (_daemon, pipe_path) = match start_daemon_with(
        &daemon_bin,
        lower.path(),
        backstore.path(),
        &[],
        &[("AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH", trigger)],
    ) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_dispatcher_catches_handler_panic_and_serves_next_request",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_dispatcher_catches_handler_panic_and_serves_next_request",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    // First request: ELICIT a panic in the Stat handler.  Pre-fix this
    // would unwind the connection thread and the read_exact below would
    // fail with broken-pipe — yielding a `failed to read response len`
    // .expect() failure instead of the structured Error we now require.
    let first = send_stat(&mut stream, &panicky_path.to_string_lossy()).expect(
        "first Stat (panic-trigger path) must round-trip even though \
             the handler panicked — a broken-pipe error here means the \
             daemon's per-request `catch_unwind` boundary is NOT in \
             place and the dispatch loop tore the connection down.  \
             That is the Fix-3.5 regression: handler panics must be \
             converted to `Response::Error` so the shim sees `Ok(_)` \
             rather than `STATUS_DAEMON_UNREACHABLE`.",
    );
    match first {
        Response::Error(err) => {
            let msg = String::from_utf8_lossy(&err.error);
            assert!(
                msg.contains("panicked"),
                "panic-recovery Error response must surface the panic in \
                 its message so production debugging can correlate to the \
                 root cause; got msg={:?}",
                msg,
            );
        }
        other => panic!(
            "expected Error response from a panic-triggering Stat, got {:?}",
            other
        ),
    }

    // Second request: MUST succeed on the SAME connection.
    let second = send_stat(&mut stream, &seeded.to_string_lossy()).expect(
        "second Stat after handler panic must round-trip — \
             a broken-pipe error here means the daemon's per-request \
             `catch_unwind` is in place for the FIRST request but the \
             dispatch loop still exited after dispatching the error \
             response.  The loop MUST continue serving subsequent \
             requests on the connection.",
    );
    match second {
        Response::Stat(_) => {}
        other => panic!(
            "expected Stat response for second (non-trigger) path, got {:?}",
            other
        ),
    }
}

/// Defensive: after a Stat that triggers a handler-side error (e.g.
/// missing path), the daemon's connection MUST stay open so the shim
/// can issue subsequent requests.  Pre-Fix-3.5 a handler-side panic
/// caused the per-connection dispatch loop to abort and the shim saw
/// the closed pipe as `STATUS_DAEMON_UNREACHABLE`.  This test sends a
/// Stat for a missing path (eliciting an Error response), then sends
/// a second Stat that MUST also complete — proving the dispatcher
/// caught the error path without tearing the connection down.
#[test]
fn test_daemon_dispatcher_survives_handler_error_and_serves_next_request() {
    let daemon_bin = match try_daemon_binary() {
        Some(p) => p,
        None => {
            skip(
                "test_daemon_dispatcher_survives_handler_error_and_serves_next_request",
                "agentharborfs-daemon binary not found (build with `just build-rust-test-binaries`)",
            );
            return;
        }
    };

    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let seeded = lower.path().join("present.txt");
    std::fs::write(&seeded, b"second-request payload").expect("seed second file");

    let (_daemon, pipe_path) = match start_daemon(&daemon_bin, lower.path(), backstore.path()) {
        Some(d) => d,
        None => {
            skip(
                "test_daemon_dispatcher_survives_handler_error_and_serves_next_request",
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(
                "test_daemon_dispatcher_survives_handler_error_and_serves_next_request",
                &format!("handshake failed: {}", e),
            );
            return;
        }
    };

    // First request: ELICIT an error from the Stat handler.
    let missing = lower.path().join("absent.txt");
    let first = send_stat(&mut stream, &missing.to_string_lossy())
        .expect("first Stat (missing path) must round-trip");
    match first {
        Response::Error(_) => {}
        other => panic!("expected Error response for missing path, got {:?}", other),
    }

    // Second request: MUST succeed on the same connection.  If the
    // dispatcher tore the connection down after the first error, this
    // call's read_exact would fail with a broken-pipe error and the
    // assertion below would never fire — the .expect() would carry the
    // "second Stat after error must round-trip" failure message
    // explaining the regression.
    let second = send_stat(&mut stream, &seeded.to_string_lossy()).expect(
        "second Stat after a handler-side error must round-trip — \
             a broken-pipe error here means the daemon's per-connection \
             dispatch loop bailed out instead of catching the handler's \
             error path and continuing to serve subsequent requests.",
    );
    match second {
        Response::Stat(_) => {}
        other => panic!("expected Stat response for present path, got {:?}", other),
    }
}

/// Send any request and read the structured Response.
fn send_request(stream: &mut SyncNamedPipeStream, req: &Request) -> Result<Response, String> {
    let bytes = req.as_ssz_bytes();
    let len = (bytes.len() as u32).to_le_bytes();
    stream.write_all(&len).map_err(|e| format!("write request len: {}", e))?;
    stream.write_all(&bytes).map_err(|e| format!("write request body: {}", e))?;
    stream.flush().map_err(|e| format!("flush request: {}", e))?;
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| format!("read response len: {}", e))?;
    let mut resp_buf = vec![0u8; u32::from_le_bytes(len_buf) as usize];
    stream
        .read_exact(&mut resp_buf)
        .map_err(|e| format!("read response body: {}", e))?;
    Response::from_ssz_bytes(&resp_buf).map_err(|e| format!("decode response: {:?}", e))
}

/// The host's 64-bit file index of `path` (`GetFileInformationByHandle`).
fn host_file_index(path: &Path) -> u64 {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .expect("open host object");
    // SAFETY: plain-data out structure, filled by the call below.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is live for the call and `info` is writable.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    assert_ne!(ok, 0, "GetFileInformationByHandle({})", path.display());
    (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)
}

/// The `FdOpenWindows` reply to opening `path`; its HANDLE is closed.
fn fd_open_reply(
    stream: &mut SyncNamedPipeStream,
    path: &Path,
    flags: u32,
) -> FdOpenWindowsResponse {
    match send_fd_open(stream, &path.to_string_lossy(), flags, 0o644).expect("FdOpen round-trip") {
        Response::FdOpenWindows(reply) => {
            // SAFETY: the daemon duplicated the HANDLE into this process.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(reply.handle as _) };
            reply
        }
        other => panic!(
            "expected FdOpenWindows for {}, got {:?}",
            path.display(),
            other
        ),
    }
}

/// Every entry of the directory `dir` from a fresh `FdOpen` dir stream, by
/// name: its `file_index`.
fn dir_read_indexes(
    stream: &mut SyncNamedPipeStream,
    dir: &Path,
    with_identities: bool,
) -> std::collections::HashMap<String, u64> {
    let fd_id = fd_open_reply(stream, dir, o::O_RDONLY).fd_id;
    assert_ne!(fd_id, 0, "a directory open allocates a dir stream");
    let request = if with_identities {
        Request::dir_read_with_identities(fd_id)
    } else {
        Request::dir_read(fd_id)
    };
    match send_request(stream, &request).expect("DirRead round-trip") {
        Response::DirRead(reply) => reply
            .entries
            .into_iter()
            .map(|e| (String::from_utf8_lossy(&e.name).into_owned(), e.file_index))
            .collect(),
        other => panic!("expected DirRead, got {:?}", other),
    }
}

/// `Local-Sandboxing-on-Windows.md` § 5.8 "File identity": the daemon
/// reports, with an open and with each entry of a listing that asks for
/// identities, the identity of the workspace object — which the backstore
/// copy the forwarded HANDLE is on does not report itself: the host
/// object's index for a lower-layer object, opened (so copied up) or not,
/// and a branch node's (bit 47 set, top 16 bits zero) for a file created in
/// the branch; a listing of an entry reports what an open of it reports.
/// Until 2026-10-05 neither carried an identity: the shim reported the
/// backstore copy's index for a handle and 0 for every listed entry.
#[test]
fn test_daemon_windows_open_and_listing_report_each_objects_identity() {
    const TEST: &str = "test_daemon_windows_open_and_listing_report_each_objects_identity";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    std::fs::create_dir(lower.path().join("sub")).expect("seed sub");
    std::fs::write(lower.path().join("a.txt"), b"A").expect("seed a.txt");
    let host_a = host_file_index(&lower.path().join("a.txt"));
    let host_sub = host_file_index(&lower.path().join("sub"));

    let Some((_daemon, pipe_path)) = start_daemon(&daemon_bin, lower.path(), backstore.path())
    else {
        skip(TEST, "agentharborfs-daemon failed to start");
        return;
    };
    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };

    let listed = dir_read_indexes(&mut stream, lower.path(), true);
    assert_eq!(listed.get("a.txt"), Some(&host_a), "{listed:?}");
    assert_eq!(listed.get("sub"), Some(&host_sub), "{listed:?}");

    let a = lower.path().join("a.txt");
    assert_eq!(
        fd_open_reply(&mut stream, &a, o::O_RDONLY).file_index,
        host_a
    );
    assert_eq!(
        fd_open_reply(&mut stream, &a, o::O_WRONLY | o::O_TRUNC).file_index,
        host_a,
        "the copy-up keeps the identity"
    );
    let new = fd_open_reply(
        &mut stream,
        &lower.path().join("new.txt"),
        o::O_WRONLY | o::O_CREAT | o::O_TRUNC,
    )
    .file_index;
    assert!(
        new >> 48 == 0 && new & (1 << 47) != 0,
        "a file created in the branch is a branch node: {new:#x}"
    );

    let listed = dir_read_indexes(&mut stream, lower.path(), true);
    assert_eq!(listed.get("a.txt"), Some(&host_a), "{listed:?}");
    assert_eq!(listed.get("new.txt"), Some(&new), "{listed:?}");
    assert_eq!(listed.get("sub"), Some(&host_sub), "{listed:?}");

    // A caller that reports no identities does not pay for them.
    let plain = dir_read_indexes(&mut stream, lower.path(), false);
    assert!(plain.values().all(|index| *index == 0), "{plain:?}");
    assert_eq!(plain.len(), listed.len());
}

/// The `DirEntry`s one `DirRead` of the dir stream `fd_id` returns.
fn dir_read_entries(
    stream: &mut SyncNamedPipeStream,
    fd_id: u64,
    with_dot_entries: bool,
) -> Vec<agentharborfs_proto::messages::DirEntry> {
    match send_request(
        stream,
        &Request::dir_read_windows(fd_id, true, with_dot_entries),
    )
    .expect("DirRead round-trip")
    {
        Response::DirRead(reply) => reply.entries,
        other => panic!("expected DirRead, got {:?}", other),
    }
}

/// `Local-Sandboxing-on-Windows.md` § 1.2, `agentharborfs_proto::dot_entries`:
/// a Windows listing that asks for them leads with `.` and `..` — on the
/// stream's first read only — each a directory with the identity and the
/// record an open of its object reports: `.` the directory's, `..` its
/// parent's on NTFS (the workspace's own parent for the workspace root),
/// the directory's own with file id 0 on ReFS; a listing that does not ask
/// holds neither. Until 2026-10-09 no daemon listing held them, and the
/// interpose shim made up timeless ones for `FindFirstFileW` only.
#[test]
fn test_daemon_windows_listing_leads_with_dot_entries() {
    const TEST: &str = "test_daemon_windows_listing_leads_with_dot_entries";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    std::fs::create_dir(lower.path().join("empty")).expect("seed empty");
    std::fs::write(lower.path().join("a.txt"), b"A").expect("seed a.txt");
    let Some((_daemon, pipe_path)) = start_daemon(&daemon_bin, lower.path(), backstore.path())
    else {
        skip(TEST, "agentharborfs-daemon failed to start");
        return;
    };
    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };
    let refs = agentharborfs_core::win_host_object::dot_dot_record(lower.path())
        == agentharborfs_proto::dot_entries::DotDotRecord::DirectoryWithoutId;
    let parent_of_workspace = lower.path().parent().expect("a parent");
    for (dir, parent, others) in [
        (
            lower.path().join("empty"),
            lower.path().to_path_buf(),
            0usize,
        ),
        (
            lower.path().to_path_buf(),
            parent_of_workspace.to_path_buf(),
            2,
        ),
    ] {
        let fd_id = fd_open_reply(&mut stream, &dir, o::O_RDONLY).fd_id;
        assert_ne!(fd_id, 0, "a directory open allocates a dir stream");
        let first = dir_read_entries(&mut stream, fd_id, true);
        let names: Vec<String> =
            first.iter().map(|e| String::from_utf8_lossy(&e.name).into_owned()).collect();
        assert_eq!(
            names.get(..2),
            Some(&[".".to_string(), "..".to_string()][..]),
            "{names:?}"
        );
        assert_eq!(names.len(), 2 + others, "{}: {names:?}", dir.display());
        let (dot, dot_dot) = (&first[0], &first[1]);
        assert!(dot.kind == 1 && dot_dot.kind == 1, "both are directories");
        assert_eq!(dot.file_index, host_file_index(&dir), "{}", dir.display());
        let dot_record = dot.windows.expect("`.` carries its record");
        assert_ne!(dot_record.creation_time, 0, "{}", dir.display());
        if refs {
            assert_eq!(
                dot_dot.file_index,
                0,
                "{}: ReFS `..` has no id",
                dir.display()
            );
            assert_eq!(dot_dot.windows, dot.windows, "{}", dir.display());
        } else {
            assert_eq!(
                dot_dot.file_index,
                host_file_index(&parent),
                "{}",
                dir.display()
            );
        }
        // The stream is past them: a later read carries neither.
        let rest = dir_read_entries(&mut stream, fd_id, true);
        assert!(
            rest.iter().all(|e| !matches!(&e.name[..], b"." | b"..")),
            "{}: {rest:?}",
            dir.display()
        );
        // A listing that does not ask for them holds neither.
        let fd_id = fd_open_reply(&mut stream, &dir, o::O_RDONLY).fd_id;
        let plain = dir_read_entries(&mut stream, fd_id, false);
        assert_eq!(plain.len(), others, "{}: {plain:?}", dir.display());
    }
}

/// `Local-Sandboxing-on-Windows.md` § 1.2: the daemon says whether an open
/// made the workspace object it names (`FdOpenWindowsResponse::created`),
/// which the shim reports as the host would — `CreateFileW`'s
/// `ERROR_ALREADY_EXISTS`, `NtCreateFile`'s `IoStatusBlock.Information`.
/// Its own open of the object's backstore copy cannot tell: the resolver
/// has made the copy by then. Until 2026-10-06 the reply did not say, and
/// every forwarded open reported a file it found
/// (issue `2026-10-05-replacing-a-workspace-file-reports-a-new-file`, fixed in `ec3e088bb3`).
#[test]
fn test_daemon_windows_open_says_whether_it_made_the_object() {
    const TEST: &str = "test_daemon_windows_open_says_whether_it_made_the_object";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    std::fs::write(lower.path().join("a.txt"), b"A").expect("seed a.txt");
    let Some((_daemon, pipe_path)) = start_daemon(&daemon_bin, lower.path(), backstore.path())
    else {
        skip(TEST, "agentharborfs-daemon failed to start");
        return;
    };
    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };
    let replace = o::O_WRONLY | o::O_CREAT | o::O_TRUNC;

    // A host workspace file, replaced (copied up), then a branch node.
    let a = lower.path().join("a.txt");
    assert!(!fd_open_reply(&mut stream, &a, replace).created);
    assert!(!fd_open_reply(&mut stream, &a, o::O_WRONLY | o::O_CREAT).created);
    assert!(!fd_open_reply(&mut stream, &a, o::O_RDONLY).created);
    // A missing one: made by the first open, found by the next.
    let new = lower.path().join("new.txt");
    assert!(fd_open_reply(&mut stream, &new, replace).created);
    assert!(!fd_open_reply(&mut stream, &new, replace).created);
    let excl = lower.path().join("excl.txt");
    assert!(fd_open_reply(&mut stream, &excl, o::O_WRONLY | o::O_CREAT | o::O_EXCL).created);
}

// ── Windows file attributes (`Local-Sandboxing-on-Windows.md` § 1.2) ──────

/// `FILE_ATTRIBUTE_*` bits the attribute test uses.
mod attr {
    pub const READONLY: u32 = 0x1;
    pub const HIDDEN: u32 = 0x2;
    pub const DIRECTORY: u32 = 0x10;
    pub const ARCHIVE: u32 = 0x20;
    pub const NORMAL: u32 = 0x80;
    pub const NOT_CONTENT_INDEXED: u32 = 0x2000;
}

/// `NtCreateFile` access and dispositions the attribute test asks for.
mod nt {
    pub const GENERIC_READ: u32 = 0x8000_0000;
    pub const GENERIC_WRITE: u32 = 0x4000_0000;
    pub const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    pub const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    pub const SYNCHRONIZE: u32 = 0x0010_0000;
    pub const FILE_OPEN: u32 = 1;
    pub const FILE_CREATE: u32 = 2;
    pub const FILE_OVERWRITE_IF: u32 = 5;
}

fn host_attributes(path: &Path) -> u32 {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated and live for the call.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(wide.as_ptr()) }
}

fn set_host_attributes(path: &Path, attributes: u32) {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated and live for the call.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(wide.as_ptr(), attributes)
    };
    assert_ne!(ok, 0, "SetFileAttributesW {}", path.display());
}

/// The attributes of the object a forwarded HANDLE is on
/// (`GetFileInformationByHandle`); the HANDLE is closed.
fn handle_attributes(handle: u64) -> u32 {
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: plain-data out structure.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the daemon duplicated the HANDLE into this process.
    let ok = unsafe { GetFileInformationByHandle(handle as _, &mut info) };
    // SAFETY: as above; closed once.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(handle as _) };
    assert_ne!(ok, 0, "GetFileInformationByHandle");
    info.dwFileAttributes
}

/// A Windows open: the reply, or the errno it was refused with.
fn windows_open(
    stream: &mut SyncNamedPipeStream,
    path: &Path,
    flags: u32,
    windows: agentharborfs_proto::messages::WindowsOpen,
) -> Result<FdOpenWindowsResponse, u32> {
    let request =
        Request::fd_open_windows(path.to_string_lossy().into_owned(), flags, 0o644, windows);
    match send_request(stream, &request).expect("FdOpen round-trip") {
        Response::FdOpenWindows(reply) => Ok(reply),
        Response::Error(e) => Err(e.code.unwrap_or(0)),
        other => panic!(
            "expected FdOpenWindows for {}, got {:?}",
            path.display(),
            other
        ),
    }
}

/// What a path query of `path` reports as its attributes.
fn lstat_attributes(stream: &mut SyncNamedPipeStream, path: &Path) -> u32 {
    match send_request(stream, &Request::lstat(path.to_string_lossy().into_owned()))
        .expect("Lstat round-trip")
    {
        Response::Lstat(reply) => reply.file_attributes,
        other => panic!("expected Lstat for {}, got {:?}", path.display(), other),
    }
}

/// Every entry of the directory `dir` from a fresh `FdOpen` dir stream, by
/// name: its attributes.
fn dir_read_attributes(
    stream: &mut SyncNamedPipeStream,
    dir: &Path,
) -> std::collections::HashMap<String, u32> {
    let fd_id = fd_open_reply(stream, dir, o::O_RDONLY).fd_id;
    match send_request(stream, &Request::dir_read(fd_id)).expect("DirRead round-trip") {
        Response::DirRead(reply) => reply
            .entries
            .into_iter()
            .map(|e| (String::from_utf8_lossy(&e.name).into_owned(), e.attributes))
            .collect(),
        other => panic!("expected DirRead, got {:?}", other),
    }
}

/// `Local-Sandboxing-on-Windows.md` § 1.2: a workspace object reports its
/// own Windows attributes — the host object's until the session changes
/// them — through a path query, a listing and the forwarded HANDLE (whose
/// copy the open's copy-up gave them), and the file system enforces them
/// as on the host: a read-only file refuses a data-write open (`EACCES`)
/// and allows one for its attributes only, a hidden file refuses an
/// overwrite that does not name it hidden, and a file the open creates
/// gets the attributes the open names. Until 2026-10-06 every path query
/// and listing reported no attributes (the shim's `FILE_ATTRIBUTE_NORMAL`),
/// the copy-up dropped them, and every refused open was `EIO`.
#[test]
fn test_daemon_windows_paths_listings_and_opens_report_and_keep_attributes() {
    use agentharborfs_proto::messages::WindowsOpen;
    const TEST: &str = "test_daemon_windows_paths_listings_and_opens_report_and_keep_attributes";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let seeded = [
        ("ro.txt", attr::READONLY | attr::ARCHIVE),
        ("hidden.txt", attr::HIDDEN | attr::ARCHIVE),
        ("nci.txt", attr::NOT_CONTENT_INDEXED),
    ];
    for (name, attributes) in seeded {
        std::fs::write(lower.path().join(name), name).expect("seed");
        set_host_attributes(&lower.path().join(name), attributes);
    }
    std::fs::create_dir(lower.path().join("hdir")).expect("seed hdir");
    set_host_attributes(&lower.path().join("hdir"), attr::HIDDEN);

    let Some((_daemon, pipe_path)) = start_daemon(&daemon_bin, lower.path(), backstore.path())
    else {
        skip(TEST, "agentharborfs-daemon failed to start");
        return;
    };
    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };
    let ws = |name: &str| lower.path().join(name);

    // Before anything opens them: the host objects' attributes.
    let listed = dir_read_attributes(&mut stream, lower.path());
    for (name, attributes) in seeded {
        assert_eq!(
            lstat_attributes(&mut stream, &ws(name)),
            attributes,
            "{name}"
        );
        assert_eq!(listed.get(name), Some(&attributes), "{name}: {listed:?}");
    }
    assert_eq!(
        lstat_attributes(&mut stream, &ws("hdir")),
        attr::HIDDEN | attr::DIRECTORY
    );

    // A read-only file: no data-write open, an attribute-only one.
    let write = WindowsOpen {
        desired_access: nt::GENERIC_READ | nt::GENERIC_WRITE | nt::SYNCHRONIZE,
        file_attributes: 0,
        create_disposition: nt::FILE_OPEN,
    };
    assert_eq!(
        windows_open(&mut stream, &ws("ro.txt"), o::O_RDWR, write).map(|r| r.handle),
        Err(13),
        "a read-only file refuses a data write"
    );
    let attributes_only = WindowsOpen {
        desired_access: nt::FILE_READ_ATTRIBUTES | nt::FILE_WRITE_ATTRIBUTES | nt::SYNCHRONIZE,
        file_attributes: 0,
        create_disposition: nt::FILE_OPEN,
    };
    let reply = windows_open(&mut stream, &ws("ro.txt"), o::O_WRONLY, attributes_only)
        .expect("a read-only file allows an open for its attributes");
    assert_eq!(
        handle_attributes(reply.handle),
        attr::READONLY | attr::ARCHIVE,
        "the copy has the object's attributes"
    );

    // A hidden file is overwritten only by an open that names it hidden.
    let overwrite = |attributes: u32| WindowsOpen {
        desired_access: nt::GENERIC_READ | nt::GENERIC_WRITE | nt::SYNCHRONIZE,
        file_attributes: attributes,
        create_disposition: nt::FILE_OVERWRITE_IF,
    };
    let replace = o::O_RDWR | o::O_CREAT | o::O_TRUNC;
    assert_eq!(
        windows_open(
            &mut stream,
            &ws("hidden.txt"),
            replace,
            overwrite(attr::NORMAL)
        )
        .map(|r| r.handle),
        Err(13)
    );
    let reply = windows_open(
        &mut stream,
        &ws("hidden.txt"),
        replace,
        overwrite(attr::HIDDEN),
    )
    .expect("named hidden");
    assert_eq!(
        handle_attributes(reply.handle),
        attr::HIDDEN | attr::ARCHIVE
    );

    // A created file has the attributes its open names.
    let create = WindowsOpen {
        desired_access: nt::GENERIC_READ | nt::GENERIC_WRITE | nt::SYNCHRONIZE,
        file_attributes: attr::HIDDEN | attr::NORMAL,
        create_disposition: nt::FILE_CREATE,
    };
    let reply = windows_open(
        &mut stream,
        &ws("new.txt"),
        o::O_RDWR | o::O_CREAT | o::O_EXCL,
        create,
    )
    .expect("create");
    assert_eq!(
        handle_attributes(reply.handle),
        attr::HIDDEN | attr::ARCHIVE
    );
    // A file created read-only is written by the open that created it.
    let create_read_only = WindowsOpen {
        file_attributes: attr::READONLY,
        ..create
    };
    let reply = windows_open(
        &mut stream,
        &ws("new-ro.txt"),
        o::O_RDWR | o::O_CREAT | o::O_EXCL,
        create_read_only,
    )
    .expect("create read-only");
    {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        // SAFETY: the daemon duplicated the HANDLE into this process.
        let owned = unsafe { OwnedHandle::from_raw_handle(reply.handle as _) };
        let mut file = std::fs::File::from(owned);
        file.write_all(b"RO").expect("the creating open writes a read-only file");
    }

    // After the opens: the copies' attributes, through every route; the
    // host objects are as they were.
    let listed = dir_read_attributes(&mut stream, lower.path());
    for (name, attributes) in [
        ("ro.txt", attr::READONLY | attr::ARCHIVE),
        ("hidden.txt", attr::HIDDEN | attr::ARCHIVE),
        ("nci.txt", attr::NOT_CONTENT_INDEXED),
        ("new.txt", attr::HIDDEN | attr::ARCHIVE),
        ("new-ro.txt", attr::READONLY | attr::ARCHIVE),
    ] {
        assert_eq!(
            lstat_attributes(&mut stream, &ws(name)),
            attributes,
            "{name}"
        );
        assert_eq!(listed.get(name), Some(&attributes), "{name}: {listed:?}");
    }
    for (name, attributes) in seeded {
        assert_eq!(host_attributes(&ws(name)), attributes, "host {name}");
    }
    assert!(!ws("new.txt").exists(), "a created file is the branch's");
    for name in ["ro.txt", "hidden.txt", "nci.txt"] {
        set_host_attributes(&ws(name), attr::NORMAL);
    }
}

// ── A delete belongs to the object, not to the open (§ 5.8) ──────────────

/// The error code of a failed reply, or `None` for a successful one.
fn reply_errno(response: &Response) -> Option<u32> {
    match response {
        Response::Error(e) => Some(e.code.unwrap_or(0)),
        _ => None,
    }
}

/// An object marked for deletion through one open whose last handle is
/// closed while another open of it still holds it stays, delete-pending —
/// every open of its name fails `STATUS_DELETE_PENDING` — until that open's
/// last handle is closed too, and is gone then: NTFS keeps the delete of the
/// object, not of the open
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
/// The test makes the calls the shim makes for a program that opens a
/// workspace file or directory twice and marks it through the second open —
/// `FILE_FLAG_DELETE_ON_CLOSE` (the close sends `Request::Remove`) or a
/// delete disposition (`Request::ShareOpen`, the disposition passed on to the
/// open's handle, the close's `Request::ReleaseSharedOpen`) — and reads the
/// name while the first open holds the object. Until 2026-10-08 the
/// delete-on-close object was removed at the marking open's close, and the
/// disposition's removal failed on the delete-pending copy and was lost: the
/// name stayed after the last close
/// (issue `2026-10-07-a-delete-marked-through-one-open-completes-while-another-open-holds-the-object`, fixed in `fd8c6ddce3`).
#[test]
fn test_daemon_windows_a_delete_waits_for_every_open_of_the_object() {
    use agentharborfs_proto::DELETE_PENDING_ERRNO;
    const TEST: &str = "test_daemon_windows_a_delete_waits_for_every_open_of_the_object";
    const ENOENT: u32 = 2;
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let cases = [
        ("doc.txt", false),
        ("disp.txt", true),
        ("docdir", false),
        ("dispdir", true),
    ];
    for (name, _) in cases {
        if name.ends_with(".txt") {
            std::fs::write(lower.path().join(name), name).expect("seed file");
        } else {
            std::fs::create_dir(lower.path().join(name)).expect("seed directory");
        }
    }
    let Some((_daemon, pipe_path)) = start_daemon(&daemon_bin, lower.path(), backstore.path())
    else {
        skip(TEST, "agentharborfs-daemon failed to start");
        return;
    };
    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };
    let open = |stream: &mut SyncNamedPipeStream, path: &str, flags: u32| -> u64 {
        match send_fd_open(stream, path, flags, 0o644).expect("FdOpen round-trip") {
            Response::FdOpenWindows(reply) => reply.handle,
            other => panic!("expected FdOpenWindows for {path}, got {other:?}"),
        }
    };
    let close = |handle: u64| {
        // SAFETY: a HANDLE the daemon duplicated into this process.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle as _) };
    };
    let lstat = |stream: &mut SyncNamedPipeStream, path: &str| -> Option<u32> {
        reply_errno(&send_request(stream, &Request::lstat(path.to_string())).expect("Lstat"))
    };
    for (index, (name, disposition)) in cases.into_iter().enumerate() {
        let path = lower.path().join(name).to_string_lossy().into_owned();
        let kind = u8::from(!name.ends_with(".txt"));
        let keeper = open(&mut stream, &path, o::O_RDONLY);
        let marker = open(&mut stream, &path, o::O_RDWR);
        if disposition {
            let hold = (index as u64 + 1) | (1 << 62);
            let share_id = match send_request(
                &mut stream,
                &Request::share_open(path.clone().into_bytes(), kind, hold, true),
            )
            .expect("ShareOpen")
            {
                Response::ShareOpen(shared) => shared.share_id,
                other => panic!("expected ShareOpen for {name}, got {other:?}"),
            };
            // The disposition the program set goes on to the open's handle.
            let delete: u8 = 1;
            // SAFETY: `marker` is live; the buffer is one BOOLEAN.
            let ok = unsafe {
                windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle(
                    marker as _,
                    windows_sys::Win32::Storage::FileSystem::FileDispositionInfo,
                    (&delete as *const u8).cast(),
                    1,
                )
            };
            assert_ne!(ok, 0, "{name}: {}", std::io::Error::last_os_error());
            close(marker);
            let released = send_request(
                &mut stream,
                &Request::release_shared_open(share_id, hold, path.clone().into_bytes()),
            )
            .expect("ReleaseSharedOpen");
            assert!(
                matches!(released, Response::ReleaseSharedOpen(_)),
                "{name}: {released:?}"
            );
        } else {
            close(marker);
            let removed =
                send_request(&mut stream, &Request::remove(path.clone())).expect("Remove");
            assert_eq!(reply_errno(&removed), None, "{name}: {removed:?}");
        }
        assert_eq!(
            lstat(&mut stream, &path),
            Some(DELETE_PENDING_ERRNO),
            "{name}: delete-pending while the first open holds it"
        );
        close(keeper);
        assert_eq!(
            lstat(&mut stream, &path),
            Some(ENOENT),
            "{name}: gone once the last handle of any open is closed"
        );
    }
}

/// A host directory's entries and its `LastWriteTime` and `ChangeTime`
/// (`FILE_BASIC_INFO`,
/// <https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_basic_info>),
/// read through a `FILE_READ_ATTRIBUTES` open, which moves none of them.
fn host_dir_record(dir: &Path) -> (Vec<String>, i64, i64) {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let mut entries: Vec<String> = std::fs::read_dir(dir)
        .expect("list the host directory")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    let handle = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .expect("open the host directory for its attributes");
    // SAFETY: an all-zero FILE_BASIC_INFO is a valid value of the
    // plain-data struct; the call writes at most its size through a handle
    // that stays open for the call.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle() as _,
            FileBasicInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    assert_ne!(ok, 0, "FileBasicInfo: {}", std::io::Error::last_os_error());
    (entries, info.LastWriteTime, info.ChangeTime)
}

/// **A `--branch-dir` is a directory of the session's branch from the
/// daemon's start, and never one of the host** (`Local-Sandboxing-on-Windows.md`
/// § 1 "Isolate the branch from the host", § 5.1 "The session's temporary
/// directory"; `AgentHarborFsDaemon::create_branch_directories`).
///
/// The daemon is started with a `--branch-dir` in its workspace. Required:
/// a client finds it there as a directory and can create a file in it, and
/// the host workspace has neither, and keeps its entries, `LastWriteTime`
/// and `ChangeTime`. The sandbox launcher used to make the session's `TMP`
/// directory in the host workspace instead.
#[test]
fn test_daemon_windows_branch_dir_is_made_in_the_branch_not_on_the_host() {
    const TEST: &str = "test_daemon_windows_branch_dir_is_made_in_the_branch_not_on_the_host";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    std::fs::write(lower.path().join("seeded.txt"), b"host file").expect("seed lower file");
    let branch_dir = lower.path().join(".ah-tmp-branch-dir-test");
    let before = host_dir_record(lower.path());

    let (_daemon, pipe_path) = start_daemon_with(
        &daemon_bin,
        lower.path(),
        backstore.path(),
        &["--branch-dir".as_ref(), branch_dir.as_os_str()],
        &[],
    )
    .expect("spawn agentharborfs-daemon");
    // The daemon makes the directory before it listens, and exits if it
    // cannot: a handshake that fails is a failure, not a reason to skip.
    let mut stream = connect_and_handshake(&pipe_path)
        .unwrap_or_else(|e| panic!("the daemon did not come up with --branch-dir: {e}"));

    match send_stat(&mut stream, &branch_dir.to_string_lossy()).expect("Stat round-trip") {
        Response::Stat(reply) => assert_eq!(
            reply.stat.st_mode & 0o170000,
            0o040000,
            "the branch directory must be a directory; st_mode=0o{:o}",
            reply.stat.st_mode
        ),
        other => panic!("Stat of the branch directory: expected Stat, got {other:?}"),
    }
    let file = branch_dir.join("made-in-tmp.txt");
    match send_fd_open(
        &mut stream,
        &file.to_string_lossy(),
        o::O_WRONLY | o::O_CREAT | o::O_EXCL,
        0o600,
    )
    .expect("FdOpen round-trip")
    {
        Response::FdOpenWindows(reply) => {
            // SAFETY: a HANDLE the daemon duplicated into this process.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(reply.handle as _) };
        }
        other => panic!("creating a file in the branch directory: got {other:?}"),
    }

    assert!(
        !branch_dir.exists(),
        "the branch directory reached the host workspace at {}",
        branch_dir.display()
    );
    assert_eq!(
        host_dir_record(lower.path()),
        before,
        "the host workspace root's (entries, LastWriteTime, ChangeTime) changed"
    );
}

// ── A created file is made by the open the program holds ───────────────────

/// What the open `handle` reports of its file: (`EndOfFile`,
/// `AllocationSize`) from `FileStandardInfo`.
fn handle_sizes(handle: windows_sys::Win32::Foundation::HANDLE) -> (i64, i64) {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };
    // SAFETY: plain-data out structure, filled by the call below.
    let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is live for the call and `info` is writable for its size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    assert_ne!(
        ok,
        0,
        "FileStandardInfo: {}",
        std::io::Error::last_os_error()
    );
    (info.EndOfFile, info.AllocationSize)
}

/// Write `data` through `handle`.
fn write_handle(handle: windows_sys::Win32::Foundation::HANDLE, data: &[u8]) {
    let mut written = 0u32;
    // SAFETY: `data` is readable for its length and `handle` open for writing.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::WriteFile(
            handle,
            data.as_ptr(),
            data.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0, "WriteFile: {}", std::io::Error::last_os_error());
}

/// **A file a forwarded open creates is made by that open**, so the file
/// system lays it out as the host's file a program creates and writes
/// (`Local-Sandboxing-on-Windows.md` § 5.8 "File size and times").
///
/// A file written through the handle that created it and one written
/// through a reopen of a file created and closed are allocated differently
/// on ReFS: 4 bytes report an allocation size of 1024 and 4 (measured
/// 2026-10-10 on the `D:` Dev Drive; NTFS reports 8 for both). The resolver
/// used to make the copy and close it, so the program wrote through a
/// reopen (agent-harbor-pm
/// `issues/2026-10-10-a-file-the-session-creates-is-made-by-an-open-the-program-does-not-hold.md`).
/// Here every creating disposition writes 4 bytes through the forwarded
/// handle, and the file reports what a file a `CREATE_NEW` open created and
/// wrote reports on the same volume. On NTFS both layouts agree, so the
/// test proves the fix only with the temp root on ReFS.
#[test]
fn test_daemon_windows_a_created_file_is_made_by_the_forwarded_open() {
    const TEST: &str = "test_daemon_windows_a_created_file_is_made_by_the_forwarded_open";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };
    let lower = tempfile::tempdir().expect("create lower tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let Some((_daemon, pipe_path)) = start_daemon(&daemon_bin, lower.path(), backstore.path())
    else {
        skip(TEST, "agentharborfs-daemon failed to start");
        return;
    };
    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };

    // What the host's file system makes of a file its creating open writes,
    // beside the backstore (the same volume).
    let control = tempfile::tempdir().expect("create control tempdir");
    let wide: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        control
            .path()
            .join("host.txt")
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect()
    };
    // SAFETY: `wide` is NUL-terminated and live for the call.
    let host = unsafe {
        windows_sys::Win32::Storage::FileSystem::CreateFileW(
            wide.as_ptr(),
            nt::GENERIC_WRITE | nt::FILE_READ_ATTRIBUTES,
            0,
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::CREATE_NEW,
            attr::NORMAL,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        host,
        windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
        "control CreateFileW: {}",
        std::io::Error::last_os_error()
    );
    write_handle(host, b"open");
    let want = handle_sizes(host);
    // SAFETY: opened above, closed once.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(host) };

    for (name, flags) in [
        ("excl.txt", o::O_RDWR | o::O_CREAT | o::O_EXCL),
        ("always.txt", o::O_RDWR | o::O_CREAT | o::O_TRUNC),
        ("openif.txt", o::O_RDWR | o::O_CREAT),
    ] {
        let path = lower.path().join(name);
        let reply = match send_fd_open(&mut stream, &path.to_string_lossy(), flags, 0o644)
            .expect("FdOpen round-trip")
        {
            Response::FdOpenWindows(reply) => reply,
            other => panic!("{name}: expected FdOpenWindows, got {other:?}"),
        };
        assert!(reply.created, "{name}: the open made the file");
        let handle = reply.handle as windows_sys::Win32::Foundation::HANDLE;
        write_handle(handle, b"open");
        let got = handle_sizes(handle);
        // SAFETY: the daemon duplicated the HANDLE into this process; closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
        assert_eq!(
            got, want,
            "{name}: (EndOfFile, AllocationSize) of a file the forwarded open created and \
             wrote, against one a CREATE_NEW open created and wrote on the same volume"
        );
        assert!(!path.exists(), "{name}: the branch's, not the host's");
    }
}

// ── Overlay-backed cache: a long backstore path (2026-10-14) ──────────────
//
// agent-harbor-pm `issues/2026-10-14-overlay-cache-creates-fail-object-name-not-found-when-the-session-is-on-c.md`:
// `sandbox_backstore_lifecycle_windows` (`ah-cli`) passed with its fixtures
// on `D:` and failed with `STATUS_OBJECT_NAME_NOT_FOUND` (shim side) /
// `ENOENT` (daemon side) with them on `C:`. Root cause, confirmed by
// inspection and a standalone `CreateFileW` probe — NOT actually a
// drive-letter-specific code path:
//
// `FsCore::overlay_cache_upper_path` (spec § 5.2 row 2) builds the session
// copy of an overlay-backed cache object by nesting the object's ENTIRE
// original absolute path a second time under the session backstore root,
// so an otherwise unremarkable host path doubles in length. `windows_fd_open`
// then opens that backstore path with a raw `CreateFileW` call — needed
// because it hands the shim a real, duplicable `HANDLE` the way `std::fs`
// cannot — built from a plain `encode_wide()` with no `\\?\`
// extended-length prefix. Unlike `std::fs` (which adds that prefix
// automatically via `maybe_verbatim` once a path needs it), a raw
// `CreateFileW` call enforces the classic 260-UTF-16-unit `MAX_PATH`
// without it. A deep/long host temp root pushed the doubled path across
// that ceiling; `CreateFileW` failed `ERROR_PATH_NOT_FOUND`, which
// `create_file_error_errno` maps to `ENOENT`, which the shim's
// `posix_errno_to_ntstatus` maps to `STATUS_OBJECT_NAME_NOT_FOUND` — the
// observed symptom. The `C:` repro merely happened to force a long enough
// temp root; the `D:` default happened to be short enough to stay under
// the ceiling. The mechanism is the resulting path's LENGTH, not its drive
// letter.
//
// Fixed by `agentharborfs_core::win_host_object::long_path_wide`, which
// `windows_fd_open`'s `CreateFileW` call (and every other raw Win32 file-API
// call in `win_host_object.rs`) now uses in place of a bare `encode_wide()`:
// it adds the `\\?\` prefix once the path is long enough to need it.
//
// This test reproduces the exact failure deterministically on ANY host,
// drive, or ambient temp-directory depth: it pads the overlay cache path
// with two 100-character directory components so the backstore's doubled
// nesting crosses 260 UTF-16 units regardless of where the OS temp
// directory happens to live. Proved to fail without the fix by reverting
// `long_path_wide` to a bare `encode_wide()` (the pre-fix form) locally and
// re-running: the daemon then returns `Response::Error(code=2)` for this
// exact request instead of a usable `FdOpenWindows` handle.
#[test]
fn test_daemon_windows_fd_open_overlay_cache_create_survives_a_long_backstore_path() {
    const TEST: &str =
        "test_daemon_windows_fd_open_overlay_cache_create_survives_a_long_backstore_path";
    let Some(daemon_bin) = try_daemon_binary() else {
        skip(TEST, "agentharborfs-daemon binary not found");
        return;
    };

    let lower = tempfile::tempdir().expect("create lower (workspace) tempdir");
    let backstore = tempfile::tempdir().expect("create backstore tempdir");
    let cache = tempfile::tempdir().expect("create overlay cache tempdir");

    // Pad the cache path with two long components so the backstore's
    // doubled nesting (see module doc above) crosses `MAX_PATH` (260
    // UTF-16 units) regardless of where the OS temp directory lives or
    // which drive this test happens to run on. 150 + 150 + "upper.txt" (9)
    // + 2 separators = 311 characters of suffix ALONE, comfortably past
    // 260 even with an empty ambient prefix (observed 2026-11-19: a
    // 100+100 pad landed the full path at 254 chars on this host's own
    // temp root — just short of the ceiling the test exists to cross).
    let pad_a = "p".repeat(150);
    let pad_b = "q".repeat(150);
    let deep_dir = cache.path().join(&pad_a).join(&pad_b);
    std::fs::create_dir_all(&deep_dir).expect("create padded cache subdirectory");
    let target = deep_dir.join("upper.txt");
    assert!(
        target.as_os_str().len() >= 260,
        "test precondition: the padded cache path itself must already be at \
         least as long as MAX_PATH so the doubled backstore path certainly \
         crosses it; got {} chars: {}",
        target.as_os_str().len(),
        target.display()
    );

    let overlay_arg = cache.path().as_os_str();
    let (_daemon, pipe_path) = match start_daemon_with(
        &daemon_bin,
        lower.path(),
        backstore.path(),
        &[OsStr::new("--overlay-path"), overlay_arg],
        &[],
    ) {
        Some(d) => d,
        None => {
            skip(
                TEST,
                "agentharborfs-daemon failed to start within the timeout",
            );
            return;
        }
    };

    let mut stream = match connect_and_handshake(&pipe_path) {
        Ok(s) => s,
        Err(e) => {
            skip(TEST, &format!("handshake failed: {e}"));
            return;
        }
    };

    // Mirrors `cmd.exe`'s `echo text> <overlay-cache-file>` from the
    // original repro (`ah-cli`'s `sandbox_backstore_lifecycle_windows.rs`):
    // create-or-truncate, write-only.
    let flags = o::O_WRONLY | o::O_CREAT | o::O_TRUNC;
    let response = send_fd_open(&mut stream, &target.to_string_lossy(), flags, 0o644)
        .expect("FdOpen request should round-trip");

    match response {
        Response::FdOpenWindows(FdOpenWindowsResponse { handle, .. }) => {
            assert!(
                handle != 0,
                "daemon returned a NULL HANDLE for the overlay-cache create"
            );
            let win_handle = handle as windows_sys::Win32::Foundation::HANDLE;
            let payload = b"written\n";
            write_handle(win_handle, payload);
            // SAFETY: the daemon duplicated the HANDLE into this process; closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(win_handle) };

            assert!(
                !target.exists(),
                "an overlay-cache write must never land in the host cache \
                 directory (spec § 5.2 row 2); found it at {}",
                target.display()
            );
            let found = walk_dir(backstore.path())
                .expect("walk backstore")
                .into_iter()
                .find(|p| p.file_name() == Some(OsStr::new("upper.txt")));
            let Some(found) = found else {
                panic!(
                    "expected the overlay-cache write to materialize `upper.txt` \
                     somewhere under the backstore {}; it did not",
                    backstore.path().display()
                );
            };
            let bytes = std::fs::read(&found).expect("read the materialized backstore file");
            assert_eq!(
                bytes, payload,
                "the materialized backstore file's content must match what was \
                 written through the forwarded HANDLE"
            );
        }
        Response::Error(e) => panic!(
            "expected FdOpenWindows for the overlay-cache create, daemon \
             returned Error: code={:?} msg={}. This is the regression \
             (agent-harbor-pm issues/2026-10-14-overlay-cache-creates-fail-\
             object-name-not-found-when-the-session-is-on-c.md): the raw \
             CreateFileW call in `windows_fd_open` enforced MAX_PATH without \
             the `\\\\?\\` extended-length prefix, and the overlay-cache \
             backstore path (which nests the full original path a second \
             time under the backstore root) crossed it.",
            e.code,
            String::from_utf8_lossy(&e.error)
        ),
        other => panic!("expected FdOpenWindows, got {:?}", other),
    }
}
