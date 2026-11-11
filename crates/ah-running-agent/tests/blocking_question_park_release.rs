// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation M4 verification: the production park/release seam
//! for a synchronous **blocking question**.
//!
//! A blocking `agentQuestion` parks the session exactly like any other
//! awaiting-input point — but as a first-class category it emits BOTH the
//! generic `SessionAwaitingInput` and the new `SessionEvent::AgentQuestion`. It
//! is released **only** by delivering an answer through the single
//! [`Session::deliver`] entry point (which resumes a dormant session), reusing
//! the existing park/resume machinery rather than adding a parallel one.
//!
//! These tests mock only the persistence boundary (the durable inbox) and the
//! resume recipe; the `Session` state machine, the park transition, and the
//! deliver-routing decision under test all run for real, and the resumed
//! process is a real [`MockRunningAgent`] that consumes the delivered answer.
//!
//! @tag agent-question-automation
//! @tag integration
//! @spec specs/Agent-Question-Automation.md

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use ah_rest_api_contract::{
    SessionAgentQuestionKind, SessionAgentQuestionOption, SessionEvent, SessionStatus,
};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, RunningAgent, RunningAgentResult, Session, SessionDeliverer,
    SessionDeliveryOutcome, SessionInbox, SessionLifecycleSink, SessionLiveness, SessionResumer,
    SharedRunningAgent,
};

/// In-memory durable-inbox double (append-only, per session id).
#[derive(Default)]
struct RecordingInbox {
    messages: Mutex<Vec<(String, String)>>,
}

impl RecordingInbox {
    fn messages_for(&self, session_id: &str) -> Vec<String> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == session_id)
            .map(|(_, m)| m.clone())
            .collect()
    }
}

#[async_trait]
impl SessionInbox for RecordingInbox {
    async fn enqueue(
        &self,
        session_id: &str,
        message: &str,
    ) -> RunningAgentResult<Option<SessionLiveness>> {
        self.messages
            .lock()
            .unwrap()
            .push((session_id.to_string(), message.to_string()));
        Ok(None)
    }
}

/// A resumer that materializes a fresh [`MockRunningAgent`] and drains the
/// durable inbox into it on startup — the resumed agent consumes the answer.
struct DrainingResumer {
    inbox: Arc<RecordingInbox>,
    produced: Mutex<Vec<Arc<MockRunningAgent>>>,
}

impl DrainingResumer {
    fn new(inbox: Arc<RecordingInbox>) -> Self {
        Self {
            inbox,
            produced: Mutex::new(Vec::new()),
        }
    }

    fn last_produced(&self) -> Arc<MockRunningAgent> {
        self.produced
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a process was materialized")
    }
}

#[async_trait]
impl SessionResumer for DrainingResumer {
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        for message in self.inbox.messages_for(session_id) {
            agent.send_input(AgentInput::Prompt(message)).await?;
        }
        self.produced.lock().unwrap().push(agent.clone());
        Ok(agent as SharedRunningAgent)
    }
}

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<SessionEvent>>,
    statuses: Mutex<Vec<SessionStatus>>,
}

impl RecordingSink {
    fn events(&self) -> Vec<SessionEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn persist_status(&self, _session_id: &str, status: SessionStatus) {
        self.statuses.lock().unwrap().push(status);
    }
}

fn count_awaiting(events: &[SessionEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, SessionEvent::SessionAwaitingInput(_)))
        .count()
}

fn find_question(
    events: &[SessionEvent],
) -> Option<ah_rest_api_contract::SessionAgentQuestionEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::AgentQuestion(ev) => Some(ev.clone()),
        _ => None,
    })
}

fn find_resumed(events: &[SessionEvent]) -> Option<ah_rest_api_contract::SessionResumedEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::SessionResumed(ev) => Some(ev.clone()),
        _ => None,
    })
}

