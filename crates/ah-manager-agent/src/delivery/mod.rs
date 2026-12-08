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
//! (`specs/Prevented-Halts-Metric.md`) can count the prevented halt.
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

use ah_rest_api_contract::{AwaitingInputKind, Participant, SessionDeliverer};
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
/// layer supplies a concrete implementation backed by the same durable delivery
/// operation that transports the answer. It finalizes the feedback request and
/// acknowledged history atomically, while ambiguous outcomes remain unresolved
/// for reconciliation. Tests supply a recording double.
///
/// Only the *parked* path calls this. The turn-end continue/steer path never
/// does — a continuation is not a feedback answer (deliverable 4).
#[async_trait]
pub trait FeedbackAnswerSink: Send + Sync {
    /// Record `answer` against the feedback request `request_id` on `session_id`,
    /// advancing its lifecycle to `Answered` as part of the answer's durable
    /// operation. Implementations may observe a queued operation and defer
    /// finalization to its materializer. An unavailable or ambiguous transport
    /// must not leave a false resolved request.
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
    /// The action sends nothing into the session: a reframe (the fork asked
    /// the developer a reframed question itself) or a pass-on (the item is
    /// left for the developer). The caller records it on the item instead
    /// (`specs/Manager-Agent.md` FM-AREQ55).
    #[error("action {kind} sends nothing into the session")]
    NothingToDeliver {
        /// The action kind (wire tag).
        kind: &'static str,
    },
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
    /// The session is held on its question (a blocking RPC the agent is
    /// waiting on), and the action does not answer it. Whatever is delivered
    /// to such a session is taken as the question's reply, so a steer would
    /// decide the question, and on an approval gate approve it
    /// (`specs/Agent-Question-Automation.md` § Delivering to a held question).
    #[error("session is held on its question; {kind} does not answer it")]
    HeldOnQuestion {
        /// The action kind (wire tag).
        kind: &'static str,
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

        // A reframe or a pass-on sends nothing into the session: the fork
        // already asked the developer, or the question is left with them
        // (`specs/Manager-Agent.md` FM-AREQ55). Refused before anything is
        // marked, recorded or sent.
        if matches!(
            action.kind(),
            ManagerActionKind::Reframe | ManagerActionKind::PassOn
        ) {
            return Err(DeliveryError::NothingToDeliver {
                kind: action.action.as_str(),
            });
        }

        // A session parked on its question waits on the blocking RPC that
        // asked it, and takes whatever reaches it as the reply: the release
        // bridge resolves an approval gate with its allow option whatever the
        // message says. So it receives only an answer to the question; a
        // steer would decide the question for the operator
        // (`specs/Agent-Question-Automation.md` § Delivering to a held
        // question). Refused before anything is recorded or sent.
        if matches!(
            decision_point.implementer_state,
            ImplementerState::ParkedOnQuestion { .. }
        ) && action.kind() != ManagerActionKind::AnswerBlockingQuestion
        {
            return Err(DeliveryError::HeldOnQuestion {
                kind: action.action.as_str(),
            });
        }

        // Both decision points are *awaiting user action to continue*: a parked
        // question and a turn-end report each leave the session sitting until the
        // user acts, which is a halt (`specs/Prevented-Halts-Metric.md`).
        // Marking the session awaiting makes `Session::deliver` emit
        // `SessionResumed{deliverer=Manager}` on BOTH the dormant-resume path and
        // the live-push path (the M4 crux: a turn-end steer of a still-live
        // session must be counted). A resume/push that resolves the wait clears
        // the flag inside `Session::deliver`, so the continuation counts once.
        //
        // The kind of the wait is what the delivery ends, and it follows the
        // resume as its `SessionResumedKind` (Session-Analytics M7 D2): an
        // answer to the question the session parked on is `QuestionPending`
        // (the metric's `manager.answer`), a continuation of a turn-end report
        // is `TurnEnded` (`manager.continue`). It is decided by the same
        // decision point as the path below, so the two cannot disagree.
        session.set_awaiting(match &decision_point.implementer_state {
            ImplementerState::ParkedOnQuestion { .. }
                if action.kind() == ManagerActionKind::AnswerBlockingQuestion =>
            {
                AwaitingInputKind::QuestionPending
            }
            _ => AwaitingInputKind::TurnEnded,
        });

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
            // Every other combination is a continuation/steer of a turn-end
            // report (a parked session was refused one above). None of these
            // touch the feedback sink.
            _ => self.deliver_continue(session, action).await,
        }
    }

    /// Answer-a-blocking-question path: deliver the answer text via
    /// `Session::deliver` as the Manager, then advance the originating feedback
    /// request to `Answered` only after the route accepts it.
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

        // Multi-Participant M2 (deliverable 1): the Manager continuation is
        // delivered as a `Manager`-kind participant, so the agent receives a
        // `[from: Manager]` header (M1 rendering) and can distinguish a
        // coordination instruction from a human request. The coarse
        // `SessionDeliverer::Manager` projection (which the Prevented-Halts
        // metric reads) is preserved via `Participant::deliverer()`.
        let outcome = session.deliver_as(answer, manager_participant()).await?;

        // Do not publish a resolved feedback request until the answer has been
        // accepted by an actual delivery route. In particular, a live session
        // without a structured-prompt consumer must remain retryable.
        self.feedback.mark_answered(session.session_id(), request_id, answer).await?;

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
        // Delivered as a `Manager` participant → `[from: Manager]` header
        // (Multi-Participant M2 deliverable 1); see `deliver_answer`.
        let outcome = session.deliver_as(&message, manager_participant()).await?;
        Ok(DeliveredDecision {
            kind: DecisionKind::Continue,
            action: action.action,
            message,
            answered_request_id: None,
            outcome,
        })
    }
}

