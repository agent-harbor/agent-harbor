// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A direct-launcher session — the shape `ah review` launches every reviewer as
//! (`ah <agent> --non-interactive --no-viewer`, which re-execs itself with
//! `--no-record` under a recorder) — must leave its terminal stream in the
//! session's own recording directory, `<recordings_dir>/<session_id>/recording.ahr`.
//!
//! That is the canonical local-session layout in `specs/Local-Mode.md` §3.4 and
//! `specs/ah-agent-record.md`, and the ONLY path a session's terminal stream is
//! reachable from by session id:
//!
//! * `ah_rest_server::handlers::recording_rpc::load_recording_from_dir` joins
//!   `<session_id>/recording.ahr` — `GET /sessions/{id}/recording/moments`,
//!   `/seek` and `/history` answer "not held" when nothing is there.
//! * `ah_core::AgentExecutor::find_recording_for_session` resolves the file the
//!   TUI opens in `ah agent replay`.
//! * The daemon's `recordings_index` row points at the sibling
//!   `<session_id>/events.ahr`, so both halves of one session live in one
//!   directory.
//!
//! The regression these tests pin: the launcher used to compute a
//! date-partitioned `<recordings_dir>/YYYY/MM/<session_id>.ahr` instead. The PTY
//! bytes were captured in full, but nothing associated them with the session, so
//! every reader above reported an empty or missing recording — which is why
//! `ah review`'s reviewer recordings looked empty while the VM path (whose
//! in-VM recorder writes inside the session directory) looked complete.
//!
//! The agent is a deterministic shell script pinned through `AH_CLAUDE_BINARY`:
//! no real LLM, no credentials, no network. `--no-monitoring` keeps the run
//! hermetic (no daemon, so no sibling `events.ahr`); the recorder's own
//! `RecAgentEvent`s still land in the recording, so one file carries both the
//! agent events and the terminal stream.

#![cfg(unix)]

use ah_process_output::ReliableWaitWithOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_core::{AgentExecutor, SESSION_RECORDING_AHR_FILE_NAME};
use ah_recorder::{AhrEvent, AhrReader};

/// Exact bytes the fake agent writes to its PTY. Asserting on these makes the
/// test a statement about the recorded terminal stream rather than about the
/// file being larger than an AHR header.
const FIRST_LINE: &str = "AH-REVIEWER-RECORDING-MARKER-7f3a";
const SECOND_LINE: &str = "reviewer-finished-marker-b21c";

/// Write a deterministic stand-in for the `claude` CLI: it answers `--version`
/// (the agent-catalog probe) and otherwise prints two known lines and exits.
fn write_fake_agent(dir: &Path) -> PathBuf {
    let path = dir.join("claude");
    ah_test_process_tree::write_executable(
        &path,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in\n\
             --version) echo '1.2.3 (Claude Code)'; exit 0 ;;\n\
             esac\n\
             printf '{FIRST_LINE}\\n'\n\
             sleep 0.2\n\
             printf '{SECOND_LINE}\\n'\n\
             exit 0\n"
        ),
    )
    .expect("write fake agent script");
    path
}

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> std::process::Output {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the direct launcher");
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    child.reliable_wait_with_output().expect("collect launcher output")
}

