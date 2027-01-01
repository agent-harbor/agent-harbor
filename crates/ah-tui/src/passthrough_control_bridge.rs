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
//!
//! The bridge also runs the recording's native-TUI question pipe
//! ([`BridgeQuestions`]), which the passthrough recorder has none of
//! (`specs/Agent-Question-Automation.md` § Delivering to a held question). It
//! reads the same output the bridge hands the link, so it sees each byte once
//! across reconnects; it settles on the interactive recorder's debounce and
//! safety tick; it types its keystrokes into the recorder's input; and it
//! takes the answers the task manager sends over the link. Without the pipe,
//! those answers go on to the session socket as before.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{SessionDeliverer, SessionEvent};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::native_tui_question_pipe::{RecorderQuestionPipe, SharedPtyWriter};

use crate::recorder_control_link::{InboundRoutes, LinkConfig, RecorderControlLink};

/// How long the bridge waits for the recorder to bind its session socket.
const SOCKET_WAIT: Duration = Duration::from_secs(30);
/// Pause between attempts to reach the session socket.
const SOCKET_RETRY: Duration = Duration::from_millis(100);
/// How long the link has to deliver what is queued when the recording ends.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the agent's output must pause before the question pipe reads the
/// screen as settled: the interactive recorder's debounce.
const QUESTION_SETTLE_DEBOUNCE: Duration = Duration::from_millis(150);
/// How often the question pipe settles regardless of output, so a confirmation
/// deadline passes and a question painted in one burst is still read: the
/// interactive recorder's safety tick.
const QUESTION_SAFETY_TICK: Duration = Duration::from_millis(500);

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
    /// The recording's native-TUI question pipe, when its agent has a
    /// recognizer.
    pub questions: Option<BridgeQuestions>,
}

/// The runner's reports (Agent Session Supervision §3.3): the link's spool,
/// and the reports to send, which end when the runner drops the sender.
pub struct BridgeReports {
    /// The runner's report spool, when it has one.
    pub spool: Option<ah_session_supervision::runner_reports::RunnerReportSpool>,
    /// Heartbeats and the end record's report, in order.
    pub reports: mpsc::UnboundedReceiver<ah_domain_types::session_supervision::RunnerReport>,
    /// The daemon's own task-manager sockets, for the runner of a supervised
    /// launch to reconnect to once the socket it was handed is gone
    /// ([`RecorderControlLink::spawn_supervised`]); empty otherwise.
    pub daemon_sockets: Vec<PathBuf>,
}

/// The recording's native-TUI question pipe and where its events go.
pub struct BridgeQuestions {
    /// The pipe, typing through [`recorder_input_writer`].
    pub pipe: RecorderQuestionPipe,
    /// The recording's event forwarder: the park, and the resume once the
    /// answer is confirmed on screen.
    pub events: mpsc::Sender<SessionEvent>,
}

/// A writer for [`RecorderQuestionPipe`] that types into the passthrough
/// recorder's input (`PassthroughRecorder::input_sender`), the path every
/// follower's keystrokes take. Writing fails once the recorder is gone.
pub fn recorder_input_writer(input: mpsc::UnboundedSender<Vec<u8>>) -> SharedPtyWriter {
    struct RecorderInput(mpsc::UnboundedSender<Vec<u8>>);
    impl std::io::Write for RecorderInput {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.send(buf.to_vec()).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the recording has ended")
            })?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    Arc::new(Mutex::new(Some(Box::new(RecorderInput(input)))))
}

