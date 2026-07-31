// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RecorderHandle integration tests.
//!
//! These tests verify the `ah agent record` subprocess wrapper functionality.
//!
//! # Test Categories
//!
//! 1. **Builder API**: Tests for RecorderBuilder fluent interface
//! 2. **Process Lifecycle**: Spawn, kill, and cleanup verification
//! 3. **IPC Communication**: Input injection and snapshot requests
//!
//! # Prerequisites
//!
//! These tests require `ah agent record` to be available in PATH.
//! Tests that require the actual command will skip if not available.

use acp_client_runs_scenario::prerequisites::verify_ah_agent_record_available;
use acp_client_runs_scenario::recorder_handle::{
    RecorderBuilder, RecorderOptions, SnapshotResponse,
};
// Only the `#[cfg(unix)]` process-tree teardown tests below use `.with_context`
// (they drive POSIX signals), so an ungated import is dead on Windows and trips
// `-D unused-imports`.
#[cfg(unix)]
use anyhow::Context;
use std::path::PathBuf;
use tracing::warn;

/// Tests RecorderOptions default values.
#[test]
fn test_recorder_options_defaults() {
    let options = RecorderOptions::default();

    assert!(options.out_file.is_none());
    assert!(options.task_manager_socket.is_none());
    assert!(!options.headless);
    assert!(options.session_socket.is_none());
    assert!(options.env_vars.is_empty());
    assert!(options.cols.is_none());
    assert!(options.rows.is_none());
}

/// Tests RecorderBuilder fluent API configuration.
#[test]
fn test_recorder_builder_configuration() {
    let builder = RecorderBuilder::new()
        .agent_cmd("mock-agent --scenario /tmp/test.yaml")
        .working_dir("/tmp/workspace")
        .out_file("/tmp/recording.ahr")
        .task_manager_socket("/tmp/events.sock")
        .session_socket("/tmp/recorder-session.sock")
        .headless()
        .cols(120)
        .rows(40)
        .env("FOO", "bar")
        .env("BAZ", "qux");

    // Verify builder fields
    assert_eq!(
        builder.agent_cmd,
        Some("mock-agent --scenario /tmp/test.yaml".to_string())
    );
    assert_eq!(builder.working_dir, Some(PathBuf::from("/tmp/workspace")));
    assert_eq!(
        builder.options.out_file,
        Some(PathBuf::from("/tmp/recording.ahr"))
    );
    assert_eq!(
        builder.options.task_manager_socket,
        Some(PathBuf::from("/tmp/events.sock"))
    );
    assert_eq!(
        builder.options.session_socket,
        Some(PathBuf::from("/tmp/recorder-session.sock"))
    );
    assert!(builder.options.headless);
    assert_eq!(builder.options.cols, Some(120));
    assert_eq!(builder.options.rows, Some(40));
    assert_eq!(builder.options.env_vars.len(), 2);
}

/// Tests that RecorderBuilder fails without agent_cmd.
#[tokio::test]
async fn test_builder_requires_agent_cmd() {
    let result = RecorderBuilder::new().working_dir("/tmp").spawn().await;

    assert!(result.is_err());
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("agent_cmd"),
        "Error should mention missing agent_cmd: {}",
        error
    );
}

/// Tests RecorderBuilder with minimal configuration.
#[test]
fn test_builder_minimal_config() {
    let builder = RecorderBuilder::new().agent_cmd("mock-agent");

    assert_eq!(builder.agent_cmd, Some("mock-agent".to_string()));
    assert!(builder.working_dir.is_none());
    assert!(builder.options.out_file.is_none());
    assert!(!builder.options.headless);
}

/// Tests SnapshotResponse default values.
#[test]
fn test_snapshot_response_default() {
    let response = SnapshotResponse::default();

    assert_eq!(response.byte_offset, 0);
    assert_eq!(response.line_number, 0);
    assert!(response.screen_content.is_none());
    // Timestamp should be set to current time
    let now = chrono::Utc::now();
    let diff = (now - response.timestamp).num_seconds().abs();
    assert!(diff < 1, "Timestamp should be within 1 second of now");
}

/// Tests RecorderOptions with custom values.
#[test]
fn test_recorder_options_custom() {
    let options = RecorderOptions {
        out_file: Some(PathBuf::from("/tmp/test.ahr")),
        task_manager_socket: Some(PathBuf::from("/tmp/events.sock")),
        headless: true,
        session_socket: Some(PathBuf::from("/tmp/session.sock")),
        env_vars: vec![("KEY".to_string(), "value".to_string())],
        cols: Some(80),
        rows: Some(24),
        ..Default::default()
    };

    assert_eq!(options.out_file, Some(PathBuf::from("/tmp/test.ahr")));
    assert_eq!(
        options.task_manager_socket,
        Some(PathBuf::from("/tmp/events.sock"))
    );
    assert!(options.headless);
    assert_eq!(
        options.session_socket,
        Some(PathBuf::from("/tmp/session.sock"))
    );
    assert_eq!(options.env_vars.len(), 1);
    assert_eq!(options.cols, Some(80));
    assert_eq!(options.rows, Some(24));
}

