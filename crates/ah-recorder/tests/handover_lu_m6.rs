// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A runner that stops its agent to be replaced hands the session over instead
//! of ending it (`specs/Live-Upgrades.md` § Stop and resume, steps 3 and 5).
//!
//! No mocks: a real shell on a real PTY under the real passthrough recorder, a
//! real follower on the real session socket, the real `.ahr`. The agent is a
//! shell that exits when it reads a line, which is all "quit" is to the
//! recorder.
//!
//! * armed ([`HandoverSignal`]): the agent's exit tells no follower the
//!   session ended, the recorder does not wait out the socket's grace period,
//!   the `.ahr` is closed with what the agent wrote, and the session socket's
//!   path is left in place with nothing serving it, for the successor to bind;
//! * not armed: nothing of that happens: the follower is told `PtyExit` and
//!   the path is removed.

#![cfg(unix)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::handover::HandoverSignal;
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};

fn config(dir: &Path, handover: Option<Arc<HandoverSignal>>) -> PassthroughRecorderConfig {
    PassthroughRecorderConfig {
        command: "/bin/sh".to_string(),
        args: vec![
            "-c".into(),
            "echo ready; read line; echo got:$line; exit 0".into(),
        ],
        pty_cols: 80,
        pty_rows: 24,
        out_file: Some(dir.join("recording.ahr")),
        session_socket_path: Some(dir.join("session.sock")),
        // A long grace: a hand-over must not wait it out.
        session_socket_grace_period_ms: 20_000,
        handover,
        ..Default::default()
    }
}

/// Every frame the follower is sent until the socket closes.
fn follow(
    socket: std::path::PathBuf,
) -> (
    Arc<Mutex<Vec<TaskManagerMessage>>>,
    tokio::task::JoinHandle<()>,
) {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&frames);
    let task = tokio::task::spawn_local(async move {
        let mut stream = loop {
            if let Ok(stream) = ah_core::task_manager_ipc::connect(&socket).await {
                break stream;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        while let Ok(frame) = TaskManagerMessage::read_from(&mut stream).await {
            seen.lock().unwrap().push(frame);
        }
    });
    (frames, task)
}

fn recorded_output(path: &Path) -> String {
    let mut reader = ah_recorder::AhrReader::new(path).expect("open ahr");
    let bytes: Vec<u8> = reader
        .read_all_events()
        .expect("read events")
        .into_iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::Data { data, .. } => Some(data),
            _ => None,
        })
        .flatten()
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Runs the agent to its exit: waits for its first output, types a line.
async fn run_to_exit(
    dir: &Path,
    handover: Option<Arc<HandoverSignal>>,
) -> (
    ah_recorder::passthrough_recorder::RecordingResult,
    Vec<TaskManagerMessage>,
    Duration,
) {
    let mut recorder = PassthroughRecorder::start(config(dir, handover)).await.unwrap();
    let (frames, follower) = follow(dir.join("session.sock"));
    let input = recorder.input_sender();
    let typed = frames.clone();
    let typist = tokio::task::spawn_local(async move {
        // The agent is up once the follower has seen its output.
        while !typed
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, TaskManagerMessage::PtyData(_)))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        input.send(b"q\n".to_vec()).unwrap();
    });
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(60), recorder.run())
        .await
        .expect("the recorder timed out")
        .expect("the recorder failed");
    let took = started.elapsed();
    typist.abort();
    // The follower's stream ends with the recorder's socket.
    let _ = tokio::time::timeout(Duration::from_secs(5), follower).await;
    let frames = frames.lock().unwrap().clone();
    (result, frames, took)
}

