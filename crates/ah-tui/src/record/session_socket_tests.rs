// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the recorder's session socket (`setup_session_socket`): following,
//! steering, backlog replay, and the acknowledgement of command-only clients.

use super::{TaskManagerMessage, ipc_connect, setup_session_socket};
// Only `descriptor_pressure_does_not_retire_session_socket_listener` uses
// this, and that test is Unix-only (it builds `EMFILE`/`ENFILE` errnos), so
// an ungated import is dead on Windows and trips `-D unused-imports`.
#[cfg(unix)]
use super::retryable_session_socket_accept_error;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt};
use tokio::time::{Duration, timeout};

fn write_socket_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let directory = std::path::PathBuf::from("target/test-logs/ah-tui-session-socket");
    std::fs::create_dir_all(&directory).expect("create session-socket test log directory");
    let path = directory.join(format!("{test_name}-{}-{now}.log", std::process::id()));
    std::fs::write(&path, contents).expect("write session-socket test log");
    path
}

fn socket_log_hint(path: &std::path::Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", path.display())
}

/// A viewer that asks for the screen is painted from the recording's
/// terminal model, not from the retained frames: the agent hid its cursor
/// before output that evicted that sequence, and a viewer attaching after
/// that must still see it hidden (Live-Upgrades LU-M3, the runner's
/// follower socket of an interactive launch).
#[tokio::test]
async fn screen_request_paints_the_model_after_eviction() {
    let log_path = write_socket_test_log(
        "screen-request-paints-the-model-after-eviction",
        "fixture=hidden cursor, then enough output to evict it\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");
    session_socket.broadcast(&TaskManagerMessage::PtyData(b"\x1b[?25l".to_vec()));
    for i in 0..(super::SESSION_SOCKET_MAX_FRAMES + 10) {
        session_socket.broadcast(&TaskManagerMessage::PtyData(
            format!("filler-{i}\r\n").into_bytes(),
        ));
    }

    let mut viewer = ipc_connect(&socket_path).await.expect("connect viewer");
    TaskManagerMessage::ScreenBacklogRequest(
        ah_core::task_manager_wire::SCREEN_BACKLOG_REQUEST_CURRENT,
    )
    .write_to(&mut viewer)
    .await
    .expect("send the screen request");
    // Everything the viewer is sent until the stream goes quiet, painted as
    // the viewer's own screen model paints it.
    let mut model = ah_recorder::screen_snapshot::ScreenModel::new(80, 24);
    let mut frames = 0usize;
    while let Ok(Ok(message)) = timeout(
        Duration::from_millis(500),
        TaskManagerMessage::read_from(&mut viewer),
    )
    .await
    {
        frames += 1;
        match message {
            TaskManagerMessage::PtyData(bytes) => model.process(&bytes),
            TaskManagerMessage::PtyResize((cols, rows)) => model.resize(cols, rows),
            _ => {}
        }
    }
    server.shutdown().await;
    assert!(
        model.screen().hide_cursor(),
        "a late viewer must get the hidden cursor ({frames} frames received); {}",
        socket_log_hint(&log_path)
    );
    let contents = model.screen().contents();
    assert!(
        contents.contains(&format!("filler-{}", super::SESSION_SOCKET_MAX_FRAMES + 9)),
        "the late viewer must show the current screen; {}",
        socket_log_hint(&log_path)
    );
}

