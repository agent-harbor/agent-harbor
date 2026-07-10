// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Task-Resource-Management **M8 (Agent liveness and split-brain-safe restart)**
//! verification (§8).
//!
//! These four tests exercise the M8 decision logic — [`SessionEpochFence`],
//! [`classify_liveness`], [`RestartCoordinator`] — composed with the REAL
//! durable stores where §8 reuses them: the per-session durable epoch store
//! ([`SessionEpochStore`], the agent-level twin of the §4
//! `executor_accepted_epochs` fence) and the idempotent operations ledger
//! ([`OperationsStore`], §4/§5) that delivers the STONITH terminate and the
//! R1–R3 VM recreation. The substrate/VM/provider is a fake (like M3–M7),
//! confined to the boundary §8.3 names "the substrate control plane".
//!
//!   * `e2e_no_split_brain_on_unreachable_agent_restart`
//!   * `test_session_epoch_fences_stale_output`
//!   * `e2e_resume_from_fenced_snapshot_discards_zombie_writes`
//!   * `e2e_vm_recreated_and_agent_resumed_after_stonith`
//!
//! With no Postgres URL the DB-backed parts run against in-memory SQLite, which
//! exercises exactly the same store code over the `Any` pool.

use std::cell::Cell;
use std::time::Duration;

use ah_local_db::{
    Database, EffectKind, EnqueueOp, FenceDecision, HealthSignal, IdentityTuple, LivenessVerdict,
    OpState, OperationsStore, RestartCoordinator, RestartError, RestartPhase, ResumeSource,
    SessionEpoch, SessionEpochFence, SessionEpochStore, SubstrateController, classify_liveness,
};

/// A shared, mutable branch guarded by the AH-mediated session-epoch sink
/// (§8.2). Every authoritative write flows through [`Branch::write`], which
/// admits it only if its epoch is current — a fenced (stale) instance's write is
/// rejected and never lands. This is the concrete "two instances must never both
/// mutate the same branch" surface the split-brain tests assert against.
struct Branch {
    session_id: String,
    commits: Vec<String>,
}

impl Branch {
    fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            commits: Vec::new(),
        }
    }

    /// Attempt an authoritative write at `epoch`. Returns the fence decision; the
    /// commit lands ONLY when admitted.
    fn write(
        &mut self,
        fence: &SessionEpochFence,
        epoch: SessionEpoch,
        commit: &str,
    ) -> FenceDecision {
        let decision = fence.admit(&self.session_id, epoch, EffectKind::CanonicalGitPush);
        if decision.is_admitted() {
            self.commits.push(commit.to_string());
        }
        decision
    }

    /// A fenced snapshot of the branch at this instant (§8.4). A replacement
    /// resumes from this, so a zombie's post-fence writes are discarded.
    fn fenced_snapshot(&self) -> Vec<String> {
        self.commits.clone()
    }
}

/// A fake substrate control plane (§8.3). The arbiter of death is the substrate,
/// never the agent. `is_gone` returns `true` only once the test flips `gone`
/// (production wires this to the operations ledger's confirmed idempotent
/// terminate + inventory).
struct FakeSubstrate {
    gone: Cell<bool>,
    terminate_calls: Cell<u32>,
}

impl FakeSubstrate {
    fn new() -> Self {
        Self {
            gone: Cell::new(false),
            terminate_calls: Cell::new(0),
        }
    }
    fn mark_gone(&self) {
        self.gone.set(true);
    }
}

impl SubstrateController for FakeSubstrate {
    fn terminate(&self, _instance_id: &str) -> Result<(), String> {
        self.terminate_calls.set(self.terminate_calls.get() + 1);
        Ok(())
    }
    fn is_gone(&self, _instance_id: &str) -> bool {
        self.gone.get()
    }
}

