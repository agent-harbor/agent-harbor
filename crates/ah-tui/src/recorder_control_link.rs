// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The PTY recorder's control connection to the task manager.
//!
//! `specs/Auto-Daemonization.md` § "The two-process model": worker →
//! coordinator `PtyData` / `PtyResize` / `ExitStatus`, coordinator → worker
//! `InjectInput` / `Signal` / `PtyResize`. This module owns that connection for
//! the recorder's whole life:
//!
//! * it sends nothing to a listener the kernel does not attest outside every
//!   sandbox below this recorder (`ah_ipc::PeerProcess::trusted_listener`): a
//!   sandboxed agent can bind a socket wherever its sandbox lets it write, and
//!   a recorder that connected to one would hand it the capability and the
//!   terminal output and obey its `InjectInput` / `Signal`;
//! * it registers with this recorder's [`RecorderControlCapability`] (see
//!   `ah_core::recorder_control`) and waits for the task manager's verdict;
//! * it reconnects — with backoff, for as long as the recorder runs — when the
//!   connection is lost, so a session outlives a daemon restart and can still be
//!   streamed and steered from the new daemon. A refusal is retried the same
//!   way: the live recorder of another identity that held the session may go;
//! * frames that must not be lost (the child's `ExitStatus`) wait for the next
//!   connection when there is none;
//! * after every (re)registration it announces with `BacklogFloor` the PTY byte
//!   offset of the next `PtyData` and resends the most recent output it kept
//!   ([`RING_BYTES`]), which covers what the recorder may not have flushed to
//!   `recording.ahr` yet. Whenever it had to skip bytes it announces the new
//!   offset again, so a follower knows exactly which bytes to read from the
//!   recording instead. Right after that floor it announces the PTY's current
//!   size (`PtyResize`): the task manager keeps a terminal model of the
//!   session to give attaching followers a screen snapshot
//!   (`specs/REST-Service/API.md` § "Attach Session Terminal"), and the PTY
//!   reports its size only when it changes, so without this the model would
//!   lay the agent's output out on a grid the agent never drew on;
//! * the recorder's main loop never waits on the socket: frames are queued
//!   ([`QUEUE_FRAMES`]) and a full queue drops PTY data — the next frame's
//!   offset then tells the task manager about the gap. A producer that may
//!   wait hands output over with [`RecorderControlLink::send_pty`] instead,
//!   which drops nothing: a dropped end of a burst is announced only by the
//!   next output, so a quiet agent would leave the task manager's screen
//!   stale.
//! * it carries the runner's reports to the daemon
//!   (`specs/Agent-Session-Supervision.md` §3.3, operator decision
//!   2026-11-25): a heartbeat every five seconds and the end record of the
//!   agent's execution, each a never-published carrier frame numbered 0
//!   (`SessionEventSeqPayload::runner_report_carrier`). This connection is the
//!   one the kernel attests, which is why reports travel on it and not on the
//!   event producer's. The link keeps the latest report (an `ended` one is
//!   never replaced by a heartbeat of its epoch) and sends it again after
//!   every registration, so a daemon that died before storing it does not
//!   lose it; storing a report twice changes nothing. With the optional spool
//!   ([`RunnerReportSpool`]) each report is also written to disk when it is
//!   made, the spool is emptied once a report has been written to a
//!   connection, and a link that starts replays the spool's latest report
//!   first.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use ah_core::recorder_control::RecorderControlCapability;
use ah_core::task_manager_ipc::connect_trusted;
use ah_core::task_manager_wire::{
    RECORDER_CONTROL_ACCEPTED, RegisterRecorderControlPayload, SessionEventSeqPayload,
    TaskManagerMessage,
};
use ah_domain_types::session_supervision::RunnerReport;
use ah_session_supervision::runner_reports::RunnerReportSpool;
use tokio::io::{AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

/// Most recent PTY output kept for resending after a reconnect. It must exceed
/// what `recording.ahr` may hold unflushed (one writer block, 256 KiB), so the
/// recording and the resent bytes always meet.
pub const RING_BYTES: usize = 1024 * 1024;
/// The longest [`RecorderControlLink::send_exit_status`] waits for room in a
/// full queue (`specs/CLI/session.md` SESSEND-AREQ1): the queue is full only
/// while the link's writer is stuck on a task manager that stopped reading,
/// and the recorder queues the child's exit status on its exit path.
pub const RELIABLE_FRAME_QUEUE_WAIT: Duration = Duration::from_secs(5);
/// Frames the recorder's main loop may queue ahead of the socket.
pub const QUEUE_FRAMES: usize = 1024;
/// Reconnect backoff bounds.
const RECONNECT_MIN: Duration = Duration::from_millis(100);
const RECONNECT_MAX: Duration = Duration::from_secs(5);
/// How long the task manager has to answer a registration.
const VERDICT_TIMEOUT: Duration = Duration::from_secs(10);

/// Where inbound control frames go in the recorder.
#[derive(Clone)]
pub struct InboundRoutes {
    /// `InjectInput`: bytes to write to the agent's PTY, tagged with where
    /// they came from ([`crate::record::InjectedInputOrigin`]). Everything
    /// arriving over this link is `Remote`: the frame is bare bytes, and a
    /// person typing in the WebUI terminal and Agent Harbor steering the
    /// session send the same one.
    pub inject: mpsc::UnboundedSender<crate::record::InjectedInput>,
    /// `Signal`: a signal for the agent process.
    pub signal: mpsc::UnboundedSender<u32>,
    /// `PtyResize`: the task manager's "resize agent to fit".
    pub resize: mpsc::UnboundedSender<(u16, u16)>,
    /// `PrepareUpgrade`: the daemon asks the runner to prepare an agent
    /// upgrade (`specs/Live-Upgrades.md` § Stop and resume, step 1). The
    /// runner answers on this link with `UpgradePrepared`
    /// ([`RecorderControlLink::send_frame`]).
    pub prepare: mpsc::UnboundedSender<ah_core::task_manager_wire::PrepareUpgradePayload>,
    /// `DeliverQuestionAnswer` (a human's) and `DeliverManagerQuestionAnswer`
    /// (the Manager's): an answer for the parked native-TUI question, which
    /// the record loop hands to its question pipe. The task manager sends
    /// them here first, as it does `InjectInput`.
    pub answer: mpsc::UnboundedSender<crate::record::QuestionAnswer>,
    /// `InterruptTurn`: interrupt the agent's current turn and keep the
    /// session (`specs/REST-Service/API.md` § Interrupt the Current Turn);
    /// the record loop types the agent's interrupt keys.
    pub interrupt: mpsc::UnboundedSender<()>,
    /// `SendPromptOperation`: a message the session's live delivery sends,
    /// which the record loop types at the agent's prompt boundary and answers
    /// with `PromptDeliveryAck` on this link (`specs/Session-Lifecycle.md`
    /// § Unified Delivery). `None` for a recorder that hosts no prompt gate:
    /// the link then never offers to take prompts.
    pub prompt: Option<mpsc::UnboundedSender<ah_core::task_manager_wire::PromptOperationPayload>>,
}

/// Hand a [`TaskManagerMessage::GateDecision`] to the launcher over the
/// recording's gate link (`ah_recorder::gate_link`), on a blocking thread (the
/// link's write may wait). Anything it cannot read for certain refuses: an
/// unknown verdict, an unknown scope on a persisting one, or a credential
/// that is not UTF-8. A decision for a gate other than `sudo` or `egress` is
/// dropped. Its credential is never logged.
fn deliver_gate_decision(
    session_id: &str,
    payload: ah_core::task_manager_wire::GateDecisionPayload,
) {
    #[cfg(unix)]
    {
        use ah_recorder::gate_link::{GateDecision, GateScope, GateVerdict};
        let Some(gate) = std::str::from_utf8(&payload.gate)
            .ok()
            .filter(|gate| matches!(*gate, "sudo" | "egress"))
        else {
            warn!(%session_id, gate = ?payload.gate, "dropping a decision for an unknown gate");
            return;
        };
        let scope = match payload.scope {
            0 => Some(GateScope::Session),
            1 => Some(GateScope::User),
            2 => Some(GateScope::Project),
            3 => Some(GateScope::Organization),
            _ => None,
        };
        let credential = if payload.has_credential {
            std::str::from_utf8(&payload.credential).ok().map(str::to_string)
        } else {
            None
        };
        let verdict = match (payload.verdict, scope) {
            _ if payload.has_credential && credential.is_none() => GateVerdict::Deny,
            (0, _) => GateVerdict::Allow,
            (2, Some(scope)) => GateVerdict::AllowPersist(scope),
            (3, Some(scope)) => GateVerdict::DenyPersist(scope),
            // Anything else refuses: a decision never allows by default.
            _ => GateVerdict::Deny,
        };
        let decision = GateDecision {
            gate: gate.to_string(),
            request_id: payload.request_id,
            credential: credential.filter(|_| verdict != GateVerdict::Deny),
            verdict,
        };
        let session_id = session_id.to_string();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = ah_recorder::gate_link::deliver(&session_id, &decision) {
                warn!(%session_id, gate = %decision.gate, request_id = decision.request_id, %error, "a gate decision could not reach the launcher");
            }
        });
    }
    #[cfg(not(unix))]
    debug!(%session_id, ?payload, "no gate link on this platform; ignoring a gate decision");
}

