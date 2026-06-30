// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lowest-layer verification for Session-Lifecycle M0: the [`Session`]
//! abstraction's authoritative `Live` / `Dormant` / `Resuming` state.
//!
//! Validates `specs/Public/Session-Lifecycle.md` (Session State) and the M0
//! milestone in `specs/Public/Session-Lifecycle.milestones.org`.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/Public/Session-Lifecycle.md

use std::sync::Arc;

use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{Session, SessionLiveness, SessionRegistry, SharedRunningAgent};

/// A Session reports `Live` while a process backs it, `Dormant` after the
/// process exits, and `Resuming` while a process is being materialized.
#[tokio::test]
async fn test_session_state_live_dormant_resuming() {
    // A session created without a backing process is Dormant: its history is
    // durable and addressable by id, but nothing is running.
    let dormant = Session::dormant("sess-dormant");
    assert_eq!(dormant.session_id(), "sess-dormant");
    assert!(dormant.running_agent().is_none());
    assert_eq!(dormant.liveness().await, SessionLiveness::Dormant);

    // A session backed by a running agent is Live.
    let agent: SharedRunningAgent = Arc::new(MockRunningAgent::new("sess-1", vec![]));
    let mut session = Session::live("sess-1", agent.clone());
    assert!(session.running_agent().is_some());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // When the backing process exits, liveness becomes Dormant — even though
    // a (now-dead) handle is still attached. Liveness reflects the real state
    // of the process, not the mere presence of a handle.
    agent.stop().await.expect("stop mock agent");
    assert!(!agent.is_running().await);
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);

    // While a fresh process is being materialized from durable state, the
    // session reports the transient Resuming state.
    session.mark_resuming();
    assert!(session.running_agent().is_none());
    assert_eq!(session.liveness().await, SessionLiveness::Resuming);

    // Adopting the freshly materialized handle under the same id returns to
    // Live and clears the Resuming marker (continuous history, new process).
    let resumed: SharedRunningAgent = Arc::new(MockRunningAgent::new("sess-1", vec![]));
    session.adopt(resumed.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // An explicit park / controlled stop returns the session to Dormant.
    session.mark_dormant();
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);
}

/// The registry resolves a Session — live or dormant — by id.
#[tokio::test]
async fn test_session_registry_resolves_live_and_dormant_by_id() {
    let registry = SessionRegistry::new();
    assert!(registry.is_empty());

    let agent: SharedRunningAgent = Arc::new(MockRunningAgent::new("live-session", vec![]));
    registry.register(Session::live("live-session", agent));
    registry.register(Session::dormant("dormant-session"));

    assert_eq!(registry.len(), 2);
    assert!(registry.contains("live-session"));
    assert!(registry.contains("dormant-session"));

    // A live session resolves and reports Live.
    let live = registry.get("live-session").expect("live session resolvable by id");
    assert_eq!(live.lock().await.liveness().await, SessionLiveness::Live);

    // A dormant session — with no live process — is equally resolvable.
    let dormant = registry.get("dormant-session").expect("dormant session resolvable by id");
    assert_eq!(
        dormant.lock().await.liveness().await,
        SessionLiveness::Dormant
    );

    // Unknown ids do not resolve.
    assert!(registry.get("nope").is_none());

    // Resolving and mutating through the registry transitions the shared
    // entry; a subsequent lookup observes the new state.
    dormant.lock().await.mark_resuming();
    let again = registry.get("dormant-session").expect("still resolvable");
    assert_eq!(
        again.lock().await.liveness().await,
        SessionLiveness::Resuming
    );

    assert!(registry.remove("live-session").is_some());
    assert!(!registry.contains("live-session"));
}
