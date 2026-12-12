// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's half of delivering a message over a session's terminal at the
//! agent's prompt boundary (`specs/Session-Lifecycle.md` § Unified Delivery,
//! "The recorder types it, through the notification channel's gate").
//!
//! The recorder that owns the agent's PTY knows every byte of the agent's
//! input, its turn boundaries and its screen, so it types the message itself
//! (`ah_tui::notification_inject::TuiInjectionHost`). The server only:
//!
//! - remembers which recorder control connection said it can
//!   (`SessionEventSeqPayload::boundary_prompts_offer`), so a recorder that
//!   predates it is never sent a prompt it would ignore;
//! - sends `SendPromptOperation` down that connection and waits for the
//!   recorder's `PromptDeliveryAck` for the operation, bounded;
//! - passes the later "processed" answer on to whoever records it.
//!
//! An answer is accepted only from the session the operation was sent to, so
//! one session's recorder cannot settle another session's delivery.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::task_manager_wire::{
    PROMPT_ACK_AMBIGUOUS, PROMPT_ACK_DELIVERED, PROMPT_ACK_NOT_DELIVERED, PROMPT_ACK_PROCESSED,
    PROMPT_ACK_UNCONFIRMED, PromptDeliveryAckPayload, PromptOperationPayload, TaskManagerMessage,
};
use tokio::sync::{mpsc, oneshot};

/// How long the recorder holds a prompt for the boundary
/// (`ah_tui::notification_inject::PROMPT_HOLD`), and the confirmation of its
/// submit after it (up to three presses, a second apart).
pub const RECORDER_PROMPT_HOLD: Duration = Duration::from_secs(120);

/// How long the server waits for the recorder's answer past the recorder's
/// own hold: the confirmation of the submit, and the frames' travel.
pub const ANSWER_SLACK: Duration = Duration::from_secs(15);

/// What the recorder answered for a prompt it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundaryOutcome {
    /// Submitted, as a turn of its own, and the submit was confirmed.
    Delivered,
    /// Never pasted: it can be sent again.
    NotDelivered(String),
    /// Pasted, and whether it was submitted is unknown: never sent again on
    /// its own.
    Ambiguous(String),
    /// Pasted and its submit key written; the recorder could not read the
    /// composer to confirm the submit, and nothing showed the text stayed.
    Unconfirmed,
}

/// Why a prompt could not be handed to a recorder at the boundary.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BoundaryUnavailable {
    /// No recorder of the session said it types at the boundary: it has no
    /// control connection, or one that predates the offer.
    #[error("session {0} has no recorder that types prompts at the agent's boundary")]
    NoRecorder(String),
}

/// What a processed answer names: the operation, its session and the
/// organization its durable row belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessedPrompt {
    pub session_id: String,
    pub org_id: String,
    pub operation_id: String,
}

/// Called when a recorder reports that the agent started the turn a prompt it
/// delivered submitted.
pub type ProcessedSink = Arc<dyn Fn(ProcessedPrompt) + Send + Sync>;

/// How many delivered operations are remembered for their processed answer.
const DELIVERED_KEPT: usize = 1024;

#[derive(Default)]
struct State {
    /// The recorder connection of each session that offered, as the sender
    /// the server writes to it on.
    offers: HashMap<String, mpsc::WeakUnboundedSender<TaskManagerMessage>>,
    /// The prompts sent and not answered yet: operation id → (session, org,
    /// the waiting delivery).
    pending: HashMap<String, (String, String, oneshot::Sender<BoundaryOutcome>)>,
    /// Delivered operations, oldest first, for their processed answer:
    /// (operation id, session, org).
    delivered: std::collections::VecDeque<(String, String, String)>,
}

/// One executor's boundary-prompt routes. Cheap to clone; clones share state.
#[derive(Clone, Default)]
pub struct BoundaryPrompts {
    state: Arc<Mutex<State>>,
    processed: Option<ProcessedSink>,
}

impl std::fmt::Debug for BoundaryPrompts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundaryPrompts").finish_non_exhaustive()
    }
}

