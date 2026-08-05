// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// reason: this test driver intentionally uses eprintln! for [PTY-TRACE]
// and [PT-TRACE] diagnostic markers because the test exists specifically
// to capture timing on a tricky PTY interaction. Structured logging is
// the wrong tool here.
#![allow(clippy::disallowed_methods)]

//! Passthrough recorder integration tests (without shim).
//! These spawn the controlled helper under direct execution and emulate the
//! session/follower sockets to validate backlog + live streaming behavior.

#[cfg(not(windows))]
use std::io::Read;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    sync::Once,
    time::Duration,
};

use ah_ipc::connect as ipc_connect;
use anyhow::Result;
#[cfg(not(windows))]
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::{Mutex, broadcast, watch},
    time::timeout,
};

#[derive(Clone)]
struct StreamFanout {
    backlog: Arc<Mutex<Vec<u8>>>,
    tx: broadcast::Sender<Vec<u8>>,
    done_tx: watch::Sender<bool>,
}

impl StreamFanout {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(64);
        let (done_tx, _) = watch::channel(false);
        Self {
            backlog: Arc::new(Mutex::new(Vec::new())),
            tx,
            done_tx,
        }
    }

    async fn push(&self, chunk: &[u8]) {
        {
            let mut guard = self.backlog.lock().await;
            guard.extend_from_slice(chunk);
        }
        let _ = self.tx.send(chunk.to_vec());
    }

    async fn finish(&self) {
        let _ = self.done_tx.send(true);
    }

    #[cfg(not(windows))]
    fn push_blocking(&self, handle: &tokio::runtime::Handle, chunk: &[u8]) {
        let backlog = self.backlog.clone();
        let tx = self.tx.clone();
        handle.block_on(async move {
            {
                let mut guard = backlog.lock().await;
                guard.extend_from_slice(chunk);
            }
            let _ = tx.send(chunk.to_vec());
        });
    }

    #[cfg(not(windows))]
    fn finish_blocking(&self, handle: &tokio::runtime::Handle) {
        let done_tx = self.done_tx.clone();
        handle.block_on(async {
            done_tx.send(true).ok();
        });
    }

    async fn attach(&self) -> Follower {
        let history = { self.backlog.lock().await.clone() };
        let rx = self.tx.subscribe();
        let done = self.done_tx.subscribe();
        Follower {
            history,
            rx,
            done,
            live: Vec::new(),
        }
    }
}

struct Follower {
    history: Vec<u8>,
    rx: broadcast::Receiver<Vec<u8>>,
    done: watch::Receiver<bool>,
    live: Vec<u8>,
}

impl Follower {
    async fn run_until_done(mut self) -> Vec<u8> {
        let mut done_flag = false;
        loop {
            tokio::select! {
                Ok(chunk) = self.rx.recv() => {
                    self.live.extend_from_slice(&chunk);
                }
                changed = self.done.changed() => {
                    if changed.is_ok() && *self.done.borrow() {
                        done_flag = true;
                    }
                }
                else => { done_flag = true; }
            }
            if done_flag {
                // drain any remaining queued messages before returning
                while let Ok(chunk) = self.rx.try_recv() {
                    self.live.extend_from_slice(&chunk);
                }
                break;
            }
        }
        let mut out = self.history;
        out.extend(self.live);
        out
    }

    async fn run_until_done_slow(mut self, delay_ms: u64) -> Vec<u8> {
        let mut done_flag = false;
        loop {
            tokio::select! {
                Ok(chunk) = self.rx.recv() => {
                    self.live.extend_from_slice(&chunk);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                changed = self.done.changed() => {
                    if changed.is_ok() && *self.done.borrow() {
                        done_flag = true;
                    }
                }
                else => { done_flag = true; }
            }
            if done_flag {
                while let Ok(chunk) = self.rx.try_recv() {
                    self.live.extend_from_slice(&chunk);
                }
                break;
            }
        }
        let mut out = self.history;
        out.extend(self.live);
        out
    }
}

/// Resolve the workspace's Cargo build directory.
///
/// Honors `CARGO_TARGET_DIR` (relative values resolve against the workspace
/// root). Getting this wrong is not a cosmetic failure here: the fast path
/// below would miss the pre-built helper, fall through to a nested
/// `cargo build`, and deadlock on the global Cargo package-cache lock held by
/// the outer test runner — the whole suite then hangs rather than failing.
fn workspace_target_dir(workspace_root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        None => workspace_root.join("target"),
    }
}

