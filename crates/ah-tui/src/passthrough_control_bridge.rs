// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The control connection of a headless passthrough recording.
//!
//! A session the task manager launches itself (a WebUI task, `ah task` on the
//! daemon) is recorded by the headless passthrough recorder
//! ([`crate::record::execute_with_passthrough_api`]). That recorder serves
//! its terminal on its follower session socket, but — unlike the interactive
//! recorder, which runs a [`RecorderControlLink`] — it never sent its terminal
//! to the task manager. The task manager's terminal hub therefore held
//! nothing for exactly the sessions it launched, and the WebUI terminal panel
//! and `GET /api/v1/sessions/{id}/pty` showed a blank terminal for them
//! (`specs/WebUI-PRD.md`, "Terminal bridge decisions").
//!
//! The bridge gives that recorder the same [`RecorderControlLink`]: it
//! follows the recorder's own session socket, in process, and forwards what
//! it reads — output with its PTY byte offset (the socket's `BacklogFloor`
//! says where its backlog starts), resizes and command output — to the link,
//! which keeps the task manager stitched to `recording.ahr` across
//! reconnects. Input and resizes the task manager sends back over the link
//! are written to the session socket, the same path every other follower's
//! keystrokes take. A follower of the session socket does not take part in
//! sizing the PTY, so the bridge changes nothing for the agent.
//!
//! Signals are not carried: the passthrough recorder takes none from
//! followers, and the task manager stops such a session by other means.

use std::path::PathBuf;
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::recorder_control_link::{InboundRoutes, LinkConfig, RecorderControlLink};

/// How long the bridge waits for the recorder to bind its session socket.
const SOCKET_WAIT: Duration = Duration::from_secs(30);
/// Pause between attempts to reach the session socket.
const SOCKET_RETRY: Duration = Duration::from_millis(100);
/// How long the link has to deliver what is queued when the recording ends.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// What the bridge needs to know.
pub struct BridgeConfig {
    /// The task manager's socket.
    pub task_manager_socket: PathBuf,
    /// The session the recorder records.
    pub session_id: String,
    /// The recorder's follower session socket.
    pub session_socket: PathBuf,
    /// The PTY's size at spawn.
    pub pty_size: (u16, u16),
}

/// Run the bridge until the recorder's session socket goes away (the
/// recording ended), then close the link. Spawn it beside the recorder.
pub async fn run(config: BridgeConfig) {
    let (inject_tx, mut inject_rx) = mpsc::unbounded_channel();
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel();
    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel();
    let link = RecorderControlLink::spawn(
        LinkConfig {
            socket: config.task_manager_socket.clone(),
            session_id: config.session_id.clone(),
            session_socket: Some(config.session_socket.clone()),
            capability: ah_core::recorder_control::RecorderControlCapability::mint(),
            start_offset: 0,
            initial_size: Some(config.pty_size),
        },
        InboundRoutes {
            inject: inject_tx,
            signal: signal_tx,
            resize: resize_tx,
        },
    );

    let mut first = true;
    loop {
        // The recorder binds its socket before it spawns the agent; a first
        // connection may still race it. Later, a socket that cannot be
        // reached means the recording ended.
        let wait = if first {
            SOCKET_WAIT
        } else {
            SOCKET_RETRY * 10
        };
        let Some(stream) = connect_within(&config.session_socket, wait).await else {
            break;
        };
        first = false;
        let (mut reader, mut writer) = tokio::io::split(stream);
        // PTY offset of the next output byte; the socket opens with a floor.
        let mut offset: u64 = 0;
        loop {
            tokio::select! {
                frame = TaskManagerMessage::read_from(&mut reader) => match frame {
                    Ok(TaskManagerMessage::BacklogFloor(floor)) => offset = floor,
                    Ok(TaskManagerMessage::PtyData(bytes)) => {
                        link.forward_pty(offset, &bytes);
                        offset += bytes.len() as u64;
                    }
                    Ok(frame @ (TaskManagerMessage::PtyResize(_)
                    | TaskManagerMessage::CommandChunk(_))) => link.forward_frame(frame),
                    // The recorder reports the exit to the task manager itself.
                    Ok(_) => {}
                    Err(_) => break,
                },
                Some((_origin, bytes)) = inject_rx.recv() => {
                    let frame = TaskManagerMessage::InjectInput(bytes).to_length_prefixed_bytes();
                    if writer.write_all(&frame).await.is_err() {
                        break;
                    }
                }
                Some((cols, rows)) = resize_rx.recv() => {
                    let frame = TaskManagerMessage::PtyResize((cols, rows)).to_length_prefixed_bytes();
                    if writer.write_all(&frame).await.is_err() {
                        break;
                    }
                }
                Some(signal) = signal_rx.recv() => {
                    debug!(signal, "a headless passthrough recording takes no signals over its link");
                }
            }
        }
        // The socket closed: the recording ended, or the recorder dropped
        // this follower for falling behind. Reconnecting tells them apart.
        debug!(session_id = %config.session_id, "session socket closed; reconnecting");
    }
    info!(session_id = %config.session_id, "headless recording ended; closing its control link");
    link.close(CLOSE_TIMEOUT).await;
}