impl BoundaryPrompts {
    /// Routes that report processed prompts to `processed`.
    #[must_use]
    pub fn with_processed_sink(processed: ProcessedSink) -> Self {
        Self {
            state: Arc::default(),
            processed: Some(processed),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `session_id`'s recorder, writing to it on `sender`, offered to type
    /// prompts at the boundary. A later connection's offer replaces it.
    pub fn offered(
        &self,
        session_id: &str,
        sender: &mpsc::WeakUnboundedSender<TaskManagerMessage>,
    ) {
        tracing::debug!(
            component = "ah-rest-server",
            operation = "boundary_prompts",
            %session_id,
            "the session's recorder types delivered prompts at the agent's boundary"
        );
        self.lock().offers.insert(session_id.to_string(), sender.clone());
    }

    /// The recorder answered for one of `session_id`'s prompts.
    pub fn answered(&self, session_id: &str, ack: &PromptDeliveryAckPayload) {
        let Ok(operation_id) = String::from_utf8(ack.operation_id.clone()) else {
            return;
        };
        let detail = String::from_utf8_lossy(&ack.detail).into_owned();
        if ack.accepted == PROMPT_ACK_PROCESSED {
            let known = {
                let mut state = self.lock();
                let at = state
                    .delivered
                    .iter()
                    .position(|(id, sent_to, _)| *id == operation_id && sent_to == session_id);
                at.and_then(|at| state.delivered.remove(at))
            };
            if let (Some((operation_id, session_id, org_id)), Some(processed)) =
                (known, self.processed.as_ref())
            {
                processed(ProcessedPrompt {
                    session_id,
                    org_id,
                    operation_id,
                });
            }
            return;
        }
        let outcome = match ack.accepted {
            PROMPT_ACK_DELIVERED => BoundaryOutcome::Delivered,
            PROMPT_ACK_NOT_DELIVERED => BoundaryOutcome::NotDelivered(detail),
            PROMPT_ACK_AMBIGUOUS => BoundaryOutcome::Ambiguous(detail),
            PROMPT_ACK_UNCONFIRMED => BoundaryOutcome::Unconfirmed,
            other => BoundaryOutcome::Ambiguous(format!(
                "the recorder answered with an unknown outcome {other}: {detail}"
            )),
        };
        let mut state = self.lock();
        match state.pending.get(&operation_id) {
            Some((sent_to, _, _)) if sent_to == session_id => {
                if let Some((sent_to, org_id, waiting)) = state.pending.remove(&operation_id) {
                    if outcome == BoundaryOutcome::Delivered {
                        if state.delivered.len() >= DELIVERED_KEPT {
                            state.delivered.pop_front();
                        }
                        state.delivered.push_back((operation_id, sent_to, org_id));
                    }
                    let _ = waiting.send(outcome);
                }
            }
            Some((sent_to, _, _)) => tracing::warn!(
                component = "ah-rest-server",
                operation = "boundary_prompts",
                %session_id,
                %sent_to,
                %operation_id,
                "ignoring a prompt answer from a session the prompt was not sent to"
            ),
            // An answer nobody waits for any more (the wait ended): the
            // durable state already says what was decided then.
            None => {}
        }
    }

    /// Whether `session_id` has a live recorder connection that offered.
    pub fn offers(&self, session_id: &str) -> bool {
        self.lock()
            .offers
            .get(session_id)
            .and_then(mpsc::WeakUnboundedSender::upgrade)
            .is_some()
    }

    /// Hand `message` to `session_id`'s recorder as operation `operation_id`,
    /// and wait up to `wait` for its answer. With no answer in time the
    /// outcome is ambiguous: the recorder may still type it.
    ///
    /// # Errors
    ///
    /// [`BoundaryUnavailable`] when no live recorder of the session offered:
    /// nothing was sent.
    pub async fn deliver(
        &self,
        session_id: &str,
        org_id: &str,
        operation_id: &str,
        message: &str,
        wait: Duration,
    ) -> Result<BoundaryOutcome, BoundaryUnavailable> {
        let (answer_tx, answer_rx) = oneshot::channel();
        {
            let mut state = self.lock();
            let Some(sender) =
                state.offers.get(session_id).and_then(mpsc::WeakUnboundedSender::upgrade)
            else {
                state.offers.remove(session_id);
                return Err(BoundaryUnavailable::NoRecorder(session_id.to_string()));
            };
            let frame = TaskManagerMessage::SendPromptOperation(PromptOperationPayload {
                operation_id: operation_id.as_bytes().to_vec(),
                prompt: message.as_bytes().to_vec(),
            });
            if sender.send(frame).is_err() {
                state.offers.remove(session_id);
                return Err(BoundaryUnavailable::NoRecorder(session_id.to_string()));
            }
            state.pending.insert(
                operation_id.to_string(),
                (session_id.to_string(), org_id.to_string(), answer_tx),
            );
        }
        let outcome = match tokio::time::timeout(wait, answer_rx).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => BoundaryOutcome::Ambiguous(
                "the prompt's wait was replaced before the recorder answered".to_string(),
            ),
            Err(_) => BoundaryOutcome::Ambiguous(format!(
                "the session's recorder did not answer within {}s",
                wait.as_secs()
            )),
        };
        // A wait that ended unanswered leaves nothing behind.
        let mut state = self.lock();
        if state
            .pending
            .get(operation_id)
            .is_some_and(|(sent_to, _, _)| sent_to == session_id)
        {
            state.pending.remove(operation_id);
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ack(operation_id: &str, accepted: u8, detail: &str) -> PromptDeliveryAckPayload {
        PromptDeliveryAckPayload {
            operation_id: operation_id.as_bytes().to_vec(),
            accepted,
            detail: detail.as_bytes().to_vec(),
        }
    }

    /// A recorder that never offered gets nothing; one that offered gets the
    /// operation, and its answer settles the delivery. Another session's
    /// answer for the operation does not.
    #[tokio::test]
    async fn a_prompt_goes_only_to_a_recorder_that_offered_and_its_own_answer_settles_it() {
        let routes = BoundaryPrompts::default();
        assert_eq!(
            routes.deliver("ses-a", "org", "op-1", "hi", Duration::from_secs(1)).await,
            Err(BoundaryUnavailable::NoRecorder("ses-a".to_string()))
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        routes.offered("ses-a", &tx.downgrade());
        assert!(routes.offers("ses-a"));
        let answering = routes.clone();
        let recorder = tokio::spawn(async move {
            let Some(TaskManagerMessage::SendPromptOperation(payload)) = rx.recv().await else {
                panic!("the recorder got no prompt");
            };
            assert_eq!(payload.operation_id, b"op-1");
            assert_eq!(payload.prompt, b"hi");
            answering.answered("ses-b", &ack("op-1", PROMPT_ACK_DELIVERED, ""));
            answering.answered("ses-a", &ack("op-1", PROMPT_ACK_NOT_DELIVERED, "composer"));
        });
        let outcome = routes.deliver("ses-a", "org", "op-1", "hi", Duration::from_secs(5)).await;
        recorder.await.expect("recorder");
        assert_eq!(
            outcome,
            Ok(BoundaryOutcome::NotDelivered("composer".to_string()))
        );
        drop(tx);
        assert!(!routes.offers("ses-a"), "the connection is gone");
    }

    /// No answer in time is ambiguous, never "not delivered": the recorder
    /// may still type it.
    #[tokio::test]
    async fn no_answer_in_time_is_ambiguous() {
        let routes = BoundaryPrompts::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        routes.offered("ses-a", &tx.downgrade());
        let outcome = routes
            .deliver("ses-a", "org", "op-1", "hi", Duration::from_millis(50))
            .await
            .expect("sent");
        assert!(
            matches!(outcome, BoundaryOutcome::Ambiguous(_)),
            "{outcome:?}"
        );
    }

    /// The processed answer of a delivered operation goes to the sink with
    /// its session and org, once; one for an operation the session was not
    /// delivered, or from another session, goes nowhere.
    #[tokio::test]
    async fn a_processed_answer_of_a_delivered_prompt_reaches_the_sink_once() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = Arc::clone(&seen);
        let routes = BoundaryPrompts::with_processed_sink(Arc::new(move |processed| {
            sink_seen.lock().expect("lock").push(processed);
        }));
        routes.answered("ses-a", &ack("op-0", PROMPT_ACK_PROCESSED, ""));
        let (tx, mut rx) = mpsc::unbounded_channel();
        routes.offered("ses-a", &tx.downgrade());
        let answering = routes.clone();
        let recorder = tokio::spawn(async move {
            let _ = rx.recv().await;
            answering.answered("ses-a", &ack("op-1", PROMPT_ACK_DELIVERED, ""));
        });
        let outcome = routes.deliver("ses-a", "org-1", "op-1", "hi", Duration::from_secs(5)).await;
        recorder.await.expect("recorder");
        assert_eq!(outcome, Ok(BoundaryOutcome::Delivered));
        routes.answered("ses-b", &ack("op-1", PROMPT_ACK_PROCESSED, ""));
        routes.answered("ses-a", &ack("op-1", PROMPT_ACK_PROCESSED, ""));
        routes.answered("ses-a", &ack("op-1", PROMPT_ACK_PROCESSED, ""));
        assert_eq!(
            *seen.lock().expect("lock"),
            vec![ProcessedPrompt {
                session_id: "ses-a".to_string(),
                org_id: "org-1".to_string(),
                operation_id: "op-1".to_string(),
            }]
        );
    }
}
