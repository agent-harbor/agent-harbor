// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-side retention of terminal `ExecuteAgent` results, so a mid-run
//! QUIC reconnect resumes the agent's work instead of discarding it.
//!
//! ## The requirement
//!
//! `Executor-Enrollment.md` §6.7.1 defines `Lost` as "the server stops trusting
//! the executor's 'alive' claim but keeps the executor row and its session graph
//! in memory for the `reattach_window` … if it does [reattach], **the server
//! re-emits any RPC-in-flight responses it buffered**".
//!
//! For `ExecuteAgent` that sentence is only satisfiable with executor-side
//! state. The RPC is unary and the guest produces exit code, stdout, stderr and
//! every `--collect-output-file` payload in a *single* terminal frame
//! ([`AgentExitPayload`]); the server therefore has nothing to buffer until that
//! frame arrives. Before this module the frame was written exactly once, on the
//! connection that carried the request — so if that connection died the result
//! existed only inside a doomed socket write, and an agent that had worked for
//! twenty minutes lost everything.
//!
//! ## What this module does
//!
//! Two things, both of which are needed:
//!
//! 1. **Detaches the run from the connection.** [`RetainingLocalServices`] runs
//!    the wrapped [`LocalServices::execute_agent`] inside a spawned task rather
//!    than inline on the stream handler's future, so cancelling the stream (the
//!    unfenced dispatcher cancels on peer close; the fenced one simply fails the
//!    response write) no longer cancels the agent.
//! 2. **Buffers the terminal outcome**, keyed by the host-assigned
//!    `ExecuteAgent.session_id`, for a bounded window after completion, so a
//!    reattached server can fetch it with
//!    [`PullRpcRequest::AwaitAgentResult`](ah_executor_control_proto::PullRpcRequest::AwaitAgentResult).
//!
//! ## At-most-once execution
//!
//! Re-delivery **never** re-runs the agent, and that is structural rather than
//! conventional:
//!
//! - the server never re-sends `ExecuteAgent`; it sends the distinct
//!   `AwaitAgentResult` verb, which has no code path that can start a run;
//! - even if some caller did re-send `ExecuteAgent` for a `session_id` this
//!   store already tracks, [`AgentResultRetention::claim`] answers
//!   [`Claim::Join`] — the second caller waits on the first run's outcome.
//!
//! ## Bounds
//!
//! Everything here is bounded, because an executor is a shared resource and a
//! guest cannot be allowed to grow memory for the lifetime of a VM:
//!
//! - **lifetime** — an entry is evicted [`RetentionPolicy::retain_after_completion`]
//!   after the run ends (default 5 min ≥ the 120 s production `reattach_window`,
//!   with room for the reconnect backoff schedule of §6.7.1);
//! - **per entry** — a buffered payload larger than
//!   [`RetentionPolicy::max_entry_bytes`] is *not* copied; the entry keeps a
//!   structured error instead, so a later fetch is told why rather than being
//!   handed silence. The default is
//!   [`MAX_MESSAGE_BYTES`](ah_executor_control_proto::MAX_MESSAGE_BYTES), i.e.
//!   exactly the size above which the frame could not be sent on the wire at
//!   all, so nothing that was ever deliverable is dropped by this cap;
//! - **total** — [`RetentionPolicy::max_retained_bytes`] across all entries,
//!   enforced by evicting the oldest already-completed entries first;
//! - **count** — [`RetentionPolicy::max_entries`] concurrent tracked runs; a
//!   claim beyond that runs *unretained* (exactly the pre-reattach behaviour)
//!   with a warning, rather than starting an untracked or unbounded run.
//!
//! The in-flight wait itself is deliberately unbounded here: an agent run is
//! legitimately hours long, and the three bounds that end a dispatch live on the
//! server side (connection close, presence `Reaped`, and the reattach window
//! expiring) — see `ah_rest_server::handlers::vm_sessions`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_executor_control_proto::{
    AgentExitPayload, BranchDiffPayload, BranchFilePayload, BranchFileWrittenPayload,
    BranchStatusPayload, BranchesPayload, MAX_MESSAGE_BYTES, PullRpcError, RecordingRpcPayload,
    SessionDiffPathPayload, SessionDiffPayload, SessionFilePayload, SessionLogsPayload,
};
use async_trait::async_trait;
use tokio::sync::{Mutex, watch};
use tracing::{debug, info, warn};

use crate::server::enrollment_pool::EnrollmentActivity;
use crate::server::pull_rpc_dispatcher::{
    ExecuteAgentRequest, LocalServices, OwnedExecuteAgentRequest,
};

/// The terminal outcome of one agent run, exactly as the dispatcher would encode
/// it: `Ok` becomes `AgentExited`, `Err` becomes the `Error` envelope.
pub type RunOutcome = Result<AgentExitPayload, PullRpcError>;

/// Size/lifetime bounds for [`AgentResultRetention`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// How long a completed run's result stays fetchable. The natural value is
    /// the server's `reattach_window` plus slack for the §6.7.1 reconnect
    /// backoff schedule (1 s, 2 s, 5 s, 10 s, 30 s, 60 s).
    pub retain_after_completion: Duration,
    /// Maximum number of concurrently tracked runs.
    pub max_entries: usize,
    /// Maximum serialized size of a single buffered payload.
    pub max_entry_bytes: usize,
    /// Maximum total serialized size of all buffered payloads.
    pub max_retained_bytes: usize,
}