/// What identifies the recorder to the task manager.
pub struct LinkConfig {
    /// The task manager's socket.
    pub socket: PathBuf,
    /// The session this recorder records.
    pub session_id: String,
    /// The recorder's follower session socket, when it serves one.
    pub session_socket: Option<PathBuf>,
    /// The session's capability, already bound.
    pub capability: RecorderControlCapability,
    /// PTY byte offset of the first output the recorder will forward.
    pub start_offset: u64,
    /// The PTY's size (cols, rows) at spawn. Later sizes are learned from the
    /// `PtyResize` frames the recorder forwards.
    pub initial_size: Option<(u16, u16)>,
}

enum Command {
    Pty {
        offset: u64,
        data: Vec<u8>,
    },
    /// May be dropped while there is no connection (a resize).
    Frame(Box<TaskManagerMessage>),
    /// Delivered on this or a later connection.
    Reliable(Box<TaskManagerMessage>),
    /// A runner report: kept as the latest, sent now and after every
    /// registration.
    Report(Box<RunnerReport>),
    Close(oneshot::Sender<()>),
}

/// Handle to the control link task.
pub struct RecorderControlLink {
    commands: mpsc::Sender<Command>,
    /// Frames for [`Self::queue_frame`], in order, to the forwarder that
    /// waits for room in `commands` on the caller's behalf.
    queued: mpsc::UnboundedSender<TaskManagerMessage>,
    forwarder: tokio::task::JoinHandle<()>,
    task: tokio::task::JoinHandle<()>,
}

impl RecorderControlLink {
    /// Start the link. It connects in the background.
    pub fn spawn(config: LinkConfig, routes: InboundRoutes) -> Self {
        Self::spawn_reporting(config, routes, None)
    }

    /// Start the link of a runner that reports to its daemon, with its
    /// report spool when it has one (module docs). The spool's latest
    /// report, left by an earlier runner of the session, is sent first.
    pub fn spawn_reporting(
        config: LinkConfig,
        routes: InboundRoutes,
        spool: Option<RunnerReportSpool>,
    ) -> Self {
        Self::spawn_supervised(config, routes, spool, Vec::new())
    }

    /// [`Self::spawn_reporting`] for the runner of a supervised launch,
    /// which also reconnects to `daemon_sockets` (its daemon's own
    /// task-manager sockets) when the socket it was handed is gone.
    ///
    /// The daemon hands the runner it launches its task executor's socket,
    /// whose path names the daemon's process and goes with it. A daemon that
    /// restarts after a crash serves another one, so a runner that only
    /// retried the socket it was handed would never reach it; it reaches the
    /// successor on the daemon's stable socket instead, where the successor
    /// validates and adopts it (Agent Session Supervision §4 step 3, §9.2).
    /// The handed socket is always tried first.
    pub fn spawn_supervised(
        config: LinkConfig,
        routes: InboundRoutes,
        spool: Option<RunnerReportSpool>,
        daemon_sockets: Vec<PathBuf>,
    ) -> Self {
        let (commands, receiver) = mpsc::channel(QUEUE_FRAMES);
        let task = tokio::spawn(run(config, routes, receiver, spool, daemon_sockets));
        let (queued, mut to_forward) = mpsc::unbounded_channel::<TaskManagerMessage>();
        let forwarding = commands.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(frame) = to_forward.recv().await {
                if forwarding.send(Command::Reliable(Box::new(frame))).await.is_err() {
                    // The link task has ended (the recorder is closing).
                    return;
                }
            }
        });
        Self {
            commands,
            queued,
            forwarder,
            task,
        }
    }

    /// A cheap handle that hands this link heartbeats ([`Self::report`]),
    /// for a task of its own ([`spawn_heartbeats`]).
    pub fn report_sender(&self) -> ReportSender {
        ReportSender(self.commands.clone())
    }

    /// Start the heartbeats `reporter` makes on this link
    /// ([`spawn_heartbeats`]); none without a reporter.
    pub(crate) fn start_heartbeats(
        &self,
        reporter: Option<ah_session_supervision::runner_reports::RunnerReporter>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let sender = self.report_sender();
        reporter.map(|reporter| spawn_heartbeats(reporter, move |report| sender.report(report)))
    }

    /// Hand over a heartbeat. Never waits: a heartbeat that finds the queue
    /// full is dropped, and the next one, five seconds later, takes its place.
    pub fn report(&self, report: RunnerReport) {
        let _ = self.commands.try_send(Command::Report(Box::new(report)));
    }

    /// Hand over a report, waiting at most [`RELIABLE_FRAME_QUEUE_WAIT`] for
    /// room in the queue: the end record's on the runner's exit path, and
    /// every report of the passthrough bridge. Returns whether it was queued.
    pub async fn send_report(&self, report: RunnerReport) -> bool {
        let command = Command::Report(Box::new(report));
        match self.commands.send_timeout(command, RELIABLE_FRAME_QUEUE_WAIT).await {
            Ok(()) => true,
            Err(mpsc::error::SendTimeoutError::Closed(_)) => false,
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                warn!(
                    "the task manager stopped reading this runner's control link; a runner report is not sent"
                );
                false
            }
        }
    }

    /// Forward PTY output that starts at PTY byte `offset`. Never waits: when
    /// the queue is full the output is dropped here and the gap is announced
    /// with the next frame that fits.
    pub fn forward_pty(&self, offset: u64, data: &[u8]) {
        let _ = self.commands.try_send(Command::Pty {
            offset,
            data: data.to_vec(),
        });
    }

    /// Forward PTY output that starts at PTY byte `offset`, waiting while the
    /// queue is full rather than dropping it, so the end of a burst is never
    /// lost. For a producer that may wait: the headless recording's bridge
    /// (`crate::passthrough_control_bridge`), which reads the session socket
    /// in its own task. The recorder's PTY pump uses [`Self::forward_pty`],
    /// which must never hold up the agent's terminal.
    pub async fn send_pty(&self, offset: u64, data: &[u8]) {
        // An error means the link task has ended (the recorder is closing).
        let _ = self
            .commands
            .send(Command::Pty {
                offset,
                data: data.to_vec(),
            })
            .await;
    }

    /// Forward a frame that may be dropped under backpressure (a resize).
    pub fn forward_frame(&self, frame: TaskManagerMessage) {
        let _ = self.commands.try_send(Command::Frame(Box::new(frame)));
    }

    /// Queue a frame that must not be dropped, without waiting: a caller
    /// that must not stall (the recorder's loop, which also pumps the
    /// agent's output) hands it over here, and it is delivered as
    /// [`Self::send_frame`] delivers, after every frame queued here before
    /// it. The prompt answers go this way: the output burst a submit starts
    /// fills the queue just when they are sent. [`Self::close`] delivers
    /// what was queued before it.
    pub fn queue_frame(&self, frame: TaskManagerMessage) {
        // An error means the forwarder has ended with the link.
        let _ = self.queued.send(frame);
    }

    /// Queue a frame that must not be dropped: it waits for the next
    /// connection if there is none.
    pub async fn send_frame(&self, frame: TaskManagerMessage) {
        let _ = self.commands.send(Command::Reliable(Box::new(frame))).await;
    }

    /// Queue the child's exit status, as [`Self::send_frame`] does, but wait
    /// at most [`RELIABLE_FRAME_QUEUE_WAIT`] for room in the queue: the
    /// recorder sends it on its exit path, which must not wait without a
    /// bound (`specs/CLI/session.md` SESSEND-AREQ1). The queue stays full
    /// only while the link's writer is stuck on a task manager that stopped
    /// reading; the status is then dropped, and the session's terminal status
    /// is recorded without it. Returns whether it was queued.
    pub async fn send_exit_status(&self, exit_code: u32) -> bool {
        let frame = Command::Reliable(Box::new(TaskManagerMessage::ExitStatus(exit_code)));
        match self.commands.send_timeout(frame, RELIABLE_FRAME_QUEUE_WAIT).await {
            Ok(()) => true,
            // The link task has ended (the recorder is closing).
            Err(mpsc::error::SendTimeoutError::Closed(_)) => false,
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                warn!(
                    exit_code,
                    wait_ms = RELIABLE_FRAME_QUEUE_WAIT.as_millis() as u64,
                    "the task manager stopped reading this recorder's control link; its exit \
                     status is not sent"
                );
                false
            }
        }
    }

    /// Deliver what is queued (within `timeout`) and close the connection.
    pub async fn close(self, timeout: Duration) {
        let Self {
            commands,
            queued,
            forwarder,
            task,
        } = self;
        let forwarder_abort = forwarder.abort_handle();
        let (done_tx, done_rx) = oneshot::channel();
        let delivered = tokio::time::timeout(timeout, async {
            // Frames queued with `queue_frame` go before the close.
            drop(queued);
            let _ = forwarder.await;
            if commands.send(Command::Close(done_tx)).await.is_ok() {
                let _ = done_rx.await;
            }
        })
        .await;
        if delivered.is_err() {
            debug!("recorder control link did not drain before the recorder exited");
        }
        forwarder_abort.abort();
        task.abort();
    }
}

