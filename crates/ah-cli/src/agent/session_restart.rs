// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-Resource-Management **M11** — the *live-wiring* layer that binds the M8
//! split-brain-safe restart decision logic
//! ([`ah_local_db::session_fence`]) to the running server's real surfaces (§8).
//!
//! M8 shipped the pure decision logic (the [`SessionEpochFence`], the
//! `unreachable != dead` [`classify_liveness`], the ordered
//! [`RestartCoordinator`], the injectable [`SubstrateController`]). This module
//! closes M8's three deferred live-wiring gaps:
//!
//! - **§8.1 — bind `classify_liveness` to the live health/presence loop.**
//!   [`classify_session_liveness`] reads the running
//!   [`ExecutorPresenceRegistry`] snapshot and builds the one canonical
//!   [`HealthSignal`] (`missed_heartbeats` + elapsed-since-last-heartbeat +
//!   `reattach_window`) the pure policy consumes — so `Suspect` is decided from
//!   real heartbeats, never a hand-rolled reading, and a still-reattachable
//!   executor reads `Live`.
//! - **§8.3 — a production [`SubstrateController`] over the real operations
//!   ledger.** [`LedgerSubstrateController`] issues STONITH as a **real,
//!   idempotent `delete` op through [`OperationsStore`]**, drained by the **real
//!   operations worker** ([`operations_worker::drain_once`]), and answers
//!   `is_gone` from the substrate control plane's own inventory
//!   ([`VmOrchestrator::list_vms`]) — never the agent's cooperation. The stale
//!   instance is the one under the lease's recorded id that carries the
//!   lease's own R3 owning-lease tag (`ah-lease-id`, §8.3 "Which instance is
//!   the stale one"): only it is deleted, and it is gone when no instance under
//!   the id carries the tag and none is untagged.
//! - **§8.4 — compose [`ResumePlan`] with a real durable snapshot store.**
//!   [`record_fenced_snapshot`] takes the branch snapshot as a durable,
//!   epoch-fenced session-event through the same authoritative sink
//!   ([`SessionEventStore::append_session_fenced`]) and returns its stable id, so
//!   the [`RestartCoordinator`]'s [`ResumePlan`] resumes from a snapshot that
//!   actually exists in the durable store — a zombie's post-fence writes are
//!   discarded, not merged.
//!
//! [`SessionEpochFence`]: ah_local_db::SessionEpochFence
//! [`classify_liveness`]: ah_local_db::classify_liveness
//! [`RestartCoordinator`]: ah_local_db::RestartCoordinator
//! [`SubstrateController`]: ah_local_db::SubstrateController
//! [`HealthSignal`]: ah_local_db::HealthSignal
//! [`ResumePlan`]: ah_local_db::ResumePlan
//! [`OperationsStore`]: ah_local_db::OperationsStore
//! [`ExecutorPresenceRegistry`]: ah_rest_server::executor_presence::ExecutorPresenceRegistry
//! [`VmOrchestrator::list_vms`]: ah_vm::VmOrchestrator::list_vms

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{
    AnyPool, EffectKind, EnqueueOp, HealthSignal, IdentityTuple, LivenessVerdict, OperationsStore,
    SessionEpoch, SessionEpochStore, SessionEventStore, classify_liveness,
};
use ah_rest_server::executor_presence::ExecutorPresenceRegistry;

use crate::agent::operations_worker::{OWNING_LEASE_FENCE, drain_once, read_owning_lease};

