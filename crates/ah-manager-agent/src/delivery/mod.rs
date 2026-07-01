// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M1** — *carrying out* a Manager decision through
//! the Session abstraction.
//!
//! M0 ([`crate::decision`]) stops at the decision: it yields a typed
//! [`ManagerAction`](crate::decision::ManagerAction) clamped to the consent
//! boundary ([`DecisionOutcome`](crate::decision::DecisionOutcome)). This module
//! is the other half — it takes a decision the Manager *may act on* and
//! delivers it into the session so the session actually progresses, stamping
//! [`SessionDeliverer::Manager`] on the delivery so the Prevented-Halts metric
//! (`specs/Public/Prevented-Halts-Metric.md`) can count the prevented halt.
//!
//! # The single delivery seam
//!
//! Every Manager message reaches the session through
//! [`Session::deliver`](ah_running_agent::Session::deliver) — the unified
//! push-vs-resume entry point from Session-Lifecycle M1/M2. This is the manager
//! harness `sendPrompt(sessionId, text)` seam: the Manager never re-implements
//! push/resume routing; it hands its chosen text to `Session::deliver` with
//! `deliverer = Manager` and the Session decides whether to push to the live
//! process or resume the dormant one. Because the same seam is used for both the
//! answer-a-blocking-question form and the turn-end continue/steer form, both
//! forms emit `SessionResumed{deliverer=Manager}` — exactly the two forms the
//! metric counts.
//!
//! # Counting a live-awaiting continuation (M4)
//!
//! A session that ended its turn awaiting direction may still have a *live*
//! process (it never went `Dormant`). A Manager continuation of such a session
//! is a push, not a resume — yet it is exactly as much a prevented halt as
//! resuming a dormant one (the session would otherwise sit awaiting user
//! action). [`ManagerDelivery::carry_out`] therefore marks the session awaiting
//! ([`Session::set_awaiting_input`]) before delivering, which makes
//! `Session::deliver` emit `SessionResumed{deliverer=Manager}` on the live-push
//! path too. The Prevented-Halts derivation (SA-M1) then counts it, deduped by
//! `(session_id, resume_seq)` where `resume_seq` is the per-session ordinal of
//! the Manager resume in the recorded event stream — so each distinct
//! continuation counts exactly once.
//!
//! # Answer-a-question vs. turn-end-continue stay distinct
//!
//! The two paths are kept separate by construction (deliverable 4):
//!
//! - **Answer a blocking question** ([`DecisionKind::Answer`]): the Manager is
//!   unblocking a session that *parked on a feedback request*. In addition to
//!   delivering the answer text, the originating feedback request's lifecycle is
//!   advanced to `Answered` via the [`FeedbackAnswerSink`] seam. This is what
//!   correlates the resume with the specific request that opened the wait.
//! - **Continue / steer at turn-end** ([`DecisionKind::Continue`]): the
//!   implementer merely *ended its turn* with a report; there is no open
//!   feedback request. The Manager delivers a continuation message and the
//!   feedback sink is **not** touched — a turn-end continuation is never
//!   mislabeled as unblocking a parked request.
//!
//! Which path is taken is not guessed from the action kind alone; it is driven
//! by the originating [`DecisionPoint`](crate::decision::DecisionPoint) (parked
//! vs. turn-end), so a `ContinueWhileAskingAsync` chosen at a turn-end never
//! marks a request answered, and an answer chosen for a parked session always
//! resolves the request it parked on.

use std::sync::Arc;

use ah_rest_api_contract::SessionDeliverer;
use ah_running_agent::{RunningAgentError, Session, SessionDeliveryOutcome};
use async_trait::async_trait;

use crate::decision::{
    ConsentDecision, DecisionOutcome, DecisionPoint, ImplementerState, ManagerAction,
    ManagerActionKind,
};