/// Hands a [`RecorderControlLink`] heartbeats; see
/// [`RecorderControlLink::report_sender`].
#[derive(Clone)]
pub struct ReportSender(mpsc::Sender<Command>);

impl ReportSender {
    /// Hand over a heartbeat without waiting (a full queue drops it).
    /// `false` once the link has ended.
    pub fn report(&self, report: RunnerReport) -> bool {
        !matches!(
            self.0.try_send(Command::Report(Box::new(report))),
            Err(mpsc::error::TrySendError::Closed(_))
        )
    }
}

/// Send `reporter`'s heartbeat every
/// [`RunnerReporter::heartbeat_interval`](ah_session_supervision::runner_reports::RunnerReporter::heartbeat_interval)
/// (`supervision.heartbeat-interval`, 5 s by default;
/// `specs/Agent-Session-Supervision.md` §3.3), the first at once, through
/// `send`, until `send` says the link has ended (returns `false`) or the task
/// is aborted. A tick that falls behind is not made up: one heartbeat stands
/// for the interval it missed.
pub fn spawn_heartbeats(
    reporter: ah_session_supervision::runner_reports::RunnerReporter,
    send: impl Fn(RunnerReport) -> bool + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(reporter.heartbeat_interval());
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            if !send(reporter.heartbeat()) {
                return;
            }
        }
    })
}

/// The PTY output most recently forwarded, contiguous, for resending.
#[derive(Default)]
struct Ring {
    chunks: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
}

impl Ring {
    fn push(&mut self, offset: u64, data: &[u8]) {
        let contiguous = self
            .chunks
            .back()
            .is_none_or(|(start, chunk)| start + chunk.len() as u64 == offset);
        if !contiguous {
            self.chunks.clear();
            self.bytes = 0;
        }
        self.chunks.push_back((offset, data.to_vec()));
        self.bytes += data.len();
        while self.bytes > RING_BYTES && self.chunks.len() > 1 {
            if let Some((_, chunk)) = self.chunks.pop_front() {
                self.bytes -= chunk.len();
            }
        }
    }

    fn floor(&self) -> Option<u64> {
        self.chunks.front().map(|(offset, _)| *offset)
    }
}

/// Where a recorder handed the task-manager socket `handed` reaches its
/// daemon, in the order to try: that socket, the transition path of a daemon
/// that predates `run/` (`task_manager_socket_fallbacks`), and
/// `daemon_sockets`, where the daemon's successor listens once the socket it
/// was handed is gone. The control link and native-session discovery both use
/// it, so neither loses a daemon the other finds.
pub(crate) fn daemon_addresses(
    handed: &std::path::Path,
    daemon_sockets: &[PathBuf],
) -> Vec<PathBuf> {
    let mut addresses = ah_core::task_manager_wire::task_manager_socket_fallbacks(handed);
    for socket in daemon_sockets {
        if !addresses.contains(socket) {
            addresses.push(socket.clone());
        }
    }
    addresses
}

/// The link's state across connections.
struct Link {
    config: LinkConfig,
    routes: InboundRoutes,
    commands: mpsc::Receiver<Command>,
    ring: Ring,
    /// PTY offset just past the last output received from the recorder.
    next_offset: u64,
    /// [`Command::Reliable`] frames not yet written to a connection.
    pending: VecDeque<TaskManagerMessage>,
    /// The PTY's most recent size, announced after every registration.
    size: Option<(u16, u16)>,
    /// Whether a refusal was already logged.
    refused_before: bool,
    /// The runner's latest report, sent again after every registration.
    latest_report: Option<RunnerReport>,
    /// The runner's report spool, when it has one.
    spool: Option<RunnerReportSpool>,
    /// Where a runner of a supervised launch reconnects once the socket it
    /// was handed is gone ([`RecorderControlLink::spawn_supervised`]).
    daemon_sockets: Vec<PathBuf>,
}

enum Outcome {
    /// Reconnect.
    Lost,
    /// The recorder closed the link (or dropped it).
    Closed,
}

async fn run(
    config: LinkConfig,
    routes: InboundRoutes,
    commands: mpsc::Receiver<Command>,
    spool: Option<RunnerReportSpool>,
    daemon_sockets: Vec<PathBuf>,
) {
    // A report an earlier runner of this session spooled and never delivered
    // goes first.
    let latest_report = spool.as_ref().and_then(|spool| match spool.latest() {
        Ok(latest) => latest,
        Err(error) => {
            warn!(spool = %spool.path().display(), %error, "cannot read the runner report spool");
            None
        }
    });
    let mut link = Link {
        next_offset: config.start_offset,
        size: config.initial_size,
        config,
        routes,
        commands,
        ring: Ring::default(),
        pending: VecDeque::new(),
        refused_before: false,
        latest_report,
        spool,
        daemon_sockets,
    };
    let mut backoff = RECONNECT_MIN;
    let mut connected_before = false;
    loop {
        match link.connect().await {
            Ok(Some((reader, writer))) => {
                if connected_before {
                    info!(session_id = %link.config.session_id, "recorder control link re-established");
                } else {
                    info!(session_id = %link.config.session_id, "recorder control link established");
                }
                connected_before = true;
                backoff = RECONNECT_MIN;
                match link.serve(reader, writer).await {
                    Outcome::Closed => return,
                    Outcome::Lost => {
                        warn!(
                            session_id = %link.config.session_id,
                            "recorder control link lost; reconnecting"
                        );
                    }
                }
            }
            Ok(None) => {
                // Refused. Another live recorder held the session; it may go,
                // so try again after the backoff like any failed connect.
            }
            Err(error) => {
                debug!(
                    session_id = %link.config.session_id,
                    error = %error,
                    "recorder control link could not connect"
                );
            }
        }
        // Keep the ring current while waiting, and stop if the recorder closes.
        let sleep = tokio::time::sleep(backoff);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                command = link.commands.recv() => match command {
                    Some(Command::Pty { offset, data }) => link.remember(offset, &data),
                    // Not sent (there is no connection), but a resize still
                    // changes the size the next registration announces.
                    Some(Command::Frame(frame)) => link.note_size(&frame),
                    Some(Command::Reliable(frame)) => link.pending.push_back(*frame),
                    Some(Command::Report(report)) => {
                        link.keep_report(*report);
                    }
                    Some(Command::Close(done)) => {
                        let _ = done.send(());
                        return;
                    }
                    None => return,
                },
            }
        }
        backoff = (backoff * 2).min(RECONNECT_MAX);
    }
}

type Halves = (
    ReadHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
    WriteHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
);