impl RetentionPolicy {
    /// Production defaults. `retain_after_completion` is 5 minutes: longer than
    /// the 120 s `reattach_window` of `PresenceConfig::production` plus the
    /// worst case of the executor's own reconnect backoff, and short enough that
    /// a VM cannot accumulate stale payloads for its whole lifetime.
    pub const fn production() -> Self {
        Self {
            retain_after_completion: Duration::from_secs(5 * 60),
            max_entries: 8,
            max_entry_bytes: MAX_MESSAGE_BYTES,
            max_retained_bytes: 4 * MAX_MESSAGE_BYTES,
        }
    }

    /// Override the retention lifetime (tests use milliseconds).
    pub fn with_retain_after_completion(mut self, retain: Duration) -> Self {
        self.retain_after_completion = retain;
        self
    }

    /// Override the per-entry buffered-payload cap.
    pub fn with_max_entry_bytes(mut self, bytes: usize) -> Self {
        self.max_entry_bytes = bytes;
        self
    }

    /// Override the concurrent-run cap.
    pub fn with_max_entries(mut self, entries: usize) -> Self {
        self.max_entries = entries;
        self
    }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self::production()
    }
}

/// One tracked agent run.
struct RetainedRun {
    /// Broadcast slot for the terminal outcome. Every joiner — the original
    /// dispatch and any number of post-reattach fetches — reads from its own
    /// receiver, so joining is cancel-safe and does not perturb the run.
    outcome: watch::Receiver<Option<Arc<RunOutcome>>>,
    /// Liveness token for the [`RunSlot`] that owns the sending half. A zero
    /// strong count with no `buffered` value means the run task died without
    /// publishing (abort or panic), which joiners must be told about rather than
    /// waiting on forever.
    slot_alive: std::sync::Weak<()>,
    /// When the run ended. `None` while it is still in flight.
    completed_at: Option<Instant>,
    /// The copy an `AwaitAgentResult` fetch is served from. `None` while the run
    /// is in flight; `Some(Err(..))` when the payload exceeded
    /// [`RetentionPolicy::max_entry_bytes`].
    buffered: Option<Arc<RunOutcome>>,
    /// Serialized size of `buffered`, counted against
    /// [`RetentionPolicy::max_retained_bytes`].
    buffered_bytes: usize,
    /// Whether this entry currently holds an LR1 idle-shutdown activity
    /// reservation (see [`AgentResultRetention::activity`]).
    holds_activity: bool,
}

impl RetainedRun {
    fn is_dead(&self) -> bool {
        self.buffered.is_none() && self.slot_alive.strong_count() == 0
    }
}

/// Process-lifetime store of detached agent runs and their buffered results.
///
/// One instance per enrollment, owned by the enrollment supervisor so it
/// **outlives individual QUIC connections** — that outliving is the entire point,
/// since the fetch arrives on a different connection than the dispatch.
pub struct AgentResultRetention {
    policy: RetentionPolicy,
    entries: Mutex<HashMap<String, RetainedRun>>,
    /// LR1 idle-shutdown counters for the owning enrollment. A detached run and
    /// its buffered result each keep `pending_pull_rpcs` non-zero, so the
    /// idle-shutdown ticker (5 min window in production) cannot stop the daemon
    /// while an agent is working on a dead connection, nor between the agent
    /// finishing and the server reattaching to collect the result.
    activity: Option<Arc<Mutex<EnrollmentActivity>>>,
}

/// The answer to [`AgentResultRetention::claim`].
pub enum Claim {
    /// Nothing is tracked for this key: the caller owns the run, must publish
    /// its outcome through the [`RunSlot`], and awaits it through the
    /// [`RunJoin`] (which is cancel-safe — dropping it abandons the wait, never
    /// the run).
    Start(RunSlot, RunJoin),
    /// A run is already tracked (in flight, or finished and buffered). The
    /// caller MUST NOT start a second run — it joins this one.
    Join(RunJoin),
    /// The store is at [`RetentionPolicy::max_entries`]. The caller should run
    /// the agent without retention, which degrades to the pre-reattach
    /// behaviour (a result that cannot outlive its connection) and is logged.
    Unretained,
}

/// The publishing half of a tracked run. Held by the detached run task.
pub struct RunSlot {
    key: String,
    store: Arc<AgentResultRetention>,
    sender: watch::Sender<Option<Arc<RunOutcome>>>,
    /// Dropped with the slot; its weak count is how the store detects a run task
    /// that died without publishing.
    _alive: Arc<()>,
}

impl RunSlot {
    /// Record the run's terminal outcome: wake every joiner, then buffer a copy
    /// for a post-reattach fetch (subject to the size bounds) and arm the
    /// eviction timer.
    pub async fn publish(self, outcome: RunOutcome) {
        let outcome = Arc::new(outcome);
        // Buffer BEFORE waking the joiners, so a joiner that wakes on the same
        // poll always observes the same verdict a later reattach would — in
        // particular the per-entry size cap is never raced past.
        self.store.complete(&self.key, outcome.clone()).await;
        // A send error only means nobody is listening (the connection already
        // died), which is precisely the case retention exists for.
        let _ = self.sender.send(Some(outcome));
    }
}

/// The joining half of a tracked run. Cheap to create; dropping it does not
/// affect the run.
pub struct RunJoin {
    key: String,
    store: Arc<AgentResultRetention>,
    outcome: watch::Receiver<Option<Arc<RunOutcome>>>,
}

