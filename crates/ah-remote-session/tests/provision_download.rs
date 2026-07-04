// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 verification tests: binary provisioning via internet download.
//!
//! These prove the §4.3 download-on-target path end-to-end over a *real*
//! `ssh localhost` (the `LocalSshd` loopback fixture) and a *real* HTTP server
//! stood up in-process. Nothing about the download is mocked: the remote target
//! runs `curl`/`wget` against the test server, the artifact lands on the remote
//! with the right bytes, and its SHA-256 is verified on the target before it is
//! accepted. A checksum mismatch is rejected.
//!
//! Verification tests:
//!   * `provision_download_from_url_checksum_verified`
//!   * `provision_prefers_local_then_falls_back_to_download`
//!
//! @tag ah-remote-session ssh-remote-sessions m11 provision download loopback
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshConfig, SshRemoteExecutor};
use ah_remote_session::deploy::{
    DownloadDescriptor, ProvisionMethod, ProvisionSource, provision_daemon, sha256_bytes,
};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// A minimal single-route HTTP/1.1 server that serves one byte payload at
/// `GET /<name>` on a loopback port. It is intentionally tiny (std only) so the
/// test has a *real* HTTP endpoint for the remote target to `curl`/`wget`
/// without pulling in a web framework. It counts the number of successful body
/// transfers so the test can assert "no download happened on a cache hit".
struct TestHttpServer {
    port: u16,
    hits: Arc<AtomicUsize>,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestHttpServer {
    /// Bind to an ephemeral loopback port and serve `payload` at `GET /<name>`.
    fn start(name: &'static str, payload: Vec<u8>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let hits = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let hits_thread = Arc::clone(&hits);
        let shutdown_thread = Arc::clone(&shutdown);
        // The listener is non-blocking-polled so the thread can exit on shutdown.
        listener.set_nonblocking(true)?;
        let thread = std::thread::spawn(move || {
            let route = format!("GET /{name} ");
            loop {
                if shutdown_thread.load(Ordering::SeqCst) {
                    return;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        Self::handle(stream, &route, &payload, &hits_thread);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        });

        Ok(Self {
            port,
            hits,
            shutdown,
            thread: Some(thread),
        })
    }

    fn handle(mut stream: TcpStream, route: &str, payload: &[u8], hits: &Arc<AtomicUsize>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        // Read the request line + headers (until CRLFCRLF). A small buffer is
        // plenty for a GET with no body.
        let mut buf = [0u8; 2048];
        let mut req = Vec::new();
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    if req.len() > 16 * 1024 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let head = String::from_utf8_lossy(&req);
        let response = if head.starts_with(route) {
            hits.fetch_add(1, Ordering::SeqCst);
            let mut r = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .into_bytes();
            r.extend_from_slice(payload);
            r
        } else {
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        };
        let _ = stream.write_all(&response);
        let _ = stream.flush();
    }

    fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }

    fn body_transfers(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Ensure SSH ControlMaster / scratch paths land under a short directory (the
/// AF_UNIX path cap is ~104 bytes; the harness's default TMPDIR is too long).
fn use_short_socket_tmpdir() {
    let dir = std::path::PathBuf::from("/tmp");
    // SAFETY: nextest runs each test as an independent process (single profile).
    unsafe {
        std::env::set_var("TMPDIR", &dir);
    }
}

/// Assert the (loopback) target has at least one downloader. The remote target
/// here is `localhost` — the same machine running the test — so requiring
/// `curl`/`wget` is honest: a missing tool is a real environment failure for the
/// download path, not a reason to silently pass. (Skipping is forbidden by the
/// no-vacuous-tests rule.)
async fn assert_remote_has_downloader(executor: &SshRemoteExecutor) {
    let out = executor
        .exec(
            "command -v curl >/dev/null 2>&1 || command -v wget >/dev/null 2>&1; echo $?",
            Duration::from_secs(15),
        )
        .await
        .expect("probe downloader");
    assert_eq!(
        out.stdout_trimmed(),
        "0",
        "loopback target must have curl or wget to exercise the download path"
    );
}

/// The target fetches the daemon from a (test-local) HTTP server, verifies the
/// checksum, and the artifact lands on the remote with the right bytes. A
/// checksum mismatch is rejected.
///
/// @tag ah-remote-session ssh-remote-sessions m11 provision download loopback
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn provision_download_from_url_checksum_verified() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let executor = SshRemoteExecutor::new(sshd.remote_host(), SshConfig::for_testing())
        .await
        .expect("ssh executor");

    assert_remote_has_downloader(&executor).await;

    // A small, distinctive artifact and its real SHA-256.
    let artifact: Vec<u8> =
        b"#!/bin/sh\necho ah-remote-session-daemon downloaded artifact\n".to_vec();
    let sha = sha256_bytes(&artifact);
    let server =
        TestHttpServer::start("ah-remote-session-daemon", artifact.clone()).expect("http server");
    let url = server.url("ah-remote-session-daemon");

    // Unique per-test scratch + cache namespace on the remote so reruns are clean.
    let scratch = format!("/tmp/ah-m11-dl-{}", std::process::id());
    executor
        .exec(&format!("mkdir -p {scratch}"), Duration::from_secs(15))
        .await
        .unwrap();
    let remote_path = format!("{scratch}/ah-remote-session-daemon");

    // Point XDG_CACHE_HOME at a per-test dir so the cache assertions below are
    // isolated. We pass it by exporting it for the remote shell via the session
    // env is not available here; instead we clear any prior cache entry by using
    // a unique version label that keys the cache path.
    let version = format!("test-{}", std::process::id());

    // 1. Download succeeds and verifies the checksum.
    let source = ProvisionSource::Download {
        url: url.clone(),
        sha256: sha.clone(),
        version: Some(version.clone()),
    };
    let method = provision_daemon(
        &executor,
        "ah-remote-session-daemon",
        None, // no local binary: this is the pure-download path
        &source,
        &remote_path,
    )
    .await
    .expect("download provision should succeed");
    assert_eq!(
        method,
        ProvisionMethod::Downloaded,
        "first provision downloads the artifact"
    );
    assert_eq!(
        server.body_transfers(),
        1,
        "exactly one HTTP body transfer for the first download"
    );

    // The artifact landed on the remote with the expected checksum.
    let remote_sum = executor
        .exec(&format!("sha256sum {remote_path}"), Duration::from_secs(30))
        .await
        .unwrap();
    let remote_hash = remote_sum.stdout_trimmed().split_whitespace().next().unwrap().to_string();
    assert_eq!(
        remote_hash, sha,
        "remote artifact checksum matches the expected"
    );

    // 2. Cache hit: a second provision of the same version+checksum reuses the
    //    on-target cache and performs NO new HTTP download.
    let remote_path2 = format!("{scratch}/daemon-2");
    let method2 = provision_daemon(
        &executor,
        "ah-remote-session-daemon",
        None,
        &source,
        &remote_path2,
    )
    .await
    .expect("second provision should hit cache");
    assert_eq!(
        method2,
        ProvisionMethod::DownloadCacheHit,
        "second provision reuses the cached, checksum-valid artifact"
    );
    assert_eq!(
        server.body_transfers(),
        1,
        "cache hit performs no additional HTTP download"
    );

    // 3. Checksum mismatch is rejected: same URL, wrong expected checksum, fresh
    //    version label (so it is not served from the cache above).
    let bad_sha = sha256_bytes(b"a totally different expected artifact");
    let bad_source = ProvisionSource::Download {
        url: url.clone(),
        sha256: bad_sha,
        version: Some(format!("{version}-bad")),
    };
    let remote_path3 = format!("{scratch}/daemon-3");
    let err = provision_daemon(
        &executor,
        "ah-remote-session-daemon",
        None,
        &bad_source,
        &remote_path3,
    )
    .await
    .expect_err("a checksum mismatch must be rejected, not launched");
    let msg = err.to_string();
    assert!(
        msg.contains("checksum mismatch"),
        "error should be a checksum mismatch, got: {msg}"
    );
    // The bad artifact must NOT be placed into the scratch dir.
    let exists = executor
        .exec(
            &format!("test -f {remote_path3} && echo yes || echo no"),
            Duration::from_secs(15),
        )
        .await
        .unwrap();
    assert_eq!(
        exists.stdout_trimmed(),
        "no",
        "a checksum-rejected artifact must not land in the scratch dir"
    );

    // Cleanup scratch + the per-test cache entries.
    let _ = executor.exec(&format!("rm -rf {scratch}"), Duration::from_secs(15)).await;
    let _ = executor
        .exec(
            &format!(
                "rm -f \"${{XDG_CACHE_HOME:-$HOME/.cache}}\"/agent-harbor/remote-bin/ah-remote-session-daemon-{version}*"
            ),
            Duration::from_secs(15),
        )
        .await;
}

/// With `Auto`: when a matching local binary exists it is SCP-uploaded (no
/// download); when absent (no usable local path) the download fallback runs.
///
/// @tag ah-remote-session ssh-remote-sessions m11 provision policy loopback
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn provision_prefers_local_then_falls_back_to_download() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let executor = SshRemoteExecutor::new(sshd.remote_host(), SshConfig::for_testing())
        .await
        .expect("ssh executor");

    assert_remote_has_downloader(&executor).await;

    let artifact: Vec<u8> = b"#!/bin/sh\necho downloaded fallback artifact\n".to_vec();
    let sha = sha256_bytes(&artifact);
    let server =
        TestHttpServer::start("ah-remote-session-daemon", artifact.clone()).expect("http server");
    let url = server.url("ah-remote-session-daemon");

    let scratch = format!("/tmp/ah-m11-auto-{}", std::process::id());
    executor
        .exec(&format!("mkdir -p {scratch}"), Duration::from_secs(15))
        .await
        .unwrap();

    let version = format!("auto-{}", std::process::id());
    let fallback = DownloadDescriptor {
        url: url.clone(),
        sha256: sha.clone(),
        version: Some(version.clone()),
    };
    let source = ProvisionSource::Auto {
        fallback: Some(fallback),
    };

    // (a) Local binary present → SCP upload, NO download.
    let mut local = tempfile::NamedTempFile::new().unwrap();
    let local_bytes = b"local-daemon-binary-bytes-distinct-from-download".to_vec();
    local.write_all(&local_bytes).unwrap();
    let local_path = local.path().to_path_buf();
    let remote_local = format!("{scratch}/from-local");

    let method_local = provision_daemon(
        &executor,
        "ah-remote-session-daemon",
        Some(local_path.as_path()),
        &source,
        &remote_local,
    )
    .await
    .expect("Auto with a present local binary should SCP-upload");
    assert!(
        matches!(method_local, ProvisionMethod::LocalUpload(_)),
        "Auto must prefer the local binary (SCP), got {method_local:?}"
    );
    assert_eq!(
        server.body_transfers(),
        0,
        "no HTTP download must happen when a local binary is present"
    );
    // The uploaded bytes are the local ones, not the server's.
    let uploaded = executor
        .exec(
            &format!("sha256sum {remote_local}"),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
    let uploaded_hash = uploaded.stdout_trimmed().split_whitespace().next().unwrap().to_string();
    assert_eq!(
        uploaded_hash,
        sha256_bytes(&local_bytes),
        "the SCP path uploaded the LOCAL binary"
    );

    // (b) No usable local binary (missing path) → download fallback runs.
    let missing = std::path::PathBuf::from("/nonexistent/ah-remote-session-daemon-arch-mismatch");
    let remote_dl = format!("{scratch}/from-download");
    let method_dl = provision_daemon(
        &executor,
        "ah-remote-session-daemon",
        Some(missing.as_path()),
        &source,
        &remote_dl,
    )
    .await
    .expect("Auto with no usable local binary should download");
    assert_eq!(
        method_dl,
        ProvisionMethod::Downloaded,
        "Auto must fall back to download when no local binary is usable"
    );
    assert_eq!(
        server.body_transfers(),
        1,
        "the fallback performed exactly one HTTP download"
    );
    // The downloaded artifact landed with the server's checksum.
    let dl_sum = executor
        .exec(&format!("sha256sum {remote_dl}"), Duration::from_secs(30))
        .await
        .unwrap();
    let dl_hash = dl_sum.stdout_trimmed().split_whitespace().next().unwrap().to_string();
    assert_eq!(
        dl_hash, sha,
        "the download path fetched the server artifact"
    );

    // Cleanup.
    let _ = executor.exec(&format!("rm -rf {scratch}"), Duration::from_secs(15)).await;
    let _ = executor
        .exec(
            &format!(
                "rm -f \"${{XDG_CACHE_HOME:-$HOME/.cache}}\"/agent-harbor/remote-bin/ah-remote-session-daemon-{version}*"
            ),
            Duration::from_secs(15),
        )
        .await;
}