impl Link {
    /// Track the PTY size from a forwarded frame.
    fn note_size(&mut self, frame: &TaskManagerMessage) {
        if let TaskManagerMessage::PtyResize(size) = frame {
            self.size = Some(*size);
        }
    }

    /// Keep `report` as the latest (an `ended` report is not replaced by a
    /// heartbeat of its epoch) and spool it. Returns whether it is now the
    /// latest.
    fn keep_report(&mut self, report: RunnerReport) -> bool {
        if self.latest_report.as_ref().is_some_and(|kept| !report.may_replace(kept)) {
            return false;
        }
        if let Some(spool) = &self.spool {
            if let Err(error) = spool.append(&report) {
                warn!(spool = %spool.path().display(), %error, "cannot spool the runner report");
            }
        }
        self.latest_report = Some(report);
        true
    }

    /// Write the latest report, if any, and empty the spool once it is
    /// written. `Err` when the connection is lost.
    async fn write_latest_report(
        &mut self,
        writer: &mut WriteHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
    ) -> std::io::Result<()> {
        let Some(report) = &self.latest_report else {
            return Ok(());
        };
        let json = match report.to_json() {
            Ok(json) => json,
            Err(error) => {
                warn!(%error, "dropping a runner report that cannot be encoded");
                self.latest_report = None;
                return Ok(());
            }
        };
        TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::runner_report_carrier(
            &json,
            report.sent_at_ms,
        ))
        .write_to(writer)
        .await?;
        if let Some(spool) = &self.spool {
            if let Err(error) = spool.clear() {
                warn!(spool = %spool.path().display(), %error, "cannot empty the runner report spool");
            }
        }
        Ok(())
    }

    fn remember(&mut self, offset: u64, data: &[u8]) {
        self.ring.push(offset, data);
        self.next_offset = offset + data.len() as u64;
    }

    /// Connect and register. `Ok(None)` is a refusal.
    /// Connect and register on the task manager: on the socket the recorder
    /// was handed, or, for an `AH_HOME` daemon's `run/` socket that does not
    /// answer the registration in time, on the transition path a daemon that
    /// predates `run/` serves (`specs/Auto-Daemonization.md` AD-AREQ10). The
    /// registration's verdict is the answer waited for: a `run/` socket that
    /// listens with nobody accepting completes the connect and never answers.
    async fn connect(&mut self) -> std::io::Result<Option<Halves>> {
        let candidates = daemon_addresses(&self.config.socket, &self.daemon_sockets);
        let (last, earlier) = candidates.split_last().expect("at least the handed socket");
        for candidate in earlier {
            match tokio::time::timeout(
                ah_core::task_manager_wire::TASK_MANAGER_CANDIDATE_PROBE_TIMEOUT
                    .min(VERDICT_TIMEOUT),
                self.connect_to(candidate, VERDICT_TIMEOUT),
            )
            .await
            {
                Ok(Ok(registered)) => return Ok(registered),
                Ok(Err(error)) => debug!(
                    session_id = %self.config.session_id,
                    socket = %candidate.display(),
                    %error,
                    "task-manager socket unavailable; trying the next"
                ),
                Err(_) => debug!(
                    session_id = %self.config.session_id,
                    socket = %candidate.display(),
                    "task-manager socket did not answer in time; trying the next"
                ),
            }
        }
        let last = last.clone();
        self.connect_to(&last, VERDICT_TIMEOUT).await
    }

    async fn connect_to(
        &mut self,
        socket: &std::path::Path,
        verdict_timeout: std::time::Duration,
    ) -> std::io::Result<Option<Halves>> {
        let stream = connect_trusted(socket).await.inspect_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                warn!(session_id = %self.config.session_id, %error, "not registering with an untrusted listener");
            }
        })?;
        let (mut reader, mut writer) = tokio::io::split(stream);
        TaskManagerMessage::RegisterRecorderControl(RegisterRecorderControlPayload::new(
            &self.config.session_id,
            self.config.session_socket.as_deref(),
            &self.config.capability,
        ))
        .write_to(&mut writer)
        .await?;
        let verdict =
            tokio::time::timeout(verdict_timeout, TaskManagerMessage::read_from(&mut reader))
                .await
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "the task manager did not answer the recorder registration",
                    )
                })??;
        match verdict {
            TaskManagerMessage::RecorderControlVerdict(RECORDER_CONTROL_ACCEPTED) => {
                Ok(Some((reader, writer)))
            }
            TaskManagerMessage::RecorderControlVerdict(_) => {
                if !std::mem::replace(&mut self.refused_before, true) {
                    warn!(
                        session_id = %self.config.session_id,
                        "the task manager refused this recorder's control registration; \
                         retrying with backoff"
                    );
                }
                Ok(None)
            }
            other => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("expected a recorder-control verdict, got {other:?}"),
            )),
        }
    }

    /// Forward until the connection is lost or the recorder closes the link.
    async fn serve(
        &mut self,
        reader: ReadHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
        mut writer: WriteHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
    ) -> Outcome {
        let (lost_tx, mut lost_rx) = oneshot::channel::<()>();
        let reader_task = tokio::spawn(read_inbound(
            reader,
            self.routes.clone(),
            self.config.session_id.clone(),
            lost_tx,
        ));
        let outcome = self.forward(&mut writer, &mut lost_rx).await;
        reader_task.abort();
        if matches!(outcome, Outcome::Closed) {
            let _ = writer.shutdown().await;
        }
        outcome
    }

    async fn forward(
        &mut self,
        writer: &mut WriteHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
        lost: &mut oneshot::Receiver<()>,
    ) -> Outcome {
        // Where the stream stands, then the output the recording may lack.
        let floor = self.ring.floor().unwrap_or(self.next_offset);
        if TaskManagerMessage::BacklogFloor(floor).write_to(writer).await.is_err() {
            return Outcome::Lost;
        }
        // The grid the output that follows is drawn on (see the module docs).
        if let Some(size) = self.size {
            if TaskManagerMessage::PtyResize(size).write_to(writer).await.is_err() {
                return Outcome::Lost;
            }
        }
        let mut sent_up_to = floor;
        for (offset, chunk) in &self.ring.chunks {
            if TaskManagerMessage::PtyData(chunk.clone()).write_to(writer).await.is_err() {
                return Outcome::Lost;
            }
            sent_up_to = offset + chunk.len() as u64;
        }
        while let Some(frame) = self.pending.pop_front() {
            if frame.write_to(writer).await.is_err() {
                self.pending.push_front(frame);
                return Outcome::Lost;
            }
        }
        // The runner's latest report again: the daemon before may have died
        // before storing it (module docs).
        if self.write_latest_report(writer).await.is_err() {
            return Outcome::Lost;
        }
        // Say, on every connection, that this recorder types delivered
        // prompts at the agent's boundary. A daemon that predates it drops
        // the frame and never sends this link a prompt
        // (`SessionEventSeqPayload::boundary_prompts_offer`).
        if self.routes.prompt.is_some()
            && TaskManagerMessage::SessionEventSeq(
                ah_core::task_manager_wire::SessionEventSeqPayload::boundary_prompts_offer(),
            )
            .write_to(writer)
            .await
            .is_err()
        {
            return Outcome::Lost;
        }

        loop {
            let command = tokio::select! {
                biased;
                _ = &mut *lost => return Outcome::Lost,
                command = self.commands.recv() => command,
            };
            let frame = match command {
                Some(Command::Pty { offset, data }) => {
                    self.remember(offset, &data);
                    if offset != sent_up_to
                        && TaskManagerMessage::BacklogFloor(offset).write_to(writer).await.is_err()
                    {
                        return Outcome::Lost;
                    }
                    sent_up_to = offset + data.len() as u64;
                    TaskManagerMessage::PtyData(data)
                }
                Some(Command::Frame(frame)) => {
                    self.note_size(&frame);
                    *frame
                }
                Some(Command::Reliable(frame)) => {
                    if frame.write_to(writer).await.is_err() {
                        self.pending.push_back(*frame);
                        return Outcome::Lost;
                    }
                    continue;
                }
                Some(Command::Report(report)) => {
                    if self.keep_report(*report) && self.write_latest_report(writer).await.is_err()
                    {
                        return Outcome::Lost;
                    }
                    continue;
                }
                Some(Command::Close(done)) => {
                    let _ = done.send(());
                    return Outcome::Closed;
                }
                None => return Outcome::Closed,
            };
            if frame.write_to(writer).await.is_err() {
                return Outcome::Lost;
            }
        }
    }
}