/// Connect to `path`, retrying until `wait` has passed.
async fn connect_within(
    path: &std::path::Path,
    wait: Duration,
) -> Option<ah_core::task_manager_ipc::BoxedIpcStream> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Ok(stream) = ah_core::task_manager_ipc::connect(path).await {
            return Some(stream);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(SOCKET_RETRY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED;

    async fn accept(
        listener: &mut ah_core::task_manager_ipc::IpcListener,
    ) -> ah_core::task_manager_ipc::BoxedIpcStream {
        tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("a connection in time")
            .expect("accept")
    }

    async fn next_frame(
        stream: &mut ah_core::task_manager_ipc::BoxedIpcStream,
    ) -> TaskManagerMessage {
        tokio::time::timeout(
            Duration::from_secs(10),
            TaskManagerMessage::read_from(stream),
        )
        .await
        .expect("a frame in time")
        .expect("read frame")
    }

    /// The bridge registers the recording's control connection, carries
    /// what the session socket serves — output at its PTY offset, resizes —
    /// to the task manager, and the task manager's input back to the session
    /// socket; it ends when the session socket goes away.
    #[tokio::test]
    async fn the_bridge_carries_the_session_socket_to_the_task_manager_and_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tm_path = dir.path().join("tm.sock");
        let session_path = dir.path().join("sess.sock");
        let mut tm = ah_core::task_manager_ipc::IpcListener::bind(&tm_path).expect("bind tm");
        let mut session =
            ah_core::task_manager_ipc::IpcListener::bind(&session_path).expect("bind session");

        let bridge = tokio::spawn(run(BridgeConfig {
            task_manager_socket: tm_path.clone(),
            session_id: "ses-bridge".into(),
            session_socket: session_path.clone(),
            pty_size: (80, 24),
        }));

        // The task manager side: a registration, the floor and the spawn size.
        let mut control = accept(&mut tm).await;
        let TaskManagerMessage::RegisterRecorderControl(payload) = next_frame(&mut control).await
        else {
            panic!("the first frame must be the registration");
        };
        assert_eq!(payload.session_id, b"ses-bridge".to_vec());
        TaskManagerMessage::RecorderControlVerdict(RECORDER_CONTROL_ACCEPTED)
            .write_to(&mut control)
            .await
            .expect("verdict");
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::PtyResize((80, 24))
        );

        // The session socket serves its floor, a resize and output.
        let mut follower = accept(&mut session).await;
        for frame in [
            TaskManagerMessage::BacklogFloor(100),
            TaskManagerMessage::PtyResize((90, 20)),
            TaskManagerMessage::PtyData(b"hello".to_vec()),
        ] {
            frame.write_to(&mut follower).await.expect("serve frame");
        }
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::PtyResize((90, 20))
        );
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::BacklogFloor(100),
            "the output is announced at its own PTY offset"
        );
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::PtyData(b"hello".to_vec())
        );

        // Input from the task manager reaches the session socket.
        TaskManagerMessage::InjectInput(b"typed".to_vec())
            .write_to(&mut control)
            .await
            .expect("inject");
        assert_eq!(
            next_frame(&mut follower).await,
            TaskManagerMessage::InjectInput(b"typed".to_vec())
        );
        TaskManagerMessage::PtyResize((100, 30))
            .write_to(&mut control)
            .await
            .expect("resize");
        assert_eq!(
            next_frame(&mut follower).await,
            TaskManagerMessage::PtyResize((100, 30))
        );

        // The recording ends: the session socket goes away, and so does the bridge.
        drop(follower);
        drop(session);
        let _ = std::fs::remove_file(&session_path);
        tokio::time::timeout(Duration::from_secs(20), bridge)
            .await
            .expect("the bridge ends with the session socket")
            .expect("join");
    }
}
