// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests M1 verification: the session park/resume seam for
//! a durable **login request**.
//!
//! When a provider login is missing/expired, the session parks exactly like any
//! other awaiting-input point — but as a first-class category it emits BOTH the
//! generic `SessionAwaitingInput` and the new `SessionEvent::LoginRequired`
//! (carrying the LoginRequest id, provider, and surface handle). It is released
//! **only** by delivering through the single [`Session::deliver`] entry point
//! (once the LoginRequest transitions to `Completed`), reusing the existing
//! park/resume machinery rather than adding a parallel one.
//!
//! These tests mock only the persistence boundary (the durable inbox) and the
//! resume recipe; the `Session` state machine, the `await_login` park
//! transition, and the deliver-routing decision under test all run for real.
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

impl SessionInbox for RecordingInbox {
    fn enqueue(&self, session_id: &str, message: &str) {
        self.messages
            .lock()
            .unwrap()
            .push((session_id.to_string(), message.to_string()));
    }
}

/// A resumer that materializes a fresh [`MockRunningAgent`] and drains the
/// durable inbox into it on startup — the resumed agent consumes the delivered
/// synthetic authenticated message.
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

fn find_login_required(
    events: &[SessionEvent],
) -> Option<ah_rest_api_contract::SessionLoginRequiredEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::LoginRequired(ev) => Some(ev.clone()),
        _ => None,
    })
}

fn find_awaiting(
    events: &[SessionEvent],
) -> Option<ah_rest_api_contract::SessionAwaitingInputEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::SessionAwaitingInput(ev) => Some(ev.clone()),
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
/// `Session::await_login` goes Dormant, sets awaiting_input, and emits
/// `SessionAwaitingInput` PLUS `LoginRequired` correlated by the same request
/// id (the LoginRequest record id). The park is released ONLY when a synthetic
/// authenticated message is delivered via `Session::deliver` (once the
/// LoginRequest completes), resuming the dormant session.
#[tokio::test]
async fn test_session_await_login_parks_and_emits_login_required() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());

    // Start from a live session backed by a running agent (the agent is running
    // and about to hit a missing/expired provider login).
    let agent = Arc::new(MockRunningAgent::new("login-park", vec![]));
    let mut session = Session::live("login-park", agent as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(sink.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // A provider login is required: park the session on the LoginRequest.
    session.await_login("login-req-7", "claude", "remote_view");

    // The park emitted BOTH events, correlated by the same request id, and the
    // session went dormant (awaiting input).
    let after_park = sink.events();
    assert_eq!(
        count_awaiting(&after_park),
        1,
        "park emits exactly one SessionAwaitingInput"
    );

    let login = find_login_required(&after_park).expect("park emits SessionEvent::LoginRequired");
    assert_eq!(String::from_utf8(login.provider.clone()).unwrap(), "claude");
    assert_eq!(
        String::from_utf8(login.surface.clone()).unwrap(),
        "remote_view"
    );
    assert_eq!(
        String::from_utf8(login.request.clone()).unwrap(),
        "login-req-7",
        "LoginRequired.request carries the LoginRequest id"
    );

    // The generic awaiting-input park is correlated by the SAME request id.
    let awaiting = find_awaiting(&after_park).expect("park emits SessionAwaitingInput");
    assert_eq!(
        String::from_utf8(awaiting.request.clone()).unwrap(),
        "login-req-7",
        "LoginRequired correlates with SessionAwaitingInput by request id"
    );

    assert!(
        session.is_awaiting_input(),
        "session is parked awaiting login completion"
    );
    assert_eq!(
        session.liveness().await,
        SessionLiveness::Dormant,
        "the parked session went dormant"
    );
    // The park persisted a Dormant-mapped status (Paused).
    assert!(
        sink.statuses().contains(&SessionStatus::Paused),
        "await_login persists a Paused (Dormant-mapped) status"
    );

    // CRITICAL: the login park is NOT released before completion is delivered —
    // no SessionResumed yet, and no process was materialized.
    assert!(
        find_resumed(&after_park).is_none(),
        "the login park must NOT be released before completion is delivered"
    );
    assert!(
        resumer.produced.lock().unwrap().is_empty(),
        "no resume happens before delivery"
    );

    // Completion (the LoginRequest transitioned to Completed) delivers a
    // synthetic authenticated message through the SINGLE Session::deliver entry
    // point. This is the only thing that releases the park.
    let outcome = session
        .deliver("login completed for claude", SessionDeliverer::System)
        .await
        .expect("deliver login completion");
    assert_eq!(
        outcome,
        SessionDeliveryOutcome::ResumedAndConsumed,
        "delivering to the dormant parked session resumes it"
    );

    // Release happened on delivery: a SessionResumed was emitted and the
    // awaiting flag cleared.
    let after_deliver = sink.events();
    let resumed = find_resumed(&after_deliver).expect("delivery releases via SessionResumed");
    assert_eq!(
        resumed.deliverer,
        SessionDeliverer::System,
        "the release records the System deliverer (login-completion resume seam)"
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

    // The resumed real agent consumed the delivered synthetic message.
    let resumed_agent = resumer.last_produced();
    let consumed = resumed_agent.recorded_inputs().await;
    assert_eq!(
        consumed.len(),
        1,
        "resumed agent consumes the delivered message"
    );
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "login completed for claude"),
        other => panic!("expected Prompt, got {other:?}"),
    }

    // Ordering invariant: the LoginRequired park precedes the SessionResumed
    // release in the recorded stream.
    let login_idx = after_deliver
        .iter()
        .position(|e| matches!(e, SessionEvent::LoginRequired(_)))
        .expect("login event present");
    let resumed_idx = after_deliver
        .iter()
        .position(|e| matches!(e, SessionEvent::SessionResumed(_)))
        .expect("resumed event present");
    assert!(
        login_idx < resumed_idx,
        "the login park must precede its release"
    );
}