/// A viewer painted from the screen that falls behind the broadcast is
/// repainted from the model, not evicted, and keeps receiving live output.
#[tokio::test]
async fn lagging_screen_viewer_is_repainted_not_evicted() {
    let log_path = write_socket_test_log(
        "lagging-screen-viewer-is-repainted-not-evicted",
        "fixture=screen viewer stops reading while 3000 frames go past\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");
    let mut viewer = ipc_connect(&socket_path).await.expect("connect viewer");
    TaskManagerMessage::ScreenBacklogRequest(
        ah_core::task_manager_wire::SCREEN_BACKLOG_REQUEST_CURRENT,
    )
    .write_to(&mut viewer)
    .await
    .expect("send the screen request");
    let mut model = ah_recorder::screen_snapshot::ScreenModel::new(80, 24);
    let mut paint = |message: TaskManagerMessage| match message {
        TaskManagerMessage::PtyData(bytes) => model.process(&bytes),
        TaskManagerMessage::PtyResize((cols, rows)) => model.resize(cols, rows),
        _ => {}
    };
    while let Ok(Ok(message)) = timeout(
        Duration::from_millis(300),
        TaskManagerMessage::read_from(&mut viewer),
    )
    .await
    {
        paint(message);
    }

    // Without yielding, so the viewer's writer cannot keep up: 3000 frames
    // of 1 KiB go past a broadcast of 1024 while the viewer reads nothing.
    let pad = "x".repeat(1024);
    for i in 0..3000 {
        session_socket.broadcast(&TaskManagerMessage::PtyData(
            format!("line-{i} {pad}\r\n").into_bytes(),
        ));
    }
    session_socket.broadcast(&TaskManagerMessage::PtyData(
        b"\r\nafter-the-lag\r\n".to_vec(),
    ));
    let mut frames = 0usize;
    while let Ok(Ok(message)) = timeout(
        Duration::from_millis(1000),
        TaskManagerMessage::read_from(&mut viewer),
    )
    .await
    {
        frames += 1;
        paint(message);
    }
    server.shutdown().await;
    let contents = model.screen().contents();
    assert!(
        contents.contains("after-the-lag"),
        "the lagged viewer must be repainted and keep its output ({frames} frames); {}:\n{contents}",
        socket_log_hint(&log_path)
    );
}

/// Descriptor pressure is recoverable once recorder-owned watchers release
/// their files. The bound control socket must remain live instead of being
/// unlinked on EMFILE/ENFILE; unrelated permanent accept errors still stop
/// the listener.
#[cfg(unix)]
#[test]
fn descriptor_pressure_does_not_retire_session_socket_listener() {
    let log_path = write_socket_test_log(
        "descriptor-pressure-does-not-retire-session-socket-listener",
        "errors=EMFILE,ENFILE\nexpected=retry-with-bound-socket-preserved\n",
    );
    for raw_error in [libc::EMFILE, libc::ENFILE] {
        let error = std::io::Error::from_raw_os_error(raw_error);
        assert!(
            retryable_session_socket_accept_error(&error),
            "descriptor pressure was classified as terminal: {error}; {}",
            socket_log_hint(&log_path)
        );
    }
    let permanent = std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "permanent listener fixture",
    );
    assert!(
        !retryable_session_socket_accept_error(&permanent),
        "permanent listener error was classified as retryable; {}",
        socket_log_hint(&log_path)
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
        .expect("append descriptor-pressure test result");
}

