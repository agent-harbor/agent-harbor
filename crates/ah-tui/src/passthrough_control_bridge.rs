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
//! reconnects. Output waits for room on the link rather than being dropped
//! ([`RecorderControlLink::send_pty`]); a bridge that falls behind is dropped
//! by the recorder as a slow follower and resumes from the socket's floor. Input and resizes the task manager sends back over the link
//! are written to the session socket, the same path every other follower's
//! keystrokes take. A follower of the session socket does not take part in
//! sizing the PTY, so the bridge changes nothing for the agent.
//!
//! Signals are not carried: the passthrough recorder takes none from
//! followers, and the task manager stops such a session by other means.
//!
//! The runner's reports to its daemon (heartbeats and the end record of its
//! execution, `specs/Agent-Session-Supervision.md` §3.3) travel on the same
//! link ([`BridgeReports`]). The bridge forwards them until the runner drops
//! its sender, and closes the link only after that (within its close
//! timeout), so the end record the runner sends after its agent exited still
//! goes out on a recording that has already ended.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch};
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
    /// The recorder's upgrade driver, when it has one: where the task
    /// manager's `PrepareUpgrade` requests go, and where the frames the
    /// driver wants delivered to the task manager (`UpgradePrepared`,
    /// `RunnerReplacing`) come from.
    pub upgrade: Option<BridgeUpgrade>,
    /// Set to `true` when the recorder handed the session over to the next
    /// runner. The session socket is that runner's now, so the bridge must
    /// not (re)connect to it: it stops following it — also while it is
    /// waiting to reach it — and ends the way it does when the recording
    /// ends, delivering what is queued and closing the link. A stop whose
    /// sender is dropped without saying `true` never fires.
    pub stop: watch::Receiver<bool>,
    /// The runner's reports to its daemon, when it makes them.
    pub reports: Option<BridgeReports>,
}

/// The runner's reports (Agent Session Supervision §3.3): the link's spool,
/// and the reports to send, which end when the runner drops the sender.
pub struct BridgeReports {
    /// The runner's report spool, when it has one.
    pub spool: Option<ah_session_supervision::runner_reports::RunnerReportSpool>,
    /// Heartbeats and the end record's report, in order.
    pub reports: mpsc::UnboundedReceiver<ah_domain_types::session_supervision::RunnerReport>,
}

/// The bridge's two ends of the recorder's upgrade driver
/// (`specs/Live-Upgrades.md` § Stop and resume, steps 1 and 2).
pub struct BridgeUpgrade {
    /// `PrepareUpgrade` requests read from the control link.
    pub requests: mpsc::UnboundedSender<ah_core::task_manager_wire::PrepareUpgradePayload>,
    /// Frames for the task manager, delivered reliably and in order.
    pub frames: mpsc::UnboundedReceiver<TaskManagerMessage>,
}

