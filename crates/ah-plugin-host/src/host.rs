// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`PluginHost`]: one owner's set of supervised plugin children.
//!
//! # Topology
//!
//! The host is a library object embedded by its owner (the daemon, an Active
//! Proxy session) — never a separate process. Each `(plugin, isolation scope)`
//! child slot has its **own** supervisor task, request queue, admission
//! semaphore, in-flight semaphore, writer task (sole owner of the child's
//! stdin), reader task (sole owner of its stdout), stderr drain, inbound
//! channel, restart/circuit tracker and process-tree handle. The only thing
//! slots share is the immutable plan and the injected health sink, so a child
//! that stops reading, floods output, fills its queue, hangs or crashes can
//! only exhaust its own budget. There is no lock or queue that two children
//! (or two owners) contend on.
//!
//! # Request lifecycle
//!
//! [`PluginHost::request`] encodes and size-checks the call, takes one of the
//! child's `queue-capacity` permits (failing fast with
//! [`RequestError::QueueFull`]) and queues it. The queue holds only live
//! requests: one withdrawn by its caller is removed — payload and all — at
//! once, so a child's queue never holds more than `queue-capacity` requests
//! or their bytes, whatever its owner abandons. The child's writer takes an
//! in-flight permit (the handshake-negotiated concurrency), assigns a
//! generation-scoped id and writes the line. The reader correlates the response
//! through that generation's [`PendingTable`](crate::PendingTable). The caller
//! waits for the response, its deadline (default/maximum
//! `request-deadline-ms`, queueing and restart time included) or its
//! cancellation token; a request still queued when its child stops or its
//! circuit opens fails at once.
//!
//! # Abandoned requests
//!
//! A request whose caller gives up (deadline, cancellation token, or a dropped
//! request future) is *abandoned*:
//!
//! * if it was never written, it never will be, and it holds nothing: its
//!   queue slot and its encoded payload are released at once;
//! * if it was written, it becomes an **orphan** of its generation: its
//!   pending-table entry stays under its own id with the reply detached (so a
//!   late answer is matched to that id and discarded — it can never complete
//!   another request, and ids from an earlier generation are rejected), the
//!   adapter's cancel notification is sent, and the orphan **keeps its
//!   in-flight permit** until the child answers it: the child never has more
//!   requests outstanding than the concurrency it declared;
//! * an orphan must be answered (a result or an error) within
//!   `abandon-grace-ms`. A child still sitting on one when that grace ends is
//!   killed ([`FaultKind::AbandonedUnanswered`]) and restarted through the
//!   ordinary crash accounting (backoff, crash window, circuit, health). So a
//!   child that ignores a request, or drops a cancelled one without answering,
//!   cannot hold a slot — let alone its only slot — for longer than the
//!   request's deadline plus the grace.
//!
//! **Deadline misses** (`deadline-misses-before-kill` consecutive ones kill
//! the child as [`FaultKind::Unresponsive`]; an on-time answer resets the
//! count) are charged to the child when a written request expires unanswered,
//! and when a *queued* request expires because of the child: while the writer
//! is blocked on the child's full stdin, or while every in-flight slot is held
//! by an orphan. Owner cancellation is never a miss, and nothing is charged
//! once a generation is ending (stopped, faulted or exited: it is torn down
//! anyway). A hung child therefore reaches its kill — and, through repeated
//! kills, its open circuit — without any further request having to reach it.
//! A queued request that expires behind a slow child that still answers every
//! written request on time is *not* the child's miss: the owner's deadline was
//! shorter than the queue ahead of it, so such expiries never kill the child or
//! open its circuit.
//!
//! When a generation ends, its outstanding requests fail with
//! [`RequestError::ChildFailed`]; queued-but-unwritten requests wait for the
//! next generation within their own deadlines.
//!
//! # Lock discipline
//!
//! Locks are only ever taken in this order: a request cell → a generation's
//! outstanding table; the control-queue receiver → the slot state mutex → the
//! status `watch` (its write lock, inside `send_replace`). No `watch` read guard is held across any other
//! acquisition or `.await` (statuses are copied out first), no std mutex guard
//! lives across an `.await` (the guards are `!Send`, so spawned tasks cannot),
//! and the health sink is never called with a lock held.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::adapter::{HandshakeRejection, OutboundCall, RuntimeAdapter};
use crate::codec::{
    EncodedTail, Inbound, LineFramer, REQUEST_ENVELOPE_OVERHEAD, RemoteError, ViolationKind,
    decode_line, response_line,
};
use crate::correlation::{PendingTable, RequestId};
use crate::health::{
    ExitReport, ExitStatusInfo, FaultKind, HealthEvent, HealthEventKind, HealthGeneration,
    HealthSubject, HealthTransition, PluginHealthSink, Telemetry,
};
use crate::identity::{ChildKey, OwnerInstance, ProtocolVersion};
use crate::plan::{ChildPlan, HostPlan};
use crate::policy::Knob;
use crate::process::{self, HostOptions, LaunchError, TreeContainment};
use crate::stderr::{StderrRing, StderrTail};
use crate::supervision::{
    CircuitState, CrashLoopTracker, ExitDecision, PersistentReason, jitter_seed, jitter_step,
};

/// How long a terminated tree may take to confirm retirement before the host
/// logs and moves on (the kill request itself is immediate).
const RETIRE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the reader may drain what a dead child already wrote.
const READER_DRAIN: Duration = Duration::from_secs(1);
/// How long to wait for a root exit status after stdout closes.
const EXIT_AFTER_EOF: Duration = Duration::from_millis(500);
/// Stdout/stderr read chunk.
const READ_CHUNK: usize = 64 * 1024;

/// Errors starting a host.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    /// The plan was validated against a different runtime protocol range.
    #[error("plan was built for runtime protocols {plan}, adapter supports {adapter}")]
    RuntimeMismatch {
        /// The plan's range.
        plan: crate::identity::ProtocolRange,
        /// The adapter's range.
        adapter: crate::identity::ProtocolRange,
    },
}

/// Why a request failed. Remote errors carry the child's message; every other
/// variant is payload-free.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RequestError {
    /// No child with this key exists in the plan.
    #[error("no such child")]
    UnknownChild,
    /// Params were present but not a JSON object or array.
    #[error("params must be a JSON object or array")]
    InvalidParams,
    /// The encoded request exceeds `max-line-bytes`.
    #[error("request of {bytes} bytes exceeds the {limit}-byte line limit")]
    Oversized {
        /// Encoded size.
        bytes: usize,
        /// The limit.
        limit: usize,
    },
    /// The child's `queue-capacity` is exhausted (fail-fast backpressure).
    #[error("child queue is full")]
    QueueFull,
    /// The child's circuit is open or the child is halted.
    #[error("child circuit is open ({reason:?})")]
    CircuitOpen {
        /// Why.
        reason: PersistentReason,
    },
    /// The child (or host) is stopping or stopped.
    #[error("child is shutting down")]
    ShuttingDown,
    /// The deadline elapsed. `written` tells whether the child received it.
    #[error("deadline exceeded (written to child: {written})")]
    DeadlineExceeded {
        /// Whether the request had been written to the child.
        written: bool,
    },
    /// The caller's cancellation token fired.
    #[error("request cancelled")]
    Cancelled,
    /// The generation that received the request ended before answering.
    #[error("child generation {generation} ended ({fault})")]
    ChildFailed {
        /// The generation the request was written to.
        generation: u64,
        /// Why it ended.
        fault: FaultKind,
    },
    /// The request was dropped before delivery (its generation ended between
    /// dequeue and write, or the host was dropped).
    #[error("request interrupted before delivery")]
    Interrupted,
    /// The child answered with a JSON-RPC error.
    #[error("child returned error {}: {}", .0.code, .0.message)]
    Remote(RemoteError),
}

/// Why an owner-initiated notification or response could not be queued.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// No child with this key exists in the plan.
    #[error("no such child")]
    UnknownChild,
    /// Params were present but not a JSON object or array.
    #[error("params must be a JSON object or array")]
    InvalidParams,
    /// The encoded message exceeds `max-line-bytes`.
    #[error("message exceeds the line limit")]
    Oversized,
    /// The child's control queue is full.
    #[error("child control queue is full")]
    QueueFull,
    /// The addressed generation is no longer current.
    #[error("generation {0} is no longer current")]
    StaleGeneration(u64),
    /// The child is stopped.
    #[error("child is stopped")]
    Stopped,
}

/// Per-request options.
#[derive(Debug, Clone, Default)]
pub struct RequestOptions {
    /// Deadline from submission; clamped to the child's `request-deadline-ms`
    /// (which is also the default).
    pub deadline: Option<Duration>,
    /// Owner cancellation for this request.
    pub cancel: Option<CancellationToken>,
}

/// A child-originated message delivered to the owner.
#[derive(Debug, Clone, PartialEq)]
pub struct InboundMessage {
    /// The generation that sent it.
    pub generation: u64,
    /// What it is.
    pub kind: InboundKind,
}

/// A child notification or request.
#[derive(Debug, Clone, PartialEq)]
pub enum InboundKind {
    /// A notification.
    Notification {
        /// Method.
        method: String,
        /// Params.
        params: Option<Value>,
        /// Other top-level members, verbatim.
        extra: Map<String, Value>,
    },
    /// A request the owner should answer with [`PluginHost::respond`].
    Request {
        /// The child's id.
        id: Value,
        /// Method.
        method: String,
        /// Params.
        params: Option<Value>,
        /// Other top-level members, verbatim.
        extra: Map<String, Value>,
    },
}