/// The seam through which the answer-a-blocking-question path advances the
/// originating feedback request's lifecycle to `Answered`.
///
/// `ah-manager-agent` stays free of any storage dependency; the REST / daemon
/// layer supplies a concrete implementation (backed by the feedback-request
/// store's `respond`, which sets the row to `FeedbackStatus::Answered`). Tests
/// supply a recording double.
///
/// Only the *parked* path calls this. The turn-end continue/steer path never
/// does — a continuation is not a feedback answer (deliverable 4).
#[async_trait]
pub trait FeedbackAnswerSink: Send + Sync {
    /// Record `answer` against the feedback request `request_id` on `session_id`,
    /// advancing its lifecycle to `Answered`. Called exactly once, before the
    /// answer text is delivered into the session, so the request is resolved
    /// even if the delivery later has to resume a dormant process.
    async fn mark_answered(
        &self,
        session_id: &str,
        request_id: &str,
        answer: &str,
    ) -> Result<(), FeedbackAnswerError>;
}

/// Error advancing a feedback request to `Answered`.
#[derive(Debug, thiserror::Error)]
pub enum FeedbackAnswerError {
    /// The request could not be found / was not pending / the store failed.
    #[error("failed to mark feedback request answered: {0}")]
    Store(String),
}

/// Errors from carrying out a Manager decision.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// The decision was deferred to the human by the consent boundary; there is
    /// nothing for M1 to deliver. Callers should leave the request open for the
    /// normal human Input-Required flow.
    #[error("decision was deferred to the human; nothing to deliver")]
    DeferredToHuman,
    /// The chosen action's required payload was absent (e.g. an
    /// `answer_blocking_question` with no `answer`). This should not happen for
    /// an outcome produced by the M0 framework (which validates on parse), but
    /// is guarded here so a hand-constructed action cannot deliver an empty
    /// message.
    #[error("action {kind} is missing the {field} needed to deliver it")]
    MissingPayload {
        /// The action kind (wire tag).
        kind: &'static str,
        /// The absent field.
        field: &'static str,
    },
    /// Advancing the originating feedback request to `Answered` failed.
    #[error(transparent)]
    Feedback(#[from] FeedbackAnswerError),
    /// The underlying [`Session::deliver`] failed.
    #[error(transparent)]
    Delivery(#[from] RunningAgentError),
}

/// Whether the delivered decision unblocked a parked feedback request or
/// continued a turn-end session. Keeps the two paths observable and distinct
/// (deliverable 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// The Manager answered a blocking question a parked session was waiting on;
    /// the originating feedback request was advanced to `Answered`.
    Answer,
    /// The Manager continued / steered a session that had merely ended its turn;
    /// no feedback request was involved.
    Continue,
}

/// A record of what [`ManagerDelivery`] delivered, for the timeline / logs and
/// for tests to assert on.
#[derive(Debug, Clone)]
pub struct DeliveredDecision {
    /// Whether this unblocked a parked request or continued a turn-end session.
    pub kind: DecisionKind,
    /// The action kind that was delivered.
    pub action: ManagerActionKind,
    /// The exact text delivered into the session.
    pub message: String,
    /// The feedback-request id that was advanced to `Answered`, present only on
    /// the [`DecisionKind::Answer`] path.
    pub answered_request_id: Option<String>,
    /// What [`Session::deliver`] did (pushed to a live session vs. resumed a
    /// dormant one). Because [`ManagerDelivery::carry_out`] marks the session
    /// awaiting before delivering, BOTH a `ResumedAndConsumed` (dormant resume)
    /// and a `PushedToLive` (live-awaiting steer) correspond to an emitted
    /// `SessionResumed{deliverer=Manager}` the Prevented-Halts metric counts.
    pub outcome: SessionDeliveryOutcome,
}

impl DeliveredDecision {
    /// `true` if delivery resumed a dormant session (and therefore emitted a
    /// `SessionResumed{deliverer=Manager}` event the metric counts).
    ///
    /// Note this is NOT the only counted case: a live session that had ended its
    /// turn awaiting direction is steered via a `PushedToLive` outcome that also
    /// emits `SessionResumed{deliverer=Manager}` (see [`DeliveredDecision::counted_as_prevented_halt`]).
    pub fn resumed_dormant(&self) -> bool {
        matches!(self.outcome, SessionDeliveryOutcome::ResumedAndConsumed)
    }

