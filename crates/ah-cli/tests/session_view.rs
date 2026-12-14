// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `ah session view` launch path (Session-Sharing
//! **M12**).
//!
//! `ah session view <SESSION_ID>` opens the interactive native session viewer
//! over a **live in-process follower** attached to the target session's recorder
//! session socket. "Connecting to a shared session is the same as connecting to
//! a local session": the follower's decoded PTY output feeds the viewer, and
//! locally-typed keys are forwarded back to the remote agent's PTY. The REST
//! client is still threaded in as the Share-popup seam.
//!
//! These tests exercise the *real* production code paths:
//!
//! 1. **Follower → viewer feed.** A fake recorder session socket speaking
//!    `ah_passthrough_protocol` sends `ServerToFollower::PtyData`; the real
//!    [`ah_cli::session_cmd::run_session_view_follower`] bridge (the exact code
//!    `handle_session_view` spawns) decodes it and delivers the bytes on the
//!    crossbeam channel the TUI's select loop consumes.
//! 2. **Keystroke forwarding.** Bytes pushed to the follower's keystroke sink
//!    reach the fake recorder as a `FollowerToServer::Keystrokes` frame.
//! 3. **Share seam.** `build_follower_session_view_deps` threads the REST client
//!    in as `session_share_api` and sets `session_id`.
//! 4. **Daemon-tunnel resolver.** With `--remote-via-daemon`, the daemon's
//!    production resolver ([`ah_cli::daemon::runtime::build_session_socket_resolver`])
//!    maps `(session_id, execution_id)` onto the on-disk `ah-sess/<short>/<exec>.sock`
//!    topology and the follower round-trips PtyData end-to-end.
//!
//! @tag session-sharing cli

#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::session_cmd::run_session_view_follower;
use ah_cli::show_execution::PredictionMode;
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use ah_rest_client::{AuthConfig, RestClient};
use tokio::net::UnixListener;

/// Drain the crossbeam PTY-bytes channel (the TUI-side endpoint) until it
/// accumulates `needle` or the deadline passes.
fn drain_until(rx: crossbeam_channel::Receiver<Vec<u8>>, needle: &'static [u8]) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut acc = Vec::new();
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(bytes) => {
                acc.extend_from_slice(&bytes);
                if acc.windows(needle.len()).any(|w| w == needle) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    acc
}

/// 1. The follower bridge decodes a recorder's `PtyData` frame and delivers the
///    bytes onto the crossbeam channel the viewer's select loop feeds from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn follower_streams_recorder_pty_to_viewer_channel() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("session.sock");

    // Fake recorder: on connect, emit one PtyData frame, then hold the
    // connection open so the follower keeps running.
    let listener = UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let (_r, mut w) = tokio::io::split(stream);
            ServerToFollower::PtyData(b"HELLO-FROM-RECORDER\r\n".to_vec())
                .write_to(&mut w)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });

    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (_keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (backlog_floor_tx, _backlog_floor_rx) = crossbeam_channel::unbounded::<u64>();

    let follower = tokio::spawn(run_session_view_follower(
        "sess-1".to_string(),
        Some(sock),
        None,
        false,
        None,
        PredictionMode::Never,
        Duration::from_millis(15),
        pty_tx,
        keystroke_rx,
        backlog_floor_tx,
    ));

    let acc = tokio::task::spawn_blocking(move || drain_until(pty_rx, b"HELLO-FROM-RECORDER"))
        .await
        .unwrap();
    assert!(
        acc.windows(b"HELLO-FROM-RECORDER".len()).any(|w| w == b"HELLO-FROM-RECORDER"),
        "expected recorder PtyData on the viewer channel, got {:?}",
        String::from_utf8_lossy(&acc)
    );
    follower.abort();
}

/// 2. Bytes pushed to the keystroke sink reach the recorder as a
///    `FollowerToServer::Keystrokes` frame (the interactive back-channel).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn follower_forwards_keystrokes_to_recorder() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("session.sock");

    let (got_tx, got_rx) = tokio::sync::oneshot::channel::<(FollowerToServer, FollowerToServer)>();
    let listener = UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let (mut r, _w) = tokio::io::split(stream);
            // The view asks for the screen first (it paints from its own
            // model), then forwards what is typed.
            if let (Ok(first), Ok(second)) = (
                FollowerToServer::read_from(&mut r).await,
                FollowerToServer::read_from(&mut r).await,
            ) {
                let _ = got_tx.send((first, second));
            }
        }
    });

    let (pty_tx, _pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (backlog_floor_tx, _backlog_floor_rx) = crossbeam_channel::unbounded::<u64>();

    let follower = tokio::spawn(run_session_view_follower(
        "sess-2".to_string(),
        Some(sock),
        None,
        false,
        None,
        PredictionMode::Never,
        Duration::from_millis(15),
        pty_tx,
        keystroke_rx,
        backlog_floor_tx,
    ));

    // The TUI's native-key path would push these encoded bytes; simulate that.
    keystroke_tx.send(b"ls -la\r".to_vec()).unwrap();

    let (first, frame) = tokio::time::timeout(Duration::from_secs(5), got_rx)
        .await
        .expect("recorder received the follower's frames in time")
        .expect("oneshot delivered");
    assert_eq!(
        first,
        FollowerToServer::RequestScreenBacklog,
        "the view must ask for the screen snapshot before anything else"
    );
    assert_eq!(
        frame,
        FollowerToServer::Keystrokes(b"ls -la\r".to_vec()),
        "keystrokes must arrive at the recorder as a Keystrokes frame"
    );
    follower.abort();
}