/// Run the bridge until the recorder's session socket goes away (the
/// recording ended), then close the link. Spawn it beside the recorder.
pub async fn run(config: BridgeConfig) {
    let (inject_tx, mut inject_rx) = mpsc::unbounded_channel();
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel();
    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel();
    // Without a driver, requests go nowhere (the receiver is dropped).
    let (prepare_tx, upgrade_frames) = match config.upgrade {
        Some(BridgeUpgrade { requests, frames }) => (requests, Some(frames)),
        None => (mpsc::unbounded_channel().0, None),
    };
    let (spool, reports) = match config.reports {
        Some(BridgeReports { spool, reports }) => (spool, Some(reports)),
        None => (None, None),
    };
    let link = Arc::new(RecorderControlLink::spawn_reporting(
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
            prepare: prepare_tx,
        },
        spool,
    ));
    // The runner's reports go out until it drops their sender; the end is
    // awaited (bounded) before the link closes.
    let report_forwarder = reports.map(|mut reports| {
        let link = Arc::clone(&link);
        tokio::spawn(async move {
            while let Some(report) = reports.recv().await {
                link.send_report(report).await;
            }
        })
    });
    // The driver's frames reach the task manager whether or not the session
    // socket is connected at the moment: the socket is released while a
    // session is handed over. When the bridge ends, the forwarder hands the
    // link what the driver had queued before it stops, so the link's close
    // delivers it too.
    let (ending_tx, mut ending) = watch::channel(false);
    let upgrade_forwarder = upgrade_frames.map(|mut frames| {
        let link = Arc::clone(&link);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    frame = frames.recv() => match frame {
                        Some(frame) => link.send_frame(frame).await,
                        None => return,
                    },
                    () = stopped(&mut ending) => break,
                }
            }
            while let Ok(frame) = frames.try_recv() {
                link.send_frame(frame).await;
            }
        })
    });
    let mut stop = config.stop;

    // What has been handed to the link, kept across connections so a
    // reconnect's resent backlog is not forwarded twice.
    let delivered = Arc::new(Mutex::new(Delivered::default()));
    // Input from the task manager not yet written to a session socket: the
    // connection it was meant for closed under it.
    let mut pending: VecDeque<TaskManagerMessage> = VecDeque::new();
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
        let Some(stream) = connect_within(&config.session_socket, wait, &mut stop).await else {
            break;
        };
        first = false;
        let (reader, mut writer) = tokio::io::split(stream);
        // Output is read and forwarded in its own task: forwarding may wait
        // for room on the link, and input must not wait behind it; reading
        // a frame there is also never cut short by another branch.
        let mut output = tokio::spawn(forward_output(
            reader,
            Arc::clone(&link),
            Arc::clone(&delivered),
        ));
        let mut output_ended = false;

        let mut connected = write_pending(&mut writer, &mut pending).await;
        let mut stopped_here = false;
        while connected && !output_ended && !stopped_here {
            tokio::select! {
                _ = &mut output => output_ended = true,
                () = stopped(&mut stop) => stopped_here = true,
                Some((_origin, bytes)) = inject_rx.recv() => {
                    pending.push_back(TaskManagerMessage::InjectInput(bytes));
                    connected = write_pending(&mut writer, &mut pending).await;
                }
                Some((cols, rows)) = resize_rx.recv() => {
                    pending.push_back(TaskManagerMessage::PtyResize((cols, rows)));
                    connected = write_pending(&mut writer, &mut pending).await;
                }
                Some(signal) = signal_rx.recv() => {
                    debug!(signal, "a headless passthrough recording takes no signals over its link");
                }
            }
        }
        // A write failed (the recorder dropped this follower) or the reader
        // ended. A reader still forwarding what the socket had buffered is
        // stopped rather than awaited, so input waits for no output: the next
        // connection's backlog resends whatever it had not handed over, and
        // `delivered` records only what it had.
        if !output_ended {
            output.abort();
            let _ = output.await;
        }
        drop(writer);
        if stopped_here {
            break;
        }
        // The socket closed: the recording ended, or the recorder dropped
        // this follower for falling behind. Reconnecting tells them apart.
        debug!(session_id = %config.session_id, "session socket closed; reconnecting");
    }
    info!(session_id = %config.session_id, "headless recording ended; closing its control link");
    // The forwarder ends once it has handed over what is queued; the
    // recorder bounds how long the whole ending may take.
    let _ = ending_tx.send(true);
    if let Some(forwarder) = upgrade_forwarder {
        let _ = forwarder.await;
    }
    if let Some(mut forwarder) = report_forwarder {
        if tokio::time::timeout(CLOSE_TIMEOUT, &mut forwarder).await.is_err() {
            debug!("the runner kept its report sender; its last reports are not awaited");
            forwarder.abort();
            let _ = forwarder.await;
        }
    }
    match Arc::try_unwrap(link) {
        Ok(link) => link.close(CLOSE_TIMEOUT).await,
        Err(_) => debug!("the control link is still shared; it closes when dropped"),
    }
}

/// What the bridge has handed to the link, across session-socket
/// connections.
#[derive(Debug, Default, Clone, Copy)]
struct Delivered {
    /// PTY offset just past the last output handed over (where the last
    /// resize or command output stood, before any output).
    offset: Option<u64>,
    /// Resizes and command output handed over at `offset`, after its output.
    /// A reconnect's backlog repeats them there; they carry no offset of
    /// their own, so they are told apart by count.
    frames_at_offset: usize,
}

fn lock(delivered: &Mutex<Delivered>) -> std::sync::MutexGuard<'_, Delivered> {
    delivered.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Read one session-socket connection's frames and forward them to `link`