/// The canonical [`Participant`] a Manager continuation is delivered as
/// (Multi-Participant M2). `Manager` kind → `[from: Manager]` attribution and
/// the `SessionDeliverer::Manager` coarse projection the Prevented-Halts metric
/// reads.
fn manager_participant() -> Participant {
    Participant::from_deliverer(SessionDeliverer::Manager)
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
        ManagerActionKind::Reframe | ManagerActionKind::PassOn => {
            return Err(DeliveryError::NothingToDeliver {
                kind: action.action.as_str(),
            });
        }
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

    use ah_rest_api_contract::{ParticipantKind, ParticipantTrust, SessionEvent, SessionStatus};
    use ah_running_agent::mock::MockRunningAgent;
    use ah_running_agent::{
        AgentInput, RunningAgentResult, SessionInbox, SessionLifecycleSink, SessionResumer,
        SharedRunningAgent,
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

    #[async_trait]
    impl SessionInbox for RecordingInbox {
        async fn enqueue(
            &self,
            _session_id: &str,
            message: &str,
        ) -> RunningAgentResult<Option<ah_running_agent::SessionLiveness>> {
            self.messages.lock().unwrap().push(message.to_string());
            Ok(None)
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
            reason: None,
            spec_refs: Vec::new(),
            sources: Vec::new(),
            reframed_request_id: None,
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
            reason: None,
            spec_refs: Vec::new(),
            sources: Vec::new(),
            reframed_request_id: None,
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

    /// Session-Analytics M7 D2: a Manager continuation records what it ended,
    /// right after its `SessionResumed` and with the same timestamp — an
    /// answer to the question the session parked on as `QuestionPending`
    /// (the prevented-halts metric's `manager.answer`), a continuation of a
    /// turn-end report as `TurnEnded` (`manager.continue`) — on the live push
    /// path and on the dormant resume path alike.
    #[tokio::test]
    async fn manager_continuation_records_the_wait_it_ended() {
        use ah_rest_api_contract::AwaitingInputKind;
        for (what, dormant, answer) in [
            ("answer, live", false, true),
            ("answer, dormant", true, true),
            ("turn-end continue, live", false, false),
            ("turn-end continue, dormant", true, false),
        ] {
            let feedback = Arc::new(RecordingFeedback::default());
            let delivery = ManagerDelivery::new(feedback);
            let sink = Arc::new(RecordingSink::default());
            let mut session = if dormant {
                dormant_session("s-kind", sink.clone())
            } else {
                live_session("s-kind", sink.clone())
            };
            let (dp, action, expected) = if answer {
                (
                    DecisionPoint::parked("fr-3", "Which DB?", vec![]),
                    answer_action("Use SQLite."),
                    AwaitingInputKind::QuestionPending,
                )
            } else {
                (
                    DecisionPoint::turn_end("Implemented parser.", vec![]),
                    continue_action("please continue"),
                    AwaitingInputKind::TurnEnded,
                )
            };
            let outcome = act_outcome(action, &dp);
            delivery.carry_out(&mut session, &dp, &outcome).await.expect(what);

            let events = sink.events.lock().unwrap();
            let at = events
                .iter()
                .position(|e| matches!(e, SessionEvent::SessionResumed(_)))
                .unwrap_or_else(|| panic!("{what}: a SessionResumed in {events:?}"));
            match (&events[at], events.get(at + 1)) {
                (
                    SessionEvent::SessionResumed(resumed),
                    Some(SessionEvent::SessionResumedKind(kind)),
                ) => {
                    assert_eq!(resumed.deliverer, SessionDeliverer::Manager, "{what}");
                    assert_eq!(kind.kind, expected, "{what}");
                    assert_eq!(kind.timestamp, resumed.timestamp, "{what}");
                }
                other => panic!("{what}: expected the resume and then its kind, got {other:?}"),
            }
            assert!(!session.is_awaiting_input(), "{what}: the wait is resolved");
        }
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

    /// Snapshot the prompt strings a mock agent received.
    async fn recorded_prompts(agent: &Arc<MockRunningAgent>) -> Vec<String> {
        agent
            .recorded_inputs()
            .await
            .into_iter()
            .filter_map(|input| match input {
                AgentInput::Prompt(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// Multi-Participant M2 (deliverable 1) verification
    /// `test_manager_message_marked_from_manager`: a Manager continuation
    /// carried out through [`ManagerDelivery`] reaches the live agent framed
    /// with a `[from: Manager]` header — distinct from how a human owner's
    /// message is framed (`[from: … (owner)]`), which the agent can tell apart.
    #[tokio::test]
    async fn test_manager_message_marked_from_manager() {
        let feedback = Arc::new(RecordingFeedback::default());
        let delivery = ManagerDelivery::new(feedback);
        let sink = Arc::new(RecordingSink::default());

        // Build a live session while keeping the mock handle so we can inspect
        // exactly what text the agent received.
        let agent = Arc::new(MockRunningAgent::new("s-manager-mark", vec![]));
        let mut session = Session::live("s-manager-mark", agent.clone() as SharedRunningAgent);
        session.set_lifecycle_sink(sink);
        session.set_inbox(Arc::new(RecordingInbox::default()));

        let dp = DecisionPoint::turn_end("Implemented parser; what next?", vec![]);
        let outcome = act_outcome(continue_action("proceed with the tests"), &dp);
        delivery.carry_out(&mut session, &dp, &outcome).await.expect("deliver");

        let prompts = recorded_prompts(&agent).await;
        assert_eq!(
            prompts.len(),
            1,
            "one Manager continuation pushed to the agent"
        );
        // The Manager is the first participant here, so no preamble is injected:
        // the pushed text is exactly the Manager-attributed continuation.
        let manager_framed = &prompts[0];
        assert!(
            manager_framed.contains("[from: Manager]\nproceed with the tests"),
            "Manager continuation carries its own [from: Manager] header; got: {manager_framed:?}"
        );

        // Contrast: a human owner's delivery on the SAME session is framed with
        // the owner header, NOT the Manager header — the agent can distinguish
        // the two senders.
        let owner = Participant {
            participant_id: "alice".into(),
            kind: ParticipantKind::Owner,
            display_name: "Alice".into(),
            ah_user_id: Some("alice".into()),
            trust: ParticipantTrust::Trusted,
            origin: Default::default(),
        };
        session.deliver_as("what about the docs?", owner).await.expect("owner deliver");

        let prompts = recorded_prompts(&agent).await;
        let owner_framed = prompts.last().expect("owner message pushed");
        // The owner's message carries its OWN attribution header, distinct from
        // the Manager's — the agent reads the human request under `(owner)`, not
        // as a Manager coordination instruction. (The lazily-injected
        // multi-participant preamble that precedes a second participant's first
        // message mentions `[from: Manager]` only as a format *example*, so we
        // assert on the owner's concrete header + body line, not a bare
        // substring.)
        assert!(
            owner_framed.contains("[from: Alice (owner)]\nwhat about the docs?"),
            "owner message carries the owner header, not the Manager's; got: {owner_framed:?}"
        );
    }

    /// A session parked on its question is held on a blocking RPC: whatever
    /// reaches it is taken as the question's reply, and the release bridge
    /// answers an approval gate with its allow option. So a steer — `continue`,
    /// `continue_while_asking_async` or `make_product_decision` — must never
    /// reach it: only an answer to the question does
    /// (`specs/Agent-Question-Automation.md` § Delivering to a held question).
    #[tokio::test]
    async fn a_steer_never_reaches_a_session_held_on_its_question() {
        for action in [
            continue_action("work on the docs meanwhile"),
            ManagerAction {
                action: ManagerActionKind::ContinueWhileAskingAsync,
                message: Some("carry on with the parser".into()),
                feedback_question: Some("Which DB?".into()),
                answer: None,
                decision: None,
                rationale: None,
                reason: None,
                spec_refs: Vec::new(),
                sources: Vec::new(),
                reframed_request_id: None,
            },
            ManagerAction {
                action: ManagerActionKind::MakeProductDecision,
                message: None,
                feedback_question: None,
                answer: None,
                decision: Some("Adopt X.".into()),
                rationale: None,
                reason: None,
                spec_refs: Vec::new(),
                sources: Vec::new(),
                reframed_request_id: None,
            },
        ] {
            let kind = action.kind();
            let feedback = Arc::new(RecordingFeedback::default());
            let delivery = ManagerDelivery::new(feedback.clone());
            let sink = Arc::new(RecordingSink::default());
            let agent = Arc::new(MockRunningAgent::new("s-held", vec![]));
            let mut session = Session::live("s-held", agent.clone());
            session.set_lifecycle_sink(sink.clone());
            session.set_inbox(Arc::new(RecordingInbox::default()));

            let dp = DecisionPoint::parked("fr-held", "Delete the build cache?", vec![]);
            let outcome = act_outcome(action, &dp);
            let err = delivery.carry_out(&mut session, &dp, &outcome).await.unwrap_err();

            assert!(
                matches!(err, DeliveryError::HeldOnQuestion { .. }),
                "{kind:?}: {err:?}"
            );
            assert!(
                recorded_prompts(&agent).await.is_empty(),
                "{kind:?} reached the agent"
            );
            assert!(feedback.calls.lock().unwrap().is_empty(), "{kind:?}");
            assert!(
                sink.events.lock().unwrap().is_empty(),
                "{kind:?} touched the timeline"
            );
        }
    }

    /// FM-AREQ55: a reframe or a pass-on is not a delivery. Carried out at
    /// a parked question or at a turn end, live or dormant, nothing reaches
    /// the agent, no feedback request is answered and the timeline is not
    /// touched: `carry_out` says there is nothing to deliver.
    #[tokio::test]
    async fn reframe_and_pass_on_deliver_nothing() {
        let reframe = ManagerAction::parse(
            r#"{"action":"reframe","reason":"gap","reframed_request_id":"7"}"#,
        )
        .expect("reframe");
        let pass_on =
            ManagerAction::parse(r#"{"action":"pass_on","reason":"the developer's call"}"#)
                .expect("pass_on");
        for action in [reframe, pass_on] {
            for dp in [
                DecisionPoint::parked("fr-q", "Which cache policy?", vec![]),
                DecisionPoint::turn_end("Implemented parser.", vec![]),
            ] {
                for dormant in [false, true] {
                    let kind = action.kind();
                    let feedback = Arc::new(RecordingFeedback::default());
                    let delivery = ManagerDelivery::new(feedback.clone());
                    let sink = Arc::new(RecordingSink::default());
                    let agent = Arc::new(MockRunningAgent::new("s-nothing", vec![]));
                    let mut session = if dormant {
                        dormant_session("s-nothing", sink.clone())
                    } else {
                        let mut live = Session::live("s-nothing", agent.clone());
                        live.set_lifecycle_sink(sink.clone());
                        live.set_inbox(Arc::new(RecordingInbox::default()));
                        live
                    };
                    let outcome = act_outcome(action.clone(), &dp);
                    let err = delivery.carry_out(&mut session, &dp, &outcome).await.unwrap_err();
                    assert!(
                        matches!(err, DeliveryError::NothingToDeliver { kind: k } if k == kind.as_str()),
                        "{kind:?} dormant={dormant}: {err:?}"
                    );
                    assert!(recorded_prompts(&agent).await.is_empty(), "{kind:?}");
                    assert!(feedback.calls.lock().unwrap().is_empty(), "{kind:?}");
                    assert!(sink.events.lock().unwrap().is_empty(), "{kind:?}");
                    assert!(
                        !session.is_awaiting_input(),
                        "{kind:?}: not marked awaiting"
                    );
                }
            }
        }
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
            reason: None,
            spec_refs: Vec::new(),
            sources: Vec::new(),
            reframed_request_id: None,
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