    /// `true` if this Manager continuation emitted a
    /// `SessionResumed{deliverer=Manager}` the Prevented-Halts metric counts.
    ///
    /// Every Manager continuation of a session that was awaiting user action —
    /// whether the process was dormant (`ResumedAndConsumed`) or still live
    /// (`PushedToLive`, the turn-end-steer case) — is counted. A message
    /// `Queued` for an in-flight resume defers to that resume's own event, so it
    /// is not double-counted here.
    pub fn counted_as_prevented_halt(&self) -> bool {
        matches!(
            self.outcome,
            SessionDeliveryOutcome::ResumedAndConsumed | SessionDeliveryOutcome::PushedToLive
        )
    }
}

/// Carries out a Manager [`DecisionOutcome`] against a [`Session`].
///
/// Holds the [`FeedbackAnswerSink`] used by the answer-a-question path; the
/// turn-end path needs no collaborator beyond the session itself.
pub struct ManagerDelivery {
    feedback: Arc<dyn FeedbackAnswerSink>,
}

impl ManagerDelivery {
    /// Build a delivery over the feedback-answer seam.
    pub fn new(feedback: Arc<dyn FeedbackAnswerSink>) -> Self {
        Self { feedback }
    }

    /// Carry out `outcome` for the session `session` was woken about,
    /// distinguishing the parked (answer) path from the turn-end (continue)
    /// path using the originating `decision_point`.
    ///
    /// Only an outcome the consent boundary permits ([`ConsentDecision::Act`])
    /// is delivered; a deferred outcome returns [`DeliveryError::DeferredToHuman`]
    /// so the caller leaves the request open for the human.
    pub async fn carry_out(
        &self,
        session: &mut Session,
        decision_point: &DecisionPoint,
        outcome: &DecisionOutcome,
    ) -> Result<DeliveredDecision, DeliveryError> {
        let action = match &outcome.consent {
            ConsentDecision::Act(action) => action,
            ConsentDecision::DeferToHuman(_) => return Err(DeliveryError::DeferredToHuman),
        };

        // Both decision points are *awaiting user action to continue*: a parked
        // question and a turn-end report each leave the session sitting until the
        // user acts, which is a halt (`specs/Public/Prevented-Halts-Metric.md`).
        // Marking the session awaiting makes `Session::deliver` emit
        // `SessionResumed{deliverer=Manager}` on BOTH the dormant-resume path and
        // the live-push path (the M4 crux: a turn-end steer of a still-live
        // session must be counted). A resume/push that resolves the wait clears
        // the flag inside `Session::deliver`, so the continuation counts once.
        session.set_awaiting_input(true);

        // The parked-vs-turn-end distinction is driven by *what woke the
        // Manager*, not by the action kind — so a continuation is never
        // mislabeled as unblocking a parked request, and vice versa
        // (deliverable 4).
        match &decision_point.implementer_state {
            ImplementerState::ParkedOnQuestion { request_id, .. }
                if action.kind() == ManagerActionKind::AnswerBlockingQuestion =>
            {
                self.deliver_answer(session, request_id, action).await
            }
            // Every other combination is a continuation/steer: a turn-end
            // report, or an async-feedback / product-decision / continue chosen
            // for a parked session (which steers rather than directly resolving
            // the parked request). None of these touch the feedback sink.
            _ => self.deliver_continue(session, action).await,
        }
    }

    /// Answer-a-blocking-question path: advance the originating feedback request
    /// to `Answered`, then deliver the answer text via `Session::deliver` as the
    /// Manager.
    async fn deliver_answer(
        &self,
        session: &mut Session,
        request_id: &str,
        action: &ManagerAction,
    ) -> Result<DeliveredDecision, DeliveryError> {
        let answer = action.answer.as_deref().ok_or(DeliveryError::MissingPayload {
            kind: action.action.as_str(),
            field: "answer",
        })?;

        // Resolve the originating request first, so it reaches `Answered` even
        // if the delivery below has to resume a dormant process.
        self.feedback.mark_answered(session.session_id(), request_id, answer).await?;

        let outcome = session.deliver(answer, SessionDeliverer::Manager).await?;

        Ok(DeliveredDecision {
            kind: DecisionKind::Answer,
            action: action.action,
            message: answer.to_string(),
            answered_request_id: Some(request_id.to_string()),
            outcome,
        })
    }

