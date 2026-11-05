// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Task-Resource-Management **M9 (Non-cooperative server-crash recovery)**
//! verification (§9).
//!
//! §9 is the uncooperative counterpart of the cooperative hot-upgrade handoff: a
//! replica that crashes WITHOUT publishing a successor is recovered by
//! lease-expiry takeover + epoch fencing, and its in-flight `creating` ops are
//! resolved via the operations ledger's `uncertain` path — never a blind
//! re-create. These tests compose the **REAL** `ah-local-db` stores the M9
//! decision logic drives:
//!
//!   * [`take_over_crashed_shard`] over the REAL [`ShardStore`] leaderless
//!     claim + epoch bump (§9 lease-expiry takeover);
//!   * the REAL executor-side [`ExecutorEpochStore`] AND session-sink
//!     [`SessionEpochStore`] fences rejecting a revived crashed owner (§9 / §4 /
//!     §8.2);
//!   * the REAL [`OperationsStore`] `uncertain` / expired-claim-reclaim /
//!     stable-idempotency-token machinery (§9 / §4/§5).
//!
//! The salvage-vs-recover behaviour that composes the live reconciler +
//! presence subsystem lives in the sibling integration test
//! `crates/ah-cli/tests/noncoop_crash_recovery_m9.rs`
//! (`e2e_noncoop_crash_salvages_reconnecting_agents`).
//!
//! With no Postgres URL the DB-backed parts run against in-memory SQLite, which
//! exercises exactly the same store code over the `Any` pool.

use std::time::Duration;

use ah_local_db::{
    DEFAULT_CELL_ID, Database, EnqueueOp, EpochCheck, ExecutorEpochStore, HandoffKind,
    IdentityTuple, OpState, OperationsStore, SalvageWindowStore, ServerNodeStore, SessionEpoch,
    SessionEpochStore, ShardStore, TakeoverOutcome, provider_idempotency_key, shard_id_for,
    take_over_crashed_shard,
};

const DEPLOYMENT: &str = "deploy-m9";

