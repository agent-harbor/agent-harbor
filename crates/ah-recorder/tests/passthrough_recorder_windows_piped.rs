// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows-only integration tests for the `PassthroughRecorder` piped-stdio
//! backend.
//!
//! Background: portable-pty's ConPTY backend does not reliably execute headless
//! children on Windows (the child process is created but never actually runs —
//! see `crates/ah-command-trace-e2e-tests/tests/passthrough_recorder.rs` for
//! the diagnostic and `specs/Public/Command-Execution-Tracing.md` for the
//! Windows platform notes). To deliver functional parity with Unix the
//! recorder uses a piped-stdio fallback on Windows, captured by dedicated
//! reader threads that produce the same `PtyEvent` stream the Unix PTY path
//! produces. These tests exercise the production code path —
//! `PassthroughRecorder::start` then `run` — and assert:
//!
//!   1. `cmd.exe /c echo` output is captured byte-perfectly via the output
//!      buffer hook (proves stdout is piped, not inherited).
//!   2. The same output is also written into the `.ahr` recording file as
//!      `Record::Data` frames (proves the AHR pipeline is wired on Windows).
//!   3. A follower connected to the session socket receives the same output
//!      bytes wrapped in `TaskManagerMessage::PtyData` frames (proves the
//!      multi-follower broadcast path is wired on Windows).
//!   4. The recorder reports the child's exit code correctly.
//!
//! `PassthroughRecorder` is not `Send` (its `RecordingSession` contains a
//! `!Send` `Rc<RefCell<TerminalState>>`), so we drive `run()` from a
//! `tokio::task::LocalSet` like the existing Unix integration tests in this
//! crate do.

#![cfg(windows)]

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_ipc::connect as ipc_connect;
use ah_recorder::{
    AhrReader,
    passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig},
};
use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::timeout;

/// Read every PTY-data byte that was written to an AHR file by replaying it
/// through the public `AhrReader`. Returns the concatenated payload bytes
/// across all `AhrEvent::Data` records (no resize / agent-event frames
/// expected from the piped backend on cmd.exe `/c echo`).
fn read_ahr_data_bytes(path: &std::path::Path) -> Result<Vec<u8>> {
    let mut reader = AhrReader::new(path)?;
    let events = reader.read_all_events()?;
    let mut out = Vec::new();
    for ev in events {
        if let ah_recorder::AhrEvent::Data { data, .. } = ev {
            out.extend_from_slice(&data);
        }
    }
    Ok(out)
}

/// Spawn `cmd.exe /c <inner>` under the production passthrough recorder API
/// and return the captured stdout buffer, AHR-data bytes, and child exit
/// code.
///
/// Drives `recorder.run()` from a `LocalSet` because `PassthroughRecorder`
/// is `!Send`.
async fn run_recorder(inner_cmd: &str) -> Result<(Vec<u8>, Vec<u8>, Option<u32>)> {
    let tmp = tempfile::tempdir()?;
    let ahr_path = tmp.path().join("recording.ahr");
    let output_buffer = Arc::new(Mutex::new(Vec::<u8>::new()));

    let config = PassthroughRecorderConfig {
        command: "cmd.exe".to_string(),
        args: vec!["/c".into(), inner_cmd.into()],
        out_file: Some(ahr_path.clone()),
        session_socket_path: None,
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };

    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(async move {
            let mut recorder = PassthroughRecorder::start(config).await?;
            let result = timeout(Duration::from_secs(30), recorder.run()).await??;
            Result::<_, anyhow::Error>::Ok(result)
        })
        .await?;

    let captured = output_buffer.lock().unwrap().clone();
    let ahr_bytes = read_ahr_data_bytes(&ahr_path)?;
    // tmp drops here; we've already extracted everything we need.
    drop(tmp);

    Ok((captured, ahr_bytes, result.exit_status.code))
}

/// Production-path test: `cmd.exe /c echo hello-from-piped` runs under the
/// passthrough recorder, captures bytes via the output_buffer hook, writes
/// them to `.ahr`, and exits with code 0.
#[tokio::test]
async fn windows_piped_captures_cmd_echo_into_ahr_and_buffer() -> Result<()> {
    let (captured, ahr_bytes, exit_code) = run_recorder("echo hello-from-piped").await?;

    assert_eq!(
        exit_code,
        Some(0),
        "cmd.exe /c echo should exit 0; got {:?}",
        exit_code
    );

    let text = String::from_utf8_lossy(&captured);
    assert!(
        text.contains("hello-from-piped"),
        "output_buffer should contain echoed text; got {:?}",
        text
    );

    let ahr_text = String::from_utf8_lossy(&ahr_bytes);
    assert!(
        ahr_text.contains("hello-from-piped"),
        ".ahr Data records should contain the same echoed text; got {:?}",
        ahr_text
    );

    Ok(())
}