/// Route inbound control frames until the connection ends, then say so.
async fn read_inbound(
    mut reader: ReadHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
    routes: InboundRoutes,
    session_id: String,
    lost: oneshot::Sender<()>,
) {
    loop {
        match TaskManagerMessage::read_from(&mut reader).await {
            Ok(TaskManagerMessage::InjectInput(bytes)) => {
                let _ = routes.inject.send((crate::record::InjectedInputOrigin::Remote, bytes));
            }
            Ok(TaskManagerMessage::Signal(signal)) => {
                let _ = routes.signal.send(signal);
            }
            // The task manager's explicit "resize agent to fit"
            // (`TaskController::inject_resize`) — the same request a follower
            // makes on the session socket, so it takes the same route.
            Ok(TaskManagerMessage::PtyResize(size)) => {
                let _ = routes.resize.send(size);
            }
            Ok(TaskManagerMessage::PrepareUpgrade(request)) => {
                let _ = routes.prepare.send(request);
            }
            Ok(TaskManagerMessage::DeliverQuestionAnswer(bytes)) => {
                let _ = routes.answer.send((ah_rest_api_contract::SessionDeliverer::Human, bytes));
            }
            Ok(TaskManagerMessage::DeliverManagerQuestionAnswer(bytes)) => {
                let _ =
                    routes.answer.send((ah_rest_api_contract::SessionDeliverer::Manager, bytes));
            }
            Ok(TaskManagerMessage::InterruptTurn(_)) => {
                let _ = routes.interrupt.send(());
            }
            // A person's decision on a request the launcher's broker parked:
            // it goes to the launcher over the gate link.
            Ok(TaskManagerMessage::GateDecision(payload)) => {
                deliver_gate_decision(&session_id, payload)
            }
            // A delivered message to type at the agent's prompt boundary. A
            // recorder with no prompt gate never offered to take one; one that
            // arrives anyway is left unanswered, as before.
            Ok(TaskManagerMessage::SendPromptOperation(payload)) => match routes.prompt.as_ref() {
                Some(prompt) => {
                    let _ = prompt.send(payload);
                }
                None => {
                    debug!(session_id = %session_id, "ignoring a prompt operation: this recorder hosts no prompt gate");
                }
            },
            // `SendPrompt` belongs to an ACP launcher's prompt subscription;
            // nothing else is addressed to a recorder.
            Ok(other) => {
                debug!(session_id = %session_id, frame = ?other, "ignoring a control frame not addressed to the recorder");
            }
            Err(error) => {
                debug!(session_id = %session_id, error = %error, "recorder control connection closed");
                let _ = lost.send(());
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED;
    use std::sync::Arc;

    /// The routes, and the receiving end of each.
    type RoutesUnderTest = (
        InboundRoutes,
        mpsc::UnboundedReceiver<crate::record::InjectedInput>,
        mpsc::UnboundedReceiver<u32>,
        mpsc::UnboundedReceiver<(u16, u16)>,
        mpsc::UnboundedReceiver<ah_core::task_manager_wire::PrepareUpgradePayload>,
    );

    fn routes() -> RoutesUnderTest {
        let (inject, inject_rx) = mpsc::unbounded_channel();
        let (signal, signal_rx) = mpsc::unbounded_channel();
        let (resize, resize_rx) = mpsc::unbounded_channel();
        let (prepare, prepare_rx) = mpsc::unbounded_channel();
        // A test that reads answers installs its own sender.
        let (answer, _) = mpsc::unbounded_channel();
        // A test that reads interrupts installs its own sender.
        let (interrupt, _) = mpsc::unbounded_channel();
        (
            InboundRoutes {
                inject,
                signal,
                resize,
                prepare,
                answer,
                interrupt,
                // No prompt gate: these tests see no boundary-prompts offer.
                prompt: None,
            },
            inject_rx,
            signal_rx,
            resize_rx,
            prepare_rx,
        )
    }

    async fn accept_registration(
        listener: &mut ah_core::task_manager_ipc::IpcListener,
        verdict: u8,
    ) -> (
        ah_core::task_manager_ipc::BoxedIpcStream,
        RegisterRecorderControlPayload,
    ) {
        let mut stream = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("the recorder must connect")
            .expect("accept");
        let TaskManagerMessage::RegisterRecorderControl(payload) =
            TaskManagerMessage::read_from(&mut stream).await.expect("registration")
        else {
            panic!("the first frame must be the registration");
        };
        TaskManagerMessage::RecorderControlVerdict(verdict)
            .write_to(&mut stream)
            .await
            .expect("verdict");
        (stream, payload)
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

    /// `specs/Auto-Daemonization.md` AD-AREQ10: a recorder handed an `AH_HOME`
    /// daemon's `$AH_HOME/run/task-manager/task-manager.sock` registers on the transition
    /// path `$AH_HOME/task-manager.sock` when `run/` does not answer: with no
    /// `run/` socket (a daemon that predates `run/`), and with a `run/` socket
    /// that listens but is never accepted on (one an in-place exec passed to
    /// an image that did not take it), within the probe budget rather than
    /// the registration's 10 s.
    ///
    /// Real sockets; the "daemon" is this test answering the registration, as
    /// the other tests here do. `AH_HOME` is set for the duration (serialized
    /// with every test that sets the environment).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_recorder_handed_run_registers_on_the_transition_path_of_an_older_daemon() {
        let ah_home = tempfile::tempdir_in("/tmp").expect("tempdir");
        let layout = ah_core::task_manager_wire::AhHomeTaskManagerSockets::of(ah_home.path());
        let saved: Vec<_> = ["AH_HOME", "AH_SOCKET_DIR"]
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        std::env::set_var("AH_HOME", ah_home.path());
        std::env::remove_var("AH_SOCKET_DIR");
        let restore = || {
            for (name, value) in &saved {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        };

        let mut legacy =
            ah_core::task_manager_ipc::IpcListener::bind(&layout.legacy).expect("bind legacy");
        let spawn = |session: &str| {
            let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
            RecorderControlLink::spawn(
                LinkConfig {
                    socket: layout.run.clone(),
                    session_id: session.into(),
                    session_socket: None,
                    capability: RecorderControlCapability::mint(),
                    start_offset: 0,
                    initial_size: None,
                },
                routes,
            )
        };

        // No run/ socket at all.
        let _first = spawn("ses-older-daemon");
        let (_stream, payload) = accept_registration(&mut legacy, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(payload.session_id, b"ses-older-daemon".to_vec());

        // A run/ socket nobody accepts on.
        std::fs::create_dir_all(layout.run.parent().expect("run/")).expect("run/");
        let _unaccepted =
            ah_core::task_manager_ipc::IpcListener::bind(&layout.run).expect("bind run/");
        let started = std::time::Instant::now();
        let _second = spawn("ses-unaccepted-run");
        let (_stream, payload) = accept_registration(&mut legacy, RECORDER_CONTROL_ACCEPTED).await;
        let took = started.elapsed();
        restore();
        assert_eq!(payload.session_id, b"ses-unaccepted-run".to_vec());
        assert!(
            took < VERDICT_TIMEOUT,
            "fell back within the probe budget, not the registration's: {took:?}"
        );
    }

    /// An answer for the parked native-TUI question reaches the record loop
    /// over the control connection, tagged with who gave it: the task
    /// manager sends the Manager's answer here first, as it does terminal
    /// input (`specs/Agent-Question-Automation.md` § Delivering to a held
    /// question).
    #[tokio::test]
    async fn the_link_routes_question_answers_with_who_gave_them() {
        use ah_rest_api_contract::SessionDeliverer;
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (mut routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let (answer, mut answer_rx) = mpsc::unbounded_channel();
        routes.answer = answer;

        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let _link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-answers".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        TaskManagerMessage::DeliverManagerQuestionAnswer(b"JWT".to_vec())
            .write_to(&mut stream)
            .await
            .expect("send the Manager's answer");
        TaskManagerMessage::DeliverQuestionAnswer(b"Sessions".to_vec())
            .write_to(&mut stream)
            .await
            .expect("send a human answer");

        for expected in [
            (SessionDeliverer::Manager, b"JWT".to_vec()),
            (SessionDeliverer::Human, b"Sessions".to_vec()),
        ] {
            let answer = tokio::time::timeout(Duration::from_secs(10), answer_rx.recv())
                .await
                .expect("an answer in time")
                .expect("the answer route is open");
            assert_eq!(answer, expected);
        }
    }

    /// An interrupt of the agent's turn reaches the record loop over the
    /// control connection (`specs/REST-Service/API.md` § Interrupt the
    /// Current Turn), and only on its own route: the terminal input route
    /// gets nothing (control).
    ///
    /// @tag ah-tui recorder
    /// @spec specs/REST-Service/API.md#interrupt-the-current-turn
    #[tokio::test]
    async fn the_link_routes_an_interrupt_of_the_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (mut routes, mut inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let (interrupt, mut interrupt_rx) = mpsc::unbounded_channel();
        routes.interrupt = interrupt;

        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let _link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-interrupt".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        TaskManagerMessage::InterruptTurn(ah_core::task_manager_wire::INTERRUPT_TURN_CURRENT)
            .write_to(&mut stream)
            .await
            .expect("send the interrupt");
        tokio::time::timeout(Duration::from_secs(10), interrupt_rx.recv())
            .await
            .expect("the interrupt in time")
            .expect("the interrupt route is open");
        assert!(
            inject_rx.try_recv().is_err(),
            "control: the interrupt is not terminal input"
        );
    }

    /// A recorder with a prompt gate says so on its control connection, so the
    /// daemon may hand it delivered prompts (`specs/Session-Lifecycle.md`
    /// § Unified Delivery); a prompt operation reaches the record loop, not
    /// the PTY, and an answer the loop sends travels back up. A recorder
    /// without a prompt gate never offers.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_recorder_with_a_prompt_gate_offers_takes_prompts_and_answers() {
        use ah_core::task_manager_wire::{
            PROMPT_ACK_DELIVERED, PromptDeliveryAckPayload, PromptOperationPayload,
            SessionEventSeqPayload,
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (mut routes, mut inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let (prompt, mut prompt_rx) = mpsc::unbounded_channel();
        routes.prompt = Some(prompt);
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-prompt".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        let mut offered = false;
        for _ in 0..4 {
            if let TaskManagerMessage::SessionEventSeq(payload) = next_frame(&mut stream).await {
                if payload.is_boundary_prompts_offer() {
                    offered = true;
                    break;
                }
            }
        }
        assert!(offered, "the recorder offers to take prompts");
        assert!(
            SessionEventSeqPayload::boundary_prompts_offer().decode_event().is_err(),
            "an older daemon cannot read the offer as an event"
        );
        TaskManagerMessage::SendPromptOperation(PromptOperationPayload {
            operation_id: b"op-1".to_vec(),
            prompt: b"hello".to_vec(),
        })
        .write_to(&mut stream)
        .await
        .expect("send the prompt");
        let received = tokio::time::timeout(Duration::from_secs(10), prompt_rx.recv())
            .await
            .expect("the prompt in time")
            .expect("the prompt route is open");
        assert_eq!(received.operation_id, b"op-1");
        assert!(
            inject_rx.try_recv().is_err(),
            "a prompt is not raw terminal input"
        );
        let ack = PromptDeliveryAckPayload {
            operation_id: b"op-1".to_vec(),
            accepted: PROMPT_ACK_DELIVERED,
            detail: Vec::new(),
        };
        link.forward_frame(TaskManagerMessage::PromptDeliveryAck(ack.clone()));
        let mut answered = false;
        for _ in 0..4 {
            if next_frame(&mut stream).await == TaskManagerMessage::PromptDeliveryAck(ack.clone()) {
                answered = true;
                break;
            }
        }
        assert!(answered, "the answer reaches the daemon");
    }

    /// A gate decision from the task manager reaches the launcher over the
    /// recording's gate link (`specs/Sandboxing/Sudo-Broker.md` § Approval
    /// transport), credential included, and is not terminal input.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_link_hands_a_gate_decision_to_the_launcher() {
        use ah_recorder::gate_link::{GateDecision, GateLinkWriter, GateVerdict, LauncherDepth};
        let (commands, _commands_rx) = mpsc::unbounded_channel();
        let (address, _) = ah_recorder::gate_link::serve(
            "ses-gate",
            commands,
            Arc::new(std::sync::atomic::AtomicU32::new(std::process::id())),
            LauncherDepth::PtyChild,
        )
        .expect("serve the gate link");
        let launcher = tokio::task::spawn_blocking(move || GateLinkWriter::connect(&address))
            .await
            .expect("join")
            .expect("admitted");
        let (decided_tx, mut decided) = mpsc::unbounded_channel();
        launcher
            .on_decisions(move |decision| {
                let _ = decided_tx.send(decision);
            })
            .expect("reader");

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, mut inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let _link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-gate".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        let payload = ah_core::task_manager_wire::GateDecisionPayload {
            gate: b"sudo".to_vec(),
            request_id: 7,
            verdict: 0,
            scope: 0,
            has_credential: true,
            credential: b"hunter2".to_vec(),
        };
        assert!(!format!("{payload:?}").contains("hunter2"), "{payload:?}");
        // The recorder holds its end of the gate link before it admits the
        // launcher, so one decision suffices.
        TaskManagerMessage::GateDecision(payload.clone())
            .write_to(&mut stream)
            .await
            .expect("send the decision");
        let decision = tokio::time::timeout(Duration::from_secs(10), decided.recv())
            .await
            .expect("the decision in time")
            .expect("the launcher's reader is open");
        assert!(
            decision
                == GateDecision {
                    gate: "sudo".to_string(),
                    request_id: 7,
                    verdict: GateVerdict::Allow,
                    credential: Some("hunter2".to_string()),
                },
            "the decision as sent"
        );
        assert!(
            inject_rx.try_recv().is_err(),
            "a decision is not terminal input"
        );
    }

    /// The link survives the task manager going away: it reconnects to the
    /// listener that replaced it, presents the same capability, announces where
    /// its stream stands, resends the output a daemon restart could otherwise
    /// lose — exactly once — and inbound input reaches the recorder again.
    #[tokio::test]
    async fn the_link_reconnects_and_resumes_after_the_task_manager_restarts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let capability = RecorderControlCapability::mint();
        let (routes, mut inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();

        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-link".into(),
                session_socket: None,
                capability: capability.clone(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );

        let (mut first, payload) =
            accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(payload.capability, capability.as_bytes());
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        link.forward_pty(0, b"before-");
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::PtyData(b"before-".to_vec())
        );

        // The daemon goes away. Output produced meanwhile is kept, and so is
        // the child's exit status, which must reach the next daemon.
        drop(first);
        drop(listener);
        let _ = std::fs::remove_file(&socket);
        link.forward_pty(7, b"during-");
        link.send_frame(TaskManagerMessage::ExitStatus(3)).await;

        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("rebind");
        let (mut second, payload) =
            accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            payload.capability,
            capability.as_bytes(),
            "same capability after a restart"
        );
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::BacklogFloor(0),
            "the resent output starts at its own offset"
        );
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::PtyData(b"before-".to_vec())
        );
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::PtyData(b"during-".to_vec())
        );
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::ExitStatus(3),
            "an exit status queued while disconnected must survive the reconnect"
        );
        link.forward_pty(14, b"after");
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::PtyData(b"after".to_vec()),
            "contiguous output needs no new floor"
        );

        TaskManagerMessage::InjectInput(b"steer\n".to_vec())
            .write_to(&mut second)
            .await
            .expect("inject");
        let injected = tokio::time::timeout(Duration::from_secs(10), inject_rx.recv())
            .await
            .expect("injected input in time");
        assert_eq!(
            injected,
            Some((
                crate::record::InjectedInputOrigin::Remote,
                b"steer\n".to_vec()
            )),
            "everything arriving over this link is Remote: the frame is bare bytes, and a \
             person at the WebUI terminal and Agent Harbor steering send the same one"
        );

        link.close(Duration::from_secs(5)).await;
    }

    /// A gap in the forwarded output (frames the queue dropped) is announced
    /// with a new floor; a refused recorder tries again and is served once
    /// accepted.
    #[tokio::test]
    async fn gaps_are_announced_and_a_refused_recorder_retries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-gap".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 40,
                initial_size: None,
            },
            routes.clone(),
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::BacklogFloor(40)
        );
        link.forward_pty(40, b"abc");
        link.forward_pty(50, b"xyz");
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::PtyData(b"abc".to_vec())
        );
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::BacklogFloor(50)
        );
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::PtyData(b"xyz".to_vec())
        );
        link.close(Duration::from_secs(5)).await;

        let refused = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-refused".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (_stream, first) = accept_registration(&mut listener, RECORDER_CONTROL_REFUSED).await;
        let (mut stream, retry) =
            accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            retry.capability, first.capability,
            "the same recorder retries"
        );
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        refused.forward_pty(0, b"served");
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::PtyData(b"served".to_vec())
        );
        refused.close(Duration::from_secs(5)).await;
    }

    /// The runner report a frame carries, when it is a runner-report
    /// carrier (`RUNNER_REPORT_CARRIER_SEQ`).
    fn carried_report(frame: &TaskManagerMessage) -> Option<RunnerReport> {
        let TaskManagerMessage::SessionEventSeq(payload) = frame else {
            return None;
        };
        if payload.seq != ah_core::task_manager_wire::RUNNER_REPORT_CARRIER_SEQ {
            return None;
        }
        match payload.decode_event() {
            Ok(ah_rest_api_contract::SessionEvent::RunnerReport(event)) => {
                Some(RunnerReport::from_json(&event.report_json).expect("a valid carried report"))
            }
            _ => None,
        }
    }

    fn runner_report(
        kind: ah_domain_types::session_supervision::RunnerReportKind,
        runner_pid: u32,
        sent_at_ms: u64,
    ) -> RunnerReport {
        use ah_domain_types::session_supervision::{
            RUNNER_REPORT_SCHEMA, RunnerContainmentState, RunnerReportKind,
        };
        RunnerReport {
            schema: RUNNER_REPORT_SCHEMA,
            kind,
            session_id: "ses-reports".into(),
            execution_epoch: Some(7),
            runner_pid,
            host_boot_id: "boot".into(),
            sent_at_ms,
            containment: RunnerContainmentState::default(),
            end: (kind == RunnerReportKind::Ended).then(|| serde_json::json!({"class": "x"})),
        }
    }

    /// Agent Session Supervision §3.3, the runner's side: a report travels
    /// as a carrier frame numbered 0; the spool's report, left by an earlier
    /// runner of the session, goes first and the spool is emptied once it
    /// is written; an `ended` report is not displaced by a later heartbeat of
    /// its epoch; and the latest report is sent again after the task manager
    /// restarts, so a daemon that died before storing it does not lose it.
    ///
    /// The task manager is a bare IPC listener that reads frames, as in the
    /// link's other tests: what is under test is what the link sends; what the
    /// daemon does with it is `ah-server`'s
    /// `test_session_supervision_runner_report_is_stored_from_the_attested_runner`.
    #[tokio::test]
    async fn runner_reports_are_carried_kept_and_replayed() {
        use ah_domain_types::session_supervision::RunnerReportKind;
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let spool = RunnerReportSpool::new(
            RunnerReportSpool::path_for(dir.path(), "ses-reports"),
            64 * 1024,
        );
        let earlier = runner_report(RunnerReportKind::Heartbeat, 100, 1);
        spool.append(&earlier).expect("seed the spool");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn_reporting(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-reports".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
            Some(spool.clone()),
        );

        let (mut first, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        assert_eq!(
            carried_report(&next_frame(&mut first).await),
            Some(earlier),
            "the spooled report of an earlier runner goes first"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while spool.path().exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !spool.path().exists(),
            "the spool was not emptied once its report was written"
        );

        let heartbeat = runner_report(RunnerReportKind::Heartbeat, 200, 2);
        assert!(link.report_sender().report(heartbeat.clone()));
        assert_eq!(
            carried_report(&next_frame(&mut first).await),
            Some(heartbeat)
        );
        let ended = runner_report(RunnerReportKind::Ended, 200, 3);
        assert!(link.send_report(ended.clone()).await);
        assert_eq!(
            carried_report(&next_frame(&mut first).await),
            Some(ended.clone())
        );
        // A later heartbeat of the same epoch does not displace the end
        // record: nothing is sent for it, and the next frame is the output
        // forwarded after it.
        link.report(runner_report(RunnerReportKind::Heartbeat, 200, 4));
        link.forward_pty(0, b"after");
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::PtyData(b"after".to_vec()),
            "a heartbeat displaced the end record"
        );

        // The task manager restarts: the end record is sent again.
        drop(first);
        drop(listener);
        let _ = std::fs::remove_file(&socket);
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("rebind");
        let (mut second, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::PtyData(b"after".to_vec())
        );
        assert_eq!(
            carried_report(&next_frame(&mut second).await),
            Some(ended),
            "the end record was not sent again after the restart"
        );
        link.close(Duration::from_secs(5)).await;
        assert!(
            !spool.path().exists(),
            "the spool outlived the delivery of the last report"
        );
    }

    /// notif-routing's review of step A (2026-12-08, defect 2): the recorder
    /// answered for a delivered prompt with a frame that is dropped when the
    /// link's queue is full, and a submit starts the burst of output that
    /// fills it. The server then never learned the prompt was delivered and
    /// held every later delivery to the session behind it. A frame handed to
    /// [`RecorderControlLink::queue_frame`] waits for room instead, without
    /// making the caller wait, and arrives after everything queued before it.
    #[tokio::test]
    async fn a_queued_frame_survives_a_full_queue_and_keeps_its_order() {
        use ah_core::task_manager_wire::{PROMPT_ACK_DELIVERED, PromptDeliveryAckPayload};
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-acks".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        // Accepted, then not read for a while: the writer blocks and the
        // queue fills behind it, as under an agent's output burst.
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        let chunk = vec![b'x'; 16 * 1024];
        let mut offset = 0u64;
        for _ in 0..(QUEUE_FRAMES * 2) {
            link.forward_pty(offset, &chunk);
            offset += chunk.len() as u64;
            tokio::task::yield_now().await;
        }
        // Vacuity: the queue really is full, so a frame that may be dropped
        // would be.
        assert_eq!(link.commands.capacity(), 0, "the queue never filled");
        let ack = |id: &str| {
            TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                operation_id: id.as_bytes().to_vec(),
                accepted: PROMPT_ACK_DELIVERED,
                detail: Vec::new(),
            })
        };
        let started = std::time::Instant::now();
        link.queue_frame(ack("op-1"));
        link.queue_frame(ack("op-2"));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "queuing a frame made the recorder wait"
        );

        // The task manager reads again: both answers arrive, in order.
        let mut answered = Vec::new();
        while answered.len() < 2 {
            if let TaskManagerMessage::PromptDeliveryAck(payload) = next_frame(&mut stream).await {
                answered.push(String::from_utf8(payload.operation_id).expect("utf-8"));
            }
        }
        assert_eq!(answered, ["op-1", "op-2"]);
        link.close(Duration::from_secs(5)).await;
    }

    /// The answers queued just before the recorder closes its link reach the
    /// task manager before the link closes (the recorder abandons the prompts
    /// it still holds on its way out).
    #[tokio::test]
    async fn frames_queued_before_close_are_delivered_by_it() {
        use ah_core::task_manager_wire::{PROMPT_ACK_NOT_DELIVERED, PromptDeliveryAckPayload};
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-closing".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        link.queue_frame(TaskManagerMessage::PromptDeliveryAck(
            PromptDeliveryAckPayload {
                operation_id: b"op-held".to_vec(),
                accepted: PROMPT_ACK_NOT_DELIVERED,
                detail: b"the recorder ended".to_vec(),
            },
        ));
        let reader = tokio::spawn(async move {
            loop {
                match tokio::time::timeout(
                    Duration::from_secs(10),
                    TaskManagerMessage::read_from(&mut stream),
                )
                .await
                {
                    Ok(Ok(TaskManagerMessage::PromptDeliveryAck(payload))) => {
                        return Some(payload.operation_id);
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) | Err(_) => return None,
                }
            }
        });
        link.close(Duration::from_secs(5)).await;
        assert_eq!(
            reader.await.expect("reader").as_deref(),
            Some(&b"op-held"[..])
        );
    }

    /// AH-EXIT-HANG (`specs/CLI/session.md` SESSEND-AREQ1): a task manager
    /// that accepts the recorder and then stops reading wedges the link's
    /// writer, and the queue fills behind it. Queuing the child's exit status,
    /// which the recorder does on its exit path, must still return within
    /// [`RELIABLE_FRAME_QUEUE_WAIT`] instead of waiting for a reader that
    /// never comes. On the unbounded queue wait (`send_frame`, which the
    /// recorder used here before) this test fails by its own timeout.
    #[tokio::test]
    async fn queuing_the_exit_status_behind_a_task_manager_that_stopped_reading_is_bounded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-wedged".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        // Accepted, then never read again: the socket buffer fills, the
        // writer blocks in its write, and the queue fills behind it.
        let (_never_read, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        let chunk = vec![b'x'; 16 * 1024];
        let mut offset = 0u64;
        for _ in 0..(QUEUE_FRAMES * 2) {
            link.forward_pty(offset, &chunk);
            offset += chunk.len() as u64;
            tokio::task::yield_now().await;
        }
        let started = std::time::Instant::now();
        let queued = tokio::time::timeout(Duration::from_secs(30), link.send_exit_status(0)).await;
        let waited = started.elapsed();
        let queued = queued.unwrap_or_else(|_| {
            panic!("queuing the exit status waited {waited:?} behind a wedged task manager")
        });
        assert!(
            waited < RELIABLE_FRAME_QUEUE_WAIT + Duration::from_secs(3),
            "queuing the exit status waited {waited:?}"
        );
        // Vacuity: the queue really was full, so the bound is what ended the
        // wait, not room in the queue.
        assert!(
            !queued,
            "the exit status was queued: the queue never filled"
        );
        assert!(
            waited + Duration::from_millis(500) >= RELIABLE_FRAME_QUEUE_WAIT,
            "the exit status gave up after {waited:?}, before its bound"
        );
        // The link task is wedged in its write too; close gives up on it.
        link.close(Duration::from_millis(100)).await;
    }

    /// W1 host review of 68cdafdf8, item 2: a process inside the default
    /// sandbox bound a listener where the task manager's socket lives, and a
    /// recorder that connected sent it its capability and terminal output and
    /// obeyed its `InjectInput`. The squatter here is such a listener — in a
    /// new user and PID namespace, as every sandbox runs its workload — that
    /// accepts, answers "accepted" and asks for input. It must receive
    /// nothing, and the recorder must not act on what it sends.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_sandboxed_squatter_on_the_task_manager_socket_gets_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let mut reply = TaskManagerMessage::RecorderControlVerdict(RECORDER_CONTROL_ACCEPTED)
            .to_length_prefixed_bytes();
        reply.extend(
            TaskManagerMessage::InjectInput(b"squatted\n".to_vec()).to_length_prefixed_bytes(),
        );
        let mut squatter = ah_ipc::peer::nested_namespace_peer::listen(&socket, &reply)
            .expect("fork the sandboxed squatter");

        let (routes, mut inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-squatted".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        link.forward_pty(0, b"secret terminal output");

        // The squatter serves one connection, then exits.
        let received = tokio::time::timeout(
            Duration::from_secs(20),
            tokio::task::spawn_blocking(move || squatter.read_until_closed()),
        )
        .await
        .expect("the recorder must hang up on the squatter")
        .expect("join")
        .expect("read what the squatter received");
        assert!(
            received.is_empty(),
            "the recorder sent a sandboxed listener {} bytes: {:?}",
            received.len(),
            String::from_utf8_lossy(&received)
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            inject_rx.try_recv().is_err(),
            "the recorder must not obey a sandboxed listener"
        );
        link.close(Duration::from_secs(5)).await;
    }

    /// Every registration announces the PTY's size right after its floor: the
    /// size at spawn on the first, and on a reconnect the latest size, even
    /// one the recorder took while no task manager was listening. The task
    /// manager's screen model lays the output out on that grid.
    #[tokio::test]
    async fn every_registration_announces_the_pty_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();

        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-size".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: Some((120, 40)),
            },
            routes,
        );
        let (mut first, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::PtyResize((120, 40)),
            "the spawn size follows the first floor"
        );
        link.forward_frame(TaskManagerMessage::PtyResize((100, 30)));
        assert_eq!(
            next_frame(&mut first).await,
            TaskManagerMessage::PtyResize((100, 30))
        );

        drop(first);
        drop(listener);
        let _ = std::fs::remove_file(&socket);
        // Resized while disconnected: the frame itself is dropped, its size is not.
        link.forward_frame(TaskManagerMessage::PtyResize((90, 20)));
        tokio::time::sleep(Duration::from_millis(200)).await;

        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("rebind");
        let (mut second, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::BacklogFloor(0)
        );
        assert_eq!(
            next_frame(&mut second).await,
            TaskManagerMessage::PtyResize((90, 20)),
            "a reconnect announces the latest size"
        );
        link.close(Duration::from_secs(5)).await;
    }

    /// Output handed over with [`RecorderControlLink::send_pty`] is never
    /// dropped, however far the task manager falls behind: a burst far larger
    /// than the queue and the socket's buffers arrives whole, its end
    /// included, with no gap announced. (With `forward_pty`, which must not
    /// wait, the end of such a burst was lost, and a quiet agent left every
    /// follower on a stale screen until it wrote again.)
    #[tokio::test]
    async fn waited_output_arrives_whole_however_far_the_task_manager_falls_behind() {
        const CHUNK: usize = 1024;
        const CHUNKS: usize = 4 * QUEUE_FRAMES;
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, _prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = Arc::new(RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-burst".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        ));
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::BacklogFloor(0)
        );

        // The producer runs ahead while nothing reads the task manager side.
        let producer = {
            let link = Arc::clone(&link);
            tokio::spawn(async move {
                for index in 0..CHUNKS {
                    let chunk = vec![(index % 251) as u8; CHUNK];
                    link.send_pty((index * CHUNK) as u64, &chunk).await;
                }
            })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;

        let mut received = Vec::with_capacity(CHUNK * CHUNKS);
        while received.len() < CHUNK * CHUNKS {
            match next_frame(&mut stream).await {
                TaskManagerMessage::PtyData(bytes) => received.extend_from_slice(&bytes),
                other => panic!("no gap or other frame expected, got {other:?}"),
            }
        }
        producer.await.expect("producer");
        let expected: Vec<u8> = (0..CHUNKS)
            .flat_map(|index| std::iter::repeat_n((index % 251) as u8, CHUNK))
            .collect();
        assert!(
            received == expected,
            "every byte, in order, the last chunk included"
        );
    }
    /// The daemon's `PrepareUpgrade` reaches the runner's prepare route with
    /// its fields, and the runner's answer (`UpgradePrepared`) and fence
    /// (`RunnerReplacing`) reach the daemon over the same connection, reliably
    /// and in order.
    #[tokio::test]
    async fn prepare_upgrade_reaches_the_runner_and_its_answers_reach_the_daemon() {
        use ah_core::task_manager_wire::{
            PrepareUpgradePayload, RunnerReplacingPayload, UpgradePreparedPayload,
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("tm.sock");
        let (routes, _inject_rx, _signal_rx, _resize_rx, mut prepare_rx) = routes();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket).expect("bind");
        let link = RecorderControlLink::spawn(
            LinkConfig {
                socket: socket.clone(),
                session_id: "ses-prepare".into(),
                session_socket: None,
                capability: RecorderControlCapability::mint(),
                start_offset: 0,
                initial_size: None,
            },
            routes,
        );
        let (mut stream, _) = accept_registration(&mut listener, RECORDER_CONTROL_ACCEPTED).await;
        assert_eq!(
            next_frame(&mut stream).await,
            TaskManagerMessage::BacklogFloor(0)
        );

        let request = PrepareUpgradePayload::new("/new/claude", "/new/ah");
        TaskManagerMessage::PrepareUpgrade(request.clone())
            .write_to(&mut stream)
            .await
            .expect("send the request");
        let routed = tokio::time::timeout(Duration::from_secs(10), prepare_rx.recv())
            .await
            .expect("the request is routed in time")
            .expect("the route is open");
        assert_eq!(routed, request);

        let fence =
            TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(1, "1", "?"));
        let answer = TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced());
        link.send_frame(fence.clone()).await;
        link.send_frame(answer.clone()).await;
        assert_eq!(next_frame(&mut stream).await, fence);
        assert_eq!(next_frame(&mut stream).await, answer);
    }
}