/// What the bridge's output reader passes to the question pipe.
enum Observed {
    /// Agent output, each byte once.
    Data(Vec<u8>),
    /// The PTY's new size.
    Resize(u16, u16),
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
    let (answer_tx, mut answer_rx) = mpsc::unbounded_channel();
    // A passthrough bridge does not know its agent's interrupt keys
    // (`AgentSoftware::interrupt_keys`): an interrupt of the turn is not
    // typed here yet, and is logged rather than guessed.
    let (interrupt_tx, mut interrupt_rx) = mpsc::unbounded_channel::<()>();
    tokio::spawn(async move {
        while interrupt_rx.recv().await.is_some() {
            tracing::warn!(
                "a passthrough session's turn cannot be interrupted yet; the interrupt was not typed"
            );
        }
    });
    // Without a driver, requests go nowhere (the receiver is dropped).
    let (prepare_tx, upgrade_frames) = match config.upgrade {
        Some(BridgeUpgrade { requests, frames }) => (requests, Some(frames)),
        None => (mpsc::unbounded_channel().0, None),
    };
    let (spool, reports, daemon_sockets) = match config.reports {
        Some(BridgeReports {
            spool,
            reports,
            daemon_sockets,
        }) => (spool, Some(reports), daemon_sockets),
        None => (None, None, Vec::new()),
    };
    let link = Arc::new(RecorderControlLink::spawn_supervised(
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
            answer: answer_tx,
            interrupt: interrupt_tx,
            // The passthrough backend owns no composition model, so it hosts
            // no prompt gate and never offers to take delivered prompts.
            prompt: None,
        },
        spool,
        daemon_sockets,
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
    // The question pipe runs in its own task: it settles on timers of its
    // own, and its answers must not wait behind output.
    let (observed, pipe_answers, question_task) = match config.questions {
        Some(questions) => {
            let (observed_tx, observed_rx) = mpsc::unbounded_channel();
            let (answers_tx, answers_rx) = mpsc::unbounded_channel();
            let task = tokio::spawn(run_questions(questions, observed_rx, answers_rx));
            (Some(observed_tx), Some(answers_tx), Some(task))
        }
        None => (None, None, None),
    };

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
            observed.clone(),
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
                // An answer for the parked question goes to the bridge's own
                // question pipe. Without one it goes to the session socket
                // the way a follower's would: as the frame it came as, so
                // who gave it survives the hop.
                Some((deliverer, bytes)) = answer_rx.recv() => match &pipe_answers {
                    Some(answers) => {
                        if answers.send((deliverer, bytes)).is_err() {
                            warn!(?deliverer, "the question pipe has ended; the answer is dropped");
                        }
                    }
                    None => {
                        pending.push_back(question_answer_frame(deliverer, bytes));
                        connected = write_pending(&mut writer, &mut pending).await;
                    }
                },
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
        // A recorder that refuses this process closes the connection at
        // accept; a pause keeps that from becoming a busy loop.
        tokio::select! {
            biased;
            () = stopped(&mut stop) => break,
            () = tokio::time::sleep(SOCKET_RETRY) => {}
        }
    }
    info!(session_id = %config.session_id, "headless recording ended; closing its control link");
    // The pipe ends with its output; what it emitted last reaches the
    // forwarder before the link closes.
    drop(observed);
    drop(pipe_answers);
    if let Some(task) = question_task {
        let _ = task.await;
    }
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
    observed: Option<mpsc::UnboundedSender<Observed>>,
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
                    if let Some(observed) = &observed {
                        let _ = observed.send(Observed::Data(bytes[skip..].to_vec()));
                    }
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
                if let (Some(observed), TaskManagerMessage::PtyResize((cols, rows))) =
                    (&observed, &frame)
                {
                    let _ = observed.send(Observed::Resize(*cols, *rows));
                }
                link.forward_frame(frame);
            }
            // The recorder reports the exit to the task manager itself.
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

/// Run the question pipe until the bridge's output ends: observe the output,
/// settle after each pause and on the safety tick, deliver the answers, and
/// send what the pipe emits to the recording's event forwarder.
async fn run_questions(
    questions: BridgeQuestions,
    mut observed: mpsc::UnboundedReceiver<Observed>,
    mut answers: mpsc::UnboundedReceiver<(SessionDeliverer, Vec<u8>)>,
) {
    let BridgeQuestions { mut pipe, events } = questions;
    let mut safety_tick = tokio::time::interval(QUESTION_SAFETY_TICK);
    safety_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // When the output last paused, while a settle is due.
    let mut settle_at: Option<tokio::time::Instant> = None;
    loop {
        let emitted = tokio::select! {
            seen = observed.recv() => {
                match seen {
                    Some(Observed::Data(bytes)) => {
                        pipe.observe(&bytes);
                        settle_at = Some(tokio::time::Instant::now() + QUESTION_SETTLE_DEBOUNCE);
                    }
                    Some(Observed::Resize(cols, rows)) => pipe.resize(cols, rows),
                    None => break,
                }
                continue;
            }
            () = sleep_until(settle_at), if settle_at.is_some() => {
                settle_at = None;
                pipe.on_settled()
            }
            _ = safety_tick.tick() => pipe.on_settled(),
            Some((deliverer, bytes)) = answers.recv() => {
                let answer = String::from_utf8_lossy(&bytes);
                if pipe.deliver_answer_as(&answer, deliverer) {
                    debug!(?deliverer, "delivered the answer to the parked native-TUI question");
                } else {
                    warn!(?deliverer, "no parked native-TUI question takes the answer");
                }
                continue;
            }
        };
        for event in emitted {
            debug!(?event, "native-TUI question pipe emitting lifecycle event");
            if events.send(event).await.is_err() {
                warn!("the recording's event forwarder has ended; the question pipe stops");
                return;
            }
        }
    }
}

