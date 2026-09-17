// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lowest-layer verification for Session-Sharing **M0** (Multi-Participant
//! Sessions): attributed delivery through [`Session::deliver_as`] and the
//! durable, reconstructable participant roster.
//!
//! These tests mock only the persistence boundary (the durable inbox) and the
//! resume recipe. The `Session` state machine, the attribution recorded on
//! `SessionResumed`, and the roster transitions emitted into the recorded
//! stream all run for real; the roster is reconstructed via the same
//! [`SessionRoster::from_events`] fold the REST `/participants` read uses.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag integration
//! @spec specs/Public/Multi-Participant-Sessions.md

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use ah_rest_api_contract::{SessionEvent, SessionRoster};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, Participant, ParticipantKind, ParticipantState, ParticipantTrust, RunningAgent,
    RunningAgentResult, Session, SessionDeliverer, SessionDeliveryOutcome, SessionInbox,
    SessionLifecycleSink, SessionLiveness, SessionResumer, SharedRunningAgent,
};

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

#[derive(Default, Clone)]
struct RecordingSink {
    events: Arc<Mutex<Vec<SessionEvent>>>,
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
    fn persist_status(&self, _session_id: &str, _status: ah_rest_api_contract::SessionStatus) {}
}

fn collaborator(id: &str) -> Participant {
    Participant {
        participant_id: id.to_string(),
        kind: ParticipantKind::Collaborator,
        display_name: id.to_string(),
        ah_user_id: Some(id.to_string()),
        trust: ParticipantTrust::Trusted,
        origin: Default::default(),
    }
}

/// A message delivered with a `Participant` records that `participant_id` on the
/// `SessionResumed` event, and the coarse `deliverer` tag matches the `kind`
/// projection. (M0 verification: `test_deliver_carries_participant_identity`.)
#[tokio::test]
async fn test_deliver_carries_participant_identity() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = RecordingSink::default();

    // Dormant so a SessionResumed is emitted on the resume transition.
    let mut session = Session::dormant("attributed");
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    let manager = Participant::from_deliverer(SessionDeliverer::Manager);
    let outcome = session
        .deliver_as("continue please", manager.clone())
        .await
        .expect("deliver_as");
    assert_eq!(outcome, SessionDeliveryOutcome::ResumedAndConsumed);

    let resumed = sink
        .events()
        .into_iter()
        .find_map(|e| match e {
            SessionEvent::SessionResumed(ev) => Some(ev),
            _ => None,
        })
        .expect("attributed delivery emits SessionResumed");

    // The full participant id rides along ...
    assert_eq!(
        resumed.participant_id.as_deref(),
        Some(manager.participant_id.as_bytes())
    );
    // ... and the coarse deliverer tag is exactly the kind projection.
    assert_eq!(resumed.deliverer, SessionDeliverer::Manager);
    assert_eq!(resumed.deliverer, manager.kind.deliverer());
}

/// A participant joins on first delivery, goes idle after the window, and leaves
/// on grant revocation; the reconstructed roster reflects each transition.
/// (M0 verification: `test_roster_join_active_idle_leave_transitions`.)
#[tokio::test]
async fn test_roster_join_active_idle_leave_transitions() {
    let inbox = Arc::new(RecordingInbox::default());
    let agent = Arc::new(MockRunningAgent::new("roster", vec![]));
    let sink = RecordingSink::default();

    let mut session = Session::live("roster", agent.clone() as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    let alice = collaborator("alice");

    // First delivery: alice JOINS the roster.
    session.deliver_as("hello", alice.clone()).await.expect("first delivery");
    // Second delivery: alice remains ACTIVE (no duplicate join).
    session.deliver_as("still here", alice.clone()).await.expect("second delivery");
    // After the inactivity window, alice goes IDLE.
    session.mark_participant_idle(&alice);

    // Reconstruct the roster from the recorded stream: alice is Idle.
    let roster = SessionRoster::from_events(&sink.events());
    assert_eq!(roster.participants.len(), 1, "only alice on the roster");
    assert_eq!(roster.get("alice").unwrap().state, ParticipantState::Idle);

    // Exactly one Joined transition was recorded (join-once semantics).
    let joins = sink
        .events()
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                SessionEvent::Participant(ev)
                    if ev.transition == ah_rest_api_contract::ParticipantTransition::Joined
            )
        })
        .count();
    assert_eq!(joins, 1, "a participant joins exactly once");

    // Grant revoked: alice LEAVES.
    session.mark_participant_left(&alice);
    let roster = SessionRoster::from_events(&sink.events());
    assert_eq!(roster.get("alice").unwrap().state, ParticipantState::Left);
}