/// Every `.ahr` anywhere under `root`, sorted, so the assertions can be about
/// the whole recordings tree and not only about the file we expect.
fn all_ahr_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("ahr") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A reviewer-shaped direct-launcher run records its terminal stream into the
/// session's recording directory, and the session-id lookup finds it there.
#[test]
#[serial_test::serial(env)]
fn direct_launcher_records_terminal_stream_into_the_session_recording_directory() {
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let tmp = tempfile::tempdir().expect("tempdir");
    let ah_home = tmp.path().join("ah-home");
    let workdir = tmp.path().join("work");
    let bin_dir = tmp.path().join("bin");
    for dir in [&ah_home, &workdir, &bin_dir] {
        std::fs::create_dir_all(dir).expect("create test directory");
    }
    let fake_agent = write_fake_agent(&bin_dir);

    let mut cmd = Command::new(ah_bin);
    cmd.args([
        "claude",
        "--non-interactive",
        "--no-viewer",
        "--no-monitoring",
        "--no-sandbox",
        "--working-copy",
        "in-place",
    ])
    .arg("--cwd")
    .arg(&workdir)
    .arg("review this")
    .current_dir(&workdir)
    .env("AH_HOME", &ah_home)
    .env("AH_CLAUDE_BINARY", &fake_agent)
    // The stand-in needs no credential, but `ah`'s non-interactive Claude
    // preflight refuses a launch it cannot authenticate. Without this the
    // test passed only where the preflight found the developer's own login
    // (on macOS, Claude Code's `Claude Code-credentials` Keychain item) and
    // failed on a host whose login Keychain is locked or empty. A fixed,
    // invalid key makes the launch independent of whoever runs it.
    .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
    // What an AH-spawned agent shell (a reviewer among them) is marked with; carried so this run takes the same
    // no-multiplexer, no-human-watching branches a reviewer does.
    .env("IN_AGENT_SHELL", "review")
    // The recordings root must come from AH_HOME alone, and no ambient daemon
    // may be adopted: both would make the assertions depend on the machine.
    .env_remove("AH_RECORDINGS_DIR")
    .env_remove("AH_RECORD_OUT_FILE")
    .env_remove("AH_TASK_MANAGER_SOCKET");

    let output = run_with_timeout(cmd, Duration::from_secs(120));
    let diagnostics = format!(
        "\n--- launcher stdout ---\n{}\n--- launcher stderr ---\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.status.success(),
        "the direct launcher must exit cleanly against the fake agent, got {:?}{diagnostics}",
        output.status,
    );

    let recordings_root = ah_home.join("recordings");
    let recordings = all_ahr_files(&recordings_root);
    assert_eq!(
        recordings.len(),
        1,
        "exactly one recording is expected under {}, found {recordings:?}{diagnostics}",
        recordings_root.display(),
    );
    let recording = &recordings[0];

    // The file name, and the one directory level between it and the recordings
    // root, ARE the contract: a reader that only has the session id must be able
    // to construct this path.
    assert_eq!(
        recording.file_name().and_then(|name| name.to_str()),
        Some(SESSION_RECORDING_AHR_FILE_NAME),
        "the PTY stream must be the session's `{SESSION_RECORDING_AHR_FILE_NAME}`, \
         not a file named after the session{diagnostics}",
    );
    let session_dir = recording.parent().expect("recording has a parent directory");
    assert_eq!(
        session_dir.parent(),
        Some(recordings_root.as_path()),
        "the session directory must sit directly under the recordings root, \
         not inside a date partition{diagnostics}",
    );
    let session_id = session_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("session directory name is UTF-8");
    uuid::Uuid::parse_str(session_id).unwrap_or_else(|error| {
        panic!(
            "the directory holding the recording must be named after the recorder-owned \
             session id, got {session_id:?}: {error}{diagnostics}"
        )
    });

    // The recorded terminal stream must reproduce the agent's output exactly,
    // and the recording must carry agent events as well as PTY data.
    let mut reader = AhrReader::new(recording).expect("open the session recording");
    let events = reader.read_all_events().expect("read the session recording");
    let mut terminal = Vec::new();
    let mut agent_events = 0usize;
    let mut data_records = 0usize;
    for event in &events {
        match event {
            AhrEvent::Data { data, .. } => {
                terminal.extend_from_slice(data);
                data_records += 1;
            }
            AhrEvent::AgentEvent { .. } => agent_events += 1,
            _ => {}
        }
    }
    let terminal = String::from_utf8_lossy(&terminal).to_string();
    assert!(
        terminal.contains(FIRST_LINE) && terminal.contains(SECOND_LINE),
        "the recorded terminal stream must contain the agent's exact output \
         ({FIRST_LINE:?} then {SECOND_LINE:?}); recorded {data_records} data record(s): \
         {terminal:?}{diagnostics}",
    );
    assert!(
        agent_events > 0,
        "the recording must carry agent events beside the terminal stream; \
         {} record(s) total, {data_records} data{diagnostics}",
        events.len(),
    );

    // Finally: the session id alone must resolve to this exact file, which is
    // what makes the recording a record of the session rather than an orphan.
    let resolved = with_ah_home(&ah_home, || {
        AgentExecutor::find_recording_for_session(session_id)
            .expect("look up the recording for the session")
    });
    assert_eq!(
        resolved.as_deref(),
        Some(recording.as_path()),
        "`find_recording_for_session` must resolve the session's recording{diagnostics}",
    );
}