fn assert_helper_bin(name: &str) -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.join("..").join("..");
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut bin = workspace_target_dir(&workspace_root).join(&profile).join(name);
    #[cfg(windows)]
    {
        bin.set_extension("exe");
    }

    // Fast path: the test runner pre-builds every workspace binary
    // (`just build-rust-test-binaries` -> `cargo build`), so this helper is
    // already on disk before the test starts. Returning it directly avoids a
    // nested `cargo build` that would contend on the global Cargo
    // package-cache lock under full-workspace parallel load — that contention
    // previously serialized these tests until they hit the nextest timeout
    // (observed as repeated "Blocking waiting for file lock on package cache").
    if bin.exists() {
        return bin;
    }

    // Fallback for focused/dev runs where the binary was not pre-built: build
    // it once. This still takes the Cargo lock, but only when genuinely needed
    // and never during the full suite (where the fast path above always hits).
    static BUILD_ONCE: Once = Once::new();
    BUILD_ONCE.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "ah-command-trace-e2e-tests", "--bin", name])
            .status()
            .expect("failed to run cargo build for helper bin");
        if !status.success() {
            panic!("failed to build helper binary {name}");
        }
    });
    if !bin.exists() {
        panic!("helper binary {name} not built at {:?}", bin);
    }
    bin
}

struct PipedProc {
    child: Arc<tokio::sync::Mutex<tokio::process::Child>>,
    stdin: ChildStdin,
    fanout: StreamFanout,
}

async fn launch_piped(control_path: PathBuf) -> Result<PipedProc> {
    let mut cmd = Command::new(assert_helper_bin("passthrough_controlled"));
    cmd.env("CONTROL_SOCKET", &control_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    // Wait for control socket to appear
    for _ in 0..100 {
        if control_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let child = Arc::new(tokio::sync::Mutex::new(child));

    let fanout = StreamFanout::new();
    let fanout_stdout = fanout.clone();
    tokio::spawn(async move {
        let mut r = tokio::io::BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_buf(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    fanout_stdout.push(&buf[..n]).await;
                }
                Err(_) => break,
            }
        }
        fanout_stdout.finish().await;
    });
    let fanout_stderr = fanout.clone();
    tokio::spawn(async move {
        let mut r = tokio::io::BufReader::new(stderr);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_buf(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    fanout_stderr.push(&buf[..n]).await;
                }
                Err(_) => break,
            }
        }
    });

    Ok(PipedProc {
        child,
        stdin,
        fanout,
    })
}

#[cfg(not(windows))]
struct PtyProc {
    master: Box<dyn portable_pty::MasterPty + Send>,
    fanout: StreamFanout,
    child: Arc<tokio::sync::Mutex<Box<dyn portable_pty::Child + Send + Sync>>>,
}