impl RunJoin {
    /// Wait for the run's terminal outcome.
    ///
    /// Cancel-safe by construction: dropping this future abandons only the
    /// *wait*, never the run.
    pub async fn join(mut self) -> RunOutcome {
        loop {
            if let Some(outcome) = self.outcome.borrow_and_update().clone() {
                return (*outcome).clone();
            }
            if self.outcome.changed().await.is_err() {
                // Every sender is gone and nothing was published: the run task
                // was aborted or panicked. Surface it instead of waiting for a
                // value that can never arrive, and drop the dead entry so the
                // key is not poisoned for the rest of the VM's life.
                self.store.evict(&self.key, "run task ended without publishing a result").await;
                return Err(PullRpcError::internal(format!(
                    "agent run for session '{}' ended without producing a result",
                    self.key
                )));
            }
        }
    }
}

impl AgentResultRetention {
    pub fn new(policy: RetentionPolicy) -> Self {
        Self {
            policy,
            entries: Mutex::new(HashMap::new()),
            activity: None,
        }
    }

    /// Install the enrollment's LR1 idle-shutdown counters (see
    /// [`AgentResultRetention::activity`]).
    pub fn with_activity(mut self, activity: Arc<Mutex<EnrollmentActivity>>) -> Self {
        self.activity = Some(activity);
        self
    }

    pub fn policy(&self) -> &RetentionPolicy {
        &self.policy
    }

    /// Claim the right to run `session_id`'s agent, or join a run already
    /// tracked here. See [`Claim`].
    pub async fn claim(self: &Arc<Self>, session_id: &str) -> Claim {
        let mut entries = self.entries.lock().await;
        if let Some(existing) = entries.get(session_id) {
            if existing.is_dead() {
                // A previous run task died without publishing. Nothing was
                // executed to completion, so replacing the entry cannot
                // duplicate a side effect.
                warn!(
                    component = "agent-result-retention",
                    session_id = %session_id,
                    "replacing a retention entry whose run task ended without publishing"
                );
                let dead = entries.remove(session_id);
                if let Some(dead) = dead {
                    self.release_activity(dead.holds_activity).await;
                }
            } else {
                debug!(
                    component = "agent-result-retention",
                    session_id = %session_id,
                    completed = existing.completed_at.is_some(),
                    "joining an already-tracked agent run instead of starting a second one"
                );
                return Claim::Join(RunJoin {
                    key: session_id.to_string(),
                    store: self.clone(),
                    outcome: existing.outcome.clone(),
                });
            }
        }
        if entries.len() >= self.policy.max_entries {
            // Try to make room by dropping results whose delivery window is
            // already behind them.
            Self::evict_completed_until(&mut entries, |map| map.len() < self.policy.max_entries);
        }
        if entries.len() >= self.policy.max_entries {
            warn!(
                component = "agent-result-retention",
                session_id = %session_id,
                tracked = entries.len(),
                max_entries = self.policy.max_entries,
                "agent-result retention is at capacity; this run will NOT be resumable across a \
                 reconnect (degrading to pre-reattach behaviour)"
            );
            return Claim::Unretained;
        }
        let (sender, receiver) = watch::channel(None);
        let receiver_for_caller = receiver.clone();
        let alive = Arc::new(());
        entries.insert(
            session_id.to_string(),
            RetainedRun {
                outcome: receiver,
                slot_alive: Arc::downgrade(&alive),
                completed_at: None,
                buffered: None,
                buffered_bytes: 0,
                holds_activity: self.activity.is_some(),
            },
        );
        drop(entries);
        self.reserve_activity().await;
        Claim::Start(
            RunSlot {
                key: session_id.to_string(),
                store: self.clone(),
                sender,
                _alive: alive,
            },
            RunJoin {
                key: session_id.to_string(),
                store: self.clone(),
                outcome: receiver_for_caller,
            },
        )
    }

    /// Serve an `AwaitAgentResult` fetch: join an in-flight run, or return the
    /// buffered result of a finished one.
    ///
    /// **This can never start a run.** A key this store does not track is a
    /// structured [`PullRpcError::agent_result_not_retained`], which is how a
    /// reattach that arrived after the retention window — or one aimed at a
    /// session this executor never ran — is reported.
    pub async fn await_result(self: &Arc<Self>, session_id: &str) -> RunOutcome {
        let join = {
            let entries = self.entries.lock().await;
            match entries.get(session_id) {
                Some(entry) if !entry.is_dead() => RunJoin {
                    key: session_id.to_string(),
                    store: self.clone(),
                    outcome: entry.outcome.clone(),
                },
                _ => {
                    return Err(PullRpcError::agent_result_not_retained(format!(
                        "no retained ExecuteAgent result for session '{session_id}' (it was never \
                         dispatched to this executor, or its retention window has expired)"
                    )));
                }
            }
        };
        // A finished run's value is already in the watch slot, so this resolves
        // immediately; an in-flight one resolves when the agent exits.
        let outcome = join.join().await;
        // Prefer the *buffered* verdict for a completed run: it is what enforces
        // the per-entry size cap, so an oversized payload is reported as such
        // rather than silently re-attempted on the wire.
        let buffered = {
            let entries = self.entries.lock().await;
            entries.get(session_id).and_then(|entry| entry.buffered.clone())
        };
        match buffered {
            Some(buffered) => (*buffered).clone(),
            None => outcome,
        }
    }

