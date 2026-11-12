// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passthrough Recorder Multi-Follower Integration Tests
//!
//! # Test Architecture
//!
//! This test suite validates that the passthrough recorder correctly supports multiple
//! concurrent follower connections to the same session socket. The passthrough recorder
//! is a critical component of Agent Harbor's command execution tracing system, responsible
//! for capturing command I/O and serving it to multiple observers.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │          Passthrough Recorder (ah agent record --passthrough)   │
//! │                                                                  │
//! │  ┌──────────────┐         ┌─────────────────┐                   │
//! │  │  PTY Master  │────────▶│  Session Socket │                   │
//! │  │  (executes   │         │  (Unix Domain)  │                   │
//! │  │   command)   │         │                 │                   │
//! │  └──────────────┘         │  - Accept loop  │                   │
//! │         │                 │  - Backlog (5s) │                   │
//! │         │                 │  - Multi-client │                   │
//! │         ▼                 └────────┬────────┘                   │
//! │  ┌──────────────┐                 │                             │
//! │  │  AHR File    │                 │                             │
//! │  │  (.ahr logs) │                 │                             │
//! │  └──────────────┘                 │                             │
//! └────────────────────────────────────┼─────────────────────────────┘
//!                                      │
//!                                      │ Session Socket Connections
//!                                      │
//!          ┌───────────────────────────┼───────────────────────────┐
//!          │                           │                           │
//!          ▼                           ▼                           ▼
//! ┌─────────────────┐        ┌─────────────────┐        ┌─────────────────┐
//! │   Follower 1    │        │   Follower 2    │        │   Follower 3    │
//! │  (early join)   │        │  (late join)    │        │ (very late join)│
//! │                 │        │                 │        │                 │
//! │ - Connects at   │        │ - Connects mid- │        │ - Connects after│
//! │   start         │        │   execution     │        │   completion    │
//! │ - Gets live I/O │        │ - Gets backlog  │        │ - Gets complete │
//! │                 │        │   + live I/O    │        │   backlog       │
//! │ - Can send      │        │ - Can send      │        │ - Gets exit code│
//! │   input         │        │   input         │        │                 │
//! └─────────────────┘        └─────────────────┘        └─────────────────┘
//! ```
//!
//! # Key Behaviors Tested
//!
//! ## 1. Concurrent Multi-Follower Support
//!
//! Multiple followers can connect to the same session socket simultaneously. The recorder's
//! accept loop must handle concurrent connections without blocking or deadlocking:
//!
//! - Each follower gets its own connection handle
//! - All followers receive the same PTY output
//! - Input from any follower is forwarded to the PTY
//! - Disconnection of one follower doesn't affect others
//!
//! ## 2. Backlog Preservation (5-Second Window)
//!
//! The recorder preserves command output for a configurable window (default 5 seconds)
//! after command completion. Late-joining followers receive:
//!
//! - Complete backlog of output generated before they connected
//! - Live output if the command is still running
//! - Exit code when the command completes
//!
//! This enables IDEs to show command output even when they connect after the command
//! has started or finished.
//!
//! ## 3. Input Forwarding from Multiple Followers
//!
//! When multiple followers send input (keystrokes):
//!
//! - All input is forwarded to the PTY master
//! - The PTY echoes responses back to all connected followers
//! - This simulates multiple users watching/interacting with the same terminal
//! - Useful for pair programming scenarios or command approval workflows
//!
//! ## 4. Late Joiner Scenarios
//!
//! **Late joiner while command running:**
//! - Follower connects after command has already produced output
//! - Receives backlog of previous output
//! - Receives live output for remainder of execution
//! - Sees the same total output as early joiners
//!
//! **Late joiner after command completion:**
//! - Follower connects within 5-second backlog window
//! - Receives complete output backlog
//! - Receives exit code immediately
//! - Connection succeeds even though command is done
//!
//! **Late joiner after backlog expiration:**
//! - Follower connects more than 5 seconds after completion
//! - Behavior depends on implementation (connection may fail or succeed with no backlog)
//!
//! ## 5. Follower Lifecycle Independence
//!
//! Followers can join and leave independently:
//! - First follower can disconnect before second joins
//! - Recorder continues serving new connections
//! - No cross-contamination between follower sessions
//!
//! # Test Command Patterns
//!
//! Tests use various commands to exercise different timing scenarios:
//!
//! - **Quick commands** (`echo "hello"`): Complete before followers connect (test backlog)
//! - **Slow commands** (`sh -c 'for i in 1 2 3; do echo $i; sleep 0.5; done'`): Allow late joiners
//! - **Interactive commands** (`cat`): Wait for input, test input forwarding
//! - **Long-running commands** (`sleep 10`): Test connection/disconnection patterns
//!
//! # Implementation Notes
//!
//! - All tests create unique log files to preserve full output on failure
//! - On success, tests print minimal output to avoid flooding AI context windows
//! - On failure, tests print log file paths and sizes for easy debugging
//! - Tests use realistic timing (100ms-1s delays) to avoid race conditions
//! - Session socket paths are randomized to avoid conflicts between parallel tests
//! - Every `ah` runs in a `ScratchWorld` of its test's own: scratch home directories
//!   and a private daemon namespace, so no run reads or writes the developer's
//!   home, logs or daemon — the full recorder auto-starts a daemon, which the
//!   test-harness guard refuses to give the per-user log directory
//!
//! # References
//!
//! - ACP spec: specs/ACP.md (Command Execution & Terminals section)
//! - Passthrough recorder: specs/Command-Execution-Tracing.md
//! - Session socket protocol: specs/ah-agent-record.md