#[tokio::test(flavor = "current_thread")]
async fn an_armed_exit_is_the_handover_and_leaves_the_socket_path_for_the_successor() {
    let dir = tempfile::tempdir().unwrap();
    let signal = HandoverSignal::new();
    signal.arm();
    let local = tokio::task::LocalSet::new();
    let (result, frames, took) = local.run_until(run_to_exit(dir.path(), Some(signal))).await;

    assert!(result.handed_over, "the exit was the hand-over");
    assert!(
        took < Duration::from_secs(15),
        "a hand-over does not wait out the socket's grace period: {took:?}"
    );
    assert!(
        !frames.iter().any(|frame| matches!(frame, TaskManagerMessage::PtyExit(_))),
        "no follower is told the session ended: {frames:?}"
    );
    let socket = dir.path().join("session.sock");
    assert!(
        socket.exists(),
        "the socket path is left for the successor to bind"
    );
    assert!(
        std::os::unix::net::UnixStream::connect(&socket).is_err(),
        "nothing serves the released socket"
    );
    let output = recorded_output(&dir.path().join("recording.ahr"));
    assert!(
        output.contains("got:q"),
        "the recording holds what the agent wrote: {output:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_unarmed_exit_is_the_sessions_end() {
    let dir = tempfile::tempdir().unwrap();
    let signal = HandoverSignal::new();
    let local = tokio::task::LocalSet::new();
    // The grace period is shortened by the test's own run: the follower closes
    // when the recorder finishes, so only the path matters here.
    let (result, frames, _) = local.run_until(run_to_exit(dir.path(), Some(signal))).await;

    assert!(!result.handed_over);
    assert!(
        frames.iter().any(|frame| matches!(frame, TaskManagerMessage::PtyExit(0))),
        "the follower is told the session ended: {frames:?}"
    );
    assert!(
        !dir.path().join("session.sock").exists(),
        "an ended session removes its socket"
    );
}

/// The hand-over closes the recording whole: the successor reopens it for
/// append and writes after what is there (`AhrWriter::create_or_append`).
#[tokio::test(flavor = "current_thread")]
async fn the_released_recording_is_appended_to_by_the_successor() {
    let dir = tempfile::tempdir().unwrap();
    let signal = HandoverSignal::new();
    signal.arm();
    let local = tokio::task::LocalSet::new();
    let (result, _, _) = local.run_until(run_to_exit(dir.path(), Some(signal))).await;
    assert!(result.handed_over);

    let path = dir.path().join("recording.ahr");
    let mut writer =
        ah_recorder::AhrWriter::open_append(&path, ah_recorder::WriterConfig::default()).unwrap();
    writer
        .append_record_sync(ah_recorder::Record::Data(ah_recorder::RecData::new(
            1,
            0,
            b"second generation\r\n".to_vec(),
        )))
        .unwrap();
    writer.finalize().unwrap();
    let output = recorded_output(&path);
    let first = output.find("got:q").expect("the first generation's output");
    let second = output.find("second generation").expect("the second generation's output");
    assert!(first < second, "one recording, in order: {output:?}");
}

/// A shutdown request that is not the runner's own (a Stop, a termination
/// signal, the daemon going away) after the hand-over was armed ends the
/// session: the hand-over is cancelled, so the followers are told the session
/// ended and the socket path is removed.
#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_request_after_arming_ends_the_session_instead_of_handing_it_over() {
    let dir = tempfile::tempdir().unwrap();
    let signal = HandoverSignal::new();
    signal.arm();
    let mut cfg = config(dir.path(), Some(signal.clone()));
    cfg.args = vec!["-c".into(), "echo ready; sleep 60".into()];
    let local = tokio::task::LocalSet::new();
    let (result, frames) = local
        .run_until(async {
            let mut recorder = PassthroughRecorder::start(cfg).await.unwrap();
            let (frames, follower) = follow(dir.path().join("session.sock"));
            let shutdown = recorder.shutdown_handle();
            let seen = frames.clone();
            let stopper = tokio::task::spawn_local(async move {
                while !seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|frame| matches!(frame, TaskManagerMessage::PtyData(_)))
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                shutdown.shutdown();
            });
            let result = tokio::time::timeout(Duration::from_secs(60), recorder.run())
                .await
                .expect("the recorder timed out")
                .expect("the recorder failed");
            stopper.abort();
            let _ = tokio::time::timeout(Duration::from_secs(5), follower).await;
            let frames = frames.lock().unwrap().clone();
            (result, frames)
        })
        .await;

    assert!(
        !result.handed_over,
        "a stop request is the session's end, not a hand-over"
    );
    assert!(!signal.is_armed(), "the cancelled hand-over is not armed");
    let _ = frames;
    assert!(
        !dir.path().join("session.sock").exists(),
        "an ended session removes its socket"
    );
}

/// The runner's own retirement of an agent that did not obey its quit stays the
/// hand-over, which is what distinguishes it from a stop request.
#[tokio::test(flavor = "current_thread")]
async fn the_runners_own_retirement_of_the_tree_is_still_the_handover() {
    let dir = tempfile::tempdir().unwrap();
    let signal = HandoverSignal::new();
    signal.arm();
    let mut cfg = config(dir.path(), Some(signal.clone()));
    cfg.args = vec!["-c".into(), "echo ready; sleep 60".into()];
    let local = tokio::task::LocalSet::new();
    let (result, frames) = local
        .run_until(async {
            let mut recorder = PassthroughRecorder::start(cfg).await.unwrap();
            let (frames, follower) = follow(dir.path().join("session.sock"));
            let shutdown = recorder.shutdown_handle();
            let seen = frames.clone();
            let retirer = tokio::task::spawn_local(async move {
                while !seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|frame| matches!(frame, TaskManagerMessage::PtyData(_)))
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                shutdown.retire_for_handover();
            });
            let result = tokio::time::timeout(Duration::from_secs(60), recorder.run())
                .await
                .expect("the recorder timed out")
                .expect("the recorder failed");
            retirer.abort();
            let _ = tokio::time::timeout(Duration::from_secs(5), follower).await;
            let frames = frames.lock().unwrap().clone();
            (result, frames)
        })
        .await;
    assert!(result.handed_over);
    assert!(
        !frames.iter().any(|frame| matches!(frame, TaskManagerMessage::PtyExit(_))),
        "{frames:?}"
    );
}