/// e2e_login_completion_resumes_parked_session
///
/// Interactive-Login-Requests M4 verification (task-backed path): once the
/// LoginRequest completion is auto-detected (verifyLogin against the automation
/// profile confirms the carried session), completion fires the resume seam by
/// delivering a synthetic authenticated message through the SINGLE
/// [`Session::deliver`] entry point. That resumes the parked session, which then
/// retries the provider call. The [`SessionResumed`] event records the deliverer
/// field reused for Prevented-Halts accounting.
#[tokio::test]
async fn e2e_login_completion_resumes_parked_session() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());

    let agent = Arc::new(MockRunningAgent::new("login-complete-resume", vec![]));
    let mut session = Session::live("login-complete-resume", agent as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(sink.clone());

    // The requester hits a missing/expired login and parks on the LoginRequest.
    session.await_login("login-req-m4", "claude", "remote_view");
    assert_eq!(
        session.liveness().await,
        SessionLiveness::Dormant,
        "the requester parks awaiting login completion"
    );
    // Completion has NOT been detected yet: the parked session must not resume.
    assert!(
        resumer.produced.lock().unwrap().is_empty(),
        "no resume before completion is auto-detected"
    );

    // Completion auto-detected (carry verified against the automation profile):
    // deliver the synthetic authenticated message through the resume seam.
    let outcome = session
        .deliver(
            "authenticated: claude login completed",
            SessionDeliverer::System,
        )
        .await
        .expect("completion delivery resumes the parked session");
    assert_eq!(
        outcome,
        SessionDeliveryOutcome::ResumedAndConsumed,
        "auto-detected completion resumes the parked session exactly once"
    );

    // The resumed session is live again and the resumed agent retried the
    // provider call by consuming the delivered synthetic authenticated message.
    assert_eq!(session.liveness().await, SessionLiveness::Live);
    let resumed = find_resumed(&sink.events()).expect("completion emits SessionResumed");
    assert_eq!(
        resumed.deliverer,
        SessionDeliverer::System,
        "SessionResumed records the deliverer field reused for Prevented-Halts accounting"
    );
    let resumed_agent = resumer.last_produced();
    let consumed = resumed_agent.recorded_inputs().await;
    assert_eq!(consumed.len(), 1, "resumed agent retries the provider call");
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "authenticated: claude login completed"),
        other => panic!("expected Prompt, got {other:?}"),
    }
}