    /// Continue/steer path: deliver the continuation message via
    /// `Session::deliver` as the Manager, without touching any feedback request.
    async fn deliver_continue(
        &self,
        session: &mut Session,
        action: &ManagerAction,
    ) -> Result<DeliveredDecision, DeliveryError> {
        let message = continuation_message(action)?;
        let outcome = session.deliver(&message, SessionDeliverer::Manager).await?;
        Ok(DeliveredDecision {
            kind: DecisionKind::Continue,
            action: action.action,
            message,
            answered_request_id: None,
            outcome,
        })
    }
}

/// The text a non-answer action delivers into the session.
///
/// `continue` / `continue_while_asking_async` deliver their steer `message`;
/// `make_product_decision` delivers the `decision` (so the implementer proceeds
/// on the decided direction). An `answer_blocking_question` reaching here (i.e.
/// chosen for a turn-end, not a parked session) delivers its `answer` as a plain
/// steer. Any missing payload is a [`DeliveryError::MissingPayload`].
fn continuation_message(action: &ManagerAction) -> Result<String, DeliveryError> {
    let (text, field) = match action.action {
        ManagerActionKind::Continue | ManagerActionKind::ContinueWhileAskingAsync => {
            (action.message.as_deref(), "message")
        }
        ManagerActionKind::MakeProductDecision => (action.decision.as_deref(), "decision"),
        ManagerActionKind::AnswerBlockingQuestion => (action.answer.as_deref(), "answer"),
    };
    text.map(str::to_string).ok_or(DeliveryError::MissingPayload {
        kind: action.action.as_str(),
        field,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use ah_rest_api_contract::{SessionEvent, SessionStatus};
    use ah_running_agent::mock::MockRunningAgent;
    use ah_running_agent::{
        RunningAgentResult, SessionInbox, SessionLifecycleSink, SessionResumer, SharedRunningAgent,
    };

    use crate::decision::{ConsentBoundary, ManagerAction, ManagerActionKind};

    /// Recording feedback sink: captures every `mark_answered` call.
    #[derive(Default)]
    struct RecordingFeedback {
        calls: Mutex<Vec<(String, String, String)>>,
    }

    #[async_trait]
    impl FeedbackAnswerSink for RecordingFeedback {
        async fn mark_answered(
            &self,
            session_id: &str,
            request_id: &str,
            answer: &str,
        ) -> Result<(), FeedbackAnswerError> {
            self.calls.lock().unwrap().push((
                session_id.to_string(),
                request_id.to_string(),
                answer.to_string(),
            ));
            Ok(())
        }
    }

    /// Records the lifecycle events a session emits.
    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<SessionEvent>>,
    }

    impl SessionLifecycleSink for RecordingSink {
        fn record_event(&self, _session_id: &str, event: SessionEvent) {
            self.events.lock().unwrap().push(event);
        }
        fn persist_status(&self, _session_id: &str, _status: SessionStatus) {}
    }

    /// A no-op durable inbox that records enqueued messages.
    #[derive(Default)]
    struct RecordingInbox {
        messages: Mutex<Vec<String>>,
    }

    impl SessionInbox for RecordingInbox {
        fn enqueue(&self, _session_id: &str, message: &str) {
            self.messages.lock().unwrap().push(message.to_string());
        }
    }

    /// A resumer that materializes a fresh live mock handle draining the inbox.
    struct MockResumer {
        session_id: String,
    }

    #[async_trait]
    impl SessionResumer for MockResumer {
        async fn resume(&self, _session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
            Ok(
                Arc::new(MockRunningAgent::new(self.session_id.clone(), vec![]))
                    as SharedRunningAgent,
            )
        }
    }

    fn act_outcome(action: ManagerAction, dp: &DecisionPoint) -> DecisionOutcome {
        let consent = ConsentBoundary::permissive().evaluate(action.clone());
        DecisionOutcome {
            situation: dp.situation(),
            prompt: crate::decision::AssembledPrompt {
                cache_prefix: String::new(),
                full: String::new(),
            },
            chosen: action,
            consent,
        }
    }

    fn answer_action(answer: &str) -> ManagerAction {
        ManagerAction {
            action: ManagerActionKind::AnswerBlockingQuestion,
            message: None,
            feedback_question: None,
            answer: Some(answer.into()),
            decision: None,
            rationale: None,
        }
    }

    fn continue_action(message: &str) -> ManagerAction {
        ManagerAction {
            action: ManagerActionKind::Continue,
            message: Some(message.into()),
            feedback_question: None,
            answer: None,
            decision: None,
            rationale: None,
        }
    }

    fn live_session(id: &str, sink: Arc<RecordingSink>) -> Session {
        let agent: SharedRunningAgent = Arc::new(MockRunningAgent::new(id, vec![]));
        let mut s = Session::live(id, agent);
        s.set_lifecycle_sink(sink);
        s.set_inbox(Arc::new(RecordingInbox::default()));
        s
    }

    fn dormant_session(id: &str, sink: Arc<RecordingSink>) -> Session {
        let mut s = Session::dormant(id);
        s.set_lifecycle_sink(sink);
        s.set_inbox(Arc::new(RecordingInbox::default()));
        s.set_resumer(Arc::new(MockResumer {
            session_id: id.to_string(),
        }));
        s
    }

    #[tokio::test]
    async fn answer_marks_feedback_and_pushes_to_live() {
        let feedback = Arc::new(RecordingFeedback::default());
        let delivery = ManagerDelivery::new(feedback.clone());
        let sink = Arc::new(RecordingSink::default());
        let mut session = live_session("s-live", sink.clone());

        let dp = DecisionPoint::parked("fr-1", "Which DB?", vec![]);
        let outcome = act_outcome(answer_action("Use SQLite."), &dp);

        let delivered = delivery.carry_out(&mut session, &dp, &outcome).await.expect("deliver");

        assert_eq!(delivered.kind, DecisionKind::Answer);
        assert_eq!(delivered.answered_request_id.as_deref(), Some("fr-1"));
        assert_eq!(delivered.outcome, SessionDeliveryOutcome::PushedToLive);

        // The feedback sink was advanced to Answered exactly once, for fr-1.
        let calls = feedback.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            ("s-live".into(), "fr-1".into(), "Use SQLite.".into())
        );
    }

    #[tokio::test]
    async fn answer_resumes_dormant_and_emits_session_resumed_manager() {
        let feedback = Arc::new(RecordingFeedback::default());
        let delivery = ManagerDelivery::new(feedback.clone());
        let sink = Arc::new(RecordingSink::default());
        let mut session = dormant_session("s-dorm", sink.clone());

        let dp = DecisionPoint::parked("fr-9", "Offline mode?", vec![]);
        let outcome = act_outcome(answer_action("Yes, offline-first."), &dp);

        let delivered = delivery.carry_out(&mut session, &dp, &outcome).await.expect("deliver");
        assert!(delivered.resumed_dormant());
        assert_eq!(feedback.calls.lock().unwrap().len(), 1);

        // A SessionResumed event with deliverer = Manager was emitted.
        let events = sink.events.lock().unwrap();
        let resumed = events
            .iter()
            .find_map(|e| match e {
                SessionEvent::SessionResumed(r) => Some(r.deliverer),
                _ => None,
            })
            .expect("a SessionResumed event");
        assert_eq!(resumed, SessionDeliverer::Manager);
    }

    #[tokio::test]
    async fn turn_end_continue_does_not_touch_feedback() {
        let feedback = Arc::new(RecordingFeedback::default());
        let delivery = ManagerDelivery::new(feedback.clone());
        let sink = Arc::new(RecordingSink::default());
        let mut session = dormant_session("s-cont", sink.clone());

        let dp = DecisionPoint::turn_end("Implemented parser.", vec![]);
        let outcome = act_outcome(continue_action("please continue"), &dp);

        let delivered = delivery.carry_out(&mut session, &dp, &outcome).await.expect("deliver");
        assert_eq!(delivered.kind, DecisionKind::Continue);
        assert!(delivered.answered_request_id.is_none());
        assert!(delivered.resumed_dormant());
        // Turn-end continuation is NOT a feedback answer.
        assert!(feedback.calls.lock().unwrap().is_empty());

        // It still resumes a dormant session as the Manager (a prevented halt).
        let events = sink.events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            SessionEvent::SessionResumed(r) if r.deliverer == SessionDeliverer::Manager
        )));
    }

    /// M4 crux: a turn-end "please continue"/steer of a session whose process is
    /// still **live** (it ended its turn awaiting direction but never went
    /// Dormant) must ALSO emit `SessionResumed{deliverer=Manager}` — on the live
    /// push path — so the continuation is counted as a prevented halt. Before
    /// M4 the live push emitted nothing and the steer was not counted.
    #[tokio::test]
    async fn turn_end_steer_of_live_session_emits_session_resumed_manager() {
        let feedback = Arc::new(RecordingFeedback::default());
        let delivery = ManagerDelivery::new(feedback.clone());
        let sink = Arc::new(RecordingSink::default());
        // A LIVE session (process still alive) that ended its turn awaiting
        // direction — the steer target of interest.
        let mut session = live_session("s-live-steer", sink.clone());

        let dp = DecisionPoint::turn_end("Implemented parser; what next?", vec![]);
        let outcome = act_outcome(continue_action("please continue with tests"), &dp);

        let delivered = delivery.carry_out(&mut session, &dp, &outcome).await.expect("deliver");

        // Pushed to the live process (not a dormant resume) …
        assert_eq!(delivered.kind, DecisionKind::Continue);
        assert_eq!(delivered.outcome, SessionDeliveryOutcome::PushedToLive);
        assert!(!delivered.resumed_dormant());
        // … yet it is counted as a prevented halt.
        assert!(delivered.counted_as_prevented_halt());
        // Turn-end continuation is NOT a feedback answer.
        assert!(feedback.calls.lock().unwrap().is_empty());

        // The push emitted a SessionResumed with deliverer = Manager — the event
        // the Prevented-Halts metric counts.
        let events = sink.events.lock().unwrap();
        let manager_resumes = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    SessionEvent::SessionResumed(r) if r.deliverer == SessionDeliverer::Manager
                )
            })
            .count();
        assert_eq!(
            manager_resumes, 1,
            "a live-awaiting turn-end steer emits exactly one Manager SessionResumed"
        );
    }

    /// A routine Manager message to a live session that was NOT awaiting user
    /// action (mid-turn, no parked question, no turn-end) is a plain push and
    /// emits NO `SessionResumed` — it is correctly not counted as a prevented
    /// halt. (The delivery path always marks awaiting from a decision point, so
    /// this exercises `Session::deliver` directly.)
    #[tokio::test]
    async fn live_delivery_not_awaiting_emits_no_session_resumed() {
        let sink = Arc::new(RecordingSink::default());
        let mut session = live_session("s-mid-turn", sink.clone());
        assert!(!session.is_awaiting_input());

        let outcome = session
            .deliver("mid-turn nudge", SessionDeliverer::Manager)
            .await
            .expect("deliver");
        assert_eq!(outcome, SessionDeliveryOutcome::PushedToLive);

        let events = sink.events.lock().unwrap();
        assert!(
            !events.iter().any(|e| matches!(e, SessionEvent::SessionResumed(_))),
            "a non-awaiting live push must not emit SessionResumed"
        );
    }

    #[tokio::test]
    async fn deferred_decision_delivers_nothing() {
        let feedback = Arc::new(RecordingFeedback::default());
        let delivery = ManagerDelivery::new(feedback.clone());
        let sink = Arc::new(RecordingSink::default());
        let mut session = live_session("s-defer", sink);

        // A product decision under the conservative boundary is deferred.
        let action = ManagerAction {
            action: ManagerActionKind::MakeProductDecision,
            message: None,
            feedback_question: None,
            answer: None,
            decision: Some("Adopt X.".into()),
            rationale: None,
        };
        let dp = DecisionPoint::parked("fr-x", "Adopt X?", vec![]);
        let consent = ConsentBoundary::conservative().evaluate(action.clone());
        let outcome = DecisionOutcome {
            situation: dp.situation(),
            prompt: crate::decision::AssembledPrompt {
                cache_prefix: String::new(),
                full: String::new(),
            },
            chosen: action,
            consent,
        };

        let err = delivery.carry_out(&mut session, &dp, &outcome).await.unwrap_err();
        assert!(matches!(err, DeliveryError::DeferredToHuman));
        assert!(feedback.calls.lock().unwrap().is_empty());
    }
}