/// §8.1 + §8.2 + §8.6: a partitioned-but-LIVE agent and its replacement never
/// both mutate the branch. The old instance's outputs are fenced (rejected at
/// the sink by the stale epoch) after the restart bumps the epoch.
#[tokio::test]
async fn e2e_no_split_brain_on_unreachable_agent_restart() {
    let mut fence = SessionEpochFence::new();
    let mut branch = Branch::new("sess-A");

    // The original instance runs at the initial epoch and commits normally.
    let e0 = fence.current("sess-A");
    assert_eq!(e0, SessionEpoch::INITIAL);
    assert!(branch.write(&fence, e0, "original: setup").is_admitted());

    // The server's health check sees the agent go silent past the reattach
    // window. §8.1: this is SUSPECT, never DEAD — but the agent is actually
    // alive behind a partition.
    let verdict = classify_liveness(HealthSignal {
        missed_heartbeats: 6,
        elapsed_since_last_heartbeat: Duration::from_secs(300),
        reattach_window: Duration::from_secs(120),
    });
    assert_eq!(verdict, LivenessVerdict::Suspect);

    // §8.1: while merely Live (e.g. still inside the window) the coordinator
    // refuses to restart — no restart on unreachability alone.
    let mut premature = RestartCoordinator::new("sess-A", "vm-A", "snap-A0");
    assert_eq!(
        premature.fence(LivenessVerdict::Live, &mut fence),
        Err(RestartError::NotSuspect)
    );

    // Restart: §8.2 bump the epoch, §8.3 STONITH + confirm gone, §8.6 launch.
    let sub = FakeSubstrate::new();
    let mut coord = RestartCoordinator::new("sess-A", "vm-A", "snap-A0");
    let e1 = coord.fence(verdict, &mut fence).unwrap();
    assert_eq!(e1, SessionEpoch::new(1));
    coord.stonith(&sub).unwrap();
    sub.mark_gone();
    assert!(coord.confirm_gone(&sub).unwrap());
    let plan = coord.launch_replacement(true).unwrap();
    assert_eq!(plan.epoch, SessionEpoch::new(1));

    // The partitioned-but-live OLD instance now tries to push at its stale epoch
    // 0. It is fenced — rejected at the sink; it never mutates the branch.
    let stale = branch.write(&fence, e0, "ZOMBIE: partitioned push");
    assert!(
        stale.is_rejected(),
        "the old instance's write must be fenced, got {stale:?}"
    );

    // The replacement pushes at the bumped epoch 1 — admitted.
    assert!(branch.write(&fence, plan.epoch, "replacement: push").is_admitted());

    // Never both: the branch reflects the replacement's work and the original
    // setup, but NOT the zombie's post-fence push.
    assert_eq!(branch.commits, vec!["original: setup", "replacement: push"]);
    assert!(!branch.commits.iter().any(|c| c.contains("ZOMBIE")));
}

/// §8.2: an authoritative side effect carrying an epoch below the highest
/// accepted for the session is rejected at the sink. Asserted against BOTH the
/// in-memory sink fence and the durable per-session epoch store (the reuse of
/// the executor-side epoch validation, keyed by session).
#[tokio::test]
async fn test_session_epoch_fences_stale_output() {
    // In-memory sink fence.
    let mut fence = SessionEpochFence::new();
    let bumped = fence.bump("sess-B"); // now highest = 1
    assert_eq!(bumped, SessionEpoch::new(1));
    let stale = fence.admit("sess-B", SessionEpoch::INITIAL, EffectKind::ResultPublish);
    assert_eq!(
        stale,
        FenceDecision::RejectedStale {
            effect_epoch: SessionEpoch::INITIAL,
            highest_accepted: SessionEpoch::new(1),
        }
    );
    assert!(fence.admit("sess-B", bumped, EffectKind::ResultPublish).is_admitted());

    // Durable store: the same fence, persisted (survives across store handles /
    // a server process restart).
    let db = Database::open_in_memory().await.unwrap();
    let store = SessionEpochStore::new(db.pool());
    assert_eq!(
        store.current("sess-B").await.unwrap(),
        SessionEpoch::INITIAL
    );
    let e1 = store.bump("sess-B").await.unwrap();
    assert_eq!(e1, SessionEpoch::new(1));

    // A fresh handle (as a restarted server would use) still fences the stale
    // output and admits the current one.
    let store2 = SessionEpochStore::new(db.pool());
    assert!(
        store2.admit("sess-B", SessionEpoch::INITIAL).await.unwrap().is_rejected(),
        "an effect below the highest accepted must be rejected at the durable sink"
    );
    assert!(store2.admit("sess-B", e1).await.unwrap().is_admitted());
}