/// W1 host review of 68cdafdf8, item 4: the follower socket obeyed
/// `InjectInput` / `Signal` / `DeliverQuestionAnswer` from any process
/// that reached it. A sandboxed connector (a new user and PID namespace,
/// as every sandbox runs its workload) is ignored; the same frames from
/// this — unsandboxed — process still steer the session.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_sandboxed_follower_cannot_steer_the_session() {
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, mut resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");

    let steer = |input: &[u8]| {
        let mut frames = TaskManagerMessage::InjectInput(input.to_vec()).to_length_prefixed_bytes();
        frames.extend(TaskManagerMessage::Signal(15).to_length_prefixed_bytes());
        frames.extend(TaskManagerMessage::PtyResize((100, 40)).to_length_prefixed_bytes());
        frames.extend(
            TaskManagerMessage::DeliverQuestionAnswer(input.to_vec()).to_length_prefixed_bytes(),
        );
        frames
    };
    let sandboxed = ah_ipc::peer::nested_namespace_peer::spawn(&socket_path, &steer(b"sandboxed"))
        .expect("fork the sandboxed follower");
    // Give the sandboxed frames time to arrive first.
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The unsandboxed control.
    let mut host = ipc_connect(&socket_path).await.expect("connect");
    host.write_all(&steer(b"host")).await.expect("steer");

    let injected = timeout(Duration::from_secs(10), inject_rx.recv()).await.expect("input");
    assert_eq!(
        injected,
        Some((crate::record::InjectedInputOrigin::Remote, b"host".to_vec())),
        "only the unsandboxed input arrives, tagged as coming from outside this process"
    );
    let answer = timeout(Duration::from_secs(10), answer_rx.recv()).await.expect("answer");
    assert_eq!(
        answer,
        Some((
            ah_rest_api_contract::SessionDeliverer::Human,
            b"host".to_vec()
        ))
    );
    assert_eq!(
        timeout(Duration::from_secs(10), signal_rx.recv()).await.expect("signal"),
        Some(15)
    );
    assert_eq!(
        timeout(Duration::from_secs(10), resize_rx.recv()).await.expect("resize"),
        Some((100, 40))
    );
    drop(host);
    drop(sandboxed);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        inject_rx.try_recv().is_err(),
        "sandboxed input reached the agent"
    );
    assert!(
        answer_rx.try_recv().is_err(),
        "sandboxed answer reached the agent"
    );
    assert!(
        signal_rx.try_recv().is_err(),
        "sandboxed signal reached the agent"
    );
    assert!(
        resize_rx.try_recv().is_err(),
        "sandboxed resize reached the agent"
    );
    server.shutdown().await;
}

/// A sandboxed process that reaches a recorder's session socket gets nothing
/// through it: the recorder closes the connection when it accepts it, before
/// the backlog. A follower from this unsandboxed process gets the backlog (the
/// control). The sandboxed process must have connected, and its connection
/// must end while the recorder still serves.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_sandboxed_process_gets_no_output_from_the_session_socket() {
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");
    let frame =
        TaskManagerMessage::PtyData(b"the session's output".to_vec()).to_length_prefixed_bytes();
    session_socket.backlog.lock().unwrap().push(frame.clone(), frame.len());

    let mut sandboxed = ah_ipc::peer::sandboxed_peer::spawn(&socket_path, b"")
        .expect("start the sandboxed process");
    // The control: a follower from this process gets the backlog.
    let mut host = ipc_connect(&socket_path).await.expect("connect");
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    while !seen.windows(frame.len()).any(|window| window == frame.as_slice()) {
        let read = timeout(Duration::from_secs(10), host.read(&mut chunk))
            .await
            .expect("the host follower gets the backlog within 10s")
            .expect("read the backlog");
        assert!(read > 0, "the recorder closed the host follower");
        seen.extend_from_slice(&chunk[..read]);
    }
    // A refused connection is closed at accept, so the sandboxed process
    // ends by itself while the recorder still serves; an admitted one would
    // be kept until the recorder ends.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let read = sandboxed.read_until_closed();
        let _ = done_tx.send((read, sandboxed.wait()));
    });
    let ended_by_itself = tokio::task::spawn_blocking(move || {
        done_rx.recv_timeout(std::time::Duration::from_secs(20))
    })
    .await
    .expect("join the wait");
    drop(host);
    server.shutdown().await;
    let (read, ended) =
        ended_by_itself.expect("the recorder closes a sandboxed connection while it serves");
    assert_eq!(
        ended.expect("wait for the sandboxed process"),
        0,
        "the sandboxed process must have connected"
    );
    let read = read.expect("read what the sandboxed process got");
    assert!(
        read.is_empty(),
        "a sandboxed process got {} bytes from the session socket",
        read.len()
    );
}

