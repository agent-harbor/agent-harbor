// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Approval requests (APR-AREQ1, APR-AREQ2): the park/release seam of a
//! session waiting on a person's approval, the sibling of the login park.
//!
//! An approval park goes `Dormant`/`awaiting_input` and emits BOTH the generic
//! `SessionAwaitingInput` and `SessionEvent::ApprovalRequired`. It is released
//! **only** by delivering the decision through the single
//! [`Session::deliver`] entry point, which resumes the dormant session and
//! emits `SessionResumed{deliverer = system}`; no parallel release exists.
//!
//! These tests mock only the persistence boundary (the durable inbox) and the
//! resume recipe; the `Session` state machine, the park transition, and the
//! deliver-routing decision under test all run for real, and the resumed process
//! is a real [`MockRunningAgent`] that consumes the delivered message.
//!
//! @tag approval-requests
//! @tag integration
//! @spec specs/Interactive-Login-Requests.md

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

fn find_approval_required(
    events: &[SessionEvent],
) -> Option<ah_rest_api_contract::SessionApprovalRequiredEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::ApprovalRequired(ev) => Some(ev.clone()),
        _ => None,
    })
}

fn find_resumed(events: &[SessionEvent]) -> Option<ah_rest_api_contract::SessionResumedEvent> {
    events.iter().find_map(|e| match e {
        SessionEvent::SessionResumed(ev) => Some(ev.clone()),
        _ => None,
    })
}

/// `Session::await_approval` parks the session, emits both events with one
/// request id, and only a `deliver` of the decision releases it.
#[tokio::test]
async fn test_session_await_approval_parks_until_the_decision_is_delivered() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());

    let agent = Arc::new(MockRunningAgent::new("approval-park", vec![]));
    let mut session = Session::live("approval-park", agent as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(sink.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    session.await_approval(
        "approval-req-3",
        "publication.approve",
        "Send the intro message",
    );

    let after_park = sink.events();
    assert_eq!(count_awaiting(&after_park), 1);
    let awaiting = find_awaiting(&after_park).expect("park emits SessionAwaitingInput");
    let approval = find_approval_required(&after_park).expect("park emits ApprovalRequired");
    assert_eq!(
        String::from_utf8(approval.category.clone()).unwrap(),
        "publication.approve"
    );
    assert_eq!(
        String::from_utf8(approval.summary.clone()).unwrap(),
        "Send the intro message"
    );
    assert_eq!(
        approval.request, awaiting.request,
        "ApprovalRequired.request correlates with the SessionAwaitingInput request id"
    );
    assert!(sink.statuses().contains(&SessionStatus::Paused));
    assert!(session.is_awaiting_input());
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);
    assert!(
        find_resumed(&after_park).is_none(),
        "the park is not released before a decision is delivered"
    );
    assert!(resumer.produced.lock().unwrap().is_empty());

    let outcome = session
        .deliver("Approved. Send this text: Hello", SessionDeliverer::System)
        .await
        .expect("deliver the decision");
    assert_eq!(outcome, SessionDeliveryOutcome::ResumedAndConsumed);

    let resumed = find_resumed(&sink.events()).expect("delivery releases via SessionResumed");
    assert_eq!(resumed.deliverer, SessionDeliverer::System);
    assert!(!session.is_awaiting_input());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    let consumed = resumer.last_produced().recorded_inputs().await;
    assert_eq!(consumed.len(), 1);
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "Approved. Send this text: Hello"),
        other => panic!("expected Prompt, got {other:?}"),
    }
}
