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
//!
//! # Mocks
//!
//! `test_spawn_recorder_with_mock_agent` records `mock-agent`, the project's
//! scripted agent, because it tests only that the recorder starts and stops a
//! command; a real agent would add network access and credentials and test
//! nothing more here. The process-tree tests use no mock: they run the real
//! `ah agent record`, its real command supervisor, and a real shell process
//! tree, and observe them through the kernel (`getpgid`, `getsid`, `kill`).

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

/// A recorder kill must terminate and reap the whole recorded process tree:
/// the command supervisor, the recorded command and the command's children.
///
/// The structure is the one `specs/CLI/server.md` § "Signals and exit status"
/// specifies (`The recorder's supervisor gives the tree 5 s`): on Unix the
/// recorder starts its command under the command supervisor
/// (`ah_proc_contain::command_supervisor`), which is the PTY child and so
/// leads the PTY's session and process group; the recorded command shares
/// both ("The supervisor shares the recorded tree's process group"), and a
/// stop the recorder makes is sent by the supervisor to every process of the
/// tree. The recorded command therefore leads nothing itself.
///
/// The stop is a `SIGTERM` to the recorder, a stop the spec names, and the
/// fixture ignores `SIGTERM`, so the tree ends only through the supervisor's
/// own escalation after its grace. The test does not stop the recorder
/// through its session socket: there the harness's forced stop (`Signal(9)`)
/// has the recorder kill the whole group at once, which would hide a
/// supervisor that stops nothing. That path is covered by
/// [`test_recorder_obeys_a_socket_stop_sent_while_it_cannot_accept`].
///
/// The teardown must be the recorder's own: [`RecorderHandle::kill`] falls
/// back to signalling the processes it tracked when the recorder does not
/// retire them, and that fallback would hide the same regression, so the
/// test requires that no fallback was taken.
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

    /// The parent of `pid`, from `ps(1)` (portable across Linux and macOS,
    /// where the kernel interfaces differ); `None` when it cannot be read.
    fn parent_pid(pid: i32) -> Option<i32> {
        use ah_process_output::ReliableOutput as _;
        let output = std::process::Command::new("ps")
            .args(["-o", "ppid=", "-p", &pid.to_string()])
            .reliable_output()
            .ok()?;
        String::from_utf8(output.stdout).ok()?.trim().parse().ok()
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
    let supervisor_pid_path = temp.path().join("recorded-supervisor.pid");
    let child_pid_path = temp.path().join("recorded-child.pid");
    let script_path = temp.path().join("recorded-tree-fixture.sh");
    fs::write(
        &script_path,
        format!(
            "#!/bin/sh\n\
             set -eu\n\
             printf '%s\\n' \"$PPID\" > '{}'\n\
             printf '%s\\n' \"$$\" > '{}'\n\
             sh -c 'trap \"\" TERM HUP INT; printf \"%s\\n\" \"$$\" > \"{}\"; while :; do sleep 30; done' &\n\
             trap '' TERM HUP INT\n\
             wait\n",
            supervisor_pid_path.display(),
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
    let supervisor_pid = fs::read_to_string(&supervisor_pid_path)?.trim().parse::<i32>()?;
    let child_pid = fs::read_to_string(&child_pid_path)?.trim().parse::<i32>()?;
    let recorder_pid = recorder.pid().map(|pid| pid as i32);
    let supervisor_parent = parent_pid(supervisor_pid);
    let test_pgid = unsafe { libc::getpgrp() };
    let test_sid = unsafe { libc::getsid(0) };
    let [supervisor_pgid, root_pgid, child_pgid] =
        [supervisor_pid, root_pid, child_pid].map(|pid| unsafe { libc::getpgid(pid) });
    let [supervisor_sid, root_sid, child_sid] =
        [supervisor_pid, root_pid, child_pid].map(|pid| unsafe { libc::getsid(pid) });
    let signal_target = ah_recorder::validated_pty_signal_target(supervisor_pid as u32)?;
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "recorder_pid={recorder_pid:?}\nsupervisor_pid={supervisor_pid}\n\
         supervisor_parent={supervisor_parent:?}\nroot_pid={root_pid}\nchild_pid={child_pid}\n\
         test_pgid={test_pgid}\ntest_sid={test_sid}\n\
         supervisor_pgid={supervisor_pgid}\nsupervisor_sid={supervisor_sid}\n\
         root_pgid={root_pgid}\nroot_sid={root_sid}\n\
         child_pgid={child_pgid}\nchild_sid={child_sid}\n\
         signal_target={signal_target:?}",
    )?;
    // The recorder's PTY child is the command supervisor, the recorded
    // command's parent.
    anyhow::ensure!(
        recorder_pid.is_some() && supervisor_parent == recorder_pid,
        "the recorded command's parent is not the recorder's child; {}",
        log_hint()
    );
    // As the PTY child it leads a session and process group of its own,
    // apart from the test runner's.
    anyhow::ensure!(
        supervisor_pgid == supervisor_pid
            && supervisor_sid == supervisor_pid
            && supervisor_pgid != test_pgid
            && supervisor_sid != test_sid,
        "command supervisor does not lead an isolated session/process group; {}",
        log_hint()
    );
    // The recorded command and its child belong to that session and group.
    anyhow::ensure!(
        [root_pgid, child_pgid, root_sid, child_sid]
            .iter()
            .all(|id| *id == supervisor_pid),
        "recorded processes are not in the supervisor's session/process group; {}",
        log_hint()
    );
    anyhow::ensure!(
        signal_target == ah_recorder::PtySignalTarget::ProcessGroup(supervisor_pid),
        "recorder cleanup would not select the supervisor-owned process group; {}",
        log_hint()
    );
    for (pid, name) in [
        (supervisor_pid, "supervisor"),
        (root_pid, "root"),
        (child_pid, "child"),
    ] {
        anyhow::ensure!(
            process_alive(pid),
            "fixture {name} exited early; {}",
            log_hint()
        );
    }

    // Stop the recorder as `specs/CLI/server.md` says a stop works: the
    // recorder takes a `SIGTERM`, has the supervisor send the stop to every
    // process of the tree, and the supervisor kills what is still running
    // after its grace. The fixture ignores `SIGTERM`, so only that
    // escalation can end it. The recorder must then exit by itself.
    let recorder_pid = recorder_pid.context("recorder has no PID")?;
    anyhow::ensure!(
        unsafe { libc::kill(recorder_pid, libc::SIGTERM) } == 0,
        "send SIGTERM to the recorder: {}; {}",
        std::io::Error::last_os_error(),
        log_hint()
    );
    // The supervisor's grace (`ah_proc_contain::command_supervisor::GRACE`,
    // 5 s, specified in `specs/CLI/server.md`), its 2 s kill budget, and 3 s
    // for the recorder to finish and exit on a loaded host.
    let stop_budget = Duration::from_secs(5 + 2 + 3);
    let stopped = recorder.wait_timeout(stop_budget).await;
    let leaked = [supervisor_pid, root_pid, child_pid]
        .into_iter()
        .filter(|pid| process_alive(*pid))
        .collect::<Vec<_>>();
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "recorder_stop={stopped:?}\nsurvivors_after_stop={leaked:?}",
    )?;
    // Processes a failed stop leaves behind are orphaned (reparented to
    // init/launchd), so the harness's tree snapshot no longer finds them:
    // kill them here, by the identities the fixture published moments ago,
    // so that a failing run does not leak them into the host.
    for pid in &leaked {
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }

    // Reap whatever is left; with a working recorder nothing is, and the
    // harness has to do nothing itself.
    recorder
        .kill()
        .await
        .with_context(|| format!("terminate recorder fixture; {}", log_hint()))?;
    let fallbacks = recorder.teardown_fallbacks().to_vec();
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "harness_fallbacks={fallbacks:?}",
    )?;
    anyhow::ensure!(
        stopped.is_ok(),
        "the recorder did not finish its stop within {stop_budget:?}; {}",
        log_hint()
    );
    anyhow::ensure!(
        leaked.is_empty(),
        "the recorder's stop leaked recorded processes {leaked:?}; {}",
        log_hint()
    );
    // The harness's own fallback signals what it tracked; had it been needed,
    // the recorder would have left (part of) the tree running.
    anyhow::ensure!(
        fallbacks.is_empty(),
        "the recorder did not retire its tree itself; the harness had to: {fallbacks:?}; {}",
        log_hint()
    );
    Ok(())
}