/// until the connection ends, recording in `delivered` what was handed over.
///
/// A follower is served the socket's backlog when it connects, so after the
/// recorder dropped this one for falling behind, the backlog repeats what an
/// earlier connection forwarded. Output below `delivered` is skipped, and so
/// are the resizes and command output that came with it, so the task manager
/// sees each byte and each command chunk once, and a gap only where one is.
/// `delivered` is updated right after each hand-over, with no await between,
/// so a task aborted at any point leaves it true.
async fn forward_output(
    mut reader: tokio::io::ReadHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
    link: Arc<RecorderControlLink>,
    delivered: Arc<Mutex<Delivered>>,
) {
    // Where the previous connection left off: the frames it forwarded at
    // that offset come again in this connection's backlog.
    let resume = *lock(&delivered);
    let mut repeated = 0usize;
    // PTY offset of the next output byte; the socket opens with a floor.
    let mut offset: u64 = 0;
    loop {
        match TaskManagerMessage::read_from(&mut reader).await {
            Ok(TaskManagerMessage::BacklogFloor(floor)) => offset = floor,
            Ok(TaskManagerMessage::PtyData(bytes)) => {
                let end = offset + bytes.len() as u64;
                let at = lock(&delivered).offset;
                let start = at.map_or(offset, |at| at.clamp(offset, end));
                if start < end {
                    // Waits while the link's queue is full instead of
                    // dropping: a dropped end of a burst would leave the task
                    // manager's screen stale until the agent wrote again.
                    // Falling behind here makes the recorder drop this
                    // follower; the reconnect resumes from the socket's floor.
                    let skip = usize::try_from(start - offset).unwrap_or(bytes.len());
                    link.send_pty(start, &bytes[skip..]).await;
                    *lock(&delivered) = Delivered {
                        offset: Some(end),
                        frames_at_offset: 0,
                    };
                }
                offset = end;
            }
            Ok(
                frame @ (TaskManagerMessage::PtyResize(_) | TaskManagerMessage::CommandChunk(_)),
            ) => {
                let mut state = lock(&delivered);
                match state.offset {
                    // Inside the resent part of the backlog: already sent.
                    Some(at) if offset < at => continue,
                    // At the previous connection's end: the first of these
                    // were sent by it.
                    Some(at)
                        if at == offset
                            && resume.offset == Some(at)
                            && repeated < resume.frames_at_offset =>
                    {
                        repeated += 1;
                        continue;
                    }
                    Some(at) if at == offset => state.frames_at_offset += 1,
                    _ => {
                        *state = Delivered {
                            offset: Some(offset),
                            frames_at_offset: 1,
                        }
                    }
                }
                drop(state);
                link.forward_frame(frame);
            }
            // The recorder reports the exit to the task manager itself.
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

/// Write the queued input to the session socket, oldest first; what cannot
/// be written stays queued for the next connection. Whether the connection
/// still takes writes.
async fn write_pending(
    writer: &mut tokio::io::WriteHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
    pending: &mut VecDeque<TaskManagerMessage>,
) -> bool {
    while let Some(frame) = pending.front() {
        if writer.write_all(&frame.to_length_prefixed_bytes()).await.is_err() {
            return false;
        }
        pending.pop_front();
    }
    true
}

/// Connect to `path`, retrying until `wait` has passed; give up at once
/// when the bridge is stopped.
async fn connect_within(
    path: &std::path::Path,
    wait: Duration,
    stop: &mut watch::Receiver<bool>,
) -> Option<ah_core::task_manager_ipc::BoxedIpcStream> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if *stop.borrow() {
            return None;
        }
        if let Ok(stream) = ah_core::task_manager_ipc::connect(path).await {
            return Some(stream);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::select! {
            biased;
            () = stopped(stop) => return None,
            () = tokio::time::sleep(SOCKET_RETRY) => {}
        }
    }
}

/// Resolve once `stop` reads `true`; never, when its sender is dropped
/// without having said so.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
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
            upgrade: None,
            stop: watch::channel(false).1,
            reports: None,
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

    /// Register the bridge's control connection at `tm`, as the task manager
    /// does, and read what the link announces first (its floor, the size).
    async fn accept_control(
        tm: &mut ah_core::task_manager_ipc::IpcListener,
    ) -> ah_core::task_manager_ipc::BoxedIpcStream {
        let mut control = accept(tm).await;
        let TaskManagerMessage::RegisterRecorderControl(_) = next_frame(&mut control).await else {
            panic!("the first frame must be the registration");
        };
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
        control
    }

    fn command_output(text: &[u8]) -> TaskManagerMessage {
        TaskManagerMessage::CommandChunk(ah_core::task_manager_wire::CommandChunkPayload {
            execution_id: b"cmd".to_vec(),
            stream: 0,
            data: text.to_vec(),
        })
    }

    /// The recorder drops a follower that falls behind, and the bridge's
    /// reconnect is served the socket's whole backlog again. What the task
    /// manager already has is not sent twice — output, nor the command
    /// output that followed it, which carries no offset — and only what is
    /// new follows, with no gap announced. A real gap (the backlog moved past
    /// what was delivered) is announced at its own offset.
    #[tokio::test]
    async fn a_reconnect_forwards_only_what_the_task_manager_has_not_had() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tm_path = dir.path().join("tm.sock");
        let session_path = dir.path().join("sess.sock");
        let mut tm = ah_core::task_manager_ipc::IpcListener::bind(&tm_path).expect("bind tm");
        let mut session =
            ah_core::task_manager_ipc::IpcListener::bind(&session_path).expect("bind session");
        let _bridge = tokio::spawn(run(BridgeConfig {
            task_manager_socket: tm_path.clone(),
            session_id: "ses-resend".into(),
            session_socket: session_path.clone(),
            pty_size: (80, 24),
            upgrade: None,
            stop: watch::channel(false).1,
            reports: None,
        }));
        let mut control = accept_control(&mut tm).await;

        let mut follower = accept(&mut session).await;
        for frame in [
            TaskManagerMessage::BacklogFloor(0),
            TaskManagerMessage::PtyData(b"abc".to_vec()),
            command_output(b"first command"),
        ] {
            frame.write_to(&mut follower).await.expect("serve");
        }
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::PtyData(b"abc".to_vec())
        );
        assert_eq!(
            next_frame(&mut control).await,
            command_output(b"first command")
        );

        // Evicted; the reconnect is served the backlog from its start again.
        drop(follower);
        let mut follower = accept(&mut session).await;
        for frame in [
            TaskManagerMessage::BacklogFloor(0),
            TaskManagerMessage::PtyResize((80, 24)),
            TaskManagerMessage::PtyData(b"ab".to_vec()),
            TaskManagerMessage::PtyData(b"c".to_vec()),
            command_output(b"first command"),
            TaskManagerMessage::PtyData(b"def".to_vec()),
            command_output(b"second command"),
        ] {
            frame.write_to(&mut follower).await.expect("serve");
        }
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::PtyData(b"def".to_vec()),
            "only the bytes past what was delivered, contiguous: no floor, no resent \
             resize, no resent command output"
        );
        assert_eq!(
            next_frame(&mut control).await,
            command_output(b"second command")
        );

        // Evicted again, and the backlog has moved past what was delivered.
        drop(follower);
        let mut follower = accept(&mut session).await;
        for frame in [
            TaskManagerMessage::BacklogFloor(20),
            TaskManagerMessage::PtyData(b"xyz".to_vec()),
        ] {
            frame.write_to(&mut follower).await.expect("serve");
        }
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::BacklogFloor(20)
        );
        assert_eq!(
            next_frame(&mut control).await,
            TaskManagerMessage::PtyData(b"xyz".to_vec())
        );
    }

    /// Input that arrives while the session socket is gone (the recorder just
    /// dropped this follower) is written on the next connection, not lost.
    #[tokio::test]
    async fn input_waits_for_the_next_session_socket_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tm_path = dir.path().join("tm.sock");
        let session_path = dir.path().join("sess.sock");
        let mut tm = ah_core::task_manager_ipc::IpcListener::bind(&tm_path).expect("bind tm");
        let mut session =
            ah_core::task_manager_ipc::IpcListener::bind(&session_path).expect("bind session");
        let _bridge = tokio::spawn(run(BridgeConfig {
            task_manager_socket: tm_path.clone(),
            session_id: "ses-input".into(),
            session_socket: session_path.clone(),
            pty_size: (80, 24),
            upgrade: None,
            stop: watch::channel(false).1,
            reports: None,
        }));
        let mut control = accept_control(&mut tm).await;
        let follower = accept(&mut session).await;
        // The recorder drops this follower, and its socket is not there to
        // reconnect to when the input arrives. (A write that fails on a
        // connection closing under it takes the same path, but a test cannot
        // hold a socket half-closed to force it.)
        drop(follower);
        drop(session);
        let _ = std::fs::remove_file(&session_path);
        TaskManagerMessage::InjectInput(b"kept".to_vec())
            .write_to(&mut control)
            .await
            .expect("inject");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut session =
            ah_core::task_manager_ipc::IpcListener::bind(&session_path).expect("rebind session");
        let mut follower = accept(&mut session).await;
        assert_eq!(
            next_frame(&mut follower).await,
            TaskManagerMessage::InjectInput(b"kept".to_vec())
        );
    }
    /// A headless recording's upgrade driver is wired through the bridge: the
    /// task manager's `PrepareUpgrade` reaches the driver's request channel,
    /// and the frames the driver hands the bridge (`RunnerReplacing`,
    /// `UpgradePrepared`) reach the task manager in order, also while the
    /// session socket cannot be reached.
    #[tokio::test]
    async fn the_bridge_carries_prepare_upgrade_to_the_driver_and_its_frames_back() {
        use ah_core::task_manager_wire::{
            PrepareUpgradePayload, RunnerReplacingPayload, UpgradePreparedPayload,
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let tm_path = dir.path().join("tm.sock");
        let session_path = dir.path().join("sess.sock");
        let mut tm = ah_core::task_manager_ipc::IpcListener::bind(&tm_path).expect("bind tm");
        let (requests, mut requested) = mpsc::unbounded_channel();
        let (frames_tx, frames) = mpsc::unbounded_channel();
        // No session socket is ever served: the frames must not depend on it.
        let _bridge = tokio::spawn(run(BridgeConfig {
            task_manager_socket: tm_path.clone(),
            session_id: "ses-upgrade".into(),
            session_socket: session_path,
            pty_size: (80, 24),
            upgrade: Some(BridgeUpgrade { requests, frames }),
            stop: watch::channel(false).1,
            reports: None,
        }));
        let mut control = accept_control(&mut tm).await;

        let request = PrepareUpgradePayload::new("/new/claude", "/new/ah");
        TaskManagerMessage::PrepareUpgrade(request.clone())
            .write_to(&mut control)
            .await
            .expect("send the request");
        let routed = tokio::time::timeout(Duration::from_secs(10), requested.recv())
            .await
            .expect("routed in time")
            .expect("open");
        assert_eq!(routed, request);

        let fence =
            TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(1, "1", "?"));
        let answer = TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced());
        frames_tx.send(fence.clone()).unwrap();
        frames_tx.send(answer.clone()).unwrap();
        assert_eq!(next_frame(&mut control).await, fence);
        assert_eq!(next_frame(&mut control).await, answer);
    }

    /// A runner that handed its session over stops the bridge
    /// ([`BridgeConfig::stop`]) instead of aborting it. The bridge then never
    /// connects to the session socket again, although the next runner binds
    /// it at the same path, and it ends as it does when the recording ends:
    /// the frame the upgrade driver queued just before the stop still
    /// reaches the task manager, and the link is closed after it.
    #[tokio::test]
    async fn a_stopped_bridge_delivers_what_is_queued_closes_its_link_and_never_reconnects() {
        use ah_core::task_manager_wire::RunnerReplacingPayload;
        let dir = tempfile::tempdir().expect("tempdir");
        let tm_path = dir.path().join("tm.sock");
        let session_path = dir.path().join("sess.sock");
        let mut tm = ah_core::task_manager_ipc::IpcListener::bind(&tm_path).expect("bind tm");
        let mut session =
            ah_core::task_manager_ipc::IpcListener::bind(&session_path).expect("bind session");
        let (requests, _requested) = mpsc::unbounded_channel();
        let (frames_tx, frames) = mpsc::unbounded_channel();
        let (stop_tx, stop) = watch::channel(false);
        let bridge = tokio::spawn(run(BridgeConfig {
            task_manager_socket: tm_path.clone(),
            session_id: "ses-handed-over".into(),
            session_socket: session_path.clone(),
            pty_size: (80, 24),
            upgrade: Some(BridgeUpgrade { requests, frames }),
            stop,
            reports: None,
        }));
        let mut control = accept_control(&mut tm).await;
        let follower = accept(&mut session).await;

        // The hand-over: this runner's recorder releases the session socket,
        // the driver queues its last frame, the bridge is told to stop, and
        // the next runner binds the session socket at the same path.
        drop(follower);
        drop(session);
        let _ = std::fs::remove_file(&session_path);
        let fence =
            TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(1, "1", "?"));
        frames_tx.send(fence.clone()).expect("the bridge holds the frames");
        stop_tx.send(true).expect("the bridge holds the stop");
        let mut next_session = ah_core::task_manager_ipc::IpcListener::bind(&session_path)
            .expect("the next runner binds the session socket");

        assert_eq!(next_frame(&mut control).await, fence);
        let after = tokio::time::timeout(
            Duration::from_secs(10),
            TaskManagerMessage::read_from(&mut control),
        )
        .await
        .expect("the stopped bridge closes its link in time");
        assert!(
            after.is_err(),
            "the link closes after the queued frame, got {after:?}"
        );
        tokio::time::timeout(Duration::from_secs(10), bridge)
            .await
            .expect("the bridge ends once stopped")
            .expect("join");
        assert!(
            tokio::time::timeout(Duration::from_millis(1500), next_session.accept())
                .await
                .is_err(),
            "a stopped bridge must not connect to the next runner's session socket"
        );
    }
}
