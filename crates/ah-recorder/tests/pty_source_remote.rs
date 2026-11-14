// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! Layer-1 unit tests for `PtySource::Remote` / `run_remote_pty`
//! (SSH-Remote-Sessions M3).
//!
//! These tests drive the recorder's remote PTY path with an **in-memory mock
//! command-exec channel** (`tokio::io::duplex`) — no daemon, no SSH, no real
//! PTY. The mock service speaks the exact wire protocol the real daemon speaks
//! (`SpawnRequest`/`SpawnAck` then a `TaskManagerMessage` stream), so the test
//! exercises the genuine `from_remote_command_exec` + `run_remote_pty` code
//! paths and asserts:
//!
//! * the recorder sends a correct `SpawnRequest`;
//! * server-emitted `PtyData`/`PtyExit` frames are written to the `.ahr` file
//!   and broadcast to the session socket;
//! * follower `inject_rx` / `resize_rx` are forwarded back to the channel as
//!   `InjectInput` / `PtyResize` frames;
//! * the child's exit code is propagated through `RecordingResult`.
//!
//! @tag ah-recorder ssh-remote-sessions m3
//! @spec specs/SSH-Remote-Sessions.md

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::command_exec::{SpawnAck, SpawnRequest};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncWriteExt, ReadHalf, WriteHalf};

/// Drives one side of the mock command-exec channel: reads the SpawnRequest,
/// replies with an ack, emits the scripted server→client frames, and records
/// every client→server control frame it receives so the test can assert on
/// forwarded input/resize.
struct MockService {
    reader: ReadHalf<tokio::io::DuplexStream>,
    writer: WriteHalf<tokio::io::DuplexStream>,
}

/// @tag ah-recorder ssh-remote-sessions m3
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_source_remote_loop_unit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ahr_path = tmp.path().join("remote.ahr");
    let session_socket = tmp.path().join("session.sock");

    // In-memory bidirectional channel standing in for the forwarded
    // command-exec socket.
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (srv_reader, srv_writer) = tokio::io::split(server_side);
    let mut service = MockService {
        reader: srv_reader,
        writer: srv_writer,
    };

    // Captured control frames the recorder forwards back to the service.
    let captured: Arc<Mutex<Vec<TaskManagerMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_task = Arc::clone(&captured);

    // The mock service: handshake, then emit output, then wait for the
    // injected input + resize the test triggers, then exit.
    let service_task = tokio::spawn(async move {
        // 1. Read the SpawnRequest and assert it carries the configured command.
        let req = SpawnRequest::read_from(&mut service.reader).await.expect("read spawn request");
        assert_eq!(req.program(), "echo");
        assert_eq!(req.args(), vec!["hello".to_string()]);
        assert_eq!(req.cols, 100);
        assert_eq!(req.rows, 30);

        // 2. Ack with a fake pid.
        SpawnAck::ok(4242).write_to(&mut service.writer).await.expect("write ack");

        // 3. Emit a chunk of PTY output.
        TaskManagerMessage::PtyData(b"hello\r\n".to_vec())
            .write_to(&mut service.writer)
            .await
            .expect("write pty data");
        service.writer.flush().await.expect("flush");

        // 4. Read the two control frames the recorder forwards back.
        for _ in 0..2 {
            match TaskManagerMessage::read_from(&mut service.reader).await {
                Ok(msg) => captured_for_task.lock().unwrap().push(msg),
                Err(e) => panic!("service failed reading control frame: {e}"),
            }
        }

        // 5. Exit with code 7.
        TaskManagerMessage::PtyExit(7)
            .write_to(&mut service.writer)
            .await
            .expect("write exit");
        service.writer.flush().await.expect("flush exit");
    });

    let config = PassthroughRecorderConfig {
        command: "echo".to_string(),
        args: vec!["hello".to_string()],
        session_socket_path: Some(session_socket.clone()),
        pty_cols: 100,
        pty_rows: 30,
        out_file: Some(ahr_path.clone()),
        session_socket_grace_period_ms: 0,
        ..Default::default()
    };

    let mut recorder = PassthroughRecorder::from_remote_command_exec(client_side, config)
        .await
        .expect("start remote recorder");

    // Connect a follower to the session socket and send keystrokes + resize.
    // These travel inject_rx/resize_rx → run_remote_pty → the mock service.
    let follower = tokio::net::UnixStream::connect(&session_socket)
        .await
        .expect("follower connects to session socket");
    let (_fr, mut fw) = tokio::io::split(follower);
    use ah_passthrough_protocol::FollowerToServer;
    FollowerToServer::Keystrokes(b"abc".to_vec())
        .write_to(&mut fw)
        .await
        .expect("send keystrokes");
    FollowerToServer::Resize {
        cols: 132,
        rows: 50,
    }
    .write_to(&mut fw)
    .await
    .expect("send resize");
    fw.flush().await.expect("flush follower");

    let result = recorder.run().await.expect("recorder run");

    // Exit code propagated.
    assert_eq!(
        result.exit_status.code,
        Some(7),
        "remote exit code must propagate through RecordingResult"
    );

    service_task.await.expect("service task join");

    // The recorder forwarded the follower's keystrokes and resize to the
    // service as InjectInput + PtyResize frames.
    let frames = captured.lock().unwrap().clone();
    assert!(
        frames
            .iter()
            .any(|m| matches!(m, TaskManagerMessage::InjectInput(b) if b == b"abc")),
        "expected forwarded InjectInput(abc), got {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|m| matches!(m, TaskManagerMessage::PtyResize((c, r)) if *c == 132 && *r == 50)),
        "expected forwarded PtyResize(132x50), got {frames:?}"
    );

    // The .ahr file recorded the data: it must contain a Data record with the
    // emitted bytes.
    let mut reader = ah_recorder::AhrReader::new(&ahr_path).expect("open ahr");
    let events = reader.read_all_events().expect("read ahr events");
    let saw_data = events.iter().any(|e| match e {
        ah_recorder::AhrEvent::Data { data, .. } => data.windows(5).any(|w| w == b"hello"),
        _ => false,
    });
    assert!(
        saw_data,
        "remote .ahr must contain the emitted output bytes"
    );
}