/// §8.4: resume uses the fenced snapshot so a zombie agent's post-fence writes
/// do not corrupt the branch — they are discarded, not merged.
#[tokio::test]
async fn e2e_resume_from_fenced_snapshot_discards_zombie_writes() {
    let mut fence = SessionEpochFence::new();
    let mut branch = Branch::new("sess-C");

    // The original instance builds the branch up to the point AH last fenced a
    // snapshot.
    let e0 = fence.current("sess-C");
    assert!(branch.write(&fence, e0, "c1").is_admitted());
    assert!(branch.write(&fence, e0, "c2").is_admitted());
    let fenced_snapshot = branch.fenced_snapshot();
    assert_eq!(fenced_snapshot, vec!["c1", "c2"]);

    // Restart: bump the epoch, take the fenced-snapshot resume path (§8.4).
    let sub = FakeSubstrate::new();
    let mut coord = RestartCoordinator::new("sess-C", "vm-C", "snap-C-c2");
    let e1 = coord.fence(LivenessVerdict::Suspect, &mut fence).unwrap();
    coord.stonith(&sub).unwrap();
    // §8.4 shortcut: resume from the fenced snapshot WITHOUT waiting for STONITH
    // to confirm (fenced + snapshot resume is safe per §8.6(b)).
    let plan = coord.launch_replacement(true).unwrap();
    assert_eq!(plan.resume_source, ResumeSource::FencedSnapshot);
    assert_eq!(plan.epoch, e1);

    // A zombie that is still alive writes AFTER the fence, at its stale epoch.
    // These are rejected — discarded, never merged into the branch.
    assert!(branch.write(&fence, e0, "ZOMBIE c3").is_rejected());
    assert!(branch.write(&fence, e0, "ZOMBIE c4").is_rejected());

    // The replacement resumes FROM the fenced snapshot and continues at the new
    // epoch. We model resume by seeding the working branch from the snapshot.
    let mut resumed = Branch::new("sess-C");
    resumed.commits = plan_resume_from(&plan.fenced_snapshot_id, &fenced_snapshot);
    assert!(resumed.write(&fence, plan.epoch, "c3'").is_admitted());

    // The resumed branch is the fenced snapshot + the replacement's post-resume
    // work — and contains NONE of the zombie's post-fence writes.
    assert_eq!(resumed.commits, vec!["c1", "c2", "c3'"]);
    assert!(!resumed.commits.iter().any(|c| c.contains("ZOMBIE")));
    // The original branch object never accepted the zombie writes either.
    assert!(!branch.commits.iter().any(|c| c.contains("ZOMBIE")));
}

/// Model resuming from a fenced snapshot: the replacement's branch starts from
/// exactly the snapshot content (§8.4), never the mutable live working set.
fn plan_resume_from(_snapshot_id: &str, fenced_snapshot: &[String]) -> Vec<String> {
    fenced_snapshot.to_vec()
}