/// Sleep until `at`; never, without one.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Write the queued input to the session socket, oldest first; what cannot
/// be written stays queued for the next connection. Whether the connection
/// still takes writes.
/// The session-socket frame that carries `deliverer`'s answer for the parked
/// question: the Manager's as `DeliverManagerQuestionAnswer`, any other as a
/// person's `DeliverQuestionAnswer`.
fn question_answer_frame(
    deliverer: ah_rest_api_contract::SessionDeliverer,
    bytes: Vec<u8>,
) -> TaskManagerMessage {
    match deliverer {
        ah_rest_api_contract::SessionDeliverer::Manager => {
            TaskManagerMessage::DeliverManagerQuestionAnswer(bytes)
        }
        _ => TaskManagerMessage::DeliverQuestionAnswer(bytes),
    }
}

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
            questions: None,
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
            questions: None,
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
            questions: None,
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
            questions: None,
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
            questions: None,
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

    async fn next_event(events: &mut mpsc::Receiver<SessionEvent>) -> SessionEvent {
        tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("an event in time")
            .expect("the pipe is running")
    }

    /// A question on the screen the session socket serves is parked by the
    /// bridge's question pipe and reported through the recording's events;
    /// the Manager's answer from the task manager is typed into the
    /// recorder's input, and the resume names the Manager once the screen
    /// moves on.
    #[tokio::test]
    async fn the_bridge_parks_a_question_and_drives_the_managers_answer() {
        // The native-TUI pipe tests' Codex question and its answered screen.
        const QUESTION: &[u8] = b"Which auth method?\r\n\r\n  1. JWT (Recommended)\r\n\xe2\x80\xba 2. Session cookies\r\n\r\nPress arrows to move\r\n";
        const ANSWERED: &[u8] =
            b"\x1b[2J\x1b[HThanks - implementing the selected authentication.\r\n";

        let dir = tempfile::tempdir().expect("tempdir");
        let tm_path = dir.path().join("tm.sock");
        let session_path = dir.path().join("sess.sock");
        let mut tm = ah_core::task_manager_ipc::IpcListener::bind(&tm_path).expect("bind tm");
        let mut session =
            ah_core::task_manager_ipc::IpcListener::bind(&session_path).expect("bind session");
        let (input_tx, mut input_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events_rx) = mpsc::channel(16);
        let pipe = RecorderQuestionPipe::new(
            ah_scenario_format::agent_question::QuestionAgent::Codex,
            recorder_input_writer(input_tx),
            false,
            "ses-questions",
            ah_agents::native_tui_question::ScreenSize::new(80, 24),
        );

        let bridge = tokio::spawn(run(BridgeConfig {
            task_manager_socket: tm_path.clone(),
            session_id: "ses-questions".into(),
            session_socket: session_path.clone(),
            pty_size: (80, 24),
            upgrade: None,
            stop: watch::channel(false).1,
            reports: None,
            questions: Some(BridgeQuestions {
                pipe,
                events: events_tx,
            }),
        }));
        let mut control = accept(&mut tm).await;
        assert!(matches!(
            next_frame(&mut control).await,
            TaskManagerMessage::RegisterRecorderControl(_)
        ));
        TaskManagerMessage::RecorderControlVerdict(RECORDER_CONTROL_ACCEPTED)
            .write_to(&mut control)
            .await
            .expect("verdict");

        let mut follower = accept(&mut session).await;
        for frame in [
            TaskManagerMessage::BacklogFloor(0),
            TaskManagerMessage::PtyData(QUESTION.to_vec()),
        ] {
            frame.write_to(&mut follower).await.expect("serve frame");
        }
        let mut parked = (false, false);
        while parked != (true, true) {
            match next_event(&mut events_rx).await {
                SessionEvent::SessionAwaitingInput(_) => parked.0 = true,
                SessionEvent::AgentQuestion(_) => parked.1 = true,
                SessionEvent::SessionAwaitingInputKind(_) => {}
                other => panic!("expected the park, got {other:?}"),
            }
        }

        TaskManagerMessage::DeliverManagerQuestionAnswer(b"JWT (Recommended)".to_vec())
            .write_to(&mut control)
            .await
            .expect("answer");
        let mut typed = Vec::new();
        while typed.len() < 4 {
            typed.extend(
                tokio::time::timeout(Duration::from_secs(10), input_rx.recv())
                    .await
                    .expect("keystrokes in time")
                    .expect("the input is open"),
            );
        }
        assert_eq!(typed, b"\x1b[A\r", "the answer selects the first option");

        TaskManagerMessage::PtyData(ANSWERED.to_vec())
            .write_to(&mut follower)
            .await
            .expect("serve the answered screen");
        // The park may also say what kind of input it waits for; the resume
        // comes after it.
        loop {
            match next_event(&mut events_rx).await {
                SessionEvent::SessionResumed(resumed) => {
                    assert_eq!(resumed.deliverer, SessionDeliverer::Manager);
                    break;
                }
                SessionEvent::SessionAwaitingInputKind(_) => {}
                other => panic!("expected the resume, got {other:?}"),
            }
        }

        drop(follower);
        drop(session);
        tokio::time::timeout(Duration::from_secs(10), bridge)
            .await
            .expect("the bridge ends with its session socket")
            .expect("bridge task");
    }
}