/// The canonical session-directory path wins, and recordings written in the
/// historical date-partitioned layout stay reachable.
#[test]
#[serial_test::serial(env)]
fn session_recording_lookup_prefers_the_session_directory_over_the_date_partition() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ah_home = tmp.path().join("ah-home");
    let recordings = ah_home.join("recordings");
    let legacy_only = "11111111-1111-4111-8111-111111111111";
    let both = "22222222-2222-4222-8222-222222222222";

    let legacy_dir = recordings.join("2026").join("09");
    std::fs::create_dir_all(&legacy_dir).expect("create legacy date partition");
    let legacy_only_path = legacy_dir.join(format!("{legacy_only}.ahr"));
    std::fs::write(&legacy_only_path, b"legacy-only").expect("write legacy recording");
    std::fs::write(legacy_dir.join(format!("{both}.ahr")), b"legacy-shadowed")
        .expect("write shadowed legacy recording");

    let canonical_dir = recordings.join(both);
    std::fs::create_dir_all(&canonical_dir).expect("create session directory");
    let canonical_path = canonical_dir.join(SESSION_RECORDING_AHR_FILE_NAME);
    std::fs::write(&canonical_path, b"canonical").expect("write canonical recording");

    let (legacy_resolved, both_resolved, missing_resolved) = with_ah_home(&ah_home, || {
        (
            AgentExecutor::find_recording_for_session(legacy_only).expect("legacy lookup"),
            AgentExecutor::find_recording_for_session(both).expect("canonical lookup"),
            AgentExecutor::find_recording_for_session("33333333-3333-4333-8333-333333333333")
                .expect("missing lookup"),
        )
    });

    assert_eq!(
        legacy_resolved.as_deref(),
        Some(legacy_only_path.as_path()),
        "a recording written in the date-partitioned layout must stay replayable",
    );
    assert_eq!(
        both_resolved.as_deref(),
        Some(canonical_path.as_path()),
        "the session's own recording directory must win over a date-partitioned file",
    );
    assert_eq!(
        missing_resolved, None,
        "a session with no recording must resolve to None, not to another session's file",
    );
}

/// Run `body` with `AH_HOME` pointed at `ah_home`, restoring the previous value
/// afterwards. `AgentExecutor::find_recording_for_session` reads the process
/// environment, and `AH_RECORDINGS_DIR` must not be able to redirect the root
/// out from under it.
fn with_ah_home<T>(ah_home: &Path, body: impl FnOnce() -> T) -> T {
    struct Restore {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }
    impl Restore {
        fn take(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            #[allow(unused_unsafe)]
            {
                std::env::remove_var(key);
            }
            Self { key, previous }
        }
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            #[allow(unused_unsafe)]
            {
                match self.previous.take() {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    let _recordings_dir = Restore::take("AH_RECORDINGS_DIR");
    let _ah_home = Restore::take("AH_HOME");
    #[allow(unused_unsafe)]
    {
        std::env::set_var("AH_HOME", ah_home);
    }
    body()
}
