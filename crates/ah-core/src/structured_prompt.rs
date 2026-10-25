// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Race-safe registration and delivery for structured follow-up prompts.
//!
//! A prompt subscriber is a launcher-side socket writer that understands
//! [`TaskManagerMessage::SendPromptOperation`](crate::task_manager_wire::TaskManagerMessage::SendPromptOperation).
//! Merely having a recorder connection is deliberately not enough: recorders
//! consume raw terminal controls and do not turn `SendPrompt` into an agent
//! turn. Delivery succeeds only after at least one registered subscriber has
//! acknowledged acceptance by the interactive ACP consumer.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex as StdMutex, Weak},
    time::Duration,
};

use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex, mpsc, oneshot},
    time::timeout,
};

use crate::task_manager_wire::{
    PromptDeliveryAckPayload, PromptOperationPayload, TaskManagerMessage,
};

/// Maximum time a local IPC writer may spend completing one `SendPrompt`
/// frame. The acknowledgement wait is bounded separately so a buggy writer
/// that never completes its oneshot cannot hang a delivery caller either.
const PROMPT_FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const PROMPT_ACKNOWLEDGEMENT_TIMEOUT: Duration = Duration::from_secs(6);
const PROMPT_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(12);
const PROMPT_SUBSCRIBER_QUEUE_CAPACITY: usize = 1;
const PROMPT_OPERATION_REPLAY_CAPACITY: usize = 256;

/// A structured prompt waiting to be written to one subscriber socket.
///
/// The socket writer must complete `written` only after the full wire frame has
/// been written. This prevents callers from reporting success merely because a
/// message entered an in-process queue.
#[derive(Debug)]
pub struct PromptWriteRequest {
    pub operation_id: String,
    pub prompt: Vec<u8>,
    pub completed: oneshot::Sender<PromptWriteOutcome>,
}

/// Result observed by the socket owner for one prompt request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptWriteOutcome {
    Accepted,
    ExplicitlyRejected(String),
    Ambiguous(String),
}