/// §9: after an uncoordinated crash, a peer takes over the crashed owner's shard
/// on lease expiry (bumping the epoch), and a revived old owner's operations /
/// RPCs are rejected as stale by BOTH the executor-side epoch store and the
/// session-sink epoch store — no server-level split-brain.
///
/// Composes the REAL [`ShardStore`] (claim + bump), [`ExecutorEpochStore`] (§4
/// executor-side validation) and [`SessionEpochStore`] (§8.2 session-sink twin).
#[tokio::test]
async fn e2e_noncoop_crash_shard_takeover_fences_revived_owner() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let sid = shard_id_for("org-X", "session", "0");

    let shards = ShardStore::new(pool);
    let exec_epochs = ExecutorEpochStore::new(pool);
    let session_epochs = SessionEpochStore::new(pool);
    let nodes = ServerNodeStore::new(pool);

    // ----- The crashed owner is the live owner of the shard at epoch 1. -----
    nodes.register("owner-crashed", "v1", "e1").await.unwrap();
    shards.ensure(DEFAULT_CELL_ID, &sid, "org-X", "0").await.unwrap();
    let e_owner = shards.claim(DEFAULT_CELL_ID, &sid, "owner-crashed", 300).await.unwrap();
    assert!(e_owner.claimed);
    assert_eq!(e_owner.epoch, 1);

    // The owner's executor RPCs are accepted at epoch 1 (records the high-water
    // mark on the REAL executor-side store), and it drives session "sess-X".
    assert_eq!(
        exec_epochs.check_and_record(DEFAULT_CELL_ID, &sid, 1).await.unwrap(),
        EpochCheck::Accepted
    );
    // The session runs at its INITIAL execution epoch before any recovery.
    assert!(
        session_epochs
            .admit("sess-X", SessionEpoch::INITIAL)
            .await
            .unwrap()
            .is_admitted()
    );

    // ----- The owner crashes uncoordinated: no successor published, and its
    //       shard lease expires in DB time. A peer must NOT be able to steal a
    //       still-live lease, so first prove the takeover is gated on expiry. --
    let peer = "peer-takeover";
    nodes.register(peer, "v1", "e2").await.unwrap();
    let premature = take_over_crashed_shard(
        pool,
        DEFAULT_CELL_ID,
        &sid,
        peer,
        300,
        DEPLOYMENT,
        Duration::from_secs(120),
    )
    .await
    .unwrap();
    assert!(
        !premature.took_over,
        "a live owner's shard must not be taken over before its lease expires"
    );
    assert_eq!(premature.epoch, 1, "no epoch bump without a real takeover");

    // The crash: force the lease deadline into the past (DB time), modelling the
    // owner no longer renewing.
    shards.set_deadline_for_test(DEFAULT_CELL_ID, &sid, -30).await.unwrap();

    // ----- Lease-expiry takeover (§9): the peer claims leaderlessly + bumps the
    //       epoch. No successor was published → NON-cooperative crash → the
    //       DEFAULT salvage window. -----
    let takeover: TakeoverOutcome = take_over_crashed_shard(
        pool,
        DEFAULT_CELL_ID,
        &sid,
        peer,
        300,
        DEPLOYMENT,
        Duration::from_secs(120),
    )
    .await
    .unwrap();
    assert!(
        takeover.took_over,
        "the crashed owner's expired shard is taken over"
    );
    assert_eq!(
        takeover.epoch, 2,
        "takeover bumps the shard epoch to fence the old owner"
    );
    assert_eq!(takeover.owner_node.as_deref(), Some(peer));
    assert_eq!(
        takeover.handoff,
        HandoffKind::NonCooperative,
        "no pre-published successor → non-cooperative crash path"
    );
    assert_eq!(takeover.salvage_window, Duration::from_secs(120));

    // The new owner, running its startup recover pass, sends executor RPCs at the
    // bumped epoch (records the new high-water mark) and recovers session "sess-X"
    // via §8 (bump its execution epoch).
    assert_eq!(
        exec_epochs
            .check_and_record(DEFAULT_CELL_ID, &sid, takeover.epoch)
            .await
            .unwrap(),
        EpochCheck::Accepted
    );
    let new_session_epoch = session_epochs.bump("sess-X").await.unwrap();
    assert_eq!(new_session_epoch, SessionEpoch::new(1));

    // ----- The crashed server REVIVES and tries to resume acting as owner. Both
    //       fences reject it — no server-level split-brain (§9). -----

    // (a) Executor-side: its buffered RPC still carries the stale shard epoch 1.
    let revived_rpc = exec_epochs.check_and_record(DEFAULT_CELL_ID, &sid, 1).await.unwrap();
    assert_eq!(
        revived_rpc,
        EpochCheck::Rejected {
            highest_accepted: 2
        },
        "the revived owner's stale-epoch RPC must be fenced executor-side"
    );

    // (b) Session-sink: its buffered session output carries the stale execution
    //     epoch 0, rejected by the durable per-session fence.
    let revived_output = session_epochs.admit("sess-X", SessionEpoch::INITIAL).await.unwrap();
    assert!(
        revived_output.is_rejected(),
        "the revived owner's stale session output must be fenced session-side, got {revived_output:?}"
    );

    // The new owner's own current-epoch effects are still admitted at both sinks
    // (the fences reject ONLY the stale revived owner, not the live new owner).
    assert_eq!(
        exec_epochs.check_and_record(DEFAULT_CELL_ID, &sid, 2).await.unwrap(),
        EpochCheck::Accepted
    );
    assert!(session_epochs.admit("sess-X", new_session_epoch).await.unwrap().is_admitted());

    // The shard is durably owned by the peer at the bumped epoch — a single owner.
    let shard = shards.get(DEFAULT_CELL_ID, &sid).await.unwrap().unwrap();
    assert_eq!(shard.owner_node.as_deref(), Some(peer));
    assert_eq!(shard.epoch, 2);
}