    /// Record a run's completion: buffer the outcome within the size bounds and
    /// arm the bounded-lifetime eviction.
    async fn complete(self: &Arc<Self>, session_id: &str, outcome: Arc<RunOutcome>) {
        let bytes = serialized_len(&outcome);
        let over_entry_cap = bytes > self.policy.max_entry_bytes;
        {
            let mut entries = self.entries.lock().await;
            let Some(entry) = entries.get_mut(session_id) else {
                // Evicted while running (capacity pressure). The in-flight
                // joiners already have the value; there is nothing to buffer.
                return;
            };
            entry.completed_at = Some(Instant::now());
            if over_entry_cap {
                warn!(
                    component = "agent-result-retention",
                    session_id = %session_id,
                    bytes,
                    max_entry_bytes = self.policy.max_entry_bytes,
                    "agent result exceeds the per-entry retention cap; buffering a structured \
                     error instead of the payload (a frame this large could not be sent on the \
                     wire either)"
                );
                entry.buffered = Some(Arc::new(Err(PullRpcError::agent_result_not_retained(
                    format!(
                        "the ExecuteAgent result for session '{session_id}' is {bytes} bytes, \
                         above the {} byte retention cap, so it could not be buffered for \
                         reattach",
                        self.policy.max_entry_bytes
                    ),
                ))));
                entry.buffered_bytes = 0;
            } else {
                entry.buffered = Some(outcome);
                entry.buffered_bytes = bytes;
            }
            // Keep the TOTAL bound by dropping the oldest completed entries —
            // never this one, whose delivery window is just opening.
            let budget = self.policy.max_retained_bytes;
            Self::evict_completed_until(&mut entries, move |map| {
                map.values().map(|e| e.buffered_bytes).sum::<usize>() <= budget
            });
        }
        info!(
            component = "agent-result-retention",
            session_id = %session_id,
            bytes,
            retain_for_secs = self.policy.retain_after_completion.as_secs(),
            "buffered a terminal ExecuteAgent result for reattach"
        );
        // Bounded lifetime: one timer per entry, and `max_entries` bounds the
        // number of timers.
        let store = self.clone();
        let key = session_id.to_string();
        let retain_for = self.policy.retain_after_completion;
        tokio::spawn(async move {
            tokio::time::sleep(retain_for).await;
            store.evict(&key, "retention window expired").await;
        });
    }

    /// Release `session_id`'s entry if its run has finished (its session
    /// ended, `EndSession`). An entry still in flight is kept: evicting it would
    /// orphan the agent that is still working. Answers whether one was released.
    pub async fn release_finished(&self, session_id: &str) -> bool {
        let finished = self
            .entries
            .lock()
            .await
            .get(session_id)
            .is_some_and(|entry| entry.completed_at.is_some() || entry.is_dead());
        if finished {
            self.evict(session_id, "its session ended").await;
        }
        finished
    }

    /// Drop one entry and release whatever it was holding.
    async fn evict(&self, session_id: &str, reason: &str) {
        let removed = self.entries.lock().await.remove(session_id);
        if let Some(entry) = removed {
            debug!(
                component = "agent-result-retention",
                session_id = %session_id,
                reason = %reason,
                "evicted a retained agent result"
            );
            self.release_activity(entry.holds_activity).await;
        }
    }

    /// Drop already-completed entries, oldest completion first, until `done`
    /// holds or there is nothing left to drop.
    ///
    /// Only completed entries are candidates: evicting an in-flight run would
    /// orphan the agent that is still working.
    ///
    /// Activity reservations for the evicted entries are deliberately NOT
    /// released here — the caller holds the map lock, and an over-held
    /// idle-shutdown reservation only keeps the daemon up slightly longer, which
    /// is the safe direction. Each such entry's TTL task still runs and
    /// releases it.
    fn evict_completed_until(
        entries: &mut HashMap<String, RetainedRun>,
        done: impl Fn(&HashMap<String, RetainedRun>) -> bool,
    ) {
        while !done(entries) {
            let oldest = entries
                .iter()
                .filter_map(|(key, entry)| entry.completed_at.map(|at| (at, key.clone())))
                .min_by_key(|(at, _)| *at)
                .map(|(_, key)| key);
            match oldest {
                Some(key) => {
                    warn!(
                        component = "agent-result-retention",
                        session_id = %key,
                        "evicting a buffered agent result early to stay inside the retention \
                         bounds; a reattach for it will be told the result is no longer retained"
                    );
                    entries.remove(&key);
                }
                None => return,
            }
        }
    }

    async fn reserve_activity(&self) {
        if let Some(activity) = self.activity.as_ref() {
            activity.lock().await.begin_pull_rpc(Instant::now());
        }
    }

    async fn release_activity(&self, held: bool) {
        if !held {
            return;
        }
        if let Some(activity) = self.activity.as_ref() {
            activity.lock().await.finish_pull_rpc(Instant::now());
        }
    }

    /// Number of tracked runs. Test/diagnostic accessor.
    pub async fn tracked(&self) -> usize {
        self.entries.lock().await.len()
    }
}

fn serialized_len(outcome: &RunOutcome) -> usize {
    match outcome {
        Ok(payload) => serde_json::to_vec(payload).map(|bytes| bytes.len()).unwrap_or(0),
        Err(err) => serde_json::to_vec(err).map(|bytes| bytes.len()).unwrap_or(0),
    }
}