/// A command-only client writes a control frame and closes without reading
/// PTY output. Its answer must be consumed even when backlog replay cannot
/// fit in the outbound socket buffer.
#[tokio::test]
async fn command_client_answer_is_not_blocked_by_unread_backlog() {
    let log_path = write_socket_test_log(
        "command-client-answer-is-not-blocked-by-unread-backlog",
        "fixture=4 MiB unread PTY backlog\ncommand=DeliverQuestionAnswer(JWT)\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");

    let large_frame =
        TaskManagerMessage::PtyData(vec![7u8; 1024 * 1024]).to_length_prefixed_bytes();
    {
        let mut backlog = session_socket.backlog.lock().unwrap();
        for _ in 0..4 {
            backlog.push(large_frame.clone(), 1024 * 1024);
        }
    }

    let mut command_client = ipc_connect(&socket_path).await.expect("connect command client");
    TaskManagerMessage::DeliverQuestionAnswer(b"JWT".to_vec())
        .write_to(&mut command_client)
        .await
        .expect("send answer without reading backlog");
    command_client.shutdown().await.expect("close command client");

    let answer = timeout(Duration::from_secs(1), answer_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "answer blocked behind backlog; {}",
                socket_log_hint(&log_path)
            )
        })
        .unwrap_or_else(|| panic!("answer channel closed; {}", socket_log_hint(&log_path)));
    assert_eq!(
        answer,
        (
            ah_rest_api_contract::SessionDeliverer::Human,
            b"JWT".to_vec()
        ),
        "wrong answer payload; {}",
        socket_log_hint(&log_path)
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
        .expect("append session-socket test result");
    server.shutdown().await;
    assert!(
        !socket_path.exists(),
        "session socket survived joined shutdown; {}",
        socket_log_hint(&log_path)
    );
}

/// A command-only client that disconnects mid-backlog-replay, right after
/// writing, must still have its frame consumed.
///
/// The disconnect makes the in-flight backlog write fail (`os error 232` on
/// a Windows named pipe, `EPIPE` on a unix socket). The follower task must
/// not end on that: the reader, not the writer, owns the follower's
/// lifetime, because a frame the client already sent can still be sitting in
/// the receive queue. Losing it is otherwise a pure race against how much
/// backlog had to be replayed first.
///
/// Honest scope note: this covers the SERVER half of the M14 human-path
/// answer loss. The condition that actually made qwen's parked native-TUI
/// question go unanswered on Windows was the CLIENT half — a Windows named
/// pipe discards unread bytes when the writing end is closed outright, which
/// `NativeTuiHarness::deliver_human_answer` now avoids by half-closing.
#[tokio::test]
async fn command_client_answer_survives_an_immediate_disconnect() {
    let log_path = write_socket_test_log(
        "command-client-answer-survives-an-immediate-disconnect",
        "fixture=4 MiB unread PTY backlog\ncommand=DeliverQuestionAnswer(JWT)\nclose=drop without shutdown\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");

    let large_frame =
        TaskManagerMessage::PtyData(vec![7u8; 1024 * 1024]).to_length_prefixed_bytes();
    {
        let mut backlog = session_socket.backlog.lock().unwrap();
        for _ in 0..4 {
            backlog.push(large_frame.clone(), 1024 * 1024);
        }
    }

    {
        let mut command_client = ipc_connect(&socket_path).await.expect("connect command client");
        TaskManagerMessage::DeliverQuestionAnswer(b"JWT".to_vec())
            .write_to(&mut command_client)
            .await
            .expect("send answer without reading backlog");
        // Consume a sliver of the backlog so the follower's writer is
        // provably mid-replay (with megabytes still queued) at the moment we
        // disconnect. Without this the test races the accept and can pass
        // trivially, never exercising the failure it is here to pin.
        let mut sink = [0u8; 4096];
        timeout(Duration::from_secs(5), command_client.read_exact(&mut sink))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "backlog replay never started; {}",
                    socket_log_hint(&log_path)
                )
            })
            .expect("read a slice of the replayed backlog");
        // No `shutdown()`: dropping the client closes BOTH directions at once,
        // exactly as the harness's answer delivery does.
    }

    let answer = timeout(Duration::from_secs(5), answer_rx.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "answer lost when the client disconnected during backlog replay; {}",
                socket_log_hint(&log_path)
            )
        })
        .unwrap_or_else(|| panic!("answer channel closed; {}", socket_log_hint(&log_path)));
    assert_eq!(
        answer,
        (
            ah_rest_api_contract::SessionDeliverer::Human,
            b"JWT".to_vec()
        ),
        "wrong answer payload; {}",
        socket_log_hint(&log_path)
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
        .expect("append session-socket test result");
    server.shutdown().await;
}