impl PromptWriteOutcome {
    /// Encode the consumer result in the stable task-manager acknowledgement
    /// fields. `2` is deliberately reserved for outcomes that may have crossed
    /// the ACP dispatch boundary and therefore must not be retried blindly.
    pub fn acknowledgement_fields(&self) -> (u8, Vec<u8>) {
        match self {
            Self::Accepted => (1, Vec::new()),
            Self::ExplicitlyRejected(detail) => (0, detail.as_bytes().to_vec()),
            Self::Ambiguous(detail) => (2, detail.as_bytes().to_vec()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompletedPromptOperation {
    payload_digest: [u8; 32],
    outcome: PromptWriteOutcome,
}

#[derive(Debug, Default)]
struct PromptOperationReplayState {
    completed: HashMap<String, CompletedPromptOperation>,
    insertion_order: VecDeque<String>,
}

/// Result of consulting a launcher's completed-operation replay cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptOperationReplay {
    /// This stable operation has not completed in the current launcher process.
    Fresh,
    /// The same operation and payload already crossed the dispatch boundary.
    Completed(PromptWriteOutcome),
    /// A peer reused a stable id for different input. Dispatching either value
    /// would make reconciliation dishonest, so the launcher must quarantine it.
    PayloadConflict,
}

/// Bounded process-lifetime deduplication for real structured-prompt launchers.
///
/// Accepted and ambiguous operations are remembered so a repeated frame on a
/// replacement socket can return the original acknowledgement without issuing
/// another ACP turn. Explicit pre-dispatch rejection is intentionally not
/// remembered because retrying that same stable operation is safe.
///
/// This cache does not need an on-disk form under the durable delivery
/// protocol: a missing acknowledgement is persisted as `in_flight` and ages to
/// `uncertain`, which is never resent automatically after either process
/// restarts. A reconciler either finalizes it without transport or explicitly
/// proves it was not delivered before rearming the same id.
#[derive(Clone)]
pub struct PromptOperationReplayCache {
    state: Arc<StdMutex<PromptOperationReplayState>>,
    capacity: usize,
}

impl Default for PromptOperationReplayCache {
    fn default() -> Self {
        Self::with_capacity(PROMPT_OPERATION_REPLAY_CAPACITY)
    }
}

impl PromptOperationReplayCache {
    /// Construct a cache with an explicit positive entry bound.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            state: Arc::new(StdMutex::new(PromptOperationReplayState::default())),
            capacity: capacity.max(1),
        }
    }

    fn payload_digest(prompt: &[u8]) -> [u8; 32] {
        Sha256::digest(prompt).into()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PromptOperationReplayState> {
        // A panic in one socket task must not permanently disable prompt
        // replay classification. The standard mutex preserves the contained
        // values when poisoned, so subsequent operations can safely recover.
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Classify a stable operation before dispatch.
    pub fn classify(&self, operation_id: &str, prompt: &[u8]) -> PromptOperationReplay {
        let state = self.lock_state();
        let Some(completed) = state.completed.get(operation_id) else {
            return PromptOperationReplay::Fresh;
        };
        if completed.payload_digest != Self::payload_digest(prompt) {
            return PromptOperationReplay::PayloadConflict;
        }
        PromptOperationReplay::Completed(completed.outcome.clone())
    }

    /// Remember a completed dispatch boundary. Known pre-dispatch rejection is
    /// retryable and is therefore deliberately left out of the cache.
    pub fn record(&self, operation_id: &str, prompt: &[u8], outcome: &PromptWriteOutcome) {
        if matches!(outcome, PromptWriteOutcome::ExplicitlyRejected(_)) {
            return;
        }
        let mut state = self.lock_state();
        if let Some(completed) = state.completed.get_mut(operation_id) {
            if completed.payload_digest == Self::payload_digest(prompt) {
                completed.outcome = outcome.clone();
            }
            return;
        }
        while state.completed.len() >= self.capacity {
            let Some(oldest) = state.insertion_order.pop_front() else {
                break;
            };
            state.completed.remove(&oldest);
        }
        state.insertion_order.push_back(operation_id.to_string());
        state.completed.insert(
            operation_id.to_string(),
            CompletedPromptOperation {
                payload_digest: Self::payload_digest(prompt),
                outcome: outcome.clone(),
            },
        );
    }
}

/// Test-only socket-write primitive used to exercise timeout behavior without
/// pretending that a completed write is a production consumer acknowledgement.
#[cfg(test)]
async fn write_prompt_request<W>(writer: &mut W, request: PromptWriteRequest) -> bool
where
    W: AsyncWrite + Unpin,
{
    let PromptWriteRequest {
        operation_id,
        prompt,
        completed,
    } = request;
    let result = timeout(
        PROMPT_FRAME_WRITE_TIMEOUT,
        TaskManagerMessage::SendPromptOperation(PromptOperationPayload {
            operation_id: operation_id.into_bytes(),
            prompt,
        })
        .write_to(writer),
    )
    .await
    .map_err(|_| {
        format!(
            "subscriber socket write timed out after {} seconds",
            PROMPT_FRAME_WRITE_TIMEOUT.as_secs()
        )
    })
    .and_then(|result| result.map_err(|error| error.to_string()));
    let succeeded = result.is_ok();
    let outcome = match result {
        Ok(()) => PromptWriteOutcome::Accepted,
        Err(error) => PromptWriteOutcome::Ambiguous(error),
    };
    let _ = completed.send(outcome);
    succeeded
}

/// Write a stable prompt operation and wait for the launcher's bounded,
/// full-consumer acknowledgement. A write/read failure after the operation is
/// offered is ambiguous; only a matching negative ack is an explicit rejection.
pub async fn exchange_prompt_request<S>(stream: &mut S, request: PromptWriteRequest) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let PromptWriteRequest {
        operation_id,
        prompt,
        completed,
    } = request;
    let frame = TaskManagerMessage::SendPromptOperation(PromptOperationPayload {
        operation_id: operation_id.as_bytes().to_vec(),
        prompt,
    });
    let outcome = match timeout(PROMPT_FRAME_WRITE_TIMEOUT, frame.write_to(stream)).await {
        Err(_) => PromptWriteOutcome::Ambiguous(format!(
            "subscriber socket write timed out after {} seconds",
            PROMPT_FRAME_WRITE_TIMEOUT.as_secs()
        )),
        Ok(Err(error)) => {
            PromptWriteOutcome::Ambiguous(format!("subscriber socket write failed: {error}"))
        }
        Ok(Ok(())) => match timeout(
            PROMPT_ACKNOWLEDGEMENT_TIMEOUT,
            TaskManagerMessage::read_from(stream),
        )
        .await
        {
            Err(_) => PromptWriteOutcome::Ambiguous(format!(
                "subscriber consumer acknowledgement timed out after {} seconds",
                PROMPT_ACKNOWLEDGEMENT_TIMEOUT.as_secs()
            )),
            Ok(Err(error)) => PromptWriteOutcome::Ambiguous(format!(
                "subscriber consumer acknowledgement failed: {error}"
            )),
            Ok(Ok(TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                operation_id: ack_id,
                accepted,
                detail,
            }))) => match String::from_utf8(ack_id) {
                Ok(ack_id) if ack_id == operation_id => {
                    let detail = String::from_utf8_lossy(&detail).into_owned();
                    match accepted {
                        1 => PromptWriteOutcome::Accepted,
                        0 => PromptWriteOutcome::ExplicitlyRejected(detail),
                        2 => PromptWriteOutcome::Ambiguous(if detail.is_empty() {
                            "subscriber reported an ambiguous dispatch outcome".to_string()
                        } else {
                            detail
                        }),
                        other => PromptWriteOutcome::Ambiguous(format!(
                            "subscriber acknowledgement has invalid accepted flag {other}"
                        )),
                    }
                }
                Ok(ack_id) => PromptWriteOutcome::Ambiguous(format!(
                    "subscriber acknowledged operation {ack_id:?}, expected {operation_id:?}"
                )),
                Err(error) => PromptWriteOutcome::Ambiguous(format!(
                    "subscriber acknowledgement operation id is not UTF-8: {error}"
                )),
            },
            Ok(Ok(other)) => PromptWriteOutcome::Ambiguous(format!(
                "subscriber returned unexpected acknowledgement frame: {other:?}"
            )),
        },
    };
    let accepted = outcome == PromptWriteOutcome::Accepted;
    let _ = completed.send(outcome);
    accepted
}