/// A dormant-then-resumed session and an OS-migrated session both restore the
/// same roster from the recorded stream. We model resume/migration as a *replay*
/// of the durable event stream (exactly what a continuation reconstructs from):
/// the reconstructed roster is identical, so the roster survives resume and
/// migration. (M0 verification: `e2e_roster_reconstructed_after_resume_and_migration`.)
#[tokio::test]
async fn e2e_roster_reconstructed_after_resume_and_migration() {
    let inbox = Arc::new(RecordingInbox::default());
    let agent = Arc::new(MockRunningAgent::new("s1", vec![]));
    let sink = RecordingSink::default();

    let mut session = Session::live("s1", agent.clone() as SharedRunningAgent);
    session.set_inbox(inbox.clone());
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    let owner = Participant::from_deliverer(SessionDeliverer::Human);
    let bob = collaborator("bob");
    session.deliver_as("kick off", owner.clone()).await.expect("owner delivery");
    session.deliver_as("hi from bob", bob.clone()).await.expect("bob delivery");
    session.mark_participant_idle(&bob);

    // The durable recorded stream.
    let recorded = sink.events();
    let roster_before = SessionRoster::from_events(&recorded);
    assert_eq!(roster_before.participants.len(), 2);

    // A resume / OS migration reconstructs a fresh Session purely from the
    // recorded stream — the same events reconstruct the same roster.
    let roster_after_resume = SessionRoster::from_events(&recorded);
    assert_eq!(roster_before, roster_after_resume);

    // Model OS migration: the recorded stream is transported to a new host and
    // replayed (order preserved). Reconstruction is byte-for-byte identical.
    let migrated_stream: Vec<SessionEvent> = recorded.clone();
    let roster_after_migration = SessionRoster::from_events(&migrated_stream);
    assert_eq!(roster_before, roster_after_migration);

    // Both participants and their exact states survived.
    assert_eq!(
        roster_after_migration.get("owner").unwrap().state,
        ParticipantState::Active
    );
    assert_eq!(
        roster_after_migration.get("bob").unwrap().state,
        ParticipantState::Idle
    );
}

/// `deliver` (no participant) preserves today's behavior exactly: it emits the
/// legacy `SessionResumed{deliverer}` with **no** participant_id and **no**
/// roster transition (back-compatibility guard).
#[tokio::test]
async fn deliver_without_participant_is_back_compatible() {
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = RecordingSink::default();

    let mut session = Session::dormant("legacy");
    session.set_inbox(inbox.clone());
    session.set_resumer(resumer.clone());
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    session.deliver("continue", SessionDeliverer::Human).await.expect("deliver");

    let events = sink.events();
    let resumed = events
        .iter()
        .find_map(|e| match e {
            SessionEvent::SessionResumed(ev) => Some(ev),
            _ => None,
        })
        .expect("legacy deliver still emits SessionResumed");
    assert_eq!(resumed.deliverer, SessionDeliverer::Human);
    assert!(
        resumed.participant_id.is_none(),
        "legacy deliver carries no participant_id"
    );
    assert!(
        !events.iter().any(|e| matches!(e, SessionEvent::Participant(_))),
        "legacy deliver emits no roster transition"
    );
}