/// 3. The deps builder threads the REST client in as the live Share-popup seam
///    and binds the session id, keeping Ctrl+Alt+S wired to the server.
#[tokio::test]
#[serial_test::parallel(env)]
async fn deps_builder_threads_share_client_and_session_id() {
    let client = RestClient::from_url("http://127.0.0.1:1", AuthConfig::default())
        .expect("build rest client");
    let (_pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (keystroke_tx, _keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

    let (_backlog_floor_tx, backlog_floor_rx) = crossbeam_channel::unbounded::<u64>();
    let deps = ah_tui::agent_session_loop::build_follower_session_view_deps(
        Arc::new(client),
        "sess-view-1",
        pty_rx,
        keystroke_tx,
        // Session-Sharing M14: no prefetched follower moment index / seek RPC
        // in this Share-seam-focused test — the viewer keeps the local moments.
        None,
        None,
        backlog_floor_rx,
    );

    assert!(
        deps.session_share_api.is_some(),
        "the RestClient must be threaded in as the live Share popup seam"
    );
    assert_eq!(
        deps.session_id.as_deref(),
        Some("sess-view-1"),
        "the session id must be set so open_share binds to the right session"
    );
    assert!(
        deps.live_pty_rx.is_some() && deps.keystroke_tx.is_some(),
        "the follower channels must be threaded into the deps"
    );
    // Native PTY-passthrough viewer is the initial active UI, with no static
    // history-card timeline.
    assert!(deps.activity_entries.is_empty());
}

/// 4. `--remote-via-daemon` end-to-end against the **production** daemon
///    resolver: the resolver maps `(session_id, execution_id)` onto the
///    `ah-sess/<short>/<exec>.sock` topology and the follower round-trips PtyData
///    through the tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn remote_via_daemon_resolves_via_runtime_resolver() {
    let _env = env_snapshot::EnvSnapshot::take();
    use ah_server::rpc::server::serve_control_socket_with_remote_and_tunnel;

    let tmp = tempfile::tempdir().unwrap();
    // The runtime resolver reads XDG_RUNTIME_DIR and builds
    // `<runtime>/ah-sess/<short-session-id>/<execution-id>.sock`.
    // (nextest isolates each test in its own process, so this env write is local.)
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", tmp.path());
    }

    let session_id = "sess-abcdef01-2345"; // short id = "sess-abc"
    let short = &session_id[..8];
    let exec_id = "exec-9";
    let sess_dir = tmp.path().join("ah-sess").join(short);
    std::fs::create_dir_all(&sess_dir).unwrap();
    let session_sock = sess_dir.join(format!("{exec_id}.sock"));
    let daemon_sock = tmp.path().join("daemon.sock");

    // Fake recorder living at the resolver's expected path.
    let listener = UnixListener::bind(&session_sock).unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let (_r, mut w) = tokio::io::split(stream);
            ServerToFollower::PtyData(b"TUNNELED-PTY-OUTPUT\r\n".to_vec())
                .write_to(&mut w)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });

    // Daemon control socket dispatching through the SAME wrapper + resolver the
    // production daemon runtime wires (`build_session_socket_resolver`).
    let daemon_listener = UnixListener::bind(&daemon_sock).unwrap();
    let resolver = ah_cli::daemon::runtime::build_session_socket_resolver();
    tokio::spawn(async move {
        while let Ok((stream, _)) = daemon_listener.accept().await {
            let resolver = resolver.clone();
            tokio::spawn(async move {
                let tm = Arc::new(NoopTaskManager);
                let _ =
                    serve_control_socket_with_remote_and_tunnel(tm, stream, None, Some(resolver))
                        .await;
            });
        }
    });

    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (_keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (backlog_floor_tx, _backlog_floor_rx) = crossbeam_channel::unbounded::<u64>();

    let follower = tokio::spawn(run_session_view_follower(
        session_id.to_string(),
        None,
        Some(exec_id.to_string()),
        true, // remote_via_daemon
        Some(daemon_sock),
        PredictionMode::Never,
        Duration::from_millis(15),
        pty_tx,
        keystroke_rx,
        backlog_floor_tx,
    ));

    let acc = tokio::task::spawn_blocking(move || drain_until(pty_rx, b"TUNNELED-PTY-OUTPUT"))
        .await
        .unwrap();
    assert!(
        acc.windows(b"TUNNELED-PTY-OUTPUT".len()).any(|w| w == b"TUNNELED-PTY-OUTPUT"),
        "expected tunneled recorder PtyData via the runtime resolver, got {:?}",
        String::from_utf8_lossy(&acc)
    );
    follower.abort();
}

/// Minimal `TaskManager` for the daemon control socket; the tunnel RPC
/// short-circuits before any of these are touched.
struct NoopTaskManager;