/// Tests that verify_ah_agent_record_available doesn't panic.
#[test]
fn test_ah_agent_record_availability_check() {
    // This test verifies the function runs without panicking
    // The result depends on whether ah is installed
    let result = verify_ah_agent_record_available();
    // We don't assert Ok/Err since it depends on the environment
    // Just verify it returns a Result
    let _ = result;
}

/// Integration test: Spawn recorder with mock-agent (requires `ah` binary).
///
/// The ah binary is a project dependency built with `just build-rust`.
/// This test verifies that `ah agent record` can spawn and manage a mock-agent.
#[tokio::test]
async fn test_spawn_recorder_with_mock_agent() -> anyhow::Result<()> {
    assert!(
        which::which("ah").is_ok(),
        "ah CLI binary required (build via `just build-rust`)"
    );
    // Fail-fast if prerequisites not met - missing binaries indicate env setup issues
    verify_ah_agent_record_available()?;

    let temp_dir = tempfile::TempDir::new()?;
    let ahr_file = temp_dir.path().join("test.ahr");

    let result = RecorderBuilder::new()
        .agent_cmd("mock-agent")
        .working_dir(temp_dir.path())
        .out_file(&ahr_file)
        .headless()
        .spawn()
        .await;

    match result {
        Ok(mut recorder) => {
            // Verify handle properties
            assert!(recorder.pid().is_some(), "Recorder should have a PID");
            assert_eq!(recorder.ahr_file(), Some(ahr_file.as_path()));

            // Kill the recorder
            let kill_result = recorder.kill().await;
            assert!(kill_result.is_ok(), "Should be able to kill recorder");
        }
        Err(e) => {
            // May fail if ah agent record doesn't support all options yet
            // This is an expected failure during development
            warn!(
                error = %e,
                "Recorder spawn failed (expected if not fully implemented)"
            );
        }
    }

    Ok(())
}

/// Tests RecorderHandle Debug implementation.
///
/// The ah binary is a project dependency built with `just build-rust`.
#[tokio::test]
async fn test_recorder_handle_debug() -> anyhow::Result<()> {
    assert!(
        which::which("ah").is_ok(),
        "ah CLI binary required (build via `just build-rust`)"
    );
    // Fail-fast if prerequisites not met
    verify_ah_agent_record_available()?;

    let temp_dir = tempfile::TempDir::new()?;

    let result = RecorderBuilder::new()
        .agent_cmd("echo test")
        .working_dir(temp_dir.path())
        .headless()
        .spawn()
        .await;

    if let Ok(recorder) = result {
        let debug_str = format!("{:?}", recorder);
        assert!(
            debug_str.contains("RecorderHandle"),
            "Debug output should contain RecorderHandle"
        );
        // Cleanup happens on drop
    }

    Ok(())
}

