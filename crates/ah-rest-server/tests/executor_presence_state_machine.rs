// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M14 integration tests for the server-side presence state machine.
//!
//! Covers two entries from
//! `milestones/Executor-Enrollment.plan.org §M14.Verification`:
//!
//! 1. `presence_transitions_through_degraded_to_lost`
//! 2. `reaped_executor_triggers_restart_policy`
//!
//! Both use the tight test configuration from
//! [`PresenceConfig::tight_for_tests`] so a full cycle completes in
//! well under a second; the production thresholds (15 s / 30 s / 120 s)
//! are out of reach for a unit-style integration suite.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{Database, IssuedSvidRow, IssuedSvidStore};
use ah_rest_server::executor_presence::{
    ExecutorPresence, ExecutorPresenceRegistry, PresenceConfig, RestartPolicy, SessionAction,
    SessionEntry,
};

async fn fresh_registry() -> Arc<ExecutorPresenceRegistry> {
    Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ))
}

async fn fresh_registry_with_db(db: Arc<Database>) -> Arc<ExecutorPresenceRegistry> {
    Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::tight_for_tests()).with_database(db))
}

// =============================================================================
// 1. presence_transitions_through_degraded_to_lost
// =============================================================================

/// Stop sending heartbeats; assert Available → Degraded after the
/// degraded threshold and Degraded → Lost after the Lost threshold.
/// Then resume heartbeats before Reaped fires and assert Degraded
/// (or Lost) → Available without affecting any session row.
#[tokio::test(flavor = "multi_thread")]
async fn presence_transitions_through_degraded_to_lost() {
    let reg = fresh_registry().await;
    let cfg = *reg.cfg();
    let t0 = Instant::now();

    reg.register("exec-a", "vm-a", t0).await;
    reg.add_session(
        "exec-a",
        SessionEntry {
            session_id: "s1".into(),
            policy: RestartPolicy::RerunOnNewExecutor,
        },
    )
    .await;

    // (1) Before the degraded threshold: still Available.
    let outcome = reg.tick_all(t0 + cfg.degraded_after / 2).await;
    assert!(outcome.is_empty(), "no transitions before threshold");
    let snap = reg.snapshot("exec-a").await.unwrap();
    assert_eq!(snap.state.presence, ExecutorPresence::Available);

    // (2) Past degraded threshold: Available → Degraded.
    let t1 = t0 + cfg.degraded_after + Duration::from_millis(20);
    let outcomes = reg.tick_all(t1).await;
    assert_eq!(outcomes.len(), 1, "one transition expected");
    assert_eq!(outcomes[0].from, ExecutorPresence::Available);
    assert_eq!(outcomes[0].to, ExecutorPresence::Degraded);
    assert!(
        outcomes[0].actions.is_empty(),
        "Degraded does not touch sessions"
    );

    // (3) Past lost threshold: Degraded → Lost.
    let t2 = t0 + cfg.lost_after + Duration::from_millis(20);
    let outcomes = reg.tick_all(t2).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].from, ExecutorPresence::Degraded);
    assert_eq!(outcomes[0].to, ExecutorPresence::Lost);
    let snap = reg.snapshot("exec-a").await.unwrap();
    assert!(
        snap.state.entered_lost_at.is_some(),
        "entered_lost_at recorded so the reattach window can countdown"
    );
    // Session row must still be present (Lost ≠ Reaped).
    assert_eq!(snap.sessions.len(), 1);

    // (4) Heartbeat in Lost (within reattach window) → Available.
    let t3 = t2 + Duration::from_millis(50);
    let outcome = reg.record_heartbeat("exec-a", t3).await.unwrap();
    assert_eq!(outcome.from, ExecutorPresence::Lost);
    assert_eq!(outcome.to, ExecutorPresence::Available);
    let snap = reg.snapshot("exec-a").await.unwrap();
    assert_eq!(snap.state.presence, ExecutorPresence::Available);
    assert_eq!(
        snap.sessions.len(),
        1,
        "session must not have been touched by the recovery transition"
    );
}

// =============================================================================
// 2. reaped_executor_triggers_restart_policy
// =============================================================================

/// Same setup, but never send another heartbeat. After Lost has been
/// reached and the reattach_window expires, assert the registry
/// reports `Reaped` and emits the right `SessionAction` per session
/// policy, AND the SVIDs in SQLite are revoked.
#[tokio::test(flavor = "multi_thread")]
async fn reaped_executor_triggers_restart_policy() {
    // Open an in-memory database with all migrations applied; seed it
    // with one issued SVID belonging to the executor we're about to
    // reap.
    let db = Arc::new(Database::open_in_memory().await.expect("open db"));
    let reg = fresh_registry_with_db(db.clone()).await;
    let cfg = *reg.cfg();
    let t0 = Instant::now();

    let svid_store = IssuedSvidStore::new(db.pool());
    let row = IssuedSvidRow {
        serial_hex: "deadbeef".into(),
        tenant: "t".into(),
        team_id: None,
        owner_user_id: None,
        project: None,
        vm_id: "vm-r".into(),
        spiffe_id: "spiffe://ah.local/ah/executor/vm-r".into(),
        issued_at: 0,
        expires_at: 9_999_999_999,
        revoked_at: None,
        session: None,
        managed: None,
    };
    svid_store.record_issued(&row).await.expect("record svid");

    reg.register("exec-r", "vm-r", t0).await;

    for (sid, policy) in [
        ("s1", RestartPolicy::RerunOnNewExecutor),
        ("s2", RestartPolicy::HoldForManualRecovery),
        ("s3", RestartPolicy::FailTask),
    ] {
        reg.add_session(
            "exec-r",
            SessionEntry {
                session_id: sid.into(),
                policy,
            },
        )
        .await;
    }

    // Push through Available → Degraded → Lost.
    let _ = reg.tick_all(t0 + cfg.degraded_after + Duration::from_millis(20)).await;
    let _ = reg.tick_all(t0 + cfg.lost_after + Duration::from_millis(20)).await;
    let snap = reg.snapshot("exec-r").await.unwrap();
    assert_eq!(snap.state.presence, ExecutorPresence::Lost);

    // Wait past the reattach window.
    let t_reap = t0 + cfg.lost_after + cfg.reattach_window + Duration::from_millis(50);
    let outcomes = reg.tick_all(t_reap).await;
    assert_eq!(outcomes.len(), 1, "one Reaped transition expected");
    assert_eq!(outcomes[0].from, ExecutorPresence::Lost);
    assert_eq!(outcomes[0].to, ExecutorPresence::Reaped);

    // Reaped → RestartPolicy applied per session.
    let actions = &outcomes[0].actions;
    assert_eq!(actions.len(), 3);
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, SessionAction::Reschedule { session_id } if session_id == "s1"))
    );
    assert!(
        actions.iter().any(
            |a| matches!(a, SessionAction::NeedsAttention { session_id } if session_id == "s2")
        )
    );
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, SessionAction::Fail { session_id } if session_id == "s3"))
    );

    // SVIDs for the reaped executor's vm_id are revoked in SQLite.
    let stored = svid_store.get_by_serial("deadbeef").await.unwrap().unwrap();
    assert!(
        stored.revoked_at.is_some(),
        "SVID row must be marked revoked after Reap"
    );
}