#[async_trait::async_trait]
impl ah_core::task_manager::TaskManager for NoopTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}
    fn description(&self) -> &str {
        "noop (test)"
    }
    async fn launch_task(
        &self,
        _params: ah_core::task_manager::TaskLaunchParams,
    ) -> ah_core::task_manager::TaskLaunchResult {
        ah_core::task_manager::TaskLaunchResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[ah_domain_types::AgentChoice],
    ) -> ah_core::task_manager::SaveDraftResult {
        ah_core::task_manager::SaveDraftResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn stop_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn clear_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
        (Vec::new(), Vec::new())
    }
    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        std::mem::forget(tx);
        rx
    }
    fn launch_commands(
        &self,
        _params: &ah_core::task_manager::TaskLaunchParams,
    ) -> Vec<ah_core::task_manager::TaskLaunchCommand> {
        Vec::new()
    }
}

/// The agent's terminal size reaches the viewer at its place in the output.
/// The viewer's grid is the agent's: before the follower reported the
/// stream's `Resize` frames, the viewer drew a 197-column agent into a fixed
/// 120-column grid, wrapping and scrambling every line (2026-11-05). Each
/// size names how many output chunks precede it, so the viewer sizes its
/// grid exactly there, whichever of the two channels it reads first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follower_reports_the_agents_size_in_order_with_its_output() {
    use ah_tui::follower_updates::{AgentGridResize, FollowerUpdate};

    let (mut server, client) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        for frame in [
            ServerToFollower::Resize {
                cols: 197,
                rows: 42,
            },
            ServerToFollower::PtyData(b"first".to_vec()),
            ServerToFollower::PtyData(b"second".to_vec()),
            ServerToFollower::Resize {
                cols: 100,
                rows: 30,
            },
            ServerToFollower::PtyData(b"third".to_vec()),
        ] {
            frame.write_to(&mut server).await.unwrap();
        }
        // Keep the stream open while the follower drains it.
        tokio::time::sleep(Duration::from_secs(3)).await;
    });

    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (_keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (floor_tx, _floor_rx) = crossbeam_channel::unbounded::<u64>();
    let (updates_tx, updates_rx) = crossbeam_channel::unbounded::<FollowerUpdate>();
    let follower = tokio::spawn(ah_cli::session_cmd::follow_session_view_stream(
        Box::new(client),
        ah_cli::show_execution::PredictionTransport::Local,
        PredictionMode::Never,
        Duration::from_millis(15),
        ah_cli::session_cmd::SessionViewChannels {
            pty_tx,
            keystroke_rx,
            backlog_floor_tx: floor_tx,
            updates_tx: Some(updates_tx),
        },
    ));

    let chunks = tokio::task::spawn_blocking(move || {
        let mut chunks = Vec::new();
        while chunks.len() < 3 {
            match pty_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(chunk) => chunks.push(chunk),
                Err(error) => panic!("only {chunks:?} arrived: {error}"),
            }
        }
        chunks
    })
    .await
    .unwrap();
    assert_eq!(
        chunks,
        vec![b"first".to_vec(), b"second".to_vec(), b"third".to_vec()]
    );

    let resizes: Vec<AgentGridResize> = updates_rx
        .try_iter()
        .map(|update| match update {
            FollowerUpdate::AgentGridResize(resize) => resize,
            other => panic!("only sizes are reported here: {other:?}"),
        })
        .collect();
    assert_eq!(
        resizes,
        vec![
            AgentGridResize {
                cols: 197,
                rows: 42,
                before_chunk: 0,
            },
            AgentGridResize {
                cols: 100,
                rows: 30,
                before_chunk: 2,
            },
        ]
    );
    follower.abort();
}

/// The follower of `ah session view` stops once the viewer is gone, while the
/// session stays up and quiet. The viewer's leaving (Ctrl+Alt+Q) is seen
/// only as its keystroke sender closing: a follower that waited for the
/// session to end, or for output it could not deliver, kept `ah` from
/// exiting for as long as the session ran (2026-12-09).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follower_stops_when_the_viewer_is_gone() {
    let (server, client) = tokio::io::duplex(64 * 1024);
    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (floor_tx, _floor_rx) = crossbeam_channel::unbounded::<u64>();
    let follower = tokio::spawn(ah_cli::session_cmd::follow_session_view_stream(
        Box::new(client),
        ah_cli::show_execution::PredictionTransport::Local,
        PredictionMode::Never,
        Duration::from_millis(15),
        ah_cli::session_cmd::SessionViewChannels {
            pty_tx,
            keystroke_rx,
            backlog_floor_tx: floor_tx,
            updates_tx: None,
        },
    ));
    // Let the follower reach its steady state before the viewer leaves.
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(keystroke_tx);
    drop(pty_rx);

    let result = tokio::time::timeout(Duration::from_secs(5), follower).await;
    // The session is still connected: only the viewer left.
    drop(server);
    match result {
        Ok(joined) => joined.expect("the follower task").expect("a detach is not an error"),
        Err(_) => panic!("the follower was still running 5 s after the viewer had gone"),
    }
}