/// Stable structured-prompt delivery failures shared by task-manager backends.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StructuredPromptDeliveryError {
    #[error(
        "structured prompt delivery is unavailable for session {session_id}: no live prompt subscriber"
    )]
    Unavailable { session_id: String },

    #[error("structured prompt delivery failed for session {session_id}: {detail}")]
    DeliveryFailed { session_id: String, detail: String },

    #[error("structured prompt was explicitly rejected for session {session_id}: {detail}")]
    Rejected { session_id: String, detail: String },

    #[error("structured prompt delivery outcome is uncertain for session {session_id}: {detail}")]
    Ambiguous { session_id: String, detail: String },
}

impl StructuredPromptDeliveryError {
    pub fn unavailable(session_id: impl Into<String>) -> Self {
        Self::Unavailable {
            session_id: session_id.into(),
        }
    }
}

#[derive(Clone)]
struct PromptSubscriber {
    id: u64,
    sender: mpsc::Sender<PromptWriteRequest>,
}

#[derive(Default)]
struct RegistryState {
    next_id: u64,
    subscribers: HashMap<String, Vec<PromptSubscriber>>,
}

/// Per-session prompt subscribers with explicit readiness and write completion.
#[derive(Clone, Default)]
pub struct PromptSubscriberRegistry {
    state: Arc<Mutex<RegistryState>>,
    delivery_locks: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
}