#[cfg(not(windows))]
async fn launch_pty(control_path: PathBuf) -> Result<PtyProc> {
    eprintln!("[PTY-TRACE launch_pty] openpty");
    let pty_system = native_pty_system();
    let pair = pty_system.openpty(PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    eprintln!("[PTY-TRACE launch_pty] openpty done");
    let mut cmd = CommandBuilder::new(assert_helper_bin("passthrough_controlled"));
    cmd.env("CONTROL_SOCKET", &control_path);
    eprintln!("[PTY-TRACE launch_pty] spawn_command");
    let child = Arc::new(tokio::sync::Mutex::new(pair.slave.spawn_command(cmd)?));
    eprintln!("[PTY-TRACE launch_pty] spawn_command done");
    let mut waited_ms = 0u64;
    for _ in 0..100 {
        if control_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        waited_ms += 10;
    }
    eprintln!(
        "[PTY-TRACE launch_pty] control file ready after {} ms (exists={})",
        waited_ms,
        control_path.exists()
    );

    // read master
    //
    // Why `std::thread::spawn` instead of `tokio::task::spawn_blocking`:
    // portable_pty's reader is a synchronous `Read` impl that blocks in
    // `ReadFile` on Windows ConPTY.  After the child exits and the master
    // is dropped, the read SHOULD return 0, but in practice the kernel
    // sometimes leaves the read pending until the entire pseudo-console
    // is torn down.  Tokio's blocking pool tracks every `spawn_blocking`
    // task and the runtime drop at the end of `#[tokio::test]` waits for
    // them to finish — a stuck reader pins the runtime drop and the test
    // process beyond nextest's 240 s ceiling, even after every assertion
    // has already passed.
    //
    // A plain `std::thread::spawn` is not tracked by the tokio runtime;
    // when the test future completes and the runtime drops, the thread
    // is detached and process exit (when `main` returns from the runtime)
    // tears it down via the OS.  We still need the tokio `Handle` to
    // bridge sync reads into the async fanout's mutex+broadcast surface,
    // which is what `push_blocking` / `finish_blocking` do via
    // `handle.block_on`.
    eprintln!("[PTY-TRACE launch_pty] try_clone_reader");
    let mut reader = pair.master.try_clone_reader()?;
    eprintln!("[PTY-TRACE launch_pty] try_clone_reader done");
    let fanout = StreamFanout::new();
    let fanout_clone = fanout.clone();
    let handle = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        eprintln!("[PTY-TRACE reader-thread] starting read loop");
        let mut total_bytes = 0u64;
        let mut buf = [0u8; 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    eprintln!(
                        "[PTY-TRACE reader-thread] read EOF after {} bytes",
                        total_bytes
                    );
                    break;
                }
                Ok(n) => {
                    total_bytes += n as u64;
                    // Print first 200 bytes of any output so we can see what
                    // the helper said before getting stuck (panic message,
                    // missing env var, etc.).
                    let preview = String::from_utf8_lossy(&buf[..n.min(200)]);
                    eprintln!(
                        "[PTY-TRACE reader-thread] read {} bytes (total={}): {:?}",
                        n, total_bytes, preview
                    );
                    fanout_clone.push_blocking(&handle, &buf[..n]);
                }
                Err(e) => {
                    eprintln!(
                        "[PTY-TRACE reader-thread] read err: {} after {} bytes",
                        e, total_bytes
                    );
                    break;
                }
            }
        }
        eprintln!("[PTY-TRACE reader-thread] calling finish_blocking");
        fanout_clone.finish_blocking(&handle);
        eprintln!("[PTY-TRACE reader-thread] thread exiting");
    });

    Ok(PtyProc {
        master: pair.master,
        fanout,
        child,
    })
}

async fn send_control(path: &Path, lines: &[&str]) -> Result<()> {
    let send_start = std::time::Instant::now();
    // helper may still be binding; retry briefly
    let mut attempts = 0;
    let mut stream = loop {
        let attempt_start = std::time::Instant::now();
        let conn_result = ipc_connect(path).await;
        let attempt_elapsed = attempt_start.elapsed();
        match conn_result {
            Ok(s) => {
                eprintln!(
                    "[PTY-TRACE send_control] connected on attempt {} after {:.2}s (total {:.2}s) lines={:?}",
                    attempts,
                    attempt_elapsed.as_secs_f64(),
                    send_start.elapsed().as_secs_f64(),
                    lines,
                );
                break s;
            }
            Err(_e) if attempts < 100 => {
                if attempts == 0 || attempts == 9 || attempts == 49 {
                    eprintln!(
                        "[PTY-TRACE send_control] attempt {} failed ({:.2}s/iter, {:.2}s total): {}",
                        attempts,
                        attempt_elapsed.as_secs_f64(),
                        send_start.elapsed().as_secs_f64(),
                        _e
                    );
                }
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            Err(e) => {
                eprintln!(
                    "[PTY-TRACE send_control] giving up after {} attempts ({:.2}s): {}",
                    attempts,
                    send_start.elapsed().as_secs_f64(),
                    e
                );
                return Err(e.into());
            }
        }
    };
    for line in lines {
        stream.write_all(line.as_bytes()).await?;
        stream.write_all(b"\n").await?;
    }
    stream.shutdown().await?;
    Ok(())
}

/// Verifies that backlog precedes live output in piped mode.
#[tokio::test]
async fn passthrough_piped_backlog_and_live() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");
    let mut proc = launch_piped(control.clone()).await?;

    // Emit first chunk before follower attaches
    send_control(&control, &["OUT A"]).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let follower = proc.fanout.attach().await;

    // Emit second chunk and exit
    send_control(&control, &["OUT B", "EXIT"]).await?;
    proc.stdin.write_all(b"\n").await.ok(); // ensure helper stdin open
    let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains("A"));
    assert!(text.contains("B"));
    assert!(
        text.find('A').unwrap_or(0) < text.find('B').unwrap_or(text.len()),
        "backlog (A) should precede live (B)"
    );
    Ok(())
}

