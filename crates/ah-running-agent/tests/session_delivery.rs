// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lowest-layer verification for Session-Lifecycle M1: unified delivery
//! routing through [`Session::deliver`].
//!
//! Validates `specs/Public/Session-Lifecycle.md` (§Unified Delivery) and the M1
//! milestone in `specs/Public/Session-Lifecycle.milestones.org`.
//!
//! These tests mock only the persistence boundary (the durable inbox) and the
//! resume recipe (which materializes a process). The `Session` state machine
//! and the routing decision under test run for real; the resumed process is a
//! real [`MockRunningAgent`] that really consumes the queued inbox message on
//! startup — nothing about the deliver-routing contract is faked.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/Public/Session-Lifecycle.md

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, RunningAgent, RunningAgentResult, Session, SessionDeliverer,
    SessionDeliveryOutcome, SessionInbox, SessionLifecycleSink, SessionLiveness, SessionResumer,
    SharedRunningAgent,
};

/// An in-memory durable-inbox double. Records every enqueued message per
/// session id, in order — the same append-only contract the production
/// `.ah/instructions.md` inbox / recorded history provides.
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

/// A resumer that really materializes a fresh [`MockRunningAgent`] and drains
/// the durable inbox into it on startup — exactly the M1 "trigger resume"
/// contract. (Production wiring of `SessionForker` + `AgentExecutor::import_session`
/// is M2; this is the minimal-but-real resume the M1 verification requires.)
struct DrainingResumer {
    inbox: Arc<RecordingInbox>,
    /// The handles produced by resume, kept so the test can inspect what the
    /// resumed process consumed.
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
        // Materialize a fresh live process from durable state ...
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        // ... and consume the queued inbox messages on startup.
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

impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn persist_status(&self, _session_id: &str, status: SessionStatus) {
        self.statuses.lock().unwrap().push(status);
    }
}

/// `deliver()` on a `Live` session pushes the message to the running agent AND
/// persists it to the durable inbox (so it is not lost if the process dies
/// before consuming it).
#[tokio::test]
async fn test_deliver_live_pushes_to_agent() {
    let inbox = Arc::new(RecordingInbox::default());
    let agent = Arc::new(MockRunningAgent::new("live-deliver", vec![]));

    let mut session = Session::live("live-deliver", agent.clone() as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    let outcome = session.deliver("hello live", SessionDeliverer::Human).await.expect("deliver");
    assert_eq!(outcome, SessionDeliveryOutcome::PushedToLive);

    // Pushed to the running agent ...
    let recorded = agent.recorded_inputs().await;
    assert_eq!(
        recorded.len(),
        1,
        "exactly one input pushed to the live agent"
    );
    match &recorded[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "hello live"),
        other => panic!("expected Prompt, got {other:?}"),
    }

    // ... AND persisted to the durable inbox so it survives process death.
    assert_eq!(
        inbox.messages_for("live-deliver"),
        vec!["hello live".to_string()],
        "live delivery must also persist to the durable inbox"
    );

    // Still live after delivery.
    assert_eq!(session.liveness().await, SessionLiveness::Live);
}

/// `deliver()` on a `Dormant` session resumes it and the resumed process
/// consumes the queued message on startup.
#[tokio::test]
async fn test_deliver_dormant_resumes_and_consumes() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());

    let mut session = Session::dormant("dormant-deliver");
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(sink.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);

    let outcome = session
        .deliver("please continue", SessionDeliverer::Manager)
        .await
        .expect("deliver");
    assert_eq!(outcome, SessionDeliveryOutcome::ResumedAndConsumed);

    // The message was queued to the durable inbox before resume.
    assert_eq!(
        inbox.messages_for("dormant-deliver"),
        vec!["please continue".to_string()]
    );

    // A real process was materialized and it CONSUMED the queued message on
    // startup (not merely re-logged it).
    let resumed = resumer.last_produced();
    assert_eq!(resumed.session_id(), "dormant-deliver");
    let consumed = resumed.recorded_inputs().await;
    assert_eq!(
        consumed.len(),
        1,
        "resumed process consumes exactly the queued message"
    );
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "please continue"),
        other => panic!("expected Prompt, got {other:?}"),
    }

    // The session is now Live, backed by the freshly adopted handle.
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // A SessionResumed event carrying the Manager deliverer was emitted at the
    // Dormant -> Resuming transition (M3 event, M1 transition).
    let resumed_event = sink
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|e| match e {
            SessionEvent::SessionResumed(ev) => Some(ev.clone()),
            _ => None,
        })
        .expect("deliver to a dormant session emits SessionResumed");
    assert_eq!(resumed_event.deliverer, SessionDeliverer::Manager);

    // The persisted status sequence reconciles liveness: Resuming at the resume
    // transition (final in-memory liveness is Live via the adopted handle).
    assert!(
        sink.statuses.lock().unwrap().contains(&SessionStatus::Resuming),
        "resume transition persists a Resuming status"
    );
}

/// `deliver()` on a session that is already `Resuming` only queues the message
/// (the in-flight materializing process drains the inbox on startup); it does
/// not start a second resume.
#[tokio::test]
async fn test_deliver_resuming_queues_only() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));

    let mut session = Session::dormant("resuming-deliver");
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());

    // Force the transient Resuming state (a process is already materializing).
    session.mark_resuming();
    assert_eq!(session.liveness().await, SessionLiveness::Resuming);

    let outcome = session.deliver("queued msg", SessionDeliverer::System).await.expect("deliver");
    assert_eq!(outcome, SessionDeliveryOutcome::Queued);

    // Queued to the inbox; no new process materialized by this deliver.
    assert_eq!(
        inbox.messages_for("resuming-deliver"),
        vec!["queued msg".to_string()]
    );
    assert!(
        resumer.produced.lock().unwrap().is_empty(),
        "delivering to a Resuming session must not start a second resume"
    );
    assert_eq!(session.liveness().await, SessionLiveness::Resuming);
}