/// §9 / §4/§5: an in-flight `create` operation the crash left behind is resolved
/// via the operations ledger's `uncertain` path — adopt the existing resource by
/// tag / stable idempotency token — NEVER a blind second provider create.
///
/// Composes the REAL [`OperationsStore`]: the create intent + outbox op land in
/// ONE transaction (R1 persist-before-allocate), the crash leaves the op mid-
/// flight (ambiguous timeout → `uncertain`, and separately an expired worker
/// claim), and the new owner resolves both WITHOUT enqueuing a second create.
#[tokio::test]
async fn test_inflight_creating_op_resolved_via_uncertain_path() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let ops = OperationsStore::new(pool);

    let op_id = "op-create-crashed";
    let lease_id = "lease-create-crashed";
    let params = ah_local_db::IntendParams {
        lease_id: lease_id.to_string(),
        org_id: "tenant-1".to_string(),
        team_id: None,
        orchestrator: "aws-ec2".to_string(),
        lease_kind: ah_local_db::LeaseKind::SessionInstance,
        session_id: Some("sess-Y".to_string()),
        session_group_id: None,
        shard_id: Some(shard_id_for("org-Y", "session", "0")),
        region: Some("us-east-1".to_string()),
        attributes: None,
        expires_at: None,
    };
    let enqueue = EnqueueOp {
        identity: IdentityTuple::new("default", "org-Y", "org-Y:session:0", 1, op_id),
        lease_id: Some(lease_id.to_string()),
        op_type: "create".to_string(),
        payload: Some(r#"{"image":"ah-agent","tags":{"ah-owner":"deploy-m9"}}"#.to_string()),
    };
    // R1: the `creating` lease + the outbox create op commit atomically.
    ops.intend_lease_and_enqueue(&params, &enqueue).await.unwrap();

    // ----- The crashed owner's worker claimed the op and issued the provider
    //       create, but crashed before recording the result — an AMBIGUOUS
    //       timeout. The op is marked `uncertain` (the provider call may or may
    //       not have taken effect). -----
    let claimed = ops.claim_next("worker-crashed", 60).await.unwrap().expect("claim create op");
    assert_eq!(claimed.operation_id, op_id);
    assert_eq!(claimed.op_type, "create");
    // The provider idempotency token is the STABLE value derived from the op id,
    // so any retry presents the SAME token → a provider no-op, never a 2nd VM.
    let stable_token = provider_idempotency_key(op_id);
    assert_eq!(claimed.provider_idempotency_key, stable_token);
    ops.mark_uncertain(
        op_id,
        Some(r#"{"reason":"lost create response on crash"}"#),
        Some("worker-crashed"),
    )
    .await
    .unwrap();
    assert_eq!(ops.state_of(op_id).await.unwrap(), Some(OpState::Uncertain));

    // ----- The new owner's recover pass lists the `uncertain` ops and resolves
    //       this one by ADOPTING the existing resource — the create DID take
    //       effect, discovered by tag / the stable idempotency token — via the
    //       UNFENCED terminal transition (owner = None). No blind re-create. ----
    let uncertain = ops.list_uncertain().await.unwrap();
    assert_eq!(
        uncertain.len(),
        1,
        "the crash left exactly one uncertain create op"
    );
    assert_eq!(uncertain[0].operation_id, op_id);
    // The reconciler recomputes the deterministic resource name / matches the
    // tag from the SAME stable idempotency token that provisioned the lease.
    let create_key = ops.create_idempotency_key_for_lease(lease_id).await.unwrap();
    assert_eq!(
        create_key.as_deref(),
        Some(stable_token.as_str()),
        "the adopt path keys off the SAME stable idempotency token, never a fresh one"
    );
    // Adopt-by-tag: resolve the uncertain op to succeeded with the discovered
    // provider handle (unfenced — the reconciler did not claim it via a worker).
    ops.mark_succeeded(
        op_id,
        Some("vm-adopted-by-tag"),
        Some(r#"{"resolved":"adopted existing resource by tag (uncertain path)"}"#),
        None,
    )
    .await
    .unwrap();
    assert_eq!(ops.state_of(op_id).await.unwrap(), Some(OpState::Succeeded));
    assert_eq!(
        ops.provider_handle_of(op_id).await.unwrap().as_deref(),
        Some("vm-adopted-by-tag")
    );

    // The op ledger holds exactly ONE create op for the lease — the crash + the
    // recovery never produced a second create (never a blind re-create).
    // (A duplicate enqueue of the same operation_id is a ledger no-op.)
    ops.enqueue(&enqueue).await.unwrap();
    assert_eq!(
        ops.create_idempotency_key_for_lease(lease_id).await.unwrap().as_deref(),
        Some(stable_token.as_str()),
        "still exactly one stable create-op token — no second create was ever enqueued"
    );

    // ----- Complementary path: a worker's `running` create op whose claim
    //       EXPIRED in the crash is reclaimed to `queued` and re-run under the
    //       SAME stable token by the new owner's worker — redelivery is safe,
    //       still never a blind second create. -----
    let op2 = "op-create-crashed-2";
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new("default", "org-Y", "org-Y:session:0", 1, op2),
        lease_id: Some("lease-2".to_string()),
        op_type: "create".to_string(),
        payload: None,
    })
    .await
    .unwrap();
    // The crashed worker claims with an already-expired TTL (crash right after).
    let first = ops.claim_next("worker-crashed", -10).await.unwrap().expect("claim");
    assert_eq!(first.operation_id, op2);
    assert_eq!(ops.state_of(op2).await.unwrap(), Some(OpState::Running));
    // The new owner's worker reclaims the expired claim and re-runs it.
    let redelivered = ops.claim_next("worker-new", 60).await.unwrap().expect("reclaim");
    assert_eq!(redelivered.operation_id, op2);
    assert_eq!(
        redelivered.provider_idempotency_key,
        provider_idempotency_key(op2),
        "the re-run presents the SAME stable idempotency token → provider no-op, not a 2nd VM"
    );
    assert_eq!(
        redelivered.attempt, 2,
        "attempt bumped once per real claim; the reclaim did not fabricate a new op"
    );
}