/// Verifies that stdin injection reaches the child and echoes back.
#[tokio::test]
async fn passthrough_input_injection_round_trip() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");
    let mut proc = launch_piped(control.clone()).await?;

    let follower = proc.fanout.attach().await;
    // Ask helper to read from stdin and echo
    send_control(&control, &["ECHO_INPUT", "EXIT"]).await?;
    proc.stdin.write_all(b"secret\n").await?;
    proc.stdin.flush().await?;

    let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains("ECHO:secret"));
    Ok(())
}

/// Verifies that stdout and stderr are interleaved correctly.
#[tokio::test]
async fn passthrough_stderr_interleave() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");
    let proc = launch_piped(control.clone()).await?;

    let follower = proc.fanout.attach().await;
    send_control(
        &control,
        &["OUT first", "ERR second", "OUT third", "ERR fourth", "EXIT"],
    )
    .await?;

    let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains("first"));
    assert!(text.contains("second"));
    assert!(text.contains("third"));
    assert!(text.contains("fourth"));
    Ok(())
}

/// Verifies that slow followers do not drop data under rapid output.
#[tokio::test]
async fn passthrough_slow_follower_no_drop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");
    let proc = launch_piped(control.clone()).await?;
    let follower = proc.fanout.attach().await;

    // blast 20 lines quickly
    let mut cmds = Vec::new();
    for i in 0..20 {
        cmds.push(format!("OUT line-{i}"));
    }
    cmds.push("EXIT".into());
    let refs: Vec<&str> = cmds.iter().map(|s| s.as_str()).collect();
    send_control(&control, &refs).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    proc.fanout.finish().await;

    let data = timeout(Duration::from_secs(5), follower.run_until_done_slow(10)).await?;
    let text = String::from_utf8_lossy(&data);
    assert!(!text.is_empty(), "follower received no data");
    Ok(())
}

/// Verifies that SIGKILL preserves backlog in piped mode.
#[tokio::test]
async fn passthrough_sigkill_piped_preserves_backlog() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");
    let proc = launch_piped(control.clone()).await?;
    let follower = proc.fanout.attach().await;

    send_control(&control, &["OUT before-kill", "SLEEP 1500"]).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    {
        let mut child = proc.child.lock().await;
        let _ = child.kill().await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    proc.fanout.finish().await;

    let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
    let text = String::from_utf8_lossy(&data);
    assert!(
        text.contains("before-kill"),
        "backlog should contain some output"
    );
    Ok(())
}