/// Run a remote recorder against a mock command-exec service that exits
/// with code 1 and then sends `after_exit` (nothing when `None`) before it
/// closes the channel; the recorder's exit status and how long its run took.
async fn remote_exit_with(
    after_exit: Option<TaskManagerMessage>,
) -> (
    ah_recorder::passthrough_recorder::ExitStatus,
    std::time::Duration,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (mut srv_reader, mut srv_writer) = tokio::io::split(server_side);
    let service_task = tokio::spawn(async move {
        SpawnRequest::read_from(&mut srv_reader).await.expect("read spawn request");
        SpawnAck::ok(4242).write_to(&mut srv_writer).await.expect("write ack");
        TaskManagerMessage::PtyExit(1)
            .write_to(&mut srv_writer)
            .await
            .expect("write exit");
        if let Some(frame) = after_exit {
            frame.write_to(&mut srv_writer).await.expect("write the frame after the exit");
        }
        srv_writer.flush().await.expect("flush");
        // Both halves drop here, so the channel closes, as the daemon's does
        // once it has relayed the exit.
    });
    let config = PassthroughRecorderConfig {
        command: "agent".to_string(),
        session_socket_path: Some(tmp.path().join("session.sock")),
        out_file: Some(tmp.path().join("remote.ahr")),
        session_socket_grace_period_ms: 0,
        ..Default::default()
    };
    let mut recorder = PassthroughRecorder::from_remote_command_exec(client_side, config)
        .await
        .expect("start remote recorder");
    // Only the run: building the recorder (its socket, its writer) is not
    // the wait after `PtyExit` this measures.
    let started = std::time::Instant::now();
    let result = recorder.run().await.expect("recorder run");
    let took = started.elapsed();
    service_task.await.expect("service task join");
    (result.exit_status, took)
}

/// NI-M7 (4), `specs/Session-Activity-States.md` § How an execution ends,
/// decision 4: the `PtyExitSignal` frame the remote-session daemon sends
/// after `PtyExit` tells the recorder its remote child died by a signal, so
/// the exit reads as a local signal death does (code `1`, `signaled`)
/// instead of a crash. A daemon that predates the frame closes the channel
/// after `PtyExit`, and the recorder reads the code alone without waiting
/// out its bound; a frame of a version this build does not know, or another
/// frame, reads the same.
///
/// @tag ah-recorder ssh-remote-sessions
/// @spec specs/Session-Activity-States.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ni_m7_4_a_remote_signal_death_reads_as_one() {
    use ah_core::task_manager_wire::PtyExitSignalPayload;
    let (signal_death, _) = remote_exit_with(Some(TaskManagerMessage::PtyExitSignal(
        PtyExitSignalPayload::for_exit(true),
    )))
    .await;
    assert_eq!(signal_death.code, Some(1));
    assert!(
        signal_death.signaled,
        "the daemon's PtyExitSignal says the remote child died by a signal: {signal_death:?}"
    );

    let (crash, _) = remote_exit_with(Some(TaskManagerMessage::PtyExitSignal(
        PtyExitSignalPayload::for_exit(false),
    )))
    .await;
    assert_eq!((crash.code, crash.signaled), (Some(1), false), "{crash:?}");

    let (old_daemon, took) = remote_exit_with(None).await;
    assert_eq!(
        (old_daemon.code, old_daemon.signaled),
        (Some(1), false),
        "{old_daemon:?}"
    );
    assert!(
        took < std::time::Duration::from_millis(900),
        "a daemon that closes the channel after PtyExit costs no wait: {took:?}"
    );

    let (unknown_version, _) = remote_exit_with(Some(TaskManagerMessage::PtyExitSignal(
        PtyExitSignalPayload {
            version: 2,
            signaled: 1,
            signal: 9,
        },
    )))
    .await;
    assert!(!unknown_version.signaled, "{unknown_version:?}");

    let (other_frame, _) =
        remote_exit_with(Some(TaskManagerMessage::PtyData(b"late".to_vec()))).await;
    assert!(!other_frame.signaled, "{other_frame:?}");
}