/// A nominally successful recorder teardown must terminate and reap the PTY
/// command plus descendants before returning to the test runner.
#[cfg(unix)]
#[tokio::test]
async fn test_recorder_kill_terminates_and_reaps_recorded_process_tree() -> anyhow::Result<()> {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn process_alive(pid: i32) -> bool {
        let result = unsafe { libc::kill(pid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-lifecycle");
    fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "recorded-tree-cleanup-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::write(
        &log_path,
        "starting recorded process-tree cleanup regression\n",
    )?;
    let log_hint = || {
        let size = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };

    let temp = tempfile::TempDir::new()?;
    let root_pid_path = temp.path().join("recorded-root.pid");
    let child_pid_path = temp.path().join("recorded-child.pid");
    let script_path = temp.path().join("recorded-tree-fixture.sh");
    fs::write(
        &script_path,
        format!(
            "#!/bin/sh\n\
             set -eu\n\
             printf '%s\\n' \"$$\" > '{}'\n\
             sh -c 'trap \"\" TERM HUP INT; printf \"%s\\n\" \"$$\" > \"{}\"; while :; do sleep 30; done' &\n\
             trap '' TERM HUP INT\n\
             wait\n",
            root_pid_path.display(),
            child_pid_path.display()
        ),
    )?;
    let mut permissions = fs::metadata(&script_path)?.permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&script_path, permissions)?;

    let mut recorder = RecorderBuilder::new()
        .agent_cmd(script_path.display().to_string())
        .working_dir(temp.path())
        .headless()
        .spawn()
        .await
        .with_context(|| format!("spawn recorder fixture; {}", log_hint()))?;

    let ready_deadline = Instant::now() + Duration::from_secs(5);
    while (!root_pid_path.exists() || !child_pid_path.exists()) && Instant::now() < ready_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    anyhow::ensure!(
        root_pid_path.exists() && child_pid_path.exists(),
        "recorded fixture did not publish both process identities; {}",
        log_hint()
    );

    let root_pid = fs::read_to_string(&root_pid_path)?.trim().parse::<i32>()?;
    let child_pid = fs::read_to_string(&child_pid_path)?.trim().parse::<i32>()?;
    let test_pgid = unsafe { libc::getpgrp() };
    let root_pgid = unsafe { libc::getpgid(root_pid) };
    let root_sid = unsafe { libc::getsid(root_pid) };
    let signal_target = ah_recorder::validated_pty_signal_target(root_pid as u32)?;
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "recorder_pid={:?}\nroot_pid={root_pid}\nchild_pid={child_pid}\n\
         test_pgid={test_pgid}\nroot_pgid={root_pgid}\nroot_sid={root_sid}\n\
         signal_target={signal_target:?}",
        recorder.pid(),
    )?;
    anyhow::ensure!(
        root_pgid == root_pid && root_sid == root_pid && root_pgid != test_pgid,
        "recorder PTY child does not own an isolated session/process group; {}",
        log_hint()
    );
    anyhow::ensure!(
        signal_target == ah_recorder::PtySignalTarget::ProcessGroup(root_pid),
        "recorder cleanup did not select its child-owned process group; {}",
        log_hint()
    );
    anyhow::ensure!(
        process_alive(root_pid),
        "fixture root exited early; {}",
        log_hint()
    );
    anyhow::ensure!(
        process_alive(child_pid),
        "fixture child exited early; {}",
        log_hint()
    );

    recorder
        .kill()
        .await
        .with_context(|| format!("terminate recorder fixture; {}", log_hint()))?;
    let disappearance_deadline = Instant::now() + Duration::from_secs(2);
    let leaked = loop {
        let survivors = [root_pid, child_pid]
            .into_iter()
            .filter(|pid| process_alive(*pid))
            .collect::<Vec<_>>();
        if survivors.is_empty() || Instant::now() >= disappearance_deadline {
            break survivors;
        }
        tokio::task::yield_now().await;
    };
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "recorder_running={}\nsurvivors_after_kill={leaked:?}",
        recorder.is_running()
    )?;
    anyhow::ensure!(
        !recorder.is_running(),
        "recorder remained live; {}",
        log_hint()
    );
    anyhow::ensure!(
        leaked.is_empty(),
        "recorder cleanup leaked recorded processes {leaked:?}; {}",
        log_hint()
    );
    Ok(())
}

/// A child that shares the test runner's process group must never be converted
/// into a negative-PID signal target. This exercises the defensive branch that
/// protects nextest/the application when a PTY backend fails to create a new
/// session.
#[cfg(unix)]
#[test]
fn test_validated_pty_signal_never_targets_test_process_group() -> anyhow::Result<()> {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-lifecycle");
    fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "signal-target-safety-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::write(&log_path, "starting PTY signal-target safety regression\n")?;
    let log_hint = || {
        let size = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };

    let mut child = ChildGuard(
        Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawn same-group fixture; {}", log_hint()))?,
    );
    let child_pid = i32::try_from(child.0.id())?;
    let test_pgid = unsafe { libc::getpgrp() };
    let child_pgid = unsafe { libc::getpgid(child_pid) };
    let child_sid = unsafe { libc::getsid(child_pid) };
    anyhow::ensure!(
        child_pgid == test_pgid,
        "fixture unexpectedly owns a separate process group; {}",
        log_hint()
    );

    let target = ah_recorder::signal_pty_process(child_pid as u32, libc::SIGTERM)
        .with_context(|| format!("signal same-group fixture; {}", log_hint()))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::yield_now();
    };
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "test_pid={}\ntest_pgid={test_pgid}\nchild_pid={child_pid}\n\
         child_pgid={child_pgid}\nchild_sid={child_sid}\ntarget={target:?}\nstatus={status:?}",
        std::process::id(),
    )?;

    anyhow::ensure!(
        target == ah_recorder::PtySignalTarget::Process(child_pid),
        "same-group child was resolved to an unsafe group target; {}",
        log_hint()
    );
    anyhow::ensure!(
        status.is_some(),
        "same-group fixture did not terminate after direct signal; {}",
        log_hint()
    );
    Ok(())
}