/// Sanity: `classify_handoff`/`take_over_crashed_shard` treat a still-active
/// coordinated-upgrade salvage extension as the COOPERATIVE path (the §6 hot
/// upgrade), NOT a non-cooperative crash — the same shard machinery serves both,
/// differing only in the salvage-window setting (§9).
#[tokio::test]
async fn cooperative_extension_is_not_a_crash_takeover() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let sid = shard_id_for("org-Z", "session", "0");
    let shards = ShardStore::new(pool);
    let nodes = ServerNodeStore::new(pool);
    nodes.register("owner", "v1", "e").await.unwrap();
    nodes.register("successor", "v2", "e").await.unwrap();
    shards.ensure(DEFAULT_CELL_ID, &sid, "org-Z", "0").await.unwrap();
    shards.claim(DEFAULT_CELL_ID, &sid, "owner", 300).await.unwrap();
    shards.set_deadline_for_test(DEFAULT_CELL_ID, &sid, -30).await.unwrap();

    // A coordinated upgrade published a durable salvage-window extension.
    SalvageWindowStore::new(pool)
        .extend(DEPLOYMENT, 600, 600, "successor", "v2")
        .await
        .unwrap();

    let outcome = take_over_crashed_shard(
        pool,
        DEFAULT_CELL_ID,
        &sid,
        "successor",
        300,
        DEPLOYMENT,
        Duration::from_secs(120),
    )
    .await
    .unwrap();
    assert!(outcome.took_over);
    assert_eq!(
        outcome.handoff,
        HandoffKind::Cooperative,
        "an active salvage extension is the cooperative hot-upgrade path"
    );
    assert_eq!(
        outcome.salvage_window,
        Duration::from_secs(600),
        "the cooperative path honours the widened salvage window"
    );
}