/// Lifecycle phase of a child slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildPhase {
    /// Verifying, spawning or handshaking (requests queue).
    Starting,
    /// Handshake accepted; serving requests.
    Ready,
    /// The generation is over and its process tree is being torn down
    /// (graceful shutdown request, kill, retirement); requests queue for the
    /// next generation unless the child is being stopped.
    Terminating,
    /// Waiting to restart after a transient crash (requests queue).
    Backoff,
    /// Circuit open; waiting for a half-open probe (requests fail fast).
    Open,
    /// Halted until [`PluginHost::reset_circuit`] (requests fail fast).
    Halted,
    /// Stopped by the owner.
    Stopped,
}

/// A snapshot of a child slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildStatus {
    /// Phase.
    pub phase: ChildPhase,
    /// Current (or last) process generation; 0 before the first spawn.
    pub generation: u64,
    /// Root PID of the current generation (diagnostic only).
    pub pid: Option<u32>,
    /// How the current generation's process tree is contained.
    pub containment: Option<TreeContainment>,
    /// Circuit state.
    pub circuit: CircuitState,
    /// Asserted persistent condition.
    pub persistent: Option<PersistentReason>,
    /// Current crash episode.
    pub crash_episode: u64,
    /// Negotiated protocol of the ready generation.
    pub protocol: Option<ProtocolVersion>,
    /// Negotiated in-flight limit of the ready generation.
    pub max_in_flight: Option<u32>,
}

/// The reply channel of an owner request.
type Reply = oneshot::Sender<Result<Value, RequestError>>;

/// A child's request queue. It holds only live requests (queued, not yet
/// written, not abandoned): a request withdrawn by its caller is removed — and
/// its payload dropped — at once, so the queue never holds more than the
/// child's `queue-capacity` requests (each holds a capacity permit) or their
/// encoded bytes, even while no writer runs to dequeue.
struct RequestQueue {
    entries: Mutex<std::collections::VecDeque<Arc<RequestCell>>>,
    ready: tokio::sync::Notify,
}

impl RequestQueue {
    fn new() -> Self {
        Self {
            entries: Mutex::new(std::collections::VecDeque::new()),
            ready: tokio::sync::Notify::new(),
        }
    }

    fn entries(&self) -> MutexGuard<'_, std::collections::VecDeque<Arc<RequestCell>>> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn push(&self, cell: Arc<RequestCell>) {
        self.entries().push_back(cell);
        self.ready.notify_one();
    }

    /// Remove `cell` (withdrawn by its caller), if it is still queued.
    fn remove(&self, cell: &RequestCell) {
        self.entries().retain(|queued| !std::ptr::eq(Arc::as_ptr(queued), cell));
    }

    /// Wait for the next queued request. Cancel-safe: the queue is checked
    /// before every wait, so a dropped wait loses nothing.
    async fn next(&self) -> Arc<RequestCell> {
        loop {
            let notified = self.ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(cell) = self.entries().pop_front() {
                return cell;
            }
            notified.await;
        }
    }

    /// Take every queued request.
    fn drain(&self) -> Vec<Arc<RequestCell>> {
        self.entries().drain(..).collect()
    }

    /// Queued requests and their encoded bytes (diagnostics and tests).
    fn retained(&self) -> (usize, usize) {
        let entries = self.entries();
        let bytes = entries.iter().map(|cell| cell.lock().payload_len()).sum();
        (entries.len(), bytes)
    }
}

/// An owner→child line that bypasses the request queue (cancel notifications,
/// owner notifications, responses to child requests, shutdown requests).
struct Control {
    /// `Some(g)`: only deliver to generation `g`; `None`: any generation.
    generation: Option<u64>,
    line: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellState {
    Queued,
    Written(RequestId),
    Abandoned,
}

/// Shared between a waiting caller and the writer, so neither can lose a
/// request: a queued request abandoned by its caller is never written. Until
/// it is written the cell also owns the request's queue-capacity slot, its
/// encoded payload and its reply channel, so a request abandoned or withdrawn
/// while queued releases all of them at once — even while no writer runs to
/// dequeue it.
struct RequestCell(Mutex<CellInner>);

struct CellInner {
    state: CellState,
    capacity: Option<OwnedSemaphorePermit>,
    /// The encoded request and its reply channel, while queued.
    pending: Option<(EncodedTail, Reply)>,
}

impl CellInner {
    /// Release everything a queued request holds.
    fn release(&mut self) -> Option<(EncodedTail, Reply)> {
        self.state = CellState::Abandoned;
        self.capacity = None;
        self.pending.take()
    }