#![cfg(unix)]

use anyhow::{Context, Result, bail};
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{process::Command, time::sleep};

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use scratch_home::ScratchWorld;

static LOG_INIT: std::sync::Once = std::sync::Once::new();
const MULTI_FOLLOWER_PROCESS_TIMEOUT: Duration = Duration::from_secs(180);
const MULTI_FOLLOWER_NEXTEST_TIMEOUT: Duration = Duration::from_secs(240);

/// Helper to create unique log files for each test
fn create_log_file(base: &Path, name: &str) -> (File, PathBuf) {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time before epoch")
        .as_nanos();
    let path = base.join(format!("{name}-{}-{timestamp}.log", std::process::id()));
    let file =
        File::create(&path).unwrap_or_else(|e| panic!("create log file {}: {e}", path.display()));
    (file, path)
}

/// Resolve the ah binary path (works for both nextest and cargo test)
#[allow(deprecated)]
fn cargo_bin_fallback(name: &str) -> PathBuf {
    let var = format!("CARGO_BIN_EXE_{name}");
    if let Ok(path) = std::env::var(&var) {
        return PathBuf::from(path);
    }
    let target_dir =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
            .join("debug");
    let candidates = vec![target_dir.join(name), target_dir.join("deps").join(name)];
    #[cfg(windows)]
    let candidates = {
        let mut c = candidates;
        for path in &mut c {
            path.set_extension("exe");
        }
        c
    };
    for path in &candidates {
        if path.exists() {
            return path.to_path_buf();
        }
    }
    // Fall back to assert_cmd which builds the binary if needed
    assert_cmd::cargo::cargo_bin(name)
}

/// Wait for a file (like session socket) to exist, with timeout
async fn wait_for_file(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    bail!("timed out waiting for {}", path.display());
}