/// A [`LocalServices`] decorator that gives `ExecuteAgent` connection-independent
/// lifetime and answers `AwaitAgentResult` from the retention store.
///
/// Every other method delegates unchanged: retention is only meaningful for the
/// one long-running, non-idempotent verb whose result cannot be recomputed.
pub struct RetainingLocalServices {
    inner: Arc<dyn LocalServices>,
    retention: Arc<AgentResultRetention>,
}

impl RetainingLocalServices {
    pub fn new(inner: Arc<dyn LocalServices>, retention: Arc<AgentResultRetention>) -> Self {
        Self { inner, retention }
    }
}

#[async_trait]
impl LocalServices for RetainingLocalServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        self.inner.get_session_diff(session_id).await
    }

    async fn get_session_diff_path(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionDiffPathPayload, PullRpcError> {
        self.inner.get_session_diff_path(session_id, path).await
    }

    async fn read_session_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionFilePayload, PullRpcError> {
        self.inner.read_session_file(session_id, path).await
    }

    async fn list_branches(
        &self,
        workspace_path: Option<&str>,
    ) -> Result<BranchesPayload, PullRpcError> {
        self.inner.list_branches(workspace_path).await
    }

    async fn branch_status(&self, branch_id: &str) -> Result<BranchStatusPayload, PullRpcError> {
        self.inner.branch_status(branch_id).await
    }

    async fn branch_diff(
        &self,
        branch_id: &str,
        against: Option<&str>,
    ) -> Result<BranchDiffPayload, PullRpcError> {
        self.inner.branch_diff(branch_id, against).await
    }

    async fn read_branch_file(
        &self,
        branch_id: &str,
        path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        self.inner.read_branch_file(branch_id, path).await
    }

    async fn write_branch_file(
        &self,
        branch_id: &str,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        self.inner.write_branch_file(branch_id, path, bytes).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        since: Option<u64>,
        until: Option<u64>,
        limit: Option<u32>,
    ) -> Result<SessionLogsPayload, PullRpcError> {
        self.inner.get_session_logs(session_id, since, until, limit).await
    }

    async fn get_recording_moments(
        &self,
        session_id: &str,
    ) -> Result<RecordingRpcPayload, PullRpcError> {
        self.inner.get_recording_moments(session_id).await
    }

    async fn recording_seek(
        &self,
        session_id: &str,
        request_json: &str,
    ) -> Result<RecordingRpcPayload, PullRpcError> {
        self.inner.recording_seek(session_id, request_json).await
    }

    async fn get_recording_history(
        &self,
        session_id: &str,
        query_json: &str,
    ) -> Result<RecordingRpcPayload, PullRpcError> {
        self.inner.get_recording_history(session_id, query_json).await
    }

    async fn on_heartbeat(&self, executor_id: &str) {
        self.inner.on_heartbeat(executor_id).await;
    }

    async fn workspace(
        &self,
        session_id: &str,
        root: &str,
        op: ah_executor_control_proto::WorkspaceOp,
    ) -> Result<ah_executor_control_proto::WorkspaceResult, PullRpcError> {
        self.inner.workspace(session_id, root, op).await
    }

    async fn on_goodbye(&self, executor_id: &str, reason: &str) {
        self.inner.on_goodbye(executor_id, reason).await;
    }

    async fn execute_operation(
        &self,
        request: ah_executor_control_proto::OperationExecutionRequest,
    ) -> Result<ah_executor_control_proto::OperationExitPayload, PullRpcError> {
        // An operation's program runs in a task of its own on the executor
        // (`crate::server::operation_runner`), and its journaled result is
        // what a redelivery returns: no retention of its own is needed.
        self.inner.execute_operation(request).await
    }

    async fn cancel_operation(&self, session_id: &str) -> Result<(), PullRpcError> {
        self.inner.cancel_operation(session_id).await
    }

    async fn resume_agent(
        &self,
        request: ah_executor_control_proto::ResumeAgentRequest,
    ) -> Result<ah_executor_control_proto::ResumeAgentPayload, PullRpcError> {
        // A resume is journaled like an operation (a non-idempotent verb), and
        // its journaled result is what a redelivery returns.
        self.inner.resume_agent(request).await
    }

    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        // Retention is keyed by the host-assigned session id. A caller that
        // omits it (legacy hosts, per the `ExecuteAgent.session_id` docs) gets
        // the pre-reattach behaviour, logged: there is no key to fetch the
        // result back by, so buffering it could only leak memory.
        let Some(session_id) = request.session_id.map(ToString::to_string) else {
            warn!(
                component = "agent-result-retention",
                agent = %request.agent,
                "ExecuteAgent arrived without a session_id; running it without reattach retention \
                 (its result cannot outlive the connection it was dispatched on)"
            );
            return self.inner.execute_agent(request).await;
        };
        match self.retention.claim(&session_id).await {
            Claim::Join(join) => {
                // Somebody re-sent ExecuteAgent for a run this executor already
                // owns. Joining it — rather than starting a second agent — is
                // what makes execution at-most-once even under redelivery.
                info!(
                    component = "agent-result-retention",
                    session_id = %session_id,
                    "ExecuteAgent redelivered for an already-tracked run; joining it without \
                     re-executing the agent"
                );
                join.join().await
            }
            Claim::Unretained => self.inner.execute_agent(request).await,
            Claim::Start(slot, join) => {
                // Detach the run from this stream's future. This is the change
                // that stops a connection death from cancelling a working agent
                // (the unfenced dispatcher cancels its dispatch future on peer
                // close; see `pull_rpc_dispatcher::dispatch_until_peer_open`).
                let owned = OwnedExecuteAgentRequest::from_borrowed(&request);
                let inner = self.inner.clone();
                tokio::spawn(async move {
                    let outcome = inner.execute_agent(owned.borrowed()).await;
                    slot.publish(outcome).await;
                });
                join.join().await
            }
        }
    }

    async fn await_agent_result(&self, session_id: &str) -> Result<AgentExitPayload, PullRpcError> {
        self.retention.await_result(session_id).await
    }

    /// The session ended (`EndSession`, D8): its finished result is not
    /// fetched again, so it is released now rather than at the end of the
    /// retention window. A run still in flight keeps its entry; ending it is
    /// what the wrapped services do (a guest-mode host tears its guest down).
    async fn end_session(&self, session_id: &str) -> Result<(), PullRpcError> {
        self.retention.release_finished(session_id).await;
        self.inner.end_session(session_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_executor_control_proto::{
        AGENT_RESULT_NOT_RETAINED_CODE, AgentOutputFile, PullRpcRequest, PullRpcResponse,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    use crate::server::pull_rpc_dispatcher::dispatch;

    fn create_test_log(test_name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from("target/test-logs/ah-cli");
        std::fs::create_dir_all(&dir).expect("create retention test log directory");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let path = dir.join(format!(
            "agent-result-retention-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(
            &path,
            format!("test_name={test_name}\npid={}\n", std::process::id()),
        )
        .expect("write retention test log");
        path
    }

    fn agent_exit_fixture() -> AgentExitPayload {
        AgentExitPayload {
            exit_code: 7,
            stdout: "review complete: 1 vulnerability fixed\n".to_string(),
            stderr: "warning: 1 unused import\n".to_string(),
            output_files: vec![AgentOutputFile {
                path: "target/ah-review/report.json".to_string(),
                content_base64: "eyJmaW5kaW5ncyI6MX0=".to_string(),
                error: None,
            }],
        }
    }

    /// A `LocalServices` whose `execute_agent` counts its invocations — the
    /// side-effect counter that proves at-most-once execution — and does not
    /// finish until released.
    struct CountingAgentService {
        runs: Arc<AtomicUsize>,
        started: Arc<Notify>,
        release: Arc<Notify>,
        payload: AgentExitPayload,
    }

    impl CountingAgentService {
        fn new() -> Self {
            Self {
                runs: Arc::new(AtomicUsize::new(0)),
                started: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
                payload: agent_exit_fixture(),
            }
        }
    }

    #[async_trait]
    impl LocalServices for CountingAgentService {
        async fn get_session_diff(
            &self,
            _session_id: &str,
        ) -> Result<SessionDiffPayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn read_branch_file(
            &self,
            _branch_id: &str,
            _path: &str,
        ) -> Result<BranchFilePayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn write_branch_file(
            &self,
            _branch_id: &str,
            _path: &str,
            _bytes: Vec<u8>,
        ) -> Result<BranchFileWrittenPayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn execute_agent(
            &self,
            _request: ExecuteAgentRequest<'_>,
        ) -> Result<AgentExitPayload, PullRpcError> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            // `notify_one` stores a permit when nobody is waiting yet;
            // `notify_waiters` does not, so a test that reached
            // `started.notified()` a moment after this line (or a release sent
            // before the next line registers) lost the wakeup and timed out.
            // Every test runs exactly one agent execution.
            self.started.notify_one();
            self.release.notified().await;
            Ok(self.payload.clone())
        }
    }

    fn execute_agent_request(session_id: &str) -> PullRpcRequest {
        PullRpcRequest::ExecuteAgent {
            session_id: Some(session_id.to_string()),
            agent: "claude".to_string(),
            prompt: Some("review this repository".to_string()),
            cwd: Some("/workspace".to_string()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: vec!["target/ah-review/report.json".to_string()],
            prompt_snapshot: None,
            session_deadline_unix: None,
        }
    }

    fn retaining(
        inner: Arc<dyn LocalServices>,
        policy: RetentionPolicy,
    ) -> (RetainingLocalServices, Arc<AgentResultRetention>) {
        let retention = Arc::new(AgentResultRetention::new(policy));
        (
            RetainingLocalServices::new(inner, retention.clone()),
            retention,
        )
    }

    /// THE regression test for the campaign failure: the dispatch that carried
    /// `ExecuteAgent` is cancelled mid-run (what a dead QUIC connection does to
    /// the stream handler), and the agent's full result is still recoverable
    /// afterwards through `AwaitAgentResult` — exit code, both streams and the
    /// collected output files.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_cancelled_dispatch_still_yields_the_agents_full_result_on_reattach() {
        let log = create_test_log("cancelled-dispatch-still-yields-full-result");
        let service = Arc::new(CountingAgentService::new());
        let runs = service.runs.clone();
        let started = service.started.clone();
        let release = service.release.clone();
        let expected = service.payload.clone();
        let (services, retention) = retaining(service, RetentionPolicy::production());

        // Dispatch, then cancel the dispatch while the agent is still working.
        let started_signal = started.notified();
        tokio::pin!(started_signal);
        {
            let dispatching = dispatch(&services, execute_agent_request("vm-session-reattach"));
            tokio::pin!(dispatching);
            tokio::select! {
                _ = &mut dispatching => panic!(
                    "the fixture agent must not finish before it is released; log={}",
                    log.display()
                ),
                _ = &mut started_signal => {}
            }
            // `dispatching` is dropped here: the connection died.
        }

        assert_eq!(
            retention.tracked().await,
            1,
            "the detached run must still be tracked after the dispatch was cancelled; log={}",
            log.display()
        );

        // The agent finishes with nobody listening on the original connection.
        release.notify_one();

        // The server reattaches on a new connection and fetches the result.
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            dispatch(
                &services,
                PullRpcRequest::AwaitAgentResult {
                    session_id: "vm-session-reattach".to_string(),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "AwaitAgentResult hung instead of returning the buffered result; log={}",
                log.display()
            )
        });

        match response {
            PullRpcResponse::AgentExited(got) => assert_eq!(
                got,
                expected,
                "the buffered result must carry the agent's exit code, both streams and every \
                 collected output file; log={}",
                log.display()
            ),
            other => panic!(
                "reattach returned {other:?} instead of the buffered agent result; log={}",
                log.display()
            ),
        }
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "the agent must be executed EXACTLY once across a reattach; log={}",
            log.display()
        );
    }

    /// Reattach must never start a second agent, even if a caller re-sends the
    /// `ExecuteAgent` request itself rather than the fetch verb.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_redelivered_execute_agent_joins_the_running_agent_instead_of_starting_another() {
        let log = create_test_log("redelivered-execute-agent-joins-the-running-agent");
        let service = Arc::new(CountingAgentService::new());
        let runs = service.runs.clone();
        let started = service.started.clone();
        let release = service.release.clone();
        let expected = service.payload.clone();
        let (services, _retention) = retaining(service, RetentionPolicy::production());
        let services = Arc::new(services);

        let first = {
            let services = services.clone();
            tokio::spawn(async move {
                dispatch(services.as_ref(), execute_agent_request("vm-session-dup")).await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap_or_else(|_| panic!("agent never started; log={}", log.display()));

        let second = {
            let services = services.clone();
            tokio::spawn(async move {
                dispatch(services.as_ref(), execute_agent_request("vm-session-dup")).await
            })
        };
        // Give the redelivery a chance to (wrongly) start a second run.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "a redelivered ExecuteAgent must join the running agent, not start a second; log={}",
            log.display()
        );

        release.notify_one();
        for (label, handle) in [("first", first), ("second", second)] {
            let response = tokio::time::timeout(Duration::from_secs(10), handle)
                .await
                .unwrap_or_else(|_| panic!("{label} dispatch hung; log={}", log.display()))
                .unwrap_or_else(|err| panic!("{label} dispatch task failed: {err}"));
            match response {
                PullRpcResponse::AgentExited(got) => assert_eq!(
                    got,
                    expected,
                    "{label} caller must receive the single run's result; log={}",
                    log.display()
                ),
                other => panic!("{label} caller received {other:?}; log={}", log.display()),
            }
        }
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "the agent must still have run exactly once after both callers returned; log={}",
            log.display()
        );
    }

    /// The identity boundary on the executor side: a fetch names the session it
    /// wants, and a session this executor is not holding a result for is
    /// refused — it never falls back to "whatever result I happen to have".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_fetch_for_another_session_is_refused_and_leaks_no_result() {
        let log = create_test_log("fetch-for-another-session-is-refused");
        let service = Arc::new(CountingAgentService::new());
        let started = service.started.clone();
        let release = service.release.clone();
        let secret = service.payload.clone();
        let (services, _retention) = retaining(service, RetentionPolicy::production());
        let services = Arc::new(services);

        let owner = {
            let services = services.clone();
            tokio::spawn(async move {
                dispatch(
                    services.as_ref(),
                    execute_agent_request("vm-session-victim"),
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap_or_else(|_| panic!("agent never started; log={}", log.display()));
        release.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(10), owner)
            .await
            .unwrap_or_else(|_| panic!("owner dispatch hung; log={}", log.display()));

        // The rightful session IS served — so a refusal below is the boundary
        // doing its job, not retention being absent.
        let rightful = dispatch(
            services.as_ref(),
            PullRpcRequest::AwaitAgentResult {
                session_id: "vm-session-victim".to_string(),
            },
        )
        .await;
        assert!(
            matches!(rightful, PullRpcResponse::AgentExited(_)),
            "the owning session's fetch must succeed, got {rightful:?}; log={}",
            log.display()
        );

        let response = tokio::time::timeout(
            Duration::from_secs(5),
            dispatch(
                services.as_ref(),
                PullRpcRequest::AwaitAgentResult {
                    session_id: "vm-session-attacker".to_string(),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "a fetch for an unknown session hung instead of being refused; log={}",
                log.display()
            )
        });

        match response {
            PullRpcResponse::Error(err) => {
                assert_eq!(
                    err.code,
                    AGENT_RESULT_NOT_RETAINED_CODE,
                    "log={}",
                    log.display()
                );
                assert!(
                    !err.message.contains(&secret.stdout),
                    "the refusal must not leak the other session's output; log={}",
                    log.display()
                );
            }
            PullRpcResponse::AgentExited(got) => panic!(
                "a fetch for session 'vm-session-attacker' was served another session's result \
                 (exit_code={}); log={}",
                got.exit_code,
                log.display()
            ),
            other => panic!("unexpected response {other:?}; log={}", log.display()),
        }
    }

    /// Bounded lifetime: after the retention window expires the fetch fails
    /// clearly and promptly rather than hanging.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_result_is_no_longer_fetchable_after_its_retention_window() {
        let log = create_test_log("result-not-fetchable-after-retention-window");
        let service = Arc::new(CountingAgentService::new());
        let started = service.started.clone();
        let release = service.release.clone();
        let (services, retention) = retaining(
            service,
            RetentionPolicy::production().with_retain_after_completion(Duration::from_millis(150)),
        );
        let services = Arc::new(services);

        let owner = {
            let services = services.clone();
            tokio::spawn(async move {
                dispatch(
                    services.as_ref(),
                    execute_agent_request("vm-session-expiry"),
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap_or_else(|_| panic!("agent never started; log={}", log.display()));
        release.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(10), owner)
            .await
            .unwrap_or_else(|_| panic!("owner dispatch hung; log={}", log.display()));

        // It must be fetchable BEFORE the window expires — otherwise this test
        // would pass on a build with no retention at all.
        let before = dispatch(
            services.as_ref(),
            PullRpcRequest::AwaitAgentResult {
                session_id: "vm-session-expiry".to_string(),
            },
        )
        .await;
        assert!(
            matches!(before, PullRpcResponse::AgentExited(_)),
            "the result must be fetchable inside the retention window, got {before:?}; log={}",
            log.display()
        );

        // Wait for the eviction timer, with generous slack for a loaded CI host.
        let deadline = Instant::now() + Duration::from_secs(10);
        while retention.tracked().await != 0 {
            assert!(
                Instant::now() < deadline,
                "the retention entry was never evicted; log={}",
                log.display()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let response = tokio::time::timeout(
            Duration::from_secs(5),
            dispatch(
                services.as_ref(),
                PullRpcRequest::AwaitAgentResult {
                    session_id: "vm-session-expiry".to_string(),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "a fetch after the retention window hung instead of failing; log={}",
                log.display()
            )
        });
        match response {
            PullRpcResponse::Error(err) => {
                assert_eq!(
                    err.code,
                    AGENT_RESULT_NOT_RETAINED_CODE,
                    "log={}",
                    log.display()
                );
                assert!(
                    err.message.contains("retention window"),
                    "the refusal must say why: {}; log={}",
                    err.message,
                    log.display()
                );
            }
            other => panic!(
                "an expired retention entry produced {other:?}; log={}",
                log.display()
            ),
        }
    }

    /// Bounded size: a payload above the per-entry cap is reported as such on
    /// reattach instead of being buffered (or silently lost).
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn an_oversized_result_is_reported_rather_than_buffered() {
        let log = create_test_log("oversized-result-is-reported");
        let service = Arc::new(CountingAgentService::new());
        let started = service.started.clone();
        let release = service.release.clone();
        let (services, _retention) = retaining(
            service,
            RetentionPolicy::production().with_max_entry_bytes(16),
        );
        let services = Arc::new(services);

        let owner = {
            let services = services.clone();
            tokio::spawn(async move {
                dispatch(
                    services.as_ref(),
                    execute_agent_request("vm-session-oversize"),
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap_or_else(|_| panic!("agent never started; log={}", log.display()));
        release.notify_one();
        // The ORIGINAL dispatch still gets the real result — the cap governs the
        // buffered copy, not the live delivery.
        let live = tokio::time::timeout(Duration::from_secs(10), owner)
            .await
            .unwrap_or_else(|_| panic!("owner dispatch hung; log={}", log.display()))
            .expect("owner dispatch task");
        assert!(
            matches!(live, PullRpcResponse::AgentExited(_)),
            "the live delivery must be unaffected by the retention cap; log={}",
            log.display()
        );

        let response = dispatch(
            services.as_ref(),
            PullRpcRequest::AwaitAgentResult {
                session_id: "vm-session-oversize".to_string(),
            },
        )
        .await;
        match response {
            PullRpcResponse::Error(err) => {
                assert_eq!(
                    err.code,
                    AGENT_RESULT_NOT_RETAINED_CODE,
                    "log={}",
                    log.display()
                );
                assert!(
                    err.message.contains("retention cap"),
                    "the refusal must name the cap: {}; log={}",
                    err.message,
                    log.display()
                );
            }
            other => panic!(
                "an oversized result produced {other:?} on reattach; log={}",
                log.display()
            ),
        }
    }

    /// An undecorated `LocalServices` — which is what an executor build without
    /// retention amounts to — answers the fetch with a structured
    /// `not_implemented` rather than hanging or panicking.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_executor_without_retention_refuses_the_fetch_structurally() {
        let log = create_test_log("executor-without-retention-refuses-fetch");
        let service = CountingAgentService::new();
        let response = dispatch(
            &service,
            PullRpcRequest::AwaitAgentResult {
                session_id: "vm-session-legacy".to_string(),
            },
        )
        .await;
        match response {
            PullRpcResponse::Error(err) => {
                assert_eq!(err.code, "not_implemented", "log={}", log.display())
            }
            other => panic!(
                "an executor without retention produced {other:?}; log={}",
                log.display()
            ),
        }
    }
}