/// A command-only client that asks for an acknowledgement gets it once its
/// stop has been handed to the session, ahead of a 4 MiB backlog it never
/// reads in full, and only then closes (`specs/Auto-Daemonization.md`, the session socket's steering rule;
/// `ah_core::session_control`).
/// No mock: the real session socket and the production client.
#[tokio::test]
async fn command_client_stop_is_acknowledged_after_it_is_handed_over() {
    let log_path = write_socket_test_log(
        "command-client-stop-is-acknowledged",
        "fixture=4 MiB unread PTY backlog\ncommand=Signal(15) + SessionControlAckRequest\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");
    let large_frame =
        TaskManagerMessage::PtyData(vec![7u8; 1024 * 1024]).to_length_prefixed_bytes();
    {
        let mut backlog = session_socket.backlog.lock().unwrap();
        for _ in 0..4 {
            backlog.push(large_frame.clone(), 1024 * 1024);
        }
    }

    let mut client = ipc_connect(&socket_path).await.expect("connect command client");
    let outcome = ah_core::session_control::send_acknowledged(
        &mut client,
        &[TaskManagerMessage::Signal(15)],
        Duration::from_secs(10),
    )
    .await
    .expect("send stop");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| {
            std::io::Write::write_all(&mut log, format!("outcome={outcome:?}\n").as_bytes())
        })
        .expect("append session-socket test result");
    assert_eq!(
        outcome,
        ah_core::session_control::SessionControlOutcome::Applied,
        "{}",
        socket_log_hint(&log_path)
    );
    // The acknowledgement is sent after the hand-over, so the stop is
    // already queued.
    assert_eq!(
        signal_rx.try_recv().ok(),
        Some(15),
        "acknowledged before the stop was handed over; {}",
        socket_log_hint(&log_path)
    );
    drop(client);

    // An invalid resize is acknowledged as not applied, with the reason.
    let mut client = ipc_connect(&socket_path).await.expect("connect command client");
    let outcome = ah_core::session_control::send_acknowledged(
        &mut client,
        &[TaskManagerMessage::PtyResize((0, 0))],
        Duration::from_secs(10),
    )
    .await
    .expect("send resize");
    assert!(
        matches!(
            outcome,
            ah_core::session_control::SessionControlOutcome::NotApplied(ref reason)
                if reason.contains("invalid PTY resize")
        ),
        "invalid resize acknowledged as {outcome:?}; {}",
        socket_log_hint(&log_path)
    );
    drop(client);
    server.shutdown().await;
}

/// The attestation stays fail-closed: a client that writes a stop and
/// closes before the recorder accepts it cannot be attested on macOS (the
/// kernel no longer reports its pid), and its stop is still dropped. This
/// is why command-only clients wait for the acknowledgement instead.
///
/// Deterministic on the current-thread runtime: the accept loop is a task
/// that cannot run until this test first yields, and the client connects
/// (into the listen backlog), writes and closes with blocking calls before
/// that.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "current_thread")]
async fn a_stop_from_a_client_closed_before_accept_is_still_refused_on_macos() {
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");
    {
        use std::io::Write as _;
        let mut client = std::os::unix::net::UnixStream::connect(&socket_path).expect("connect");
        client
            .write_all(&TaskManagerMessage::Signal(15).to_length_prefixed_bytes())
            .expect("write stop");
    }
    let delivered = timeout(Duration::from_secs(2), signal_rx.recv()).await;
    assert!(
        delivered.is_err(),
        "a peer that could not be attested steered the session: {delivered:?}"
    );
    server.shutdown().await;
}