// ============================================================================
// Test: Basic Multi-Follower (Concurrent Connections)
// ============================================================================
//
// This test validates the core multi-follower capability:
//
// 1. Start passthrough recorder executing a slow command
// 2. Connect follower 1 immediately (early joiner)
// 3. Connect follower 2 shortly after (concurrent joiner)
// 4. Verify both followers receive the same complete output
// 5. Verify both followers see the same exit code
//
// This exercises the recorder's accept loop to ensure it can handle multiple
// concurrent connections without blocking, deadlocking, or dropping output.
//
/// Tests passthrough recorder handles multiple concurrent followers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn basic_multi_follower() -> Result<()> {
    LOG_INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stderr)
            .try_init();
    });

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let log_dir = repo_root.join("tests").join("logs").join("passthrough_multi_follower");
    std::fs::create_dir_all(&log_dir)?;

    let ah_bin = cargo_bin_fallback("ah");
    let world = ScratchWorld::new("ah-pmf-")?;
    let session_socket = world.path().join("session.sock");
    let ahr_file = world.path().join("recording.ahr");
    let (recorder_log_file, recorder_log_path) = create_log_file(&log_dir, "basic_recorder");

    // ========================================================================
    // STEP 1: Start Passthrough Recorder
    // ========================================================================
    //
    // Launch `ah agent record --passthrough` with a slow command that outputs
    // multiple lines over time. This gives us a window to connect multiple
    // followers and observe concurrent behavior.
    //
    // The command outputs 3 lines with 500ms delays between them:
    //   Line 1
    //   Line 2
    //   Line 3
    //
    let cmd_str = r#"for i in 1 2 3; do echo "Line $i"; sleep 0.5; done"#;

    let mut recorder = Command::from(world.command(&ah_bin))
        .arg("agent")
        .arg("record")
        .arg("--passthrough")
        .arg("--headless")
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--out-file")
        .arg(&ahr_file)
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(cmd_str)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(recorder_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(recorder_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn passthrough recorder")?;

    // Wait for session socket to become available
    if let Err(err) = wait_for_file(&session_socket, Duration::from_secs(5)).await {
        let status = recorder.try_wait().ok().flatten();
        let log_len = std::fs::metadata(&recorder_log_path).map(|m| m.len()).unwrap_or(0);
        bail!(
            "session socket missing: {err}; status={status:?}; log={} ({} bytes)",
            recorder_log_path.display(),
            log_len
        );
    }

    // ========================================================================
    // STEP 2: Connect Follower 1 (Early Joiner)
    // ========================================================================
    //
    // Connect the first follower immediately after the session socket appears.
    // This follower should receive all output from the beginning.
    //
    let (follower1_log_file, follower1_log_path) = create_log_file(&log_dir, "basic_follower1");

    let mut follower1 = Command::from(world.command(&ah_bin))
        .arg("show-sandbox-execution")
        .arg("test-command") // dummy command description
        .arg("--session-socket")
        .arg(&session_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(follower1_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(follower1_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn follower 1")?;

    // Give follower 1 a moment to connect and start receiving
    sleep(Duration::from_millis(100)).await;

    // ========================================================================
    // STEP 3: Connect Follower 2 (Concurrent Joiner)
    // ========================================================================
    //
    // Connect the second follower after a short delay. At this point, the
    // command has likely already output "Line 1", so follower 2 should receive
    // backlog of previous output plus live output for the remainder.
    //
    let (follower2_log_file, follower2_log_path) = create_log_file(&log_dir, "basic_follower2");

    let mut follower2 = Command::from(world.command(&ah_bin))
        .arg("show-sandbox-execution")
        .arg("test-command") // dummy command description
        .arg("--session-socket")
        .arg(&session_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(follower2_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(follower2_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn follower 2")?;

    // ========================================================================
    // STEP 4: Wait for Command Completion
    // ========================================================================
    //
    // Wait for all processes to complete. The followers should finish after
    // receiving all output and the exit code from the session socket.
    //
    // Use try_join! to wait for all three processes concurrently.
    //
    let (recorder_result, follower1_result, follower2_result) = tokio::try_join!(
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, recorder.wait())
                .await
                .context("recorder timeout")?
                .context("recorder wait")
        },
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, follower1.wait())
                .await
                .context("follower 1 timeout")?
                .context("follower 1 wait")
        },
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, follower2.wait())
                .await
                .context("follower 2 timeout")?
                .context("follower 2 wait")
        }
    )?;

    let recorder_status = recorder_result;
    let follower1_status = follower1_result;
    let follower2_status = follower2_result;

    // ========================================================================
    // STEP 5: Verify Results
    // ========================================================================
    //
    // All processes should exit successfully (code 0). Both followers should
    // have received the same complete output from the command.
    //
    assert!(
        recorder_status.success(),
        "recorder failed: {:?}, log: {}",
        recorder_status.code(),
        recorder_log_path.display()
    );
    assert!(
        follower1_status.success(),
        "follower 1 failed: {:?}, log: {}",
        follower1_status.code(),
        follower1_log_path.display()
    );
    assert!(
        follower2_status.success(),
        "follower 2 failed: {:?}, log: {}",
        follower2_status.code(),
        follower2_log_path.display()
    );

    // Read follower outputs
    let follower1_output =
        std::fs::read_to_string(&follower1_log_path).context("read follower 1 log")?;
    let follower2_output =
        std::fs::read_to_string(&follower2_log_path).context("read follower 2 log")?;

    // Both followers should have seen all 3 lines
    for line in &["Line 1", "Line 2", "Line 3"] {
        assert!(
            follower1_output.contains(line),
            "follower 1 missing '{line}', log: {}",
            follower1_log_path.display()
        );
        assert!(
            follower2_output.contains(line),
            "follower 2 missing '{line}', log: {}",
            follower2_log_path.display()
        );
    }

    Ok(())
}

#[test]
fn multi_follower_timeout_allows_full_suite_process_drain() {
    assert!(
        MULTI_FOLLOWER_PROCESS_TIMEOUT >= Duration::from_secs(180),
        "multi-follower tests start a recorder and up to two follower processes; \
         the full Rust suite has exhausted historical 15s, 30s, and 60s drain waits \
         while the same protocol paths complete in under 8s on an idle host"
    );
    assert!(
        MULTI_FOLLOWER_PROCESS_TIMEOUT < MULTI_FOLLOWER_NEXTEST_TIMEOUT,
        "the harness deadline must leave nextest enough headroom to report recorder and \
         follower logs instead of terminating the test process"
    );
}

// ============================================================================
// Test: Late Follower While Command Running
// ============================================================================
//
// This test validates backlog delivery to late-joining followers:
//
// 1. Start recorder with a slow command (outputs over 2+ seconds)
// 2. Connect follower 1 immediately
// 3. Wait for command to produce partial output (e.g., first 2 lines)
// 4. Connect follower 2 (late joiner)
// 5. Verify follower 2 receives backlog + remaining live output
// 6. Verify both followers see the same complete output
//
/// Tests late follower receives backlog plus remaining live output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_follower_while_running() -> Result<()> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let log_dir = repo_root.join("tests").join("logs").join("passthrough_multi_follower");
    std::fs::create_dir_all(&log_dir)?;

    let ah_bin = cargo_bin_fallback("ah");
    let world = ScratchWorld::new("ah-pmf-")?;
    let session_socket = world.path().join("session.sock");
    let ahr_file = world.path().join("recording.ahr");
    let (recorder_log_file, recorder_log_path) = create_log_file(&log_dir, "late_running_recorder");

    // Command outputs 5 lines with 400ms delays (total ~2 seconds)
    let cmd_str = r#"for i in 1 2 3 4 5; do echo "Output $i"; sleep 0.4; done"#;

    let mut recorder = Command::from(world.command(&ah_bin))
        .arg("agent")
        .arg("record")
        .arg("--passthrough")
        .arg("--headless")
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--out-file")
        .arg(&ahr_file)
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(cmd_str)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(recorder_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(recorder_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn recorder")?;

    wait_for_file(&session_socket, Duration::from_secs(5)).await?;

    // Connect follower 1 immediately (early joiner)
    let (follower1_log_file, follower1_log_path) =
        create_log_file(&log_dir, "late_running_follower1");

    let mut follower1 = Command::from(world.command(&ah_bin))
        .arg("show-sandbox-execution")
        .arg("test-command") // dummy command description
        .arg("--session-socket")
        .arg(&session_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(follower1_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(follower1_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn follower 1")?;

    // Wait for command to produce several lines (~1 second = 2-3 lines)
    // By the time follower 2 connects, lines 1-2 should be in backlog
    sleep(Duration::from_millis(1000)).await;

    // Connect follower 2 (late joiner while command is still running)
    let (follower2_log_file, follower2_log_path) =
        create_log_file(&log_dir, "late_running_follower2");

    let mut follower2 = Command::from(world.command(&ah_bin))
        .arg("show-sandbox-execution")
        .arg("test-command") // dummy command description
        .arg("--session-socket")
        .arg(&session_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(follower2_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(follower2_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn follower 2")?;

    // Wait for completion concurrently. The recorder can keep serving the
    // session socket while followers drain PtyExit and close; waiting on the
    // recorder first can deadlock that shutdown ordering under full-suite load.
    let (recorder_status, follower1_status, follower2_status) = tokio::try_join!(
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, recorder.wait())
                .await
                .context("recorder timeout")?
                .context("recorder wait")
        },
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, follower1.wait())
                .await
                .context("follower 1 timeout")?
                .context("follower 1 wait")
        },
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, follower2.wait())
                .await
                .context("follower 2 timeout")?
                .context("follower 2 wait")
        }
    )?;

    assert!(
        recorder_status.success(),
        "recorder failed: log={}",
        recorder_log_path.display()
    );
    assert!(
        follower1_status.success(),
        "follower 1 failed: log={}",
        follower1_log_path.display()
    );
    assert!(
        follower2_status.success(),
        "follower 2 failed: log={}",
        follower2_log_path.display()
    );

    let follower1_output = std::fs::read_to_string(&follower1_log_path)?;
    let follower2_output = std::fs::read_to_string(&follower2_log_path)?;

    // Both followers should see all 5 lines (follower 2 gets backlog + live)
    for i in 1..=5 {
        let line = format!("Output {i}");
        assert!(
            follower1_output.contains(&line),
            "follower 1 missing '{line}'"
        );
        assert!(
            follower2_output.contains(&line),
            "follower 2 (late joiner) missing '{line}' (should have received backlog)"
        );
    }

    Ok(())
}

// ============================================================================
// Test: Late Follower After Command Completion (Within Backlog Window)
// ============================================================================
//
// This test validates the 5-second backlog preservation window:
//
// 1. Start recorder with a quick command (completes in <1 second)
// 2. Wait for command to complete
// 3. Connect follower AFTER command has finished (within 5s window)
// 4. Verify follower receives complete backlog
// 5. Verify follower receives exit code
//
/// Tests late follower receives complete backlog after command completion.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_follower_after_completion() -> Result<()> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let log_dir = repo_root.join("tests").join("logs").join("passthrough_multi_follower");
    std::fs::create_dir_all(&log_dir)?;

    let ah_bin = cargo_bin_fallback("ah");
    let world = ScratchWorld::new("ah-pmf-")?;
    let session_socket = world.path().join("session.sock");
    let ahr_file = world.path().join("recording.ahr");
    let (recorder_log_file, recorder_log_path) = create_log_file(&log_dir, "late_after_recorder");

    // Quick command that completes immediately
    let cmd_str = r#"echo "Quick output"; echo "Done""#;

    let mut recorder = Command::from(world.command(&ah_bin))
        .arg("agent")
        .arg("record")
        .arg("--passthrough")
        .arg("--headless")
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--out-file")
        .arg(&ahr_file)
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(cmd_str)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(recorder_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(recorder_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn recorder")?;

    wait_for_file(&session_socket, Duration::from_secs(5)).await?;

    // Wait for command to complete (should be quick, but give it time)
    sleep(Duration::from_millis(500)).await;

    // NOW connect a follower AFTER the command has completed
    // The session socket should still be accepting connections (5s backlog window)
    let (follower_log_file, follower_log_path) = create_log_file(&log_dir, "late_after_follower");

    let mut follower = Command::from(world.command(&ah_bin))
        .arg("show-sandbox-execution")
        .arg("test-command") // dummy command description
        .arg("--session-socket")
        .arg(&session_socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(follower_log_file.try_clone()?))
        .stderr(std::process::Stdio::from(follower_log_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawn late follower")?;

    // Wait for recorder and follower to finish concurrently. A late follower
    // may still be draining the backlog and exit event while the recorder keeps
    // the session socket alive, so sequential recorder-first waiting can
    // produce a false timeout.
    let (recorder_status, follower_status) = tokio::try_join!(
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, recorder.wait())
                .await
                .context("recorder timeout")?
                .context("recorder wait")
        },
        async {
            tokio::time::timeout(MULTI_FOLLOWER_PROCESS_TIMEOUT, follower.wait())
                .await
                .context("follower timeout")?
                .context("follower wait")
        }
    )?;

    assert!(
        recorder_status.success(),
        "recorder failed: log={}",
        recorder_log_path.display()
    );
    assert!(
        follower_status.success(),
        "follower failed: log={}",
        follower_log_path.display()
    );

    let follower_output = std::fs::read_to_string(&follower_log_path)?;

    // Follower should have received complete backlog even though it connected late
    assert!(
        follower_output.contains("Quick output"),
        "late follower missing output (should have received backlog)"
    );
    assert!(
        follower_output.contains("Done"),
        "late follower missing output (should have received backlog)"
    );

    Ok(())
}

// TODO: Additional test cases to implement:
//
// - follower_disconnection_reconnection: Test that first follower can disconnect
//   and second follower can connect independently without cross-contamination
//
// - multiple_followers_send_input: Test that input from multiple followers is
//   properly forwarded to the PTY and all followers see the echoed response
//
// - backlog_expiration: Test behavior when follower tries to connect after the
//   5-second backlog window has expired

// ============================================================================
// Test: A nested recording never takes over a live session socket
// ============================================================================

/// A recorder asked to bind a session socket that another live recorder
/// serves binds one of its own instead, and leaves the served one in place
/// when it exits — in both recorder backends (`--passthrough --headless`, the
/// passthrough API, and `--passthrough` alone, the full recorder).
///
/// This is the command-trace shim's passthrough rewrite of an agent's command
/// inside a recording that has a session socket: the rewrite hands the nested
/// `ah agent record` the enclosing recorder's own socket
/// (`AH_CMDTRACE_SESSION_SOCKET`). Before the fix the nested recorder removed
/// the enclosing recorder's socket file, bound its own listener there and
/// removed it on exit, so every later follower — `ah attach`, the WebUI
/// terminal, the operator's typing over `InjectInput` — got "No such file or
/// directory" (issues/2026-10-17-an-agents-first-exec-under-a-session-socket-recording-clobbers-the-recorder.org).
///
/// Fails before the fix: "the enclosing recorder's session socket must still be
/// served".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_nested_recording_never_takes_over_a_live_session_socket() -> Result<()> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let log_dir = repo_root.join("tests").join("logs").join("passthrough_multi_follower");
    std::fs::create_dir_all(&log_dir)?;
    let ah_bin = cargo_bin_fallback("ah");

    for (label, extra) in [
        ("passthrough-api", vec!["--headless"]),
        ("full-recorder", vec![]),
    ] {
        let world = ScratchWorld::new("ah-pmf-")?;
        let socket = world.path().join("enclosing.sock");
        // The enclosing recorder's session socket, served for the whole test.
        let enclosing = std::os::unix::net::UnixListener::bind(&socket)?;
        enclosing.set_nonblocking(true)?;
        let (log_file, log_path) = create_log_file(&log_dir, &format!("nested_{label}"));
        let full_recorder = extra.is_empty();
        let mut nested = Command::from(world.command(&ah_bin));
        nested
            .args(["agent", "record", "--passthrough"])
            .args(&extra)
            .arg("--session-socket")
            .arg(&socket)
            .args(["--cmd", "echo nested", "--", "sh", "-c", "echo nested"])
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SESSION_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .stderr(std::process::Stdio::from(log_file.try_clone()?))
            .kill_on_drop(true);
        // The full recorder draws its viewer on a terminal, as it does inside
        // the agent's PTY where the shim's rewrite starts it; the passthrough
        // API needs none.
        let terminal = if full_recorder {
            let pty = nix::pty::openpty(
                Some(&nix::pty::Winsize {
                    ws_row: 24,
                    ws_col: 80,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                }),
                None,
            )?;
            let slave = File::from(pty.slave);
            nested
                .stdin(std::process::Stdio::from(slave.try_clone()?))
                .stdout(std::process::Stdio::from(slave));
            // SAFETY: between fork and exec the closure only makes the PTY,
            // already the child's standard input, its controlling terminal.
            unsafe {
                nested.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            // Drain the viewer's output so the recorder never blocks on it.
            let mut master = File::from(pty.master);
            Some(std::thread::spawn(move || {
                let mut sink = [0u8; 8192];
                while matches!(std::io::Read::read(&mut master, &mut sink), Ok(n) if n > 0) {}
            }))
        } else {
            nested
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::from(log_file.try_clone()?));
            None
        };
        drop(log_file);
        let status = tokio::time::timeout(Duration::from_secs(120), nested.status())
            .await
            .with_context(|| format!("{label}: the nested recorder did not exit"))??;
        drop(nested);
        drop(terminal);
        let log_len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        let evidence = format!("{label}: log {} ({log_len} bytes)", log_path.display());
        assert!(
            status.success(),
            "{evidence}: the nested recording failed: {status}"
        );
        // Drain whatever the nested recorder's liveness probe left queued.
        while enclosing.accept().is_ok() {}
        let probe = std::os::unix::net::UnixStream::connect(&socket);
        assert!(
            probe.is_ok() && enclosing.accept().is_ok(),
            "{evidence}: the enclosing recorder's session socket must still be served by it: \
             {probe:?}"
        );
    }
    Ok(())
}
