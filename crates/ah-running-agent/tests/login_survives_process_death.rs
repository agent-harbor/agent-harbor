// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests **M5** acceptance:
//! `e2e_login_request_survives_process_death`.
//!
//! A login-parked session whose process dies is resumable once the durable
//! `LoginRequest` completes — with **no login-specific restart machinery**. The
//! login park rides the same `Session::deliver` park/resume seam as feedback, so
//! the durable record (persisted in the DB, tenant-scoped) plus the durable inbox
//! are sufficient: after the original process is gone, a brand-new `Session`
//! reconstructed from persistence (`Session::dormant` — no live process attached,
//! exactly the post-death state) resumes when the completion is delivered, and
//! the freshly-materialized process drains the synthetic authenticated message.
//!
//! This mocks only the persistence boundary (the durable inbox) and the resume
//! recipe; the `Session` state machine and the deliver-routing decision under
//! test run for real, and the resumed process is a real `MockRunningAgent`.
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

/// In-memory durable-inbox double (append-only, per session id). Survives the
/// death of the original process, as the real durable inbox does.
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

/// The standard resumer: materializes a fresh process and drains the durable
/// inbox into it — the ordinary resume recipe, with nothing login-specific.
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

impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn persist_status(&self, _session_id: &str, status: SessionStatus) {
        self.statuses.lock().unwrap().push(status);
    }
}

/// A login-parked session whose process dies is resumable once the durable
/// LoginRequest completes, using only the standard resume seam.
#[tokio::test]
async fn e2e_login_request_survives_process_death() {
    let inbox = Arc::new(RecordingInbox::default());
    let sink = Arc::new(RecordingSink::default());
    let session_id = "login-parked-session";

    // --- Phase 1: the original process parks on a login, then DIES. ---
    {
        let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        let mut session = Session::live(session_id, agent as SharedRunningAgent);
        session.set_inbox(inbox.clone());
        session.set_resumer(resumer.clone());
        session.set_lifecycle_sink(sink.clone());

        // Detection raised a LoginRequest; the session parks on it (Dormant).
        session.await_login("login-req-death", "gemini", "");
        assert_eq!(session.liveness().await, SessionLiveness::Dormant);
        assert!(session.is_awaiting_input());

        // The process dies: the whole `Session` (and its in-memory live handle) is
        // dropped here at end of scope, leaving only the durable record + inbox.
    }

    // --- Phase 2: a NEW process/`Session` is reconstructed from persistence. It
    // has no live agent attached (the death state) — modelled by
    // `Session::dormant`. There is no login-specific restart path: the same
    // resumer and inbox that any parked session uses are rewired. ---
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let mut resumed_session = Session::dormant(session_id);
    resumed_session.set_inbox(inbox.clone());
    resumed_session.set_resumer(resumer.clone());
    resumed_session.set_lifecycle_sink(sink.clone());
    resumed_session.set_awaiting_input(true);
    assert_eq!(
        resumed_session.liveness().await,
        SessionLiveness::Dormant,
        "the reconstructed post-death session has no live process"
    );

    // --- Phase 3: the durable LoginRequest completes. The completion delivers the
    // synthetic authenticated message through the SINGLE `Session::deliver` entry
    // point (deliverer = System) — the exact resume seam the REST completion
    // handler drives — and the reconstructed session resumes. ---
    let outcome = resumed_session
        .deliver("authenticated", SessionDeliverer::System)
        .await
        .expect("deliver synthetic authenticated message to the reconstructed session");
    assert_eq!(
        outcome,
        SessionDeliveryOutcome::ResumedAndConsumed,
        "completing the durable login resumes the post-death session via the standard seam"
    );
    assert_eq!(
        resumed_session.liveness().await,
        SessionLiveness::Live,
        "the resumed session is live again and can retry the provider call"
    );
    assert!(!resumed_session.is_awaiting_input());

    // The freshly-materialized process consumed the synthetic authenticated
    // message drained from the durable inbox — no login-specific machinery, just
    // the ordinary resume recipe.
    let resumed_agent = resumer.last_produced();
    let consumed = resumed_agent.recorded_inputs().await;
    assert_eq!(
        consumed.len(),
        1,
        "the resumed process consumes exactly the delivered message"
    );
    match &consumed[0] {
        AgentInput::Prompt(s) => assert_eq!(s, "authenticated"),
        other => panic!("expected Prompt, got {other:?}"),
    }
}