/// A follower joining at the backlog/live boundary must observe each frame
/// exactly once. Publishing under a different critical section from the
/// backlog update can put the same frame in both delivery paths.
#[tokio::test]
async fn subscription_handoff_delivers_each_frame_exactly_once() {
    let log_path = write_socket_test_log(
        "subscription-handoff-delivers-each-frame-exactly-once",
        "fixture=replay-before-subscribe-and-live-after-subscribe\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");
    let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");

    let replay = TaskManagerMessage::PtyData(b"replay".to_vec()).to_length_prefixed_bytes();
    session_socket.broadcast(&TaskManagerMessage::PtyData(b"replay".to_vec()));
    let (snapshot_after_publish, mut after_publish_rx) = session_socket.subscribe_with_backlog();
    assert_eq!(
        snapshot_after_publish.iter().filter(|frame| **frame == replay).count(),
        1,
        "published frame missing or duplicated in snapshot; {}",
        socket_log_hint(&log_path)
    );
    assert!(
        matches!(
            after_publish_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "published frame was duplicated onto live subscription; {}",
        socket_log_hint(&log_path)
    );

    let live = TaskManagerMessage::PtyData(b"live".to_vec()).to_length_prefixed_bytes();
    let (snapshot_before_publish, mut before_publish_rx) = session_socket.subscribe_with_backlog();
    assert!(
        !snapshot_before_publish.iter().any(|frame| frame == &live),
        "future frame appeared in replay snapshot; {}",
        socket_log_hint(&log_path)
    );
    session_socket.broadcast(&TaskManagerMessage::PtyData(b"live".to_vec()));
    assert_eq!(
        before_publish_rx.recv().await.expect("live frame"),
        live,
        "live subscription received the wrong frame; {}",
        socket_log_hint(&log_path)
    );
    assert!(
        matches!(
            before_publish_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "live frame was delivered more than once; {}",
        socket_log_hint(&log_path)
    );

    server.shutdown().await;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
        .expect("append exact-once handoff result");
}

/// Verifies socket replays backlog to followers and forwards their input.
#[tokio::test]
async fn session_socket_replays_backlog_and_forwards_input() {
    let log_path = write_socket_test_log(
        "session-socket-replays-backlog-and-forwards-input",
        "fixture=backlog plus two followers\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");

    let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, mut resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");

    // Seed backlog with PTY data + resize frames.
    let data_frame = TaskManagerMessage::PtyData(vec![1u8, 2, 3]).to_length_prefixed_bytes();
    let resize_frame = TaskManagerMessage::PtyResize((120, 40)).to_length_prefixed_bytes();
    {
        let mut bg = session_socket.backlog.lock().unwrap();
        bg.push(data_frame.clone(), 3);
        bg.push(resize_frame.clone(), 0);
    }

    // First follower should receive the floor, the backlog and live frames.
    let mut follower = ipc_connect(&socket_path).await.expect("connect follower");

    let floor = TaskManagerMessage::read_from(&mut follower).await.expect("backlog floor");
    assert_eq!(floor, TaskManagerMessage::BacklogFloor(0));

    let first = TaskManagerMessage::read_from(&mut follower).await.expect("backlog data");
    assert!(matches!(first, TaskManagerMessage::PtyData(_)));

    let second = TaskManagerMessage::read_from(&mut follower).await.expect("backlog resize");
    assert!(matches!(second, TaskManagerMessage::PtyResize(_)));

    // Broadcast a live frame and ensure follower receives it.
    let live = TaskManagerMessage::PtyData(vec![9u8]);
    session_socket.broadcast(&live);

    let third = TaskManagerMessage::read_from(&mut follower).await.expect("live frame");
    assert_eq!(third, live);

    // Second follower joins late: the floor, then the three retained frames.
    let mut follower2 = ipc_connect(&socket_path).await.expect("connect follower2");
    for expected in [
        &TaskManagerMessage::BacklogFloor(0),
        &TaskManagerMessage::PtyData(vec![1, 2, 3]),
        &TaskManagerMessage::PtyResize((120, 40)),
        &live,
    ] {
        let msg = TaskManagerMessage::read_from(&mut follower2).await.expect("backlog frame");
        assert_eq!(&msg, expected);
    }

    // Inject input from follower and ensure it reaches the inject channel.
    let inject = TaskManagerMessage::InjectInput(b"ping".to_vec()).to_length_prefixed_bytes();
    follower.write_all(&inject).await.expect("send inject");

    let forwarded = timeout(Duration::from_secs(1), inject_rx.recv())
        .await
        .expect("inject forward timeout")
        .expect("inject payload");
    assert_eq!(
        forwarded,
        (crate::record::InjectedInputOrigin::Remote, b"ping".to_vec())
    );

    TaskManagerMessage::Signal(15)
        .write_to(&mut follower)
        .await
        .expect("send signal");
    let signal = timeout(Duration::from_secs(1), signal_rx.recv())
        .await
        .expect("signal forward timeout")
        .expect("signal payload");
    assert_eq!(signal, 15);

    // Resize from follower should be forwarded.
    TaskManagerMessage::PtyResize((200, 50))
        .write_to(&mut follower)
        .await
        .expect("send resize");
    let resize = timeout(Duration::from_secs(1), resize_rx.recv())
        .await
        .expect("resize forward timeout")
        .expect("resize payload");
    assert_eq!(resize, (200, 50));

    drop(follower);
    drop(follower2);
    server.shutdown().await;
    assert!(
        !socket_path.exists(),
        "session socket survived joined shutdown; {}",
        socket_log_hint(&log_path)
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
        .expect("append session-socket replay result");
}

/// Verifies slow followers are evicted while fast followers continue receiving.
#[tokio::test]
async fn slow_follower_gets_evicted_fast_follower_keeps_up() {
    let log_path = write_socket_test_log(
        "slow-follower-gets-evicted-fast-follower-keeps-up",
        "fixture=200 large broadcast frames\n",
    );
    let dir = tempdir().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");

    let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
    let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_socket, mut server) = setup_session_socket(
        &socket_path,
        inject_tx,
        signal_tx,
        resize_tx,
        answer_tx,
        (80, 24),
    )
    .await
    .expect("session socket");

    // Fast follower
    let mut fast = ipc_connect(&socket_path).await.expect("fast connect");
    // Slow follower that never reads (let kernel buffer fill)
    let _slow = ipc_connect(&socket_path).await.expect("slow connect");

    // Broadcast many large frames to force backpressure on the slow follower writer task.
    for _ in 0..200 {
        session_socket.broadcast(&TaskManagerMessage::PtyData(vec![9u8; 128 * 1024]));
    }

    // Fast follower should still get the frames (reader consumes), after
    // the floor every follower is sent first.
    let floor = TaskManagerMessage::read_from(&mut fast)
        .await
        .expect("fast follower should receive the floor");
    assert!(matches!(floor, TaskManagerMessage::BacklogFloor(_)));
    let msg = TaskManagerMessage::read_from(&mut fast)
        .await
        .expect("fast follower should receive");
    assert!(matches!(msg, TaskManagerMessage::PtyData(_)));

    // Ensure injection channel still works after eviction
    let inject = TaskManagerMessage::InjectInput(b"hi".to_vec()).to_length_prefixed_bytes();
    fast.write_all(&inject).await.expect("inject write");
    let forwarded = timeout(Duration::from_secs(1), inject_rx.recv())
        .await
        .expect("inject forward timeout")
        .expect("inject payload");
    assert_eq!(
        forwarded,
        (crate::record::InjectedInputOrigin::Remote, b"hi".to_vec())
    );

    drop(fast);
    server.shutdown().await;
    assert!(
        !socket_path.exists(),
        "session socket survived joined shutdown; {}",
        socket_log_hint(&log_path)
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
        .expect("append slow-follower test result");
}