    fn payload_len(&self) -> usize {
        self.pending.as_ref().map_or(0, |(tail, _)| tail.len())
    }
}

impl RequestCell {
    fn new(capacity: OwnedSemaphorePermit, tail: EncodedTail, reply: Reply) -> Self {
        Self(Mutex::new(CellInner {
            state: CellState::Queued,
            capacity: Some(capacity),
            pending: Some((tail, reply)),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, CellInner> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Issue an id (under the cell lock) unless the caller abandoned it; the
    /// queue-capacity slot and the reply move to the pending entry `issue`
    /// creates. Returns the id and the payload to write.
    fn begin_write(
        &self,
        issue: impl FnOnce(Option<OwnedSemaphorePermit>, Reply) -> RequestId,
    ) -> Option<(RequestId, EncodedTail)> {
        let mut inner = self.lock();
        if inner.state != CellState::Queued {
            return None;
        }
        let (tail, reply) = inner.pending.take()?;
        let id = issue(inner.capacity.take(), reply);
        inner.state = CellState::Written(id);
        Some((id, tail))
    }

    fn abandon(&self) -> CellState {
        let mut inner = self.lock();
        let prior = inner.state;
        let released = inner.release();
        drop(inner);
        drop(released);
        prior
    }

    /// Withdraw a request that is still queued; a written one is left alone.
    fn withdraw_if_queued(&self) -> bool {
        let mut inner = self.lock();
        if inner.state != CellState::Queued {
            return false;
        }
        let released = inner.release();
        drop(inner);
        drop(released);
        true
    }

    /// Fail a request that is still queued with `error`.
    fn fail_if_queued(&self, error: RequestError) {
        let mut inner = self.lock();
        if inner.state != CellState::Queued {
            return;
        }
        let released = inner.release();
        drop(inner);
        if let Some((_, reply)) = released {
            let _ = reply.send(Err(error));
        }
    }
}

struct PendingEntry {
    reply: Option<oneshot::Sender<Result<Value, RequestError>>>,
    /// Set for owner requests (not the handshake or the shutdown request).
    owner_request: bool,
    _capacity: Option<OwnedSemaphorePermit>,
    _in_flight: Option<OwnedSemaphorePermit>,
}

impl PendingEntry {
    fn internal(reply: Option<oneshot::Sender<Result<Value, RequestError>>>) -> Self {
        Self {
            reply,
            owner_request: false,
            _capacity: None,
            _in_flight: None,
        }
    }

    fn complete(self, outcome: Result<Value, RequestError>) {
        if let Some(reply) = self.reply {
            let _ = reply.send(outcome);
        }
    }
}

/// One generation's correlation state: the pending table plus the orphans
/// (abandoned, written, unanswered requests) and when each one's grace ends.
struct Outstanding {
    table: PendingTable<PendingEntry>,
    orphans: BTreeMap<u64, tokio::time::Instant>,
}

impl Outstanding {
    /// Mark a still-pending request as an orphan whose answer is due by
    /// `due`. Returns `false` if it was already answered.
    fn orphan(&mut self, id: RequestId, due: tokio::time::Instant) -> bool {
        if self.table.get_mut(id).is_none() {
            return false;
        }
        self.orphans.entry(id.sequence()).or_insert(due);
        true
    }

    /// Correlate a response; reports whether it answered an orphan.
    fn resolve(&mut self, wire_id: &Value) -> Result<(PendingEntry, bool), ViolationKind> {
        let (id, entry) = self.table.resolve(wire_id)?;
        let orphan = self.orphans.remove(&id.sequence()).is_some();
        Ok((entry, orphan))
    }

    fn next_due(&self) -> Option<tokio::time::Instant> {
        self.orphans.values().min().copied()
    }
}

/// One process generation's I/O state.
struct GenerationIo {
    generation: u64,
    outstanding: Mutex<Outstanding>,
    tree: Arc<process::ProcessTree>,
    fault: mpsc::UnboundedSender<FaultKind>,
    deadline_misses: AtomicU32,
    /// Set while the writer is inside a stdin write: a deadline that expires
    /// while the child is not draining its stdin is the child's miss even if
    /// the request itself was never written. Cleared by [`Writing`] even when
    /// the writer is aborted mid-write.
    writing: AtomicBool,
    /// Set once the generation's end is decided (stop, fault, exit): no
    /// deadline miss is charged from then on.
    ending: AtomicBool,
    /// The negotiated in-flight limit (0 until the handshake completed).
    max_in_flight: AtomicU32,
    /// Wakes the serving loop when a new orphan's grace starts.
    orphaned: tokio::sync::Notify,
    /// Cancelled when the generation is torn down (or the host is dropped),
    /// ending its writer, reader and stderr tasks. Deliberately *not* tied to
    /// the owner's cancellation: the writer owns the child's stdin, and a
    /// child exits at stdin EOF — which, before the tree is killed, would
    /// orphan descendants that left its process group. The tree is always
    /// killed first.
    ended: CancellationToken,
}

impl GenerationIo {
    fn outstanding(&self) -> MutexGuard<'_, Outstanding> {
        self.outstanding.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether every in-flight slot is held by an orphan: the child sits on
    /// requests it already failed to answer, so nothing else can reach it.
    fn saturated_by_orphans(&self) -> bool {
        let limit = self.max_in_flight.load(Ordering::Acquire);
        limit > 0 && self.outstanding().orphans.len() >= limit as usize
    }

    /// Whether a queued request that expired now expired because of the
    /// child: it is not draining its stdin, or orphans hold every slot — and
    /// the generation is not already ending.
    fn starves_queue(&self) -> bool {
        !self.ending.load(Ordering::Acquire)
            && (self.writing.load(Ordering::Acquire) || self.saturated_by_orphans())
    }
}

/// Marks a stdin write in progress for as long as it lives, so an aborted
/// write (the writer task cancelled mid-write) cannot leave the mark behind.
struct Writing<'a>(&'a AtomicBool);

impl<'a> Writing<'a> {
    fn begin(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Write one line to the child's stdin under the [`Writing`] mark.
async fn write_marked(
    stdin: &mut (impl tokio::io::AsyncWrite + Unpin),
    writing: &AtomicBool,
    line: &[u8],
) -> bool {
    let _writing = Writing::begin(writing);
    stdin.write_all(line).await.is_ok() && stdin.flush().await.is_ok()
}

struct SlotState {
    phase: ChildPhase,
    generation: u64,
    tracker: CrashLoopTracker,
    current: Option<Arc<GenerationIo>>,
    pid: Option<u32>,
    containment: Option<TreeContainment>,
    protocol: Option<ProtocolVersion>,
    max_in_flight: Option<u32>,
}

/// One `(plugin, isolation scope)` child slot. Owns everything the child uses.
struct Slot<R: RuntimeAdapter> {
    plan: Arc<ChildPlan>,
    options: HostOptions,
    subject: HealthSubject,
    adapter: Arc<R>,
    sink: Arc<dyn PluginHealthSink>,
    capacity: Arc<Semaphore>,
    queue: RequestQueue,
    /// Held by the generation's writer for its whole life, so a writer that
    /// is still being cancelled never dequeues alongside its successor.
    queue_consumer: tokio::sync::Mutex<()>,
    control_tx: mpsc::Sender<Control>,
    control_rx: tokio::sync::Mutex<mpsc::Receiver<Control>>,
    inbound_tx: mpsc::Sender<InboundMessage>,
    inbound_rx: Mutex<Option<mpsc::Receiver<InboundMessage>>>,
    inbound_taken: AtomicBool,
    inbound_discarded: AtomicU64,
    stderr: Mutex<StderrRing>,
    state: Mutex<SlotState>,
    status: watch::Sender<ChildStatus>,
    /// Stops the current supervisor; replaced by `start_child`.
    stop: Mutex<CancellationToken>,
    /// Whether the pending stop should first attempt a graceful shutdown.
    graceful: AtomicBool,
    /// Wakes a supervisor waiting on an open/halted circuit after a reset.
    wake: tokio::sync::Notify,
    supervisor: Mutex<Option<JoinHandle<()>>>,
    jitter: Mutex<u64>,
}

/// The fields of a status snapshot that admission decisions read, copied out
/// of the `watch` so its read guard is released at once.
#[derive(Clone, Copy)]
struct Admission {
    phase: ChildPhase,
    persistent: Option<PersistentReason>,
}

impl Admission {
    fn of(status: &ChildStatus) -> Self {
        Self {
            phase: status.phase,
            persistent: status.persistent,
        }
    }

    /// The error a request gets in this state, if it may not wait.
    fn refusal(self) -> Option<RequestError> {
        match self.phase {
            ChildPhase::Stopped => Some(RequestError::ShuttingDown),
            ChildPhase::Open | ChildPhase::Halted => Some(RequestError::CircuitOpen {
                reason: self.persistent.unwrap_or(PersistentReason::CrashThreshold),
            }),
            _ => None,
        }
    }
}

impl<R: RuntimeAdapter> Slot<R> {
    fn state(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn stop_token(&self) -> CancellationToken {
        self.stop.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The published phase (the `watch` guard is released before returning).
    fn phase(&self) -> ChildPhase {
        self.status.borrow().phase
    }

    fn current(&self) -> Option<Arc<GenerationIo>> {
        self.state().current.clone()
    }

    /// Publish a status snapshot (caller holds the state lock).
    fn publish(&self, state: &SlotState) {
        let tracker = &state.tracker;
        self.status.send_replace(ChildStatus {
            phase: state.phase,
            generation: state.generation,
            pid: state.pid,
            containment: state.containment,
            circuit: tracker.circuit(),
            persistent: tracker.persistent(),
            crash_episode: tracker.episode(),
            protocol: state.protocol,
            max_in_flight: state.max_in_flight,
        });
    }

    fn set_phase(&self, phase: ChildPhase) {
        let mut state = self.state();
        state.phase = phase;
        self.publish(&state);
    }

    /// Emit an event. Never called with the state lock held (a sink may call
    /// back into the host).
    fn emit(&self, kind: HealthEventKind) {
        let (episode, generation) = {
            let state = self.state();
            (state.tracker.episode(), state.generation)
        };
        self.sink.record(HealthEvent {
            subject: self.subject.clone(),
            generation: HealthGeneration {
                plan_revision: self.plan.revision(),
                crash_episode: episode,
                process_generation: generation,
            },
            at: SystemTime::now(),
            kind,
        });
    }

    fn telemetry(&self, telemetry: Telemetry) {
        self.emit(HealthEventKind::Telemetry(telemetry));
    }

    fn transition(&self, transition: HealthTransition) {
        self.emit(HealthEventKind::Transition(transition));
    }

    fn jitter_sample(&self) -> u16 {
        let mut state = self.jitter.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (next, draw) = jitter_step(*state);
        *state = next;
        draw
    }

    fn stderr_ring(&self) -> MutexGuard<'_, StderrRing> {
        self.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Abandon a request (see the module docs): a queued one is skipped by
    /// the writer (and is the child's deadline miss if the child starved it);
    /// a written one becomes an orphan that gets the adapter's cancel
    /// notification, keeps its in-flight slot and must be answered within
    /// `abandon-grace-ms` (a deadline also counts as a miss).
    fn abandon(&self, cell: &RequestCell, deadline: bool) -> CellState {
        let prior = cell.abandon();
        self.queue.remove(cell);
        match prior {
            CellState::Queued if deadline => {
                if let Some(io) = self.current() {
                    if io.starves_queue() {
                        self.note_deadline_miss(&io);
                    }
                }
            }
            CellState::Written(id) => {
                let io = self.current().filter(|io| io.generation == id.generation());
                // An ended generation already failed (and forgot) the request.
                if let Some(io) = io {
                    let due = tokio::time::Instant::now()
                        + self.plan.policy().millis(Knob::AbandonGraceMs);
                    // `false`: the answer raced the abandonment and won.
                    let orphaned = io.outstanding().orphan(id, due);
                    if orphaned {
                        io.orphaned.notify_one();
                        if let Some(call) = self.adapter.cancel_notification(&self.plan, id) {
                            let line = EncodedTail::new(&call.method, call.params.as_ref())
                                .notification_line();
                            // Best effort: a full control queue means the child is
                            // not reading; the grace and miss accounting cover it.
                            let _ = self.control_tx.try_send(Control {
                                generation: Some(id.generation()),
                                line,
                            });
                        }
                        if deadline {
                            self.note_deadline_miss(&io);
                        }
                    }
                }
            }
            CellState::Queued | CellState::Abandoned => {}
        }
        prior
    }

    fn note_deadline_miss(&self, io: &GenerationIo) {
        if io.ending.load(Ordering::Acquire) {
            // The generation is being torn down: nothing left to charge.
            return;
        }
        let consecutive = io.deadline_misses.fetch_add(1, Ordering::AcqRel) + 1;
        self.telemetry(Telemetry::DeadlineMissed { consecutive });
        if consecutive >= self.plan.policy().count(Knob::DeadlineMissesBeforeKill) {
            let _ = io.fault.send(FaultKind::Unresponsive);
        }
    }

    /// Fail every queued (unwritten) request with `error`. Waits until no
    /// writer (in particular one still being cancelled) can dequeue.
    async fn fail_queued(&self, error: RequestError) {
        let _consumer = self.queue_consumer.lock().await;
        for cell in self.queue.drain() {
            cell.fail_if_queued(error.clone());
        }
    }

    fn deliver_inbound(&self, io: &GenerationIo, kind: InboundKind) -> Result<(), FaultKind> {
        if !self.inbound_taken.load(Ordering::Acquire) {
            // Nobody subscribed: discard (counted), never block the child.
            self.inbound_discarded.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        match self.inbound_tx.try_send(InboundMessage {
            generation: io.generation,
            kind,
        }) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(FaultKind::InboundOverflow),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.inbound_discarded.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        }
    }
}

/// How a generation ended.
enum GenerationEnd {
    /// Intentional stop (owner stop, shutdown, cancellation, drop).
    Stopped,
    /// Crash of any kind.
    Crashed {
        fault: FaultKind,
        exit: Option<ExitStatusInfo>,
    },
    /// The executable failed its digest check (nothing was spawned).
    IntegrityFailure,
    /// The owner cannot contain the child at all (nothing was spawned).
    ContainmentUnavailable,
}

struct HostShared<R: RuntimeAdapter> {
    plan: HostPlan,
    slots: BTreeMap<ChildKey, Arc<Slot<R>>>,
    cancel: CancellationToken,
}

impl<R: RuntimeAdapter> Drop for HostShared<R> {
    fn drop(&mut self) {
        // Owner drop: synchronously kill every live process tree (without
        // relying on the async runtime to still be running) *before* anything
        // closes a child's stdio, then stop every supervisor and its tasks. A
        // tree that could not be proven dead is reported, never assumed dead.
        let live: Vec<(&Arc<Slot<R>>, Arc<GenerationIo>)> = self
            .slots
            .values()
            .filter_map(|slot| slot.current().map(|io| (slot, io)))
            .collect();
        for (slot, io) in &live {
            if !io.tree.kill() {
                tracing::warn!(component = "ah-plugin-host", child = %slot.plan.key(), "plugin process tree not confirmed dead when the host was dropped");
                slot.telemetry(Telemetry::KillUnconfirmed);
            }
        }
        self.cancel.cancel();
        for (_, io) in &live {
            io.ended.cancel();
        }
        for slot in self.slots.values() {
            if let Some(task) =
                slot.supervisor.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
            {
                task.abort();
            }
        }
    }
}

/// One owner's embedded plugin host. See the [module docs](self).
///
/// Dropping the host stops every child and kills every process tree.
pub struct PluginHost<R: RuntimeAdapter> {
    shared: Arc<HostShared<R>>,
}

impl<R: RuntimeAdapter> std::fmt::Debug for PluginHost<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("owner", self.shared.plan.owner())
            .field("plan", &self.shared.plan.digest())
            .field("children", &self.shared.slots.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl<R: RuntimeAdapter> PluginHost<R> {
    /// Start (prewarm) every child of `plan` with the default
    /// [`HostOptions`]. Must be called inside a Tokio runtime. `adapter` must
    /// support exactly the protocol range the plan was built for. Every event
    /// is reported to `sink`.
    pub fn start(
        plan: HostPlan,
        adapter: R,
        sink: Arc<dyn PluginHealthSink>,
    ) -> Result<Self, HostError> {
        Self::start_with_options(plan, adapter, sink, HostOptions::default())
    }

    /// [`Self::start`] with owner-local launch options.
    pub fn start_with_options(
        plan: HostPlan,
        adapter: R,
        sink: Arc<dyn PluginHealthSink>,
        options: HostOptions,
    ) -> Result<Self, HostError> {
        if plan.runtime_protocols() != adapter.supported_protocols() {
            return Err(HostError::RuntimeMismatch {
                plan: plan.runtime_protocols(),
                adapter: adapter.supported_protocols(),
            });
        }
        let adapter = Arc::new(adapter);
        let cancel = CancellationToken::new();
        let seed_base = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64);
        let mut slots = BTreeMap::new();
        for (index, child) in plan.child_arcs().enumerate() {
            let slot = new_slot(
                child.clone(),
                options.clone(),
                plan.owner(),
                adapter.clone(),
                sink.clone(),
                &cancel,
                jitter_seed(seed_base, index),
            );
            slots.insert(child.key().clone(), slot);
        }
        let shared = Arc::new(HostShared {
            plan,
            slots,
            cancel,
        });
        for slot in shared.slots.values() {
            spawn_supervisor(slot, None);
        }
        Ok(Self { shared })
    }

    /// The plan this host runs.
    pub fn plan(&self) -> &HostPlan {
        &self.shared.plan
    }

    /// The owner identity.
    pub fn owner(&self) -> &OwnerInstance {
        self.shared.plan.owner()
    }

    /// Every child key, ordered.
    pub fn children(&self) -> impl Iterator<Item = &ChildKey> {
        self.shared.slots.keys()
    }

    fn slot(&self, key: &ChildKey) -> Option<&Arc<Slot<R>>> {
        self.shared.slots.get(key)
    }

    /// A status snapshot of one child.
    pub fn status(&self, key: &ChildKey) -> Option<ChildStatus> {
        self.slot(key).map(|slot| slot.status.borrow().clone())
    }

    /// Watch a child's status changes.
    pub fn watch_status(&self, key: &ChildKey) -> Option<watch::Receiver<ChildStatus>> {
        self.slot(key).map(|slot| slot.status.subscribe())
    }

    /// Wait until the child is ready (or `timeout` elapses / it stops).
    /// Returns the ready generation.
    pub async fn wait_ready(&self, key: &ChildKey, timeout: Duration) -> Option<u64> {
        let mut status = self.watch_status(key)?;
        let ready = tokio::time::timeout(timeout, async {
            // Copy the result out so the watch guard is not held.
            status
                .wait_for(|status| matches!(status.phase, ChildPhase::Ready | ChildPhase::Stopped))
                .await
                .map(|status| (status.phase, status.generation))
        })
        .await
        .ok()?
        .ok()?;
        (ready.0 == ChildPhase::Ready).then_some(ready.1)
    }

    /// The bounded stderr tail of a child (all generations), for owner-side
    /// bounded-log inspection. Never included in health events.
    pub fn stderr_tail(&self, key: &ChildKey) -> Option<StderrTail> {
        self.slot(key).map(|slot| slot.stderr_ring().tail())
    }

    /// Requests currently holding one of the child's `queue-capacity` slots:
    /// queued, in flight, or abandoned but still unanswered (diagnostics and
    /// backpressure metrics).
    pub fn queue_depth(&self, key: &ChildKey) -> Option<usize> {
        self.slot(key).map(|slot| {
            slot.plan
                .policy()
                .size(Knob::QueueCapacity)
                .saturating_sub(slot.capacity.available_permits())
        })
    }

    /// Requests waiting in the child's queue (not yet written) and their
    /// encoded bytes. Bounded by `queue-capacity` requests of at most
    /// `max-line-bytes` each: a request its owner abandons leaves the queue,
    /// with its payload, at once.
    pub fn queued(&self, key: &ChildKey) -> Option<(usize, usize)> {
        self.slot(key).map(|slot| slot.queue.retained())
    }

    /// Inbound messages discarded because nobody subscribed (or the
    /// subscriber dropped its receiver).
    pub fn inbound_discarded(&self, key: &ChildKey) -> Option<u64> {
        self.slot(key).map(|slot| slot.inbound_discarded.load(Ordering::Relaxed))
    }

    /// Subscribe to a child's notifications and requests. Only one
    /// subscriber exists per child; returns `None` if already taken. Once
    /// subscribed, an owner that stops draining lets the child exceed
    /// `inbound-queue-capacity`, which faults that child only.
    pub fn take_inbound(&self, key: &ChildKey) -> Option<mpsc::Receiver<InboundMessage>> {
        let slot = self.slot(key)?;
        let receiver = slot
            .inbound_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        slot.inbound_taken.store(true, Ordering::Release);
        Some(receiver)
    }

    /// Send a request and wait for its response.
    pub async fn request(
        &self,
        key: &ChildKey,
        call: OutboundCall,
        options: RequestOptions,
    ) -> Result<Value, RequestError> {
        let slot = self.slot(key).ok_or(RequestError::UnknownChild)?;
        if call
            .params
            .as_ref()
            .is_some_and(|params| !(params.is_object() || params.is_array()))
        {
            return Err(RequestError::InvalidParams);
        }
        let policy = slot.plan.policy();
        let limit = policy.size(Knob::MaxLineBytes);
        let tail = EncodedTail::new(&call.method, call.params.as_ref());
        let bytes = tail.len() + REQUEST_ENVELOPE_OVERHEAD;
        if bytes > limit {
            return Err(RequestError::Oversized { bytes, limit });
        }
        let ceiling = policy.millis(Knob::RequestDeadlineMs);
        let deadline = options.deadline.map_or(ceiling, |deadline| deadline.min(ceiling));
        let started = tokio::time::Instant::now();
        // Subscribe before the admission check so no later change is missed;
        // copy the snapshot out so the watch's read guard is released at once.
        let mut status = slot.status.subscribe();
        let admission = Admission::of(&status.borrow_and_update());
        if let Some(refusal) = admission.refusal() {
            return Err(refusal);
        }
        let capacity =
            slot.capacity.clone().try_acquire_owned().map_err(|_| RequestError::QueueFull)?;
        let (reply, mut response) = oneshot::channel();
        let cell = Arc::new(RequestCell::new(capacity, tail, reply));
        slot.queue.push(cell.clone());
        let mut guard = AbandonGuard {
            slot: slot.as_ref(),
            cell: &cell,
            armed: true,
        };
        let cancel = options.cancel.unwrap_or_default();
        enum Waited {
            Reply(Result<Result<Value, RequestError>, oneshot::error::RecvError>),
            Deadline,
            Cancelled,
            Refused(RequestError),
        }
        let sleep = tokio::time::sleep_until(started + deadline);
        tokio::pin!(sleep);
        let waited = loop {
            tokio::select! {
                reply = &mut response => break Waited::Reply(reply),
                () = &mut sleep => break Waited::Deadline,
                () = cancel.cancelled() => break Waited::Cancelled,
                changed = status.changed() => {
                    let admission = match changed {
                        Ok(()) => Admission::of(&status.borrow_and_update()),
                        // The slot is gone (cannot outlive the host); stop
                        // watching and rely on the reply/deadline.
                        Err(_) => Admission { phase: ChildPhase::Stopped, persistent: None },
                    };
                    // A request still queued when its child stops or its
                    // circuit opens would otherwise wait out its deadline.
                    if let Some(refusal) = admission.refusal() {
                        if cell.withdraw_if_queued() {
                            slot.queue.remove(&cell);
                            break Waited::Refused(refusal);
                        }
                    }
                    if changed.is_err() {
                        // Keep waiting without the closed watch.
                        let reply = tokio::select! {
                            reply = &mut response => Waited::Reply(reply),
                            () = &mut sleep => Waited::Deadline,
                            () = cancel.cancelled() => Waited::Cancelled,
                        };
                        break reply;
                    }
                }
            }
        };
        guard.armed = false;
        match waited {
            Waited::Reply(reply) => reply.unwrap_or(Err(RequestError::Interrupted)),
            Waited::Refused(refusal) => Err(refusal),
            Waited::Deadline | Waited::Cancelled => {
                let deadline = matches!(waited, Waited::Deadline);
                let prior = slot.abandon(&cell, deadline);
                // A response that raced the deadline still wins.
                if let Ok(reply) = response.try_recv() {
                    return reply;
                }
                if deadline {
                    Err(RequestError::DeadlineExceeded {
                        written: matches!(prior, CellState::Written(_)),
                    })
                } else {
                    Err(RequestError::Cancelled)
                }
            }
        }
    }

    /// Queue an owner→child notification for the current (or next)
    /// generation. Fails fast when the child's control queue is full.
    pub fn notify(&self, key: &ChildKey, call: OutboundCall) -> Result<(), SendError> {
        let slot = self.slot(key).ok_or(SendError::UnknownChild)?;
        if call
            .params
            .as_ref()
            .is_some_and(|params| !(params.is_object() || params.is_array()))
        {
            return Err(SendError::InvalidParams);
        }
        let line = EncodedTail::new(&call.method, call.params.as_ref()).notification_line();
        self.send_control(slot, None, line)
    }

    /// Answer a child-originated request received from generation
    /// `generation`. Responses to an ended generation are refused.
    pub fn respond(
        &self,
        key: &ChildKey,
        generation: u64,
        id: &Value,
        outcome: Result<Value, RemoteError>,
    ) -> Result<(), SendError> {
        let slot = self.slot(key).ok_or(SendError::UnknownChild)?;
        let current = slot.current().map(|io| io.generation);
        if current != Some(generation) {
            return Err(SendError::StaleGeneration(generation));
        }
        self.send_control(slot, Some(generation), response_line(id, &outcome))
    }

    fn send_control(
        &self,
        slot: &Slot<R>,
        generation: Option<u64>,
        line: Vec<u8>,
    ) -> Result<(), SendError> {
        if line.len() > slot.plan.policy().size(Knob::MaxLineBytes) {
            return Err(SendError::Oversized);
        }
        // Checked and queued under the state lock: `finish` publishes
        // `Stopped` and drains the control queue under the same lock, so a
        // message is either refused or dropped with the stopped child — it
        // never reaches a child started later.
        let state = slot.state();
        if state.phase == ChildPhase::Stopped {
            return Err(SendError::Stopped);
        }
        let queued = slot.control_tx.try_send(Control { generation, line });
        drop(state);
        queued.map_err(|_| SendError::QueueFull)
    }

    /// Owner reset of an open or halted circuit (e.g. an authorized
    /// "restart" action): refresh the restart budget and start a probe now.
    /// The persistent condition clears only after the probe is stable.
    pub fn reset_circuit(&self, key: &ChildKey) -> bool {
        let Some(slot) = self.slot(key) else {
            return false;
        };
        let reset = slot.state().tracker.reset(Instant::now());
        if reset {
            slot.telemetry(Telemetry::CircuitReset);
            slot.wake.notify_one();
        }
        reset
    }

    /// Gracefully stop one child (idle expiry, scope end): send the adapter's
    /// shutdown request, wait up to `shutdown-grace-ms`, then kill the whole
    /// tree. Resolves when the child is stopped. [`Self::start_child`]
    /// restarts it.
    pub async fn stop_child(&self, key: &ChildKey) -> bool {
        let Some(slot) = self.slot(key) else {
            return false;
        };
        signal_stop(slot, true);
        join_supervisor(slot).await;
        true
    }

    /// Restart a stopped child (its crash/circuit history is retained).
    /// Returns `false` unless the child is [`ChildPhase::Stopped`] — which is
    /// published only after the previous supervisor finished all of its
    /// cleanup — and the host is not cancelled.
    pub fn start_child(&self, key: &ChildKey) -> bool {
        let Some(slot) = self.slot(key) else {
            return false;
        };
        if self.shared.cancel.is_cancelled() {
            return false;
        }
        {
            // Check-and-claim under the state lock: two concurrent calls
            // cannot both start a supervisor.
            let mut state = slot.state();
            if state.phase != ChildPhase::Stopped {
                return false;
            }
            state.phase = ChildPhase::Starting;
            slot.publish(&state);
        }
        *slot.stop.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            self.shared.cancel.child_token();
        slot.graceful.store(false, Ordering::Release);
        // The previous supervisor may still be returning from `finish`; the
        // new one waits for it before doing anything.
        let previous =
            slot.supervisor.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        spawn_supervisor(slot, previous);
        true
    }

    /// Gracefully stop every child concurrently and wait for all of them.
    pub async fn shutdown(&self) {
        for slot in self.shared.slots.values() {
            signal_stop(slot, true);
        }
        for slot in self.shared.slots.values() {
            join_supervisor(slot).await;
        }
    }

    /// Owner cancellation: immediately kill every process tree (no graceful
    /// shutdown request) and wait for the supervisors to finish.
    pub async fn cancel(&self) {
        for slot in self.shared.slots.values() {
            signal_stop(slot, false);
        }
        self.shared.cancel.cancel();
        for slot in self.shared.slots.values() {
            join_supervisor(slot).await;
        }
    }
}

/// Caller-side guard: dropping a request future abandons its request.
struct AbandonGuard<'a, R: RuntimeAdapter> {
    slot: &'a Slot<R>,
    cell: &'a RequestCell,
    armed: bool,
}

impl<R: RuntimeAdapter> Drop for AbandonGuard<'_, R> {
    fn drop(&mut self) {
        if self.armed {
            self.slot.abandon(self.cell, false);
        }
    }
}

fn new_slot<R: RuntimeAdapter>(
    plan: Arc<ChildPlan>,
    options: HostOptions,
    owner: &OwnerInstance,
    adapter: Arc<R>,
    sink: Arc<dyn PluginHealthSink>,
    host_cancel: &CancellationToken,
    seed: u64,
) -> Arc<Slot<R>> {
    let policy = plan.policy();
    let control_capacity = policy.size(Knob::QueueCapacity).max(1);
    let (control_tx, control_rx) = mpsc::channel(control_capacity);
    let (inbound_tx, inbound_rx) = mpsc::channel(policy.size(Knob::InboundQueueCapacity).max(1));
    let tracker = CrashLoopTracker::new(plan.restart_policy());
    let state = SlotState {
        phase: ChildPhase::Starting,
        generation: 0,
        tracker,
        current: None,
        pid: None,
        containment: None,
        protocol: None,
        max_in_flight: None,
    };
    let (status, _) = watch::channel(ChildStatus {
        phase: ChildPhase::Starting,
        generation: 0,
        pid: None,
        containment: None,
        circuit: CircuitState::Closed,
        persistent: None,
        crash_episode: 0,
        protocol: None,
        max_in_flight: None,
    });
    Arc::new(Slot {
        subject: HealthSubject {
            owner: owner.clone(),
            child: plan.key().clone(),
            package: plan.package().clone(),
            executable_digest: plan.executable_digest(),
        },
        capacity: Arc::new(Semaphore::new(policy.size(Knob::QueueCapacity))),
        stderr: Mutex::new(StderrRing::new(policy.size(Knob::StderrMaxBytes))),
        plan,
        options,
        adapter,
        sink,
        queue: RequestQueue::new(),
        queue_consumer: tokio::sync::Mutex::new(()),
        control_tx,
        control_rx: tokio::sync::Mutex::new(control_rx),
        inbound_tx,
        inbound_rx: Mutex::new(Some(inbound_rx)),
        inbound_taken: AtomicBool::new(false),
        inbound_discarded: AtomicU64::new(0),
        state: Mutex::new(state),
        status,
        stop: Mutex::new(host_cancel.child_token()),
        graceful: AtomicBool::new(false),
        wake: tokio::sync::Notify::new(),
        supervisor: Mutex::new(None),
        jitter: Mutex::new(seed),
    })
}

/// Start a slot's supervisor task. It first waits for `previous` (a
/// supervisor that may still be returning), so two never overlap.
fn spawn_supervisor<R: RuntimeAdapter>(slot: &Arc<Slot<R>>, previous: Option<JoinHandle<()>>) {
    let task = tokio::spawn({
        let slot = slot.clone();
        async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            supervise(slot).await;
        }
    });
    *slot.supervisor.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
}

/// Ask a slot's supervisor to stop (gracefully: shutdown request + grace).
fn signal_stop<R: RuntimeAdapter>(slot: &Slot<R>, graceful: bool) {
    let stop = slot.stop_token();
    if !graceful {
        slot.graceful.store(false, Ordering::Release);
    } else if !stop.is_cancelled() {
        slot.graceful.store(true, Ordering::Release);
    }
    stop.cancel();
}

/// Wait for a slot's supervisor to finish.
async fn join_supervisor<R: RuntimeAdapter>(slot: &Slot<R>) {
    let task = slot.supervisor.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(task) = task {
        let _ = task.await;
    }
}

/// The per-slot supervisor: spawn → handshake → serve → teardown → decide.
async fn supervise<R: RuntimeAdapter>(slot: Arc<Slot<R>>) {
    let stop = slot.stop_token();
    let mut probe = matches!(slot.state().tracker.circuit(), CircuitState::Open { .. });
    loop {
        if stop.is_cancelled() {
            break;
        }
        let generation = {
            let mut state = slot.state();
            state.generation += 1;
            state.phase = ChildPhase::Starting;
            state.pid = None;
            state.containment = None;
            state.protocol = None;
            state.max_in_flight = None;
            slot.publish(&state);
            state.generation
        };
        let started = Instant::now();
        let end = run_generation(&slot, generation, probe, &stop).await;
        let (fault, exit) = match end {
            GenerationEnd::Stopped => break,
            GenerationEnd::IntegrityFailure => {
                let decision = slot.state().tracker.on_integrity_failure();
                if !handle_decision(&slot, decision, &stop).await {
                    break;
                }
                probe = true;
                continue;
            }
            GenerationEnd::ContainmentUnavailable => {
                let decision = slot.state().tracker.on_containment_unavailable();
                if !handle_decision(&slot, decision, &stop).await {
                    break;
                }
                probe = true;
                continue;
            }
            GenerationEnd::Crashed { fault, exit } => (fault, exit),
        };
        let now = Instant::now();
        let cleared = slot.state().tracker.poll_stable(now);
        if cleared.is_some() {
            slot.transition(HealthTransition::Recovered {
                stable_for: slot.plan.restart_policy().stable_recovery,
            });
        }
        let stderr = slot.stderr_ring().stats();
        slot.telemetry(Telemetry::Exited(ExitReport {
            fault,
            exit,
            uptime: now.saturating_duration_since(started),
            stderr,
        }));
        let sample = slot.jitter_sample();
        let decision = slot.state().tracker.on_exit(now, sample);
        if !handle_decision(&slot, decision, &stop).await {
            break;
        }
        probe = matches!(slot.state().tracker.circuit(), CircuitState::Open { .. });
    }
    finish(&slot).await;
}

/// Emit the decision's events and wait out its delay. Returns `false` when the
/// slot was stopped while waiting.
async fn handle_decision<R: RuntimeAdapter>(
    slot: &Arc<Slot<R>>,
    decision: ExitDecision,
    stop: &CancellationToken,
) -> bool {
    let (crashes_in_window, restarts_in_episode) = {
        let state = slot.state();
        (
            state.tracker.crashes_in_window(),
            state.tracker.restarts_in_episode(),
        )
    };
    match decision {
        ExitDecision::Restart {
            delay,
            attempt,
            became_persistent,
        } => {
            if let Some(reason) = became_persistent {
                slot.transition(HealthTransition::CrashLoop {
                    reason,
                    crashes_in_window,
                    restarts_in_episode,
                });
            }
            let open = matches!(slot.state().tracker.circuit(), CircuitState::Open { .. });
            slot.telemetry(Telemetry::RestartScheduled {
                attempt,
                delay,
                probe: open,
            });
            if open {
                slot.set_phase(ChildPhase::Open);
                let reason =
                    slot.state().tracker.persistent().unwrap_or(PersistentReason::CrashThreshold);
                slot.fail_queued(RequestError::CircuitOpen { reason }).await;
                wait_for_probe(slot, stop).await
            } else {
                slot.set_phase(ChildPhase::Backoff);
                tokio::select! {
                    () = tokio::time::sleep(delay) => true,
                    () = stop.cancelled() => false,
                }
            }
        }
        ExitDecision::Halt {
            reason,
            became_persistent,
        } => {
            if became_persistent {
                slot.transition(HealthTransition::CrashLoop {
                    reason,
                    crashes_in_window,
                    restarts_in_episode,
                });
            }
            slot.telemetry(Telemetry::Halted { reason });
            slot.set_phase(ChildPhase::Halted);
            slot.fail_queued(RequestError::CircuitOpen { reason }).await;
            wait_for_probe(slot, stop).await
        }
    }
}

/// Wait until the open circuit's probe time (which a reset may move to now).
async fn wait_for_probe<R: RuntimeAdapter>(slot: &Arc<Slot<R>>, stop: &CancellationToken) -> bool {
    loop {
        let probe_at = match slot.state().tracker.circuit() {
            CircuitState::Open { probe_at, .. } => probe_at,
            _ => return true,
        };
        if let Some(at) = probe_at {
            if slot.phase() == ChildPhase::Halted {
                slot.set_phase(ChildPhase::Open);
            }
            let at = tokio::time::Instant::from_std(at);
            tokio::select! {
                () = tokio::time::sleep_until(at) => return true,
                () = slot.wake.notified() => {}
                () = stop.cancelled() => return false,
            }
        } else {
            tokio::select! {
                () = slot.wake.notified() => {}
                () = stop.cancelled() => return false,
            }
        }
    }
}

/// Final cleanup after the supervisor loop ends. `Stopped` is published only
/// at the very end, so [`PluginHost::start_child`] (which requires it) can
/// never interleave a new supervisor with this cleanup; requests that slip in
/// meanwhile withdraw themselves when they observe `Stopped`.
async fn finish<R: RuntimeAdapter>(slot: &Arc<Slot<R>>) {
    let persistent = slot.state().tracker.persistent();
    slot.fail_queued(RequestError::ShuttingDown).await;
    slot.telemetry(Telemetry::Stopped);
    if persistent.is_some() {
        slot.transition(HealthTransition::Retired);
    }
    // The control receiver (the writer is gone) is taken before the state
    // lock; `Stopped` is published and every owner message still queued is
    // dropped under that lock, atomically with respect to `send_control`.
    let mut control = slot.control_rx.lock().await;
    let mut state = slot.state();
    state.phase = ChildPhase::Stopped;
    state.pid = None;
    state.containment = None;
    state.protocol = None;
    state.max_in_flight = None;
    slot.publish(&state);
    while control.try_recv().is_ok() {}
}

/// Spawn, handshake and serve one generation, then tear it down.
async fn run_generation<R: RuntimeAdapter>(
    slot: &Arc<Slot<R>>,
    generation: u64,
    probe: bool,
    stop: &CancellationToken,
) -> GenerationEnd {
    // Hashing, copying and spawning are blocking work: keep them off the
    // async workers.
    let launched = {
        let plan = slot.plan.clone();
        let options = slot.options.clone();
        tokio::task::spawn_blocking(move || process::launch(&plan, options)).await
    };
    let launched = match launched {
        Ok(Ok(launched)) => launched,
        Ok(Err(LaunchError::Integrity(error))) => {
            tracing::warn!(component = "ah-plugin-host", child = %slot.plan.key(), %error, "plugin executable failed verification");
            return GenerationEnd::IntegrityFailure;
        }
        Ok(Err(LaunchError::Containment(error))) => {
            tracing::warn!(component = "ah-plugin-host", child = %slot.plan.key(), %error, "plugin child cannot be contained; halted");
            return GenerationEnd::ContainmentUnavailable;
        }
        Ok(Err(LaunchError::Spawn(error))) => {
            tracing::warn!(component = "ah-plugin-host", child = %slot.plan.key(), %error, "plugin child spawn failed");
            return GenerationEnd::Crashed {
                fault: FaultKind::SpawnFailed,
                exit: None,
            };
        }
        Err(error) => {
            tracing::warn!(component = "ah-plugin-host", child = %slot.plan.key(), %error, "plugin child launch task failed");
            return GenerationEnd::Crashed {
                fault: FaultKind::SpawnFailed,
                exit: None,
            };
        }
    };
    let tree = launched.tree.clone();
    let (fault_tx, mut fault_rx) = mpsc::unbounded_channel();
    let io = Arc::new(GenerationIo {
        generation,
        outstanding: Mutex::new(Outstanding {
            table: PendingTable::new(generation),
            orphans: BTreeMap::new(),
        }),
        tree: tree.clone(),
        fault: fault_tx,
        deadline_misses: AtomicU32::new(0),
        writing: AtomicBool::new(false),
        ending: AtomicBool::new(false),
        max_in_flight: AtomicU32::new(0),
        orphaned: tokio::sync::Notify::new(),
        ended: CancellationToken::new(),
    });
    {
        let mut state = slot.state();
        state.current = Some(io.clone());
        state.pid = Some(tree.pid());
        state.containment = Some(tree.containment());
        slot.publish(&state);
    }
    slot.telemetry(Telemetry::Spawned {
        pid: tree.pid(),
        probe,
    });
    let stderr_task = tokio::spawn(pump_stderr(launched.stderr, slot.clone(), io.ended.clone()));
    let mut reader_task = tokio::spawn(read_stdout(launched.stdout, io.clone(), slot.clone()));
    let mut stdin = launched.stdin;

    let end = match handshake(slot, &io, &mut stdin, &mut fault_rx, stop).await {
        Ok((protocol, max_in_flight)) => {
            io.max_in_flight.store(max_in_flight, Ordering::Release);
            {
                let mut state = slot.state();
                state.tracker.on_ready(Instant::now());
                state.phase = ChildPhase::Ready;
                state.protocol = Some(protocol);
                state.max_in_flight = Some(max_in_flight);
                slot.publish(&state);
            }
            slot.telemetry(Telemetry::Ready {
                protocol,
                max_in_flight,
            });
            let in_flight = Arc::new(Semaphore::new(max_in_flight as usize));
            let writer = tokio::spawn(write_stdin(stdin, io.clone(), slot.clone(), in_flight));
            let end = serve(slot, &io, &mut fault_rx, stop).await;
            io.ending.store(true, Ordering::Release);
            // Kill the tree while the writer still holds the child's stdin
            // (see `GenerationIo::ended`), then stop the writer. The kill
            // waits for the reaper: off the async workers.
            tree.kill_off_worker().await;
            writer.abort();
            end
        }
        Err(end) => end,
    };

    // Teardown: the whole tree goes, whatever ended the generation.
    io.ending.store(true, Ordering::Release);
    slot.set_phase(ChildPhase::Terminating);
    // An unconfirmed kill is not final: retirement keeps killing and reaping
    // (bounded) and gives the verdict, which is reported when negative.
    tree.kill_off_worker().await;
    if let Err(error) = tree.retire(RETIRE_TIMEOUT).await {
        tracing::warn!(component = "ah-plugin-host", child = %slot.plan.key(), %error, "plugin process tree retirement unconfirmed");
        slot.telemetry(Telemetry::RetirementUnconfirmed);
    }
    if tokio::time::timeout(READER_DRAIN, &mut reader_task).await.is_err() {
        reader_task.abort();
    }
    let mut stderr_task = stderr_task;
    if tokio::time::timeout(READER_DRAIN, &mut stderr_task).await.is_err() {
        // A surviving descendant may still hold the inherited stderr pipe.
        stderr_task.abort();
    }
    io.ended.cancel();
    let fault = match &end {
        GenerationEnd::Crashed { fault, .. } => *fault,
        _ => FaultKind::UnexpectedExit,
    };
    let outstanding = {
        let mut outstanding = io.outstanding();
        outstanding.orphans.clear();
        outstanding.table.drain()
    };
    for (_, entry) in outstanding {
        let error = if matches!(end, GenerationEnd::Stopped) {
            RequestError::ShuttingDown
        } else {
            RequestError::ChildFailed { generation, fault }
        };
        entry.complete(Err(error));
    }
    {
        let mut state = slot.state();
        state.current = None;
        state.pid = None;
        state.containment = None;
        slot.publish(&state);
    }
    end
}

/// Write the handshake and wait for its acceptance.
async fn handshake<R: RuntimeAdapter>(
    slot: &Arc<Slot<R>>,
    io: &Arc<GenerationIo>,
    stdin: &mut ChildStdin,
    fault_rx: &mut mpsc::UnboundedReceiver<FaultKind>,
    stop: &CancellationToken,
) -> Result<(ProtocolVersion, u32), GenerationEnd> {
    let plan = &slot.plan;
    let call = slot.adapter.handshake(plan);
    let (reply, response) = oneshot::channel();
    let id = io.outstanding().table.issue(PendingEntry::internal(Some(reply)));
    let line = EncodedTail::new(&call.method, call.params.as_ref()).request_line(&id.to_string());
    let timeout = plan.policy().millis(Knob::HandshakeTimeoutMs);
    let rejected = |reason| GenerationEnd::Crashed {
        fault: FaultKind::HandshakeRejected(reason),
        exit: None,
    };
    let exchange = async {
        // A write failure means the child is already gone; the exit/fault
        // branches below report why.
        if stdin.write_all(&line).await.is_ok() && stdin.flush().await.is_ok() {
            response.await
        } else {
            std::future::pending().await
        }
    };
    tokio::select! {
        biased;
        () = stop.cancelled() => Err(GenerationEnd::Stopped),
        fault = fault_rx.recv() => Err(crash_with_exit(io, fault.unwrap_or(FaultKind::StdoutClosed)).await),
        exit = io.tree.wait_root() => Err(GenerationEnd::Crashed { fault: FaultKind::UnexpectedExit, exit: exit.status }),
        () = tokio::time::sleep(timeout) => Err(GenerationEnd::Crashed { fault: FaultKind::HandshakeTimeout, exit: None }),
        reply = exchange => match reply {
            Ok(Ok(result)) => {
                let accepted = slot.adapter.accept_handshake(plan, &result).map_err(rejected)?;
                if !plan.protocol().contains(accepted.protocol) {
                    return Err(rejected(HandshakeRejection::ProtocolMismatch));
                }
                let planned = plan.policy().count(Knob::MaxInFlight);
                let max_in_flight = match accepted.max_in_flight {
                    Some(0) => return Err(rejected(HandshakeRejection::InvalidConcurrency)),
                    Some(declared) => declared.min(planned),
                    None => planned,
                };
                Ok((accepted.protocol, max_in_flight))
            }
            Ok(Err(_)) => Err(rejected(HandshakeRejection::Refused)),
            Err(_) => Err(GenerationEnd::Crashed { fault: FaultKind::StdoutClosed, exit: None }),
        },
    }
}

/// Turn a fault into a crash; for a closed stdout, prefer the root's exit.
async fn crash_with_exit(io: &GenerationIo, fault: FaultKind) -> GenerationEnd {
    if fault == FaultKind::StdoutClosed {
        if let Ok(exit) = tokio::time::timeout(EXIT_AFTER_EOF, io.tree.wait_root()).await {
            return GenerationEnd::Crashed {
                fault: FaultKind::UnexpectedExit,
                exit: exit.status,
            };
        }
    }
    GenerationEnd::Crashed { fault, exit: None }
}

/// Serve a ready generation until it faults, exits, leaves an orphan
/// unanswered past its grace, or is stopped.
async fn serve<R: RuntimeAdapter>(
    slot: &Arc<Slot<R>>,
    io: &Arc<GenerationIo>,
    fault_rx: &mut mpsc::UnboundedReceiver<FaultKind>,
    stop: &CancellationToken,
) -> GenerationEnd {
    loop {
        let stable_at = slot.state().tracker.stable_at();
        let stable_sleep = async {
            match stable_at {
                Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                None => std::future::pending().await,
            }
        };
        let orphan_due = io.outstanding().next_due();
        let orphan_sleep = async {
            match orphan_due {
                Some(due) => tokio::time::sleep_until(due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => {
                io.ending.store(true, Ordering::Release);
                slot.set_phase(ChildPhase::Terminating);
                if slot.graceful.load(Ordering::Acquire) {
                    graceful_exit(slot, io).await;
                }
                return GenerationEnd::Stopped;
            }
            fault = fault_rx.recv() => {
                return crash_with_exit(io, fault.unwrap_or(FaultKind::StdoutClosed)).await;
            }
            exit = io.tree.wait_root() => {
                return GenerationEnd::Crashed { fault: FaultKind::UnexpectedExit, exit: exit.status };
            }
            () = orphan_sleep => {
                let now = tokio::time::Instant::now();
                // Answered orphans were removed by the reader, so any due one
                // left is still unanswered.
                if io.outstanding().orphans.values().any(|due| *due <= now) {
                    return GenerationEnd::Crashed { fault: FaultKind::AbandonedUnanswered, exit: None };
                }
            }
            // A new orphan may be due before the one being waited for.
            () = io.orphaned.notified() => {}
            () = stable_sleep => {
                let cleared = {
                    let mut state = slot.state();
                    let cleared = state.tracker.poll_stable(Instant::now());
                    slot.publish(&state);
                    cleared
                };
                if cleared.is_some() {
                    slot.transition(HealthTransition::Recovered {
                        stable_for: slot.plan.restart_policy().stable_recovery,
                    });
                }
            }
        }
    }
}

/// Ask the child to exit (adapter shutdown request) and wait up to the grace
/// period for its root to exit. The caller kills the tree regardless.
async fn graceful_exit<R: RuntimeAdapter>(slot: &Arc<Slot<R>>, io: &Arc<GenerationIo>) {
    let grace = slot.plan.policy().millis(Knob::ShutdownGraceMs);
    let Some(call) = slot.adapter.shutdown_request(&slot.plan) else {
        return;
    };
    if grace.is_zero() {
        return;
    }
    io.tree.before_graceful_exit_off_worker().await;
    let id = io.outstanding().table.issue(PendingEntry::internal(None));
    let line = EncodedTail::new(&call.method, call.params.as_ref()).request_line(&id.to_string());
    if slot
        .control_tx
        .try_send(Control {
            generation: Some(io.generation),
            line,
        })
        .is_err()
    {
        return;
    }
    let _ = tokio::time::timeout(grace, io.tree.wait_root()).await;
}

/// The writer: the only task that touches this generation's stdin.
async fn write_stdin<R: RuntimeAdapter>(
    mut stdin: ChildStdin,
    io: Arc<GenerationIo>,
    slot: Arc<Slot<R>>,
    in_flight: Arc<Semaphore>,
) {
    let ended = io.ended.clone();
    tokio::select! {
        () = ended.cancelled() => {}
        () = write_loop(&mut stdin, &io, &slot, &in_flight) => {}
    }
}

async fn write_loop<R: RuntimeAdapter>(
    stdin: &mut ChildStdin,
    io: &GenerationIo,
    slot: &Slot<R>,
    in_flight: &Arc<Semaphore>,
) {
    let _consumer = slot.queue_consumer.lock().await;
    let mut control = slot.control_rx.lock().await;
    let mut permit: Option<OwnedSemaphorePermit> = None;
    loop {
        let line = if permit.is_none() {
            tokio::select! {
                biased;
                message = control.recv() => match message {
                    Some(message) => control_line(io, message),
                    None => return,
                },
                acquired = in_flight.clone().acquire_owned() => match acquired {
                    Ok(acquired) => {
                        permit = Some(acquired);
                        continue;
                    }
                    Err(_) => return,
                },
            }
        } else {
            tokio::select! {
                biased;
                message = control.recv() => match message {
                    Some(message) => control_line(io, message),
                    None => return,
                },
                cell = slot.queue.next() => {
                    let mut in_flight = permit.take();
                    let issued = cell.begin_write(|capacity, reply| {
                        io.outstanding().table.issue(PendingEntry {
                            reply: Some(reply),
                            owner_request: true,
                            _capacity: capacity,
                            _in_flight: in_flight.take(),
                        })
                    });
                    match issued {
                        Some((id, tail)) => Some(tail.request_line(&id.to_string())),
                        None => {
                            // Abandoned before it was written: never sent.
                            // Keep the in-flight permit for the next one.
                            permit = in_flight;
                            None
                        }
                    }
                }
            }
        };
        if let Some(line) = line {
            if !write_marked(stdin, &io.writing, &line).await {
                // The child closed stdin; its exit or the deadline-miss
                // accounting ends the generation.
                return;
            }
        }
    }
}

fn control_line(io: &GenerationIo, message: Control) -> Option<Vec<u8>> {
    match message.generation {
        Some(generation) if generation != io.generation => None,
        _ => Some(message.line),
    }
}

/// The reader: the only task that touches this generation's stdout.
async fn read_stdout<R: RuntimeAdapter>(
    mut stdout: ChildStdout,
    io: Arc<GenerationIo>,
    slot: Arc<Slot<R>>,
) {
    let ended = io.ended.clone();
    tokio::select! {
        () = ended.cancelled() => {}
        () = read_loop(&mut stdout, &io, &slot) => {}
    }
}

async fn read_loop<R: RuntimeAdapter>(stdout: &mut ChildStdout, io: &GenerationIo, slot: &Slot<R>) {
    let policy = slot.plan.policy();
    let mut framer = LineFramer::new(policy.size(Knob::MaxLineBytes));
    let depth = policy.count(Knob::MaxJsonDepth);
    let mut buffer = vec![0u8; READ_CHUNK];
    let mut lines = Vec::new();
    loop {
        let read = match stdout.read(&mut buffer).await {
            Ok(0) | Err(_) => {
                let _ = io.fault.send(FaultKind::StdoutClosed);
                return;
            }
            Ok(read) => read,
        };
        lines.clear();
        if let Err(violation) = framer.feed(&buffer[..read], &mut lines) {
            let _ = io.fault.send(FaultKind::ProtocolViolation(violation));
            return;
        }
        for line in lines.drain(..) {
            if let Err(fault) = route_line(slot, io, &line, depth) {
                let _ = io.fault.send(fault);
                return;
            }
        }
    }
}

fn route_line<R: RuntimeAdapter>(
    slot: &Slot<R>,
    io: &GenerationIo,
    line: &[u8],
    depth: u32,
) -> Result<(), FaultKind> {
    match decode_line(line, depth).map_err(FaultKind::ProtocolViolation)? {
        Inbound::Response { id, outcome } => {
            let (entry, orphan) =
                io.outstanding().resolve(&id).map_err(FaultKind::ProtocolViolation)?;
            if entry.owner_request && !orphan {
                // An on-time answer proves the child responsive again.
                io.deadline_misses.store(0, Ordering::Release);
            }
            // An orphan's reply channel is closed (or its caller is gone):
            // the late answer is dropped here and frees the orphan's slots.
            entry.complete(outcome.map_err(RequestError::Remote));
            Ok(())
        }
        Inbound::Notification {
            method,
            params,
            extra,
        } => slot.deliver_inbound(
            io,
            InboundKind::Notification {
                method,
                params,
                extra,
            },
        ),
        Inbound::Request {
            id,
            method,
            params,
            extra,
        } => slot.deliver_inbound(
            io,
            InboundKind::Request {
                id,
                method,
                params,
                extra,
            },
        ),
    }
}

/// Always drain stderr; retain only the bounded tail.
async fn pump_stderr<R: RuntimeAdapter>(
    mut stderr: ChildStderr,
    slot: Arc<Slot<R>>,
    ended: CancellationToken,
) {
    let mut buffer = vec![0u8; READ_CHUNK];
    loop {
        tokio::select! {
            () = ended.cancelled() => return,
            read = stderr.read(&mut buffer) => match read {
                Ok(0) | Err(_) => return,
                Ok(read) => slot.stderr_ring().push(&buffer[..read]),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    //! The request queue never retains what its callers abandoned, and the
    //! stdin-write mark never outlives the write.

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use tokio::sync::{Semaphore, oneshot};

    use super::{CellState, EncodedTail, RequestCell, RequestError, RequestQueue, write_marked};
    use crate::test_log::{ensure, logged};

    const PAYLOAD: usize = 1024 * 1024;

    type Response = oneshot::Receiver<Result<serde_json::Value, RequestError>>;

    fn cell(permits: &Arc<Semaphore>) -> Result<(Arc<RequestCell>, Response), String> {
        let capacity = permits.clone().try_acquire_owned().map_err(|e| e.to_string())?;
        let tail = EncodedTail::new("echo", Some(&json!({"pad": "x".repeat(PAYLOAD)})));
        let (reply, response) = oneshot::channel();
        Ok((Arc::new(RequestCell::new(capacity, tail, reply)), response))
    }

    /// R5: requests withdrawn while queued leave the queue with their payload
    /// and their capacity slot at once; only the live one is retained, written
    /// next, and failing what is still queued answers its caller.
    #[test]
    fn withdrawn_queued_requests_release_their_payload_and_slot_at_once() {
        logged(
            "withdrawn_queued_requests_release_their_payload_and_slot_at_once",
            |log| {
                let permits = Arc::new(Semaphore::new(4));
                let queue = RequestQueue::new();
                let (first, _first_reply) = cell(&permits)?;
                let (second, _second_reply) = cell(&permits)?;
                let (live, mut live_reply) = cell(&permits)?;
                for queued in [&first, &second, &live] {
                    queue.push(queued.clone());
                }
                let (count, bytes) = queue.retained();
                log.line(format!("three queued: {count} retained, {bytes} bytes"));
                ensure!(log, count == 3 && bytes > 3 * PAYLOAD, "{count} / {bytes}");
                // Abandoned (deadline / cancellation / dropped future) and
                // withdrawn (the child stopped).
                ensure!(
                    log,
                    first.abandon() == CellState::Queued,
                    "first was queued"
                );
                queue.remove(&first);
                ensure!(log, second.withdraw_if_queued(), "second was queued");
                queue.remove(&second);
                let (count, bytes) = queue.retained();
                let available = permits.available_permits();
                log.line(format!(
                    "after withdrawing two: {count} retained, {bytes} bytes, {available} permits free"
                ));
                ensure!(
                    log,
                    count == 1 && bytes > PAYLOAD && bytes < 2 * PAYLOAD,
                    "retained {count} requests / {bytes} bytes"
                );
                ensure!(log, available == 3, "{available} permits free, expected 3");
                ensure!(
                    log,
                    first.lock().payload_len() == 0 && second.lock().payload_len() == 0,
                    "a withdrawn request kept its payload"
                );
                ensure!(
                    log,
                    first.begin_write(|_, _| unreachable!()).is_none(),
                    "an abandoned request was written"
                );
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                let next = runtime.block_on(async {
                    tokio::time::timeout(Duration::from_secs(5), queue.next()).await
                });
                let next = next.map_err(|_| "the live request was not dequeued".to_owned())?;
                ensure!(log, Arc::ptr_eq(&next, &live), "dequeued another request");
                queue.push(next);
                for cell in queue.drain() {
                    cell.fail_if_queued(RequestError::ShuttingDown);
                }
                let failed = live_reply.try_recv();
                log.line(format!("failed live request: {failed:?}"));
                ensure!(
                    log,
                    matches!(failed, Ok(Err(RequestError::ShuttingDown))),
                    "{failed:?}"
                );
                ensure!(
                    log,
                    queue.retained() == (0, 0) && permits.available_permits() == 4,
                    "the queue or a permit was retained"
                );
                Ok(())
            },
        );
    }

    /// The stdin-write mark is set during a write and cleared when the write
    /// is aborted mid-way (the writer task cancelled while the child's stdin
    /// is full), so teardown never sees a stale "writing" state.
    #[test]
    fn an_aborted_write_clears_the_writing_mark() {
        logged("an_aborted_write_clears_the_writing_mark", |log| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            runtime.block_on(async {
                let writing = Arc::new(AtomicBool::new(false));
                // Nobody reads the other end: the write blocks once 64 bytes
                // are buffered.
                let (mut stdin, _unread) = tokio::io::duplex(64);
                let task = {
                    let writing = writing.clone();
                    tokio::spawn(async move {
                        write_marked(&mut stdin, &writing, &vec![b'x'; PAYLOAD]).await
                    })
                };
                let mut marked = false;
                for _ in 0..500 {
                    tokio::task::yield_now().await;
                    if writing.load(Ordering::Acquire) {
                        marked = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                ensure!(log, marked, "the write never started");
                task.abort();
                let aborted = task.await;
                let cleared = !writing.load(Ordering::Acquire);
                log.line(format!(
                    "aborted: {:?}; mark cleared {cleared}",
                    aborted.as_ref().err().map(tokio::task::JoinError::is_cancelled)
                ));
                ensure!(
                    log,
                    aborted.as_ref().is_err_and(tokio::task::JoinError::is_cancelled),
                    "the write was not aborted mid-way"
                );
                ensure!(log, cleared, "an aborted write left the writing mark set");
                Ok(())
            })
        });
    }
}