impl PromptSubscriberRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the exclusive structured-prompt consumer for a session.
    ///
    /// Registration is a readiness lease, not a broadcast subscription. A new
    /// launcher supersedes the previous sender immediately; dropping that
    /// sender closes the old handler's receiver. This prevents overlapping
    /// launchers from both executing one non-idempotent ACP turn.
    pub async fn register(
        &self,
        session_id: impl Into<String>,
    ) -> (u64, mpsc::Receiver<PromptWriteRequest>) {
        let session_id = session_id.into();
        let (sender, receiver) = mpsc::channel(PROMPT_SUBSCRIBER_QUEUE_CAPACITY);
        let mut state = self.state.lock().await;
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.subscribers.insert(session_id, vec![PromptSubscriber { id, sender }]);
        (id, receiver)
    }

    /// Remove a subscriber if it still owns the session readiness lease.
    pub async fn unregister(&self, session_id: &str, subscriber_id: u64) {
        let mut state = self.state.lock().await;
        if let Some(subscribers) = state.subscribers.get_mut(session_id) {
            subscribers.retain(|subscriber| subscriber.id != subscriber_id);
            if subscribers.is_empty() {
                state.subscribers.remove(session_id);
            }
        }
    }

    /// Revoke the current readiness lease for a session.
    ///
    /// An operator reconciliation of `not_delivered` must discard the
    /// launcher's process-local accepted/ambiguous replay knowledge before the
    /// same durable operation can be attempted again. Dropping the registry
    /// sender closes the reverse socket handler; the launcher then terminates
    /// or reconnects with a fresh bounded replay cache.
    pub async fn revoke(&self, session_id: &str) -> bool {
        self.state.lock().await.subscribers.remove(session_id).is_some()
    }

    /// Whether at least one non-closed structured consumer is registered now.
    ///
    /// This is an explicit capability snapshot for synchronous capability
    /// surfaces. [`Self::send_prompt`] performs the authoritative check again,
    /// so a disconnect between the snapshot and the write is still reported.
    pub async fn is_ready(&self, session_id: &str) -> bool {
        let mut state = self.state.lock().await;
        let Some(subscribers) = state.subscribers.get_mut(session_id) else {
            return false;
        };
        subscribers.retain(|subscriber| !subscriber.sender.is_closed());
        let ready = !subscribers.is_empty();
        if !ready {
            state.subscribers.remove(session_id);
        }
        ready
    }

    async fn delivery_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.delivery_locks.lock().await;
        if let Some(lock) = locks.get(session_id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(session_id.to_string(), Arc::downgrade(&lock));
        lock
    }

    async fn remove_idle_delivery_lock(&self, session_id: &str, lock: &Arc<Mutex<()>>) {
        if Arc::strong_count(lock) != 1 {
            return;
        }
        let candidate = Arc::downgrade(lock);
        let mut locks = self.delivery_locks.lock().await;
        if Arc::strong_count(lock) == 1
            && locks
                .get(session_id)
                .is_some_and(|registered| Weak::ptr_eq(registered, &candidate))
        {
            locks.remove(session_id);
        }
    }

    /// Compatibility entry point for callers without an existing durable id.
    /// A fresh id is stable for this one invocation; durable callers should use
    /// [`Self::send_prompt_operation`].
    pub async fn send_prompt(
        &self,
        session_id: &str,
        prompt: Vec<u8>,
    ) -> Result<(), StructuredPromptDeliveryError> {
        self.send_prompt_operation(session_id, &uuid::Uuid::new_v4().to_string(), prompt)
            .await
    }

    /// Send a stable prompt operation to the session's exclusive consumer.
    /// Success requires that consumer's matching acknowledgement. A failed
    /// consumer is pruned before the result is returned.
    pub async fn send_prompt_operation(
        &self,
        session_id: &str,
        operation_id: &str,
        prompt: Vec<u8>,
    ) -> Result<(), StructuredPromptDeliveryError> {
        // A subscriber has one sequential socket writer. Serialize deliveries
        // per session so an acknowledgement deadline never starts while a
        // previous request is merely ahead of it in the writer queue. Without
        // this gate, a timed-out queued request could still be written later,
        // producing a false failure followed by an unrecorded agent turn.
        let delivery_lock = self.delivery_lock(session_id).await;
        let delivery_guard = delivery_lock.lock().await;
        let result = self.send_prompt_serialized(session_id, operation_id, prompt).await;
        drop(delivery_guard);
        self.remove_idle_delivery_lock(session_id, &delivery_lock).await;
        result
    }

    async fn send_prompt_serialized(
        &self,
        session_id: &str,
        operation_id: &str,
        prompt: Vec<u8>,
    ) -> Result<(), StructuredPromptDeliveryError> {
        let target = {
            let mut state = self.state.lock().await;
            let Some(subscribers) = state.subscribers.get_mut(session_id) else {
                return Err(StructuredPromptDeliveryError::unavailable(session_id));
            };
            subscribers.retain(|subscriber| !subscriber.sender.is_closed());
            let target = subscribers.last().cloned();
            if target.is_none() {
                state.subscribers.remove(session_id);
                return Err(StructuredPromptDeliveryError::unavailable(session_id));
            }
            target.expect("exclusive subscriber checked above")
        };

        let (completed, acknowledged) = oneshot::channel();
        let outcome = match target.sender.try_send(PromptWriteRequest {
            operation_id: operation_id.to_string(),
            prompt,
            completed,
        }) {
            Ok(()) => {
                // The socket owner independently bounds both the complete
                // frame write and consumer acknowledgement. Give that
                // exchange its full deadline: using only the acknowledgement
                // deadline here could return uncertainty while a bounded
                // frame write was still in progress, after which the agent
                // could accept an operation the caller had abandoned.
                timeout(PROMPT_EXCHANGE_TIMEOUT, acknowledged).await.map_or_else(
                    |_| {
                        PromptWriteOutcome::Ambiguous(format!(
                            "subscriber writer did not complete the exchange within {} seconds",
                            PROMPT_EXCHANGE_TIMEOUT.as_secs()
                        ))
                    },
                    |result| {
                        result.unwrap_or_else(|_| {
                            PromptWriteOutcome::Ambiguous(
                                "subscriber writer closed before acknowledging the frame"
                                    .to_string(),
                            )
                        })
                    },
                )
            }
            Err(mpsc::error::TrySendError::Closed(_)) => PromptWriteOutcome::ExplicitlyRejected(
                "subscriber channel closed before enqueue".to_string(),
            ),
            Err(mpsc::error::TrySendError::Full(_)) => PromptWriteOutcome::ExplicitlyRejected(
                "subscriber backpressure queue is full".to_string(),
            ),
        };

        if outcome != PromptWriteOutcome::Accepted {
            let mut state = self.state.lock().await;
            if let Some(subscribers) = state.subscribers.get_mut(session_id) {
                subscribers.retain(|subscriber| subscriber.id != target.id);
                if subscribers.is_empty() {
                    state.subscribers.remove(session_id);
                }
            }
        }

        match outcome {
            PromptWriteOutcome::Accepted => Ok(()),
            PromptWriteOutcome::Ambiguous(detail) => {
                Err(StructuredPromptDeliveryError::Ambiguous {
                    session_id: session_id.to_string(),
                    detail: format!("subscriber {}: {detail}", target.id),
                })
            }
            PromptWriteOutcome::ExplicitlyRejected(detail) => {
                Err(StructuredPromptDeliveryError::Rejected {
                    session_id: session_id.to_string(),
                    detail: format!("subscriber {}: {detail}", target.id),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    struct FailureLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-core-structured-prompt-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create structured-prompt test log");
            Self { path, file }
        }
    }

    impl Drop for FailureLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launcher_replay_cache_deduplicates_terminal_operations_and_bounds_memory() {
        let mut log = FailureLog::new("launcher-replay-cache");
        let cache = PromptOperationReplayCache::with_capacity(2);

        let fresh = cache.classify("operation-1", b"first prompt");
        cache.record(
            "operation-1",
            b"first prompt",
            &PromptWriteOutcome::Accepted,
        );
        let accepted_replay = cache.classify("operation-1", b"first prompt");
        let conflicting_replay = cache.classify("operation-1", b"changed prompt");

        cache.record(
            "retryable-rejection",
            b"retry me",
            &PromptWriteOutcome::ExplicitlyRejected("queue full".to_string()),
        );
        let rejected_replay = cache.classify("retryable-rejection", b"retry me");

        cache.record(
            "operation-2",
            b"second prompt",
            &PromptWriteOutcome::Ambiguous("ack lost after dispatch".to_string()),
        );
        cache.record(
            "operation-3",
            b"third prompt",
            &PromptWriteOutcome::Accepted,
        );
        let evicted = cache.classify("operation-1", b"first prompt");
        let ambiguous_replay = cache.classify("operation-2", b"second prompt");

        let _ = writeln!(
            log.file,
            "fresh={fresh:?} accepted_replay={accepted_replay:?} \
             conflicting_replay={conflicting_replay:?} rejected_replay={rejected_replay:?} \
             evicted={evicted:?} ambiguous_replay={ambiguous_replay:?}"
        );

        assert_eq!(fresh, PromptOperationReplay::Fresh);
        assert_eq!(
            accepted_replay,
            PromptOperationReplay::Completed(PromptWriteOutcome::Accepted)
        );
        assert_eq!(conflicting_replay, PromptOperationReplay::PayloadConflict);
        assert_eq!(rejected_replay, PromptOperationReplay::Fresh);
        assert_eq!(evicted, PromptOperationReplay::Fresh);
        assert_eq!(
            ambiguous_replay,
            PromptOperationReplay::Completed(PromptWriteOutcome::Ambiguous(
                "ack lost after dispatch".to_string()
            ))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launcher_replay_cache_recovers_from_mutex_poisoning() {
        let mut log = FailureLog::new("launcher-replay-cache-poison");
        let cache = PromptOperationReplayCache::with_capacity(2);
        let poison_target = cache.clone();
        let panic_result = std::thread::spawn(move || {
            let _guard = poison_target.state.lock().expect("lock cache before poisoning");
            panic!("inject replay-cache panic");
        })
        .join();

        cache.record(
            "operation-after-poison",
            b"prompt",
            &PromptWriteOutcome::Accepted,
        );
        let replay = cache.classify("operation-after-poison", b"prompt");
        let _ = writeln!(log.file, "panic={panic_result:?} replay={replay:?}");

        assert!(panic_result.is_err(), "test must poison the mutex");
        assert_eq!(
            replay,
            PromptOperationReplay::Completed(PromptWriteOutcome::Accepted)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn missing_prompt_subscriber_is_unavailable() {
        let mut log = FailureLog::new("missing-subscriber");
        let registry = PromptSubscriberRegistry::new();

        let result = registry.send_prompt("direct-session", b"follow up".to_vec()).await;
        let _ = writeln!(log.file, "result={result:?}");

        assert_eq!(
            result,
            Err(StructuredPromptDeliveryError::Unavailable {
                session_id: "direct-session".to_string()
            })
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn closed_prompt_subscriber_is_pruned_and_unavailable() {
        let mut log = FailureLog::new("closed-subscriber");
        let registry = PromptSubscriberRegistry::new();
        let (_id, receiver) = registry.register("closed-session").await;
        drop(receiver);

        let ready = registry.is_ready("closed-session").await;
        let result = registry.send_prompt("closed-session", b"follow up".to_vec()).await;
        let _ = writeln!(log.file, "ready={ready} result={result:?}");

        assert!(!ready);
        assert!(matches!(
            result,
            Err(StructuredPromptDeliveryError::Unavailable { .. })
        ));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn revoked_prompt_subscriber_drops_the_launcher_readiness_lease() {
        let mut log = FailureLog::new("revoked-subscriber");
        let registry = PromptSubscriberRegistry::new();
        let (_id, mut receiver) = registry.register("reconciled-session").await;

        let revoked = registry.revoke("reconciled-session").await;
        let closed = receiver.recv().await;
        let ready = registry.is_ready("reconciled-session").await;
        let delivery = registry
            .send_prompt_operation(
                "reconciled-session",
                "reconciled-operation",
                b"retry after authoritative evidence".to_vec(),
            )
            .await;
        let _ = writeln!(
            log.file,
            "revoked={revoked} receiver={closed:?} ready={ready} delivery={delivery:?}"
        );

        assert!(revoked);
        assert!(closed.is_none(), "revocation must close the launcher queue");
        assert!(!ready);
        assert!(matches!(
            delivery,
            Err(StructuredPromptDeliveryError::Unavailable { .. })
        ));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prompt_subscriber_write_failure_propagates_and_is_pruned() {
        let mut log = FailureLog::new("write-failure");
        let registry = PromptSubscriberRegistry::new();
        let (_id, mut receiver) = registry.register("failed-session").await;
        let writer = tokio::spawn(async move {
            let request = receiver.recv().await.expect("prompt request");
            let _ =
                request.completed.send(PromptWriteOutcome::Ambiguous("broken pipe".to_string()));
        });

        let result = registry.send_prompt("failed-session", b"follow up".to_vec()).await;
        writer.await.expect("writer task");
        let ready_after = registry.is_ready("failed-session").await;
        let _ = writeln!(log.file, "result={result:?} ready_after={ready_after}");

        assert!(matches!(
            result,
            Err(StructuredPromptDeliveryError::Ambiguous { ref detail, .. })
                if detail.contains("broken pipe")
        ));
        assert!(!ready_after, "failed subscriber must be pruned");
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn unacknowledged_prompt_subscriber_is_bounded_and_pruned() {
        let mut log = FailureLog::new("unacknowledged-subscriber");
        let registry = PromptSubscriberRegistry::new();
        let (_id, mut receiver) = registry.register("hung-session").await;
        let sender_registry = registry.clone();
        let delivery = tokio::spawn(async move {
            sender_registry.send_prompt("hung-session", b"follow up".to_vec()).await
        });

        let request = receiver.recv().await.expect("prompt write request");
        tokio::time::advance(PROMPT_EXCHANGE_TIMEOUT + Duration::from_millis(1)).await;
        let result = delivery.await.expect("delivery task");
        let ready_after = registry.is_ready("hung-session").await;
        let _ = writeln!(log.file, "result={result:?} ready_after={ready_after}");

        assert!(matches!(
            result,
            Err(StructuredPromptDeliveryError::Ambiguous { ref detail, .. })
                if detail.contains("did not complete the exchange")
        ));
        assert!(!ready_after, "timed-out subscriber must be pruned");
        drop(request);
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn stalled_prompt_socket_write_is_bounded_and_acknowledged_as_failure() {
        let mut log = FailureLog::new("stalled-socket-write");
        let (mut writer, _unread_peer) = tokio::io::duplex(16);
        let (completed, acknowledged) = oneshot::channel();
        let request = PromptWriteRequest {
            operation_id: "stalled-operation".to_string(),
            prompt: vec![b'x'; 1024],
            completed,
        };
        let writer_task =
            tokio::spawn(async move { write_prompt_request(&mut writer, request).await });

        tokio::task::yield_now().await;
        tokio::time::advance(PROMPT_FRAME_WRITE_TIMEOUT + Duration::from_millis(1)).await;
        let succeeded = writer_task.await.expect("writer task");
        let acknowledgement = acknowledged.await.expect("write acknowledgement");
        let _ = writeln!(
            log.file,
            "succeeded={succeeded} acknowledgement={acknowledgement:?}"
        );

        assert!(!succeeded);
        assert!(matches!(
            acknowledgement,
            PromptWriteOutcome::Ambiguous(ref detail)
                if detail.contains("socket write timed out")
        ));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn malformed_prompt_ack_is_ambiguous_not_retryable_rejection() {
        let mut log = FailureLog::new("malformed-ack");
        let (mut server, mut consumer) = tokio::io::duplex(4096);
        let consumer_task = tokio::spawn(async move {
            let request = TaskManagerMessage::read_from(&mut consumer)
                .await
                .expect("read prompt operation");
            let TaskManagerMessage::SendPromptOperation(operation) = request else {
                panic!("expected stable prompt operation");
            };
            TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                operation_id: operation.operation_id,
                accepted: 3,
                detail: b"malformed".to_vec(),
            })
            .write_to(&mut consumer)
            .await
            .expect("write malformed acknowledgement");
        });
        let (completed, observed) = oneshot::channel();

        let accepted = exchange_prompt_request(
            &mut server,
            PromptWriteRequest {
                operation_id: "malformed-ack-operation".to_string(),
                prompt: b"do not retry blindly".to_vec(),
                completed,
            },
        )
        .await;
        let outcome = observed.await.expect("observe exchange outcome");
        consumer_task.await.expect("consumer task");
        let _ = writeln!(log.file, "accepted={accepted} outcome={outcome:?}");

        assert!(!accepted);
        assert!(matches!(
            outcome,
            PromptWriteOutcome::Ambiguous(ref detail)
                if detail.contains("invalid accepted flag 3")
        ));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn post_dispatch_uncertainty_ack_cannot_become_retryable_rejection() {
        let mut log = FailureLog::new("uncertain-ack");
        let (mut server, mut consumer) = tokio::io::duplex(4096);
        let consumer_task = tokio::spawn(async move {
            let request = TaskManagerMessage::read_from(&mut consumer)
                .await
                .expect("read prompt operation");
            let TaskManagerMessage::SendPromptOperation(operation) = request else {
                panic!("expected stable prompt operation");
            };
            TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                operation_id: operation.operation_id,
                accepted: 2,
                detail: b"ACP response timed out after dispatch began".to_vec(),
            })
            .write_to(&mut consumer)
            .await
            .expect("write uncertainty acknowledgement");
        });
        let (completed, observed) = oneshot::channel();

        let accepted = exchange_prompt_request(
            &mut server,
            PromptWriteRequest {
                operation_id: "uncertain-ack-operation".to_string(),
                prompt: b"must not retry blindly".to_vec(),
                completed,
            },
        )
        .await;
        let outcome = observed.await.expect("observe uncertainty outcome");
        consumer_task.await.expect("consumer task");
        let _ = writeln!(log.file, "accepted={accepted} outcome={outcome:?}");

        assert!(!accepted);
        assert_eq!(
            outcome,
            PromptWriteOutcome::Ambiguous(
                "ACP response timed out after dispatch began".to_string()
            )
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn replacement_subscriber_is_exclusive_and_cannot_duplicate_delivery() {
        let mut log = FailureLog::new("exclusive-replacement");
        let registry = PromptSubscriberRegistry::new();
        let (old_id, mut old_rx) = registry.register("replacement-session").await;
        let (new_id, mut new_rx) = registry.register("replacement-session").await;
        let new_consumer = tokio::spawn(async move {
            let request = new_rx.recv().await.expect("replacement prompt request");
            let prompt = request.prompt.clone();
            let _ = request.completed.send(PromptWriteOutcome::Ambiguous(
                "injected post-dispatch uncertainty".to_string(),
            ));
            prompt
        });

        let result = registry.send_prompt("replacement-session", b"exact prompt".to_vec()).await;
        let new_prompt = new_consumer.await.expect("replacement consumer");
        let old_result = old_rx.try_recv();
        let ready_after = registry.is_ready("replacement-session").await;
        let _ = writeln!(
            log.file,
            "old_id={old_id} new_id={new_id} result={result:?} old={old_result:?} new={new_prompt:?} ready_after={ready_after}"
        );

        assert!(matches!(
            old_result,
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert_eq!(new_prompt, b"exact prompt");
        assert!(matches!(
            result,
            Err(StructuredPromptDeliveryError::Ambiguous { .. })
        ));
        assert!(!ready_after, "failed exclusive subscriber must be pruned");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn replacement_during_in_flight_delivery_finishes_old_then_uses_new_exclusively() {
        let mut log = FailureLog::new("exclusive-in-flight-replacement");
        let registry = PromptSubscriberRegistry::new();
        let (old_id, mut old_rx) = registry.register("in-flight-replacement").await;
        let first_registry = registry.clone();
        let first = tokio::spawn(async move {
            first_registry
                .send_prompt_operation(
                    "in-flight-replacement",
                    "operation-before-replacement",
                    b"first exact prompt".to_vec(),
                )
                .await
        });
        let first_request = old_rx.recv().await.expect("old consumer receives in-flight prompt");
        let first_prompt = first_request.prompt.clone();

        let (new_id, mut new_rx) = registry.register("in-flight-replacement").await;
        first_request
            .completed
            .send(PromptWriteOutcome::Accepted)
            .expect("old in-flight consumer acknowledges its operation");
        let first_result = first.await.expect("first delivery task");

        let second_registry = registry.clone();
        let second = tokio::spawn(async move {
            second_registry
                .send_prompt_operation(
                    "in-flight-replacement",
                    "operation-after-replacement",
                    b"second exact prompt".to_vec(),
                )
                .await
        });
        let second_request = new_rx.recv().await.expect("new consumer receives next prompt");
        let second_prompt = second_request.prompt.clone();
        second_request
            .completed
            .send(PromptWriteOutcome::Accepted)
            .expect("new consumer acknowledges next operation");
        let second_result = second.await.expect("second delivery task");
        let old_after = old_rx.try_recv();
        let _ = writeln!(
            log.file,
            "old_id={old_id} new_id={new_id} first={first_result:?} \
             first_prompt={first_prompt:?} second={second_result:?} \
             second_prompt={second_prompt:?} old_after={old_after:?}"
        );

        assert_eq!(first_result, Ok(()));
        assert_eq!(first_prompt, b"first exact prompt");
        assert_eq!(second_result, Ok(()));
        assert_eq!(second_prompt, b"second exact prompt");
        assert!(matches!(
            old_after,
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn concurrent_prompts_are_serialized_before_ack_deadlines_start() {
        let mut log = FailureLog::new("concurrent-delivery-serialization");
        let registry = PromptSubscriberRegistry::new();
        let (_id, mut receiver) = registry.register("serialized-session").await;

        let first_registry = registry.clone();
        let first = tokio::spawn(async move {
            first_registry.send_prompt("serialized-session", b"first".to_vec()).await
        });
        let first_request = receiver.recv().await.expect("first prompt request");

        let second_registry = registry.clone();
        let second = tokio::spawn(async move {
            second_registry.send_prompt("serialized-session", b"second".to_vec()).await
        });
        tokio::task::yield_now().await;

        {
            let premature = tokio::time::timeout(Duration::from_secs(1), receiver.recv());
            tokio::pin!(premature);
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(
                premature.as_mut().await.is_err(),
                "second prompt must not enter the writer queue before the first is acknowledged"
            );
        }

        first_request
            .completed
            .send(PromptWriteOutcome::Accepted)
            .expect("acknowledge first prompt");
        assert_eq!(first.await.expect("first delivery task"), Ok(()));
        let second_request = receiver.recv().await.expect("second prompt request");
        assert_eq!(second_request.prompt, b"second");
        second_request
            .completed
            .send(PromptWriteOutcome::Accepted)
            .expect("acknowledge second prompt");
        let second_result = second.await.expect("second delivery task");
        let _ = writeln!(log.file, "second_result={second_result:?}");
        assert_eq!(second_result, Ok(()));
    }
}
