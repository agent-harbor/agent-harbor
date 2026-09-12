// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests M1 verification: the production park/release seam
//! for a durable **LoginRequest**.
//!
//! A login park goes `Dormant`/`awaiting_input` exactly like a blocking
//! agent-question — but as a first-class category it emits BOTH the generic
//! `SessionAwaitingInput` and the new `SessionEvent::LoginRequired`. It is
//! released **only** by delivering a synthetic "authenticated" message through
//! the single [`Session::deliver`] entry point (which resumes the dormant
//! session and emits `SessionResumed{deliverer = system}`), reusing the existing
//! park/resume machinery rather than adding a parallel one.
//!
//! These tests mock only the persistence boundary (the durable inbox) and the
//! resume recipe; the `Session` state machine, the park transition, and the
//! deliver-routing decision under test all run for real, and the resumed process
//! is a real [`MockRunningAgent`] that consumes the delivered message.
//!
//! @tag interactive-login-requests
//! @tag integration
//! @spec specs/Public/Interactive-Login-Requests.md

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use ah_rest_api_contract::{SessionEvent, SessionStatus};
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
/// durable inbox into it on startup — the resumed agent consumes the synthetic
/// authenticated message.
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

    fn statuses(&self) -> Vec<SessionStatus> {
        self.statuses.lock().unwrap().clone()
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

fn find_awaiting(
    events: &[SessionEvent],
) -> Option<ah_rest_api_contract::SessionAwaitingInputEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::SessionAwaitingInput(ev) => Some(ev.clone()),
        _ => None,
    })
}

fn find_login_required(
    events: &[SessionEvent],
) -> Option<ah_rest_api_contract::SessionLoginRequiredEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::LoginRequired(ev) => Some(ev.clone()),
        _ => None,
    })
}

fn find_resumed(events: &[SessionEvent]) -> Option<ah_rest_api_contract::SessionResumedEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::SessionResumed(ev) => Some(ev.clone()),
        _ => None,
    })
}

/// test_session_await_login_parks_and_emits_login_required
///
/// `Session::await_login` goes Dormant, sets awaiting_input, persists Paused, and
/// emits BOTH `SessionAwaitingInput` and `SessionEvent::LoginRequired` correlated
/// by the same request id; a `deliver` of the synthetic authenticated message
/// releases it (SessionResumed), reusing the existing deliver path with no
/// parallel release primitive.
#[tokio::test]
async fn test_session_await_login_parks_and_emits_login_required() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());

    // Start from a live session backed by a running agent (a cloud step / any
    // Session-backed requester that needs an authenticated provider session).
    let agent = Arc::new(MockRunningAgent::new("login-park", vec![]));
    let mut session = Session::live("login-park", agent as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(sink.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // The requester detected a missing/expired provider session and raised a
    // LoginRequest: park the session on it.
    session.await_login("login-req-7", "gemini", "");

    // The park emitted BOTH events, correlated by the same request id, and the
    // session went dormant (awaiting input).
    let after_park = sink.events();
    assert_eq!(
        count_awaiting(&after_park),
        1,
        "park emits exactly one SessionAwaitingInput"
    );
    let awaiting = find_awaiting(&after_park).expect("park emits SessionAwaitingInput");
    let login = find_login_required(&after_park).expect("park emits SessionEvent::LoginRequired");
    assert_eq!(String::from_utf8(login.provider.clone()).unwrap(), "gemini");
    assert_eq!(
        String::from_utf8(login.request.clone()).unwrap(),
        "login-req-7"
    );
    assert_eq!(
        login.request, awaiting.request,
        "LoginRequired.request correlates with the SessionAwaitingInput request id"
    );

    // A Dormant-mapped Paused status was persisted so the REST projection agrees
    // with the parked in-memory liveness.
    assert!(
        sink.statuses().contains(&SessionStatus::Paused),
        "park persists a Paused (Dormant-mapped) status"
    );
    assert!(
        session.is_awaiting_input(),
        "session is parked awaiting the login to complete"
    );
    assert_eq!(
        session.liveness().await,
        SessionLiveness::Dormant,
        "the login-parked session went dormant"
    );

    // CRITICAL: the login park is NOT released before completion is delivered —
    // no SessionResumed has been emitted, and no process has been materialized.
    assert!(
        find_resumed(&after_park).is_none(),
        "the login park must NOT be released before an authenticated delivery"
    );
    assert!(
        resumer.produced.lock().unwrap().is_empty(),
        "no resume happens before delivery"
    );

    // Completion delivers a synthetic authenticated message through the SINGLE
    // Session::deliver entry point with deliverer = System (the resume seam from
    // the LoginRequest completion). This is the only thing that releases it.
    let outcome = session
        .deliver("authenticated", SessionDeliverer::System)
        .await
        .expect("deliver synthetic authenticated message");
    assert_eq!(
        outcome,
        SessionDeliveryOutcome::ResumedAndConsumed,
        "delivering to the dormant login-parked session resumes it"
    );

    // Release happened on delivery: a SessionResumed{deliverer=System} was
    // emitted and the awaiting flag cleared.
    let after_deliver = sink.events();
    let resumed = find_resumed(&after_deliver).expect("delivery releases via SessionResumed");
    assert_eq!(
        resumed.deliverer,
        SessionDeliverer::System,
        "the release records the System deliverer (login completion resume seam)"
    );
    assert!(
        !session.is_awaiting_input(),
        "awaiting-input cleared on release"
    );
    assert_eq!(
        session.liveness().await,
        SessionLiveness::Live,
        "the released session is live again and can retry the provider call"
    );

    // The resumed real agent consumed the synthetic authenticated message.
    let resumed_agent = resumer.last_produced();
    let consumed = resumed_agent.recorded_inputs().await;
    assert_eq!(
        consumed.len(),
        1,
        "resumed agent consumes exactly the delivered authenticated message"
    );
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "authenticated"),
        other => panic!("expected Prompt, got {other:?}"),
    }

    // Ordering invariant: the LoginRequired park precedes the SessionResumed
    // release in the recorded stream.
    let login_idx = after_deliver
        .iter()
        .position(|e| matches!(e, SessionEvent::LoginRequired(_)))
        .expect("login-required event present");
    let resumed_idx = after_deliver
        .iter()
        .position(|e| matches!(e, SessionEvent::SessionResumed(_)))
        .expect("resumed event present");
    assert!(
        login_idx < resumed_idx,
        "the login park must precede its release"
    );
}