/// test_production_blocking_question_parks_and_releases_on_deliver
///
/// A blocking question parks the session (emitting BOTH `SessionAwaitingInput`
/// and `SessionEvent::AgentQuestion`) and is released ONLY when an answer is
/// delivered via `Session::deliver`, resuming the session (which had gone
/// dormant while parked) and letting the resumed agent consume the answer.
#[tokio::test]
async fn test_production_blocking_question_parks_and_releases_on_deliver() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());

    // Start from a live session backed by a running agent (the native agent is
    // running and about to ask a question).
    let agent = Arc::new(MockRunningAgent::new("blocking-q", vec![]));
    let mut session = Session::live("blocking-q", agent as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(sink.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // The agent asks a blocking single-choice question: park the session.
    let options = vec![
        SessionAgentQuestionOption {
            id: Some("pg".to_string()),
            label: "Postgres".to_string(),
            description: None,
            preview: None,
            recommended: Some(true),
            permission: None,
        },
        SessionAgentQuestionOption {
            id: Some("sqlite".to_string()),
            label: "SQLite".to_string(),
            description: None,
            preview: None,
            recommended: None,
            permission: None,
        },
    ];
    session.await_question(
        "feedback-req-1",
        SessionAgentQuestionKind::SingleChoice,
        "Which database should we use?",
        &options,
    );

    // The park emitted BOTH events, correlated by the same request id, and the
    // session went dormant (awaiting input).
    let after_park = sink.events();
    assert_eq!(
        count_awaiting(&after_park),
        1,
        "park emits exactly one SessionAwaitingInput"
    );
    let question = find_question(&after_park).expect("park emits SessionEvent::AgentQuestion");
    assert_eq!(question.kind, SessionAgentQuestionKind::SingleChoice);
    assert_eq!(
        String::from_utf8(question.prompt.clone()).unwrap(),
        "Which database should we use?"
    );
    assert_eq!(
        String::from_utf8(question.request.clone()).unwrap(),
        "feedback-req-1",
        "AgentQuestion.request correlates with the SessionAwaitingInput request"
    );
    let decoded_opts: Vec<SessionAgentQuestionOption> =
        serde_json::from_slice(&question.options_json).expect("decode options");
    assert_eq!(decoded_opts, options);

    assert!(
        session.is_awaiting_input(),
        "session is parked awaiting an answer"
    );
    assert_eq!(
        session.liveness().await,
        SessionLiveness::Dormant,
        "the parked session went dormant"
    );

    // CRITICAL: the question is NOT released before an answer is delivered — no
    // SessionResumed has been emitted yet, and no process was materialized.
    assert!(
        find_resumed(&after_park).is_none(),
        "the blocking question must NOT be released before an answer is delivered"
    );
    assert!(
        resumer.produced.lock().unwrap().is_empty(),
        "no resume happens before delivery"
    );

    // Deliver the answer via the SINGLE Session::deliver entry point (Manager
    // answers on the user's behalf). This is the only thing that releases it.
    let outcome = session
        .deliver("Use Postgres (option pg)", SessionDeliverer::Manager)
        .await
        .expect("deliver answer");
    assert_eq!(
        outcome,
        SessionDeliveryOutcome::ResumedAndConsumed,
        "delivering to the dormant parked session resumes it"
    );

    // Release happened on delivery: a SessionResumed{deliverer=Manager} was
    // emitted and the awaiting flag cleared.
    let after_deliver = sink.events();
    let resumed = find_resumed(&after_deliver).expect("delivery releases via SessionResumed");
    assert_eq!(
        resumed.deliverer,
        SessionDeliverer::Manager,
        "the release records the Manager deliverer (prevented-halts key)"
    );
    assert!(
        !session.is_awaiting_input(),
        "awaiting-input cleared on release"
    );
    assert_eq!(
        session.liveness().await,
        SessionLiveness::Live,
        "the released session is live again"
    );

    // The resumed real agent consumed the delivered answer on startup.
    let resumed_agent = resumer.last_produced();
    let consumed = resumed_agent.recorded_inputs().await;
    assert_eq!(
        consumed.len(),
        1,
        "resumed agent consumes exactly the delivered answer"
    );
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "Use Postgres (option pg)"),
        other => panic!("expected Prompt, got {other:?}"),
    }

    // Ordering invariant: the AgentQuestion park precedes the SessionResumed
    // release in the recorded stream (parked, then released — never the other
    // way around).
    let question_idx = after_deliver
        .iter()
        .position(|e| matches!(e, SessionEvent::AgentQuestion(_)))
        .expect("question event present");
    let resumed_idx = after_deliver
        .iter()
        .position(|e| matches!(e, SessionEvent::SessionResumed(_)))
        .expect("resumed event present");
    assert!(
        question_idx < resumed_idx,
        "the question park must precede its release"
    );
}