/// Verifies that the recorder distinguishes exit codes — a non-zero exit
/// from `cmd.exe /c exit 7` round-trips through `RecordingResult::exit_status`.
#[tokio::test]
async fn windows_piped_reports_child_exit_code() -> Result<()> {
    let (_captured, _ahr_bytes, exit_code) = run_recorder("exit 7").await?;
    assert_eq!(
        exit_code,
        Some(7),
        "expected exit code 7 from `cmd.exe /c exit 7`; got {:?}",
        exit_code
    );
    Ok(())
}

/// Verifies the session-socket follower pathway end-to-end on Windows:
/// a follower connecting to the session socket receives the same bytes the
/// child wrote to stdout, wrapped in `PtyData` frames. This proves the
/// piped backend correctly broadcasts captured bytes — the production code
/// path the IDE and SessionViewer attach to.
#[tokio::test]
async fn windows_piped_session_socket_delivers_child_output_to_follower() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ahr_path = tmp.path().join("recording.ahr");
    let sock_path = tmp.path().join("passthrough-piped.sock");

    let config = PassthroughRecorderConfig {
        command: "cmd.exe".to_string(),
        args: vec!["/c".into(), "echo follower-trace".into()],
        out_file: Some(ahr_path.clone()),
        session_socket_path: Some(sock_path.clone()),
        // Keep the socket open long enough for a late follower connection.
        session_socket_grace_period_ms: 2000,
        ..Default::default()
    };

    let local = tokio::task::LocalSet::new();
    let sock_path_for_follower = sock_path.clone();

    let (follower_bytes, exit_code) = local
        .run_until(async move {
            // Start the recorder before spawning the follower so the
            // listener exists by the time we connect.
            let mut recorder = PassthroughRecorder::start(config).await?;

            // Spawn the follower in the same LocalSet — it's not `Send`
            // because `ipc_connect` returns a non-Send stream on Windows
            // named pipes, but it's `'static` from the LocalSet's view.
            let follower_handle = tokio::task::spawn_local(async move {
                // Brief retry while the listener binds.
                let mut stream = {
                    let mut last_err: Option<anyhow::Error> = None;
                    let mut connected = None;
                    for _ in 0..200 {
                        match ipc_connect(&sock_path_for_follower).await {
                            Ok(s) => {
                                connected = Some(s);
                                break;
                            }
                            Err(e) => {
                                last_err = Some(e.into());
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                    }
                    connected.ok_or_else(|| {
                        last_err.unwrap_or_else(|| {
                            anyhow::anyhow!("failed to connect to session socket")
                        })
                    })?
                };

                let mut accumulated = Vec::new();
                loop {
                    match timeout(
                        Duration::from_secs(8),
                        TaskManagerMessage::read_from(&mut stream),
                    )
                    .await
                    {
                        Ok(Ok(TaskManagerMessage::PtyData(bytes))) => {
                            accumulated.extend_from_slice(&bytes);
                        }
                        Ok(Ok(_other)) => {
                            // Ignore non-data frames (resize/exit) — the
                            // assertion only cares about the byte stream.
                        }
                        Ok(Err(_)) => break, // peer EOF
                        Err(_) => break,     // timeout — recorder finished broadcasting
                    }
                }
                Result::<_, anyhow::Error>::Ok(accumulated)
            });

            let result = timeout(Duration::from_secs(30), recorder.run()).await??;
            let follower_bytes = follower_handle.await??;
            Result::<_, anyhow::Error>::Ok((follower_bytes, result.exit_status.code))
        })
        .await?;

    drop(tmp);

    assert_eq!(exit_code, Some(0), "cmd.exe exit code mismatch");

    let decoded_text = String::from_utf8_lossy(&follower_bytes);
    assert!(
        decoded_text.contains("follower-trace"),
        "follower should have received the child's stdout via the session \
         socket; PtyData payload concat = {:?}",
        decoded_text
    );

    Ok(())
}