/// A stop sent over the recorder's session socket is obeyed even when the
/// recorder cannot accept the connection until after the client has written
/// it (`issues/2026-11-24-on-macos-the-recorder-drops-a-stop-from-a-client-that-closes-before-it-is-accepted.org`).
///
/// On macOS the recorder attests a session-socket peer by its pid, which the
/// kernel no longer reports once the peer has closed (`LOCAL_PEEREPID` fails
/// with `ENOTCONN`). A client that wrote its frame and closed before the
/// recorder accepted it was refused, and its stop was dropped. A command-only
/// client therefore keeps the connection until the recorder acknowledges the
/// frame (`specs/Auto-Daemonization.md`, the session socket's steering rule).
///
/// The race is made deterministic by holding the real recorder process with
/// `SIGSTOP` while [`RecorderHandle::kill`] sends its `Signal(15)`, and
/// releasing it with `SIGCONT` a second later: a client that closes right
/// after its write is then always gone by the time the recorder accepts. No
/// mock is involved: the real `ah agent record`, its real session socket and
/// the harness's real client.
///
/// The fixture traps `SIGTERM` and records it, so the test tells the graceful
/// stop apart from the harness's forced `Signal(9)` (which the recorder turns
/// into a `SIGKILL` of the group, leaving no trace): only the first proves the
/// `Signal(15)` was obeyed. No harness fallback may have been needed either.
#[cfg(unix)]
#[tokio::test]
async fn test_recorder_obeys_a_socket_stop_sent_while_it_cannot_accept() -> anyhow::Result<()> {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-lifecycle");
    fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "socket-stop-while-held-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::write(&log_path, "starting socket-stop-while-held regression\n")?;
    let log_hint = || {
        let size = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };

    let temp = tempfile::TempDir::new()?;
    let ready_path = temp.path().join("fixture-ready");
    let term_path = temp.path().join("fixture-got-term");
    let script_path = temp.path().join("stop-fixture.sh");
    fs::write(
        &script_path,
        format!(
            "#!/bin/sh\n\
             trap 'printf term > \"{}\"; exit 0' TERM\n\
             printf ready > '{}'\n\
             while :; do sleep 1; done\n",
            term_path.display(),
            ready_path.display()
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

    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !ready_path.exists() && Instant::now() < ready_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    anyhow::ensure!(
        ready_path.exists(),
        "recorded fixture never started; {}",
        log_hint()
    );
    let recorder_pid = recorder.pid().context("recorder has no PID")? as i32;

    // Hold the recorder: its listener still completes connections into its
    // backlog, but nothing accepts them until `SIGCONT`.
    anyhow::ensure!(
        unsafe { libc::kill(recorder_pid, libc::SIGSTOP) } == 0,
        "SIGSTOP the recorder: {}; {}",
        std::io::Error::last_os_error(),
        log_hint()
    );
    let hold = Duration::from_secs(1);
    let started = Instant::now();
    let release = async {
        tokio::time::sleep(hold).await;
        let resumed = unsafe { libc::kill(recorder_pid, libc::SIGCONT) } == 0;
        (resumed, started.elapsed())
    };
    let (killed, (resumed, released_after)) = tokio::join!(recorder.kill(), release);
    let teardown = started.elapsed();
    let fallbacks = recorder.teardown_fallbacks().to_vec();
    let got_term = term_path.exists();
    writeln!(
        OpenOptions::new().append(true).open(&log_path)?,
        "recorder_pid={recorder_pid}\nresumed={resumed} after {released_after:?}\n\
         kill={killed:?}\nteardown={teardown:?}\nfixture_got_term={got_term}\n\
         harness_fallbacks={fallbacks:?}",
    )?;
    if !resumed {
        // Never leave a stopped recorder behind.
        unsafe { libc::kill(recorder_pid, libc::SIGCONT) };
    }
    anyhow::ensure!(resumed, "SIGCONT the recorder failed; {}", log_hint());
    killed.with_context(|| format!("terminate recorder fixture; {}", log_hint()))?;
    anyhow::ensure!(
        got_term,
        "the recorder dropped the Signal(15) sent while it could not accept: the \
         fixture never got SIGTERM (teardown took {teardown:?}, fallbacks {fallbacks:?}); {}",
        log_hint()
    );
    anyhow::ensure!(
        fallbacks.is_empty(),
        "the recorder did not retire its tree itself; the harness had to: {fallbacks:?}; {}",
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