/// §8.1 — classify a session executor's liveness from the **live presence
/// registry**, the same surface the reconciler's `PresenceLiveness` reads.
///
/// Returns `None` when the executor is unknown to the registry (never enrolled /
/// already forgotten) — the caller treats an absent record as "nothing to
/// classify" and does not fabricate a verdict. Otherwise it maps the registry's
/// FSM state one-to-one onto the pure [`HealthSignal`] and applies
/// [`classify_liveness`], which can only ever return [`LivenessVerdict::Live`] or
/// [`LivenessVerdict::Suspect`] (never "dead"): a still-reattachable executor is
/// `Live`, one silent past the `reattach_window` is `Suspect`.
pub async fn classify_session_liveness(
    registry: &ExecutorPresenceRegistry,
    executor_id: &str,
    now: Instant,
) -> Option<LivenessVerdict> {
    let record = registry.snapshot(executor_id).await?;
    let signal = HealthSignal {
        missed_heartbeats: record.state.missed_heartbeats,
        elapsed_since_last_heartbeat: now.saturating_duration_since(record.state.last_heartbeat),
        reattach_window: registry.cfg().reattach_window,
    };
    Some(classify_liveness(signal))
}

/// §8.4 — take the branch snapshot the replacement will resume from as a
/// **durable, epoch-fenced** record in the authoritative session-output sink, and
/// return its stable id (`"session-snapshot:{session_id}:{seq}"`).
///
/// The snapshot is written through [`SessionEventStore::append_session_fenced`]
/// under `epoch`, so it is admitted only while that epoch is current for the
/// session (the fence protects the snapshot commit exactly as it protects any
/// other authoritative output). Returns `None` if the write was fenced (a stale
/// caller must not be able to plant the snapshot a replacement resumes from).
///
/// The returned id is what the [`ResumePlan`]'s `fenced_snapshot_id` carries, so
/// the resume is provably from a snapshot that exists in the durable store.
///
/// [`ResumePlan`]: ah_local_db::ResumePlan
pub async fn record_fenced_snapshot(
    events: &SessionEventStore<'_>,
    epochs: &SessionEpochStore<'_>,
    session_id: &str,
    epoch: SessionEpoch,
    payload: Option<&str>,
) -> Result<Option<String>, String> {
    let seq = events
        .append_session_fenced(
            epochs,
            session_id,
            epoch,
            EffectKind::BranchSnapshot,
            "branch-snapshot",
            payload,
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(seq.map(|seq| format!("session-snapshot:{session_id}:{seq}")))
}

/// §8.3 — a production [`SubstrateController`] that drives STONITH through the
/// **real idempotent operations ledger** and confirms death against the
/// **substrate control plane's own inventory**.
///
/// - [`terminate`](SubstrateController::terminate) enqueues an idempotent
///   `delete` op (a duplicate delivery of the same `operation_id` is a ledger
///   no-op) marked as the owning-lease fence
///   ([`OWNING_LEASE_FENCE`]), and then runs one real operations-worker drain
///   pass. The worker reads the owning-lease tag of the instance under the
///   lease's recorded id immediately before the delete, force-deletes it only
///   when it carries this lease's tag (the stale instance), reads the tag again
///   right after, and records both readings with the outcome on the op
///   ([`stop_evidence`](Self::stop_evidence)); it marks the lease terminated
///   (I3) only once the stale instance is confirmed gone
///   (Task-Resource-Management §8.3, "Which instance is the stale one").
/// - [`is_gone`](SubstrateController::is_gone) asks the substrate control plane
///   directly (its inventory and tagged inventory) — the arbiter of death is
///   the cloud API, never the agent's cooperation. It answers "gone" when no
///   instance under the id carries this lease's tag; an instance under the id
///   with another lease's tag does not keep the stale one present, and an
///   untagged one does (it is reported as unverifiable in the op's evidence).
///
/// The sync trait methods bridge to the async ledger via the captured tokio
/// [`Handle`](tokio::runtime::Handle) with `block_in_place`, so this controller
/// **must be constructed and driven inside a multi-threaded tokio runtime** (the
/// daemon's `#[tokio::main]` runtime, or a `#[tokio::test(flavor = "multi_thread")]`).
///
/// [`SubstrateController`]: ah_local_db::SubstrateController
pub struct LedgerSubstrateController {
    pool: AnyPool,
    orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    /// The orchestrator id the target lease's VM lives on (for the `is_gone`
    /// inventory query).
    orchestrator_id: String,
    worker_node: String,
    deployment_id: String,
    /// The durable lease whose substrate VM is being STONITHed.
    lease_id: String,
    /// The op identity (carries the STABLE delete `operation_id` — the ledger
    /// idempotency token) so a re-issued terminate is a ledger no-op.
    delete_identity: IdentityTuple,
    handle: tokio::runtime::Handle,
}

impl LedgerSubstrateController {
    /// Build a controller bound to one session's target lease + delete op. The
    /// `delete_identity`'s `operation_id` is the stable ledger idempotency token.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool: AnyPool,
        orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>>,
        orchestrator_id: impl Into<String>,
        worker_node: impl Into<String>,
        deployment_id: impl Into<String>,
        lease_id: impl Into<String>,
        delete_identity: IdentityTuple,
    ) -> Self {
        Self {
            pool,
            orchestrators,
            orchestrator_id: orchestrator_id.into(),
            worker_node: worker_node.into(),
            deployment_id: deployment_id.into(),
            lease_id: lease_id.into(),
            delete_identity,
            handle: tokio::runtime::Handle::current(),
        }
    }

    /// The async body of `terminate` — enqueue the idempotent delete op and run
    /// one real operations-worker drain pass over it. Exposed so an already-async
    /// caller can drive STONITH without the `block_in_place` bridge.
    pub async fn terminate_async(&self, instance_id: &str) -> Result<(), String> {
        let ops = OperationsStore::new(&self.pool);
        let payload = format!(
            r#"{{"vm_id":{},"fence":{}}}"#,
            json_str(instance_id),
            json_str(OWNING_LEASE_FENCE)
        );
        ops.enqueue(&EnqueueOp {
            identity: self.delete_identity.clone(),
            lease_id: Some(self.lease_id.clone()),
            op_type: "delete".to_string(),
            payload: Some(payload),
        })
        .await
        .map_err(|e| format!("enqueue delete op: {e}"))?;
        // Drive the REAL operations worker: it force-deletes the substrate VM and
        // confirms it gone by inventory `list`, then marks the lease terminated.
        drain_once(
            &self.pool,
            &self.orchestrators,
            &self.worker_node,
            &self.deployment_id,
        )
        .await;
        Ok(())
    }

    /// The evidence the fence recorded on its `delete` op (JSON): the
    /// owning-lease-tag reading immediately before the delete (`before`),
    /// whether it deleted, the reading right after it (`after`), the
    /// `outcome` (`confirmed-gone`, `not-confirmed`, `unverifiable`,
    /// `unreadable` or `delete-failed`) and, for an untagged instance under
    /// the id, the `unverifiable` report for the operator. `None` before the
    /// worker attempted the delete.
    ///
    /// # Errors
    ///
    /// The ledger could not be read.
    pub async fn stop_evidence(&self) -> Result<Option<String>, String> {
        OperationsStore::new(&self.pool)
            .result_of(&self.delete_identity.operation_id)
            .await
            .map_err(|e| format!("read the delete op's evidence: {e}"))
    }
}

impl ah_local_db::SubstrateController for LedgerSubstrateController {
    fn terminate(&self, instance_id: &str) -> Result<(), String> {
        let instance = instance_id.to_string();
        tokio::task::block_in_place(|| self.handle.block_on(self.terminate_async(&instance)))
    }

    fn is_gone(&self, instance_id: &str) -> bool {
        // Ask the substrate control plane directly (the arbiter) — never the
        // agent. `list_vms` is synchronous on the orchestrator.
        // §8.3: gone when no instance under the id carries this lease's tag
        // and none is untagged. An inventory that cannot be read cannot
        // confirm (fail-closed: §8.6 refuses to launch until confirmed OR
        // fenced+snapshot).
        match self.orchestrators.get(&self.orchestrator_id) {
            Some(orch) => read_owning_lease(orch.as_ref(), instance_id, &self.lease_id)
                .is_ok_and(|reading| reading.confirms_gone()),
            None => false,
        }
    }
}

/// Minimal JSON string escaper for the delete-op payload (`vm_id`). Avoids
/// pulling `serde_json` just to encode one field.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}