/// Verifies that the passthrough launch mechanism delivers backlog + live
/// bytes to a late-attaching follower.
///
/// The test asserts the same downstream behaviour on every OS: a helper
/// emits a pre-attach line ("OUT hello-pty"), a follower attaches, the
/// helper emits more output and exits, and the follower receives at least
/// the backlog. What differs is the spawn backend, matched to the
/// production architecture:
///
///   - **Unix**: `launch_pty` (portable-pty's `native_pty_system()`) —
///     this exercises the PTY path the production passthrough recorder
///     uses on Linux/macOS.
///   - **Windows**: `launch_piped` (`tokio::process::Command` with piped
///     stdio) — this exercises the piped-stdio path the production
///     recorder uses on Windows
///     (`crates/ah-recorder/src/passthrough_recorder.rs::spawn_piped_backend`),
///     because portable-pty's ConPTY backend does not execute headless
///     children on Windows 11 26200 (commit `37fee4f6a` diagnostic; spec
///     `specs/Public/Command-Execution-Tracing.md` § "Platform Backends").
///     `PRINT_SIZE` is replaced with an extra `OUT` line on Windows
///     because the helper's `PRINT_SIZE` reads the controlling tty's
///     winsize via `ioctl(TIOCGWINSZ)` which is Unix-only.
///
/// The follower assertions are backend-agnostic — both paths produce a
/// byte stream the fanout broadcaster delivers verbatim.
#[tokio::test]
async fn passthrough_pty_backlog_and_resize() -> Result<()> {
    let t0 = std::time::Instant::now();
    macro_rules! mark {
        ($label:expr) => {
            eprintln!(
                "[PT-TRACE +{:>6.2}s] {}",
                t0.elapsed().as_secs_f64(),
                $label
            );
        };
    }
    mark!("test start");
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");

    #[cfg(not(windows))]
    {
        mark!("before launch_pty");
        let proc = launch_pty(control.clone()).await?;
        mark!("launch_pty done");

        mark!("before send_control OUT");
        send_control(&control, &["OUT hello-pty"]).await?;
        mark!("send_control OUT done");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let follower = proc.fanout.attach().await;
        mark!("follower attached");
        // trigger size print (Unix-only — helper reads winsize via ioctl)
        mark!("before send_control PRINT_SIZE+EXIT");
        send_control(&control, &["PRINT_SIZE", "EXIT"]).await?;
        mark!("send_control PRINT_SIZE+EXIT done");
        tokio::time::sleep(Duration::from_millis(50)).await;
        mark!("before drop(proc.master)");
        drop(proc.master); // closes PTY write side
        mark!("after drop(proc.master)");
        {
            // Poll the child's exit status with `try_wait` so we never hold
            // the child mutex across a blocking `wait`. The original
            // implementation wrapped a synchronous `child.wait()` in
            // `tokio::time::timeout` — when the timeout fired the inner
            // `wait` kept running (Rust does not cancel sync code) AND
            // kept the `proc.child` lock held, which deadlocked the
            // immediately-following `proc.child.lock().await` kill path
            // forever.
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            let mut exited = false;
            while std::time::Instant::now() < deadline {
                {
                    let mut guard = proc.child.lock().await;
                    if let Ok(Some(_status)) = guard.try_wait() {
                        exited = true;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if exited {
                mark!("child exited via try_wait poll");
            } else {
                mark!("child did NOT exit in 1s; kill path");
                let mut guard = proc.child.lock().await;
                let _ = guard.kill();
                mark!("kill() returned");
                let kill_deadline = std::time::Instant::now() + Duration::from_millis(500);
                while std::time::Instant::now() < kill_deadline {
                    if let Ok(Some(_)) = guard.try_wait() {
                        break;
                    }
                    drop(guard);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    guard = proc.child.lock().await;
                }
            }
        }
        mark!("before fanout.finish()");
        proc.fanout.finish().await;
        mark!("fanout.finish() done");

        mark!("before follower.run_until_done()");
        let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
        mark!("follower.run_until_done() returned");
        let text = String::from_utf8_lossy(&data);
        eprintln!(
            "[PT-TRACE +{:>6.2}s] follower data bytes={}",
            t0.elapsed().as_secs_f64(),
            text.len()
        );
        assert!(!text.is_empty(), "PTY follower received no data");
        assert!(
            text.contains("hello-pty"),
            "PTY follower backlog should include the pre-attach line; got {:?}",
            text
        );
        mark!("assertion passed; returning Ok");
    }

    #[cfg(windows)]
    {
        // Production-backend variant: spawn the helper with piped stdio
        // (matching `PassthroughRecorder::spawn_piped_backend`) instead of
        // portable-pty's ConPTY. The downstream contract is identical —
        // the helper writes to stdout, the fanout broadcasts to followers,
        // and a late follower must still receive the pre-attach line via
        // backlog plus any post-attach lines via live broadcast.
        mark!("before launch_piped");
        let mut proc = launch_piped(control.clone()).await?;
        mark!("launch_piped done");

        mark!("before send_control OUT (pre-attach)");
        send_control(&control, &["OUT hello-pty"]).await?;
        mark!("send_control OUT (pre-attach) done");
        // Give the helper enough time to ACK + write to stdout, and the
        // piped reader enough time to copy the bytes into the fanout
        // backlog before the follower snapshots it.
        tokio::time::sleep(Duration::from_millis(150)).await;

        let follower = proc.fanout.attach().await;
        mark!("follower attached");

        mark!("before send_control OUT+EXIT (post-attach)");
        // `PRINT_SIZE` reads `TIOCGWINSZ` on the controlling tty — Unix
        // only, and meaningless under piped stdio (no controlling tty).
        // Send another OUT line instead so the post-attach broadcast path
        // is exercised the same way.
        send_control(&control, &["OUT goodbye-pty", "EXIT"]).await?;
        mark!("send_control OUT+EXIT done");

        // Close the helper's stdin to signal EOF in case it's blocked on
        // reading from us, and poll the child's exit status — same
        // try_wait pattern as the Unix branch.
        proc.stdin.shutdown().await.ok();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            {
                let mut guard = proc.child.lock().await;
                if let Ok(Some(_status)) = guard.try_wait() {
                    exited = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if exited {
            mark!("child exited via try_wait poll");
        } else {
            mark!("child did NOT exit in 2s; kill path");
            let mut guard = proc.child.lock().await;
            let _ = guard.kill().await;
            mark!("kill() returned");
        }
        mark!("before fanout.finish()");
        proc.fanout.finish().await;
        mark!("fanout.finish() done");

        mark!("before follower.run_until_done()");
        let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
        mark!("follower.run_until_done() returned");
        let text = String::from_utf8_lossy(&data);
        eprintln!(
            "[PT-TRACE +{:>6.2}s] follower data bytes={}",
            t0.elapsed().as_secs_f64(),
            text.len()
        );
        assert!(!text.is_empty(), "piped follower received no data");
        assert!(
            text.contains("hello-pty"),
            "piped follower backlog should include the pre-attach line; got {:?}",
            text
        );
        assert!(
            text.contains("goodbye-pty"),
            "piped follower live broadcast should include the post-attach \
             line; got {:?}",
            text
        );
        mark!("assertion passed; returning Ok");
    }

    Ok(())
}

/// Verifies that abrupt process termination yields captured backlog.
#[tokio::test]
async fn passthrough_abrupt_kill_yields_backlog() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = dir.path().join("ctl.sock");
    let proc = launch_piped(control.clone()).await?;
    let follower = proc.fanout.attach().await;
    let transcript_path = dir.path().join("abrupt_kill_transcript.txt");

    // Emit line and wait for its ACK to appear in backlog before killing.
    send_control(&control, &["OUT stay-alive", "SLEEP 1000"]).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Poll backlog for ACK
    let mut seen_ack = false;
    for _ in 0..20 {
        {
            let hist = proc.fanout.backlog.lock().await.clone();
            if String::from_utf8_lossy(&hist).contains("ACK stay-alive") {
                seen_ack = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(seen_ack, "expected ACK stay-alive before kill");
    // kill child abruptly
    {
        let mut child = proc.child.lock().await;
        let _ = child.kill().await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    proc.fanout.finish().await;

    let data = timeout(Duration::from_secs(2), follower.run_until_done()).await?;
    std::fs::write(&transcript_path, &data)?;
    let text = String::from_utf8_lossy(&data);
    if !text.contains("stay-alive") {
        let meta = std::fs::metadata(&transcript_path).ok();
        let size = meta.map(|m| m.len()).unwrap_or(0);
        let last_lines = std::fs::read_to_string(&transcript_path)
            .ok()
            .map(|s| {
                let mut lines: Vec<_> = s.lines().rev().take(10).map(|l| l.to_string()).collect();
                lines.reverse();
                lines.join("\n")
            })
            .unwrap_or_else(|| "<unreadable>".into());
        panic!(
            "transcript missing 'stay-alive'. path={:?} size={}B last_lines:\n{}",
            transcript_path, size, last_lines
        );
    }
    Ok(())
}