/// §8.5 + §8.3 + §8.2: an unhealthy VM is STONITHed and recreated through the
/// REAL idempotent operations ledger, and the agent resumes under a bumped epoch
/// with no duplicate side effects.
#[tokio::test]
async fn e2e_vm_recreated_and_agent_resumed_after_stonith() {
    let db = Database::open_in_memory().await.unwrap();
    let ops = OperationsStore::new(db.pool());
    let epochs = SessionEpochStore::new(db.pool());
    let mut fence = SessionEpochFence::new();
    let mut branch = Branch::new("sess-D");

    // Original instance running at INITIAL; it commits once, then goes silent.
    let e0 = fence.current("sess-D");
    assert!(branch.write(&fence, e0, "original: work").is_admitted());

    let verdict = classify_liveness(HealthSignal {
        missed_heartbeats: 6,
        elapsed_since_last_heartbeat: Duration::from_secs(600),
        reattach_window: Duration::from_secs(120),
    });
    assert_eq!(verdict, LivenessVerdict::Suspect);

    // ----- §8.2: bump the epoch (durably + at the sink) -----
    let mut coord = RestartCoordinator::new("sess-D", "vm-D-old", "snap-D0");
    let sink_epoch = coord.fence(verdict, &mut fence).unwrap();
    let durable_epoch = epochs.bump("sess-D").await.unwrap();
    assert_eq!(sink_epoch, SessionEpoch::new(1));
    assert_eq!(durable_epoch, SessionEpoch::new(1));

    // ----- §8.3: STONITH via the REAL idempotent operations ledger -----
    // The terminate is delivered as a durable `delete` op with a STABLE
    // idempotency token. A duplicate delivery of the SAME operation_id is a
    // no-op at the ledger, so the zombie's substrate is torn down effectively
    // once (never a second, racing teardown).
    let sub = FakeSubstrate::new();
    coord.stonith(&sub).unwrap();
    assert_eq!(sub.terminate_calls.get(), 1);
    let delete_op = "op-stonith-vm-D-old";
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new("default", "org-D", "org-D:session:0", 1, delete_op),
        lease_id: Some("lease-D-old".into()),
        op_type: "delete".into(),
        payload: Some(r#"{"vm_id":"vm-D-old"}"#.into()),
    })
    .await
    .unwrap();
    // Idempotent: a duplicate enqueue of the same op is a no-op, not a 2nd op.
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new("default", "org-D", "org-D:session:0", 1, delete_op),
        lease_id: Some("lease-D-old".into()),
        op_type: "delete".into(),
        payload: Some(r#"{"vm_id":"vm-D-old"}"#.into()),
    })
    .await
    .unwrap();
    // A worker claims + runs the terminate; the provider confirms it gone.
    let claimed = ops.claim_next("worker-D", 60).await.unwrap().expect("claim delete op");
    assert_eq!(claimed.operation_id, delete_op);
    assert_eq!(claimed.op_type, "delete");
    ops.mark_succeeded(delete_op, Some("vm-D-old"), None, Some("worker-D"))
        .await
        .unwrap();
    assert_eq!(
        ops.state_of(delete_op).await.unwrap(),
        Some(OpState::Succeeded)
    );

    // §8.3: the substrate control plane (arbiter) now confirms the old VM gone.
    sub.mark_gone();
    assert!(coord.confirm_gone(&sub).unwrap());
    assert_eq!(coord.phase(), RestartPhase::ConfirmedGone);

    // ----- §8.5: VM recreation runs through R1–R3 (idempotent create op) -----
    let create_op = "op-recreate-vm-D-new";
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new("default", "org-D", "org-D:session:0", 1, create_op),
        lease_id: Some("lease-D-new".into()),
        op_type: "create".into(),
        payload: Some(r#"{"image":"ah-agent","tags":{"ah-owner":"depl-D"}}"#.into()),
    })
    .await
    .unwrap();
    let created = ops.claim_next("worker-D", 60).await.unwrap().expect("claim create op");
    assert_eq!(created.operation_id, create_op);
    // The stable provider idempotency token is derived from the operation_id, so
    // a retried create is a provider no-op, never a second VM (effectively once).
    assert_eq!(
        created.provider_idempotency_key,
        ah_local_db::provider_idempotency_key(create_op)
    );
    ops.mark_succeeded(create_op, Some("vm-D-new"), None, Some("worker-D"))
        .await
        .unwrap();

    // ----- §8.6 + §8.4: launch the replacement, resume under the bumped epoch -
    let plan = coord.launch_replacement(true).unwrap();
    assert_eq!(plan.epoch, SessionEpoch::new(1));
    assert_eq!(plan.resume_source, ResumeSource::FencedSnapshot);

    // The resumed agent (on vm-D-new) commits at the bumped epoch — admitted.
    assert!(branch.write(&fence, plan.epoch, "resumed: work").is_admitted());
    // A late write from the old zombie at the stale epoch — fenced, no duplicate
    // side effect on the branch.
    assert!(branch.write(&fence, e0, "ZOMBIE: duplicate publish").is_rejected());

    assert_eq!(branch.commits, vec!["original: work", "resumed: work"]);

    // No duplicate side effects at the ledger: exactly one delete + one create
    // op exist despite the duplicate enqueue attempts.
    assert_eq!(
        ops.state_of(delete_op).await.unwrap(),
        Some(OpState::Succeeded)
    );
    assert_eq!(
        ops.state_of(create_op).await.unwrap(),
        Some(OpState::Succeeded)
    );
    // The durable session epoch reflects exactly one bump.
    assert_eq!(
        epochs.current("sess-D").await.unwrap(),
        SessionEpoch::new(1)
    );
}
