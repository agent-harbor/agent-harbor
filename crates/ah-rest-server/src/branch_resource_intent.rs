// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side resource-intent wiring for REST-daemon AgentHarborFS branches
//! (Task-Resource-Management M13 transport parity + M16 sound bucket).
//!
//! These helpers mirror the in-process `ah agent branch` helpers
//! (`ah-cli/src/agent/branch.rs`) so a branch created/deleted over the REST
//! transport records the SAME R1/R2 cleanup obligation the in-process path does,
//! in the REST server's state database.
//!
//! # Tenant ownership
//!
//! The obligation belongs to the requesting organization. Every ledger
//! operation goes through [`TenantResourceIntentStore`]: it runs in that
//! organization's signed tenant transaction and stamps it as the intent's
//! `owner_org_id`, which hosted PostgreSQL's forced row-level security on
//! `resource_intents` requires. A branch delete therefore only finds its own
//! organization's obligation. On a local SQLite state database (the daemon's
//! REST server) the same rows carry the local tenant as owner, and the local
//! reconciler/reaper, which scans the ledger deployment-wide, still sees them.
//!
//! # Why the provider bucket matters (the M13 → M16 correction)
//!
//! The held M13 attempt recorded the obligation under `branch_ledger_provider()`
//! = FSKit (macOS) / FUSE — the SUBSTRATE buckets. That was unsound: the
//! substrate reconciler scopes intents to a provider kind and classifies them
//! against that provider's `inventory()`, which scans real host mounts/backing
//! images and NEVER sees a logical REST branch. The intent was therefore
//! permanently unmatched → never renewed → reaped past the salvage window →
//! `confirm_absent` trivially TRUE → advanced to `terminated` **while the branch
//! still lived** (a false discharge — exactly the leak the ledger prevents).
//!
//! M16 fixes this by recording under the dedicated
//! [`LedgerProvider::AgentHarborFsBranch`] bucket, which the control-transport
//! `AgentHarborFsBranchProvider` inventories — so a committed branch intent is matched
//! + renewed every scan and only discharged once the branch is actually gone.

use ah_local_db::resource_intents::ResourceProvider as LedgerProvider;
use ah_local_db::{ResourceIntent, ResourceIntentPlan, TenantResourceIntentStore};
use anyhow::Result;

/// The resource-ledger provider that owns *logical* AgentHarborFS branches. This is
/// the dedicated `AgentHarborFsBranch` bucket — NOT the FSKit/FUSE substrate bucket —
/// so the obligation is matched by the control-transport branch inventory and
/// never false-discharged (see the module docs).
pub fn branch_ledger_provider() -> LedgerProvider {
    LedgerProvider::AgentHarborFsBranch
}

/// Mint a fresh ownership-root id for a new branch (embeddable in a substrate
/// name so it survives the R3 round-trip).
pub fn new_branch_owner_id() -> String {
    format!("branch-{}", uuid::Uuid::new_v4())
}

/// **R1 + R2.** Record the branch's cleanup obligation *before* the branch is
/// allocated, then record the concrete branch id once allocation succeeds.
///
/// The intent row is durably committed (`state=creating`, carrying the
/// owning-branch id + provider + planned name) **before** `allocate` runs, so a
/// crash between intent-write and allocation leaves a reap-eligible intent, not
/// a silent orphan. `allocate` performs the real branch creation and returns the
/// concrete branch id, written back as the intent identity (R2). Idempotent by
/// token via [`TenantResourceIntentStore::provision`].
pub async fn provision_branch_intent<F, Fut>(
    store: &TenantResourceIntentStore,
    owner_id: &str,
    provider: LedgerProvider,
    allocate: F,
) -> Result<ResourceIntent>
where
    F: FnOnce(ResourceIntent) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    store.ensure_branch(owner_id).await?;
    let plan = ResourceIntentPlan {
        branch_id: owner_id.to_string(),
        provider,
        resource_kind: "branch".to_string(),
        planned_name: format!("agentharborfs-branch-{owner_id}"),
        idempotency_token: format!("agentharborfs-branch:{owner_id}"),
    };
    let intent = store
        .provision(&plan, move |intent| async move {
            allocate(intent).await.map_err(|e| ah_local_db::Error::generic(e.to_string()))
        })
        .await?;
    Ok(intent)
}

/// **R2 confirm-before-terminal.** Advance the intent to `terminating`, run the
/// delete + a control-transport list-back confirmation via
/// `delete_and_confirm_gone` (which returns whether the branch is actually
/// gone), and only mark the intent `terminated` once the branch is confirmed
/// absent. If it still lists, the intent is left non-terminal so the
/// reconciler/reaper retries. Returns whether the branch was confirmed gone.
pub async fn terminate_branch_intent<F, Fut>(
    store: &TenantResourceIntentStore,
    intent_id: &str,
    delete_and_confirm_gone: F,
) -> Result<bool>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    store.mark_terminating(intent_id).await?;
    let gone = delete_and_confirm_gone().await?;
    if gone {
        store.mark_terminated(intent_id, true).await?;
    } else {
        tracing::warn!(target: "ah-rest-server",
            "branch resource for intent {intent_id} not confirmed gone after delete; \
             leaving intent non-terminal for the reaper to retry"
        );
    }
    Ok(gone)
}

/// Find the store organization's active intent whose recorded handle is
/// `branch_id` (the AgentHarborFS branch id written back at R2), if any.
pub async fn find_branch_intent(
    store: &TenantResourceIntentStore,
    provider: LedgerProvider,
    branch_id: &str,
) -> Result<Option<ResourceIntent>> {
    let active = store.list_active(provider).await?;
    Ok(active.into_iter().find(|i| i.resource_identity.as_deref() == Some(branch_id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{Database, ResourceIntentState, ResourceIntentStore, TenantContext};
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    /// A minimal in-memory stand-in for the REST daemon's `AgentHarborFsSnapshotManager`
    /// branch surface (create / get / delete), so the server-side obligation
    /// wiring can be exercised without a live AgentHarborFS mount.
    #[derive(Clone, Default)]
    struct FakeBranchManager {
        present: Arc<Mutex<HashSet<String>>>,
    }
    impl FakeBranchManager {
        fn create(&self, id: &str) {
            self.present.lock().unwrap().insert(id.to_string());
        }
        fn delete(&self, id: &str) {
            self.present.lock().unwrap().remove(id);
        }
        /// The control-transport list-back: is the branch still present?
        fn get_present(&self, id: &str) -> bool {
            self.present.lock().unwrap().contains(id)
        }
    }

    /// M16 server-side: the REST-daemon branch create records the obligation
    /// under the `AgentHarborFsBranch` bucket (NOT FSKit/FUSE), and delete confirms
    /// gone via a control-transport list-back before advancing to terminal.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn e2e_server_side_branch_obligation_recorded_and_confirmed() {
        let db = Database::open_in_memory().await.expect("open db");
        let tenant = TenantContext::default();
        let store = TenantResourceIntentStore::new(&db, &tenant);
        let manager = FakeBranchManager::default();
        let branch_id = "rest-branch-001";

        // --- create: obligation recorded BEFORE allocation, under the branch
        //     bucket; concrete branch id written back (R1 + R2). ---------------
        let owner_id = new_branch_owner_id();
        let provider = branch_ledger_provider();
        let mgr = manager.clone();
        let bid = branch_id.to_string();
        let intent =
            provision_branch_intent(&store, &owner_id, provider, move |_intent| async move {
                // The obligation must already be durably committed at allocation time.
                mgr.create(&bid);
                Ok(bid)
            })
            .await
            .expect("provision");
        assert_eq!(intent.state, ResourceIntentState::Running);
        assert_eq!(intent.resource_identity.as_deref(), Some(branch_id));
        let owner: Option<String> =
            sqlx::query_scalar("SELECT owner_org_id FROM resource_intents WHERE id = ?")
                .bind(&intent.id)
                .fetch_one(db.pool())
                .await
                .expect("read owner");
        assert_eq!(
            owner.as_deref(),
            Some(tenant.org_id().as_str()),
            "the obligation is recorded under the requesting organization"
        );
        // The deployment-wide reaper view still sees the tenant's obligation.
        assert!(
            ResourceIntentStore::new(db.pool())
                .list_active(LedgerProvider::AgentHarborFsBranch)
                .await
                .expect("reaper list")
                .iter()
                .any(|i| i.id == intent.id),
            "the local reconciler/reaper must still see the obligation"
        );

        // The obligation lives in the AgentHarborFsBranch bucket...
        let active_branch =
            store.list_active(LedgerProvider::AgentHarborFsBranch).await.expect("list");
        assert!(
            active_branch.iter().any(|i| i.id == intent.id),
            "obligation recorded under the AgentHarborFsBranch bucket"
        );
        // ...and NOT under the FSKit/FUSE substrate buckets — this is the exact
        // false-discharge trap M13 fell into.
        assert!(
            store
                .list_active(LedgerProvider::AgentHarborFsFskit)
                .await
                .expect("list")
                .is_empty(),
            "must NOT be recorded under the FSKit substrate bucket"
        );
        assert!(
            store
                .list_active(LedgerProvider::AgentHarborFsFuse)
                .await
                .expect("list")
                .is_empty(),
            "must NOT be recorded under the FUSE substrate bucket"
        );

        // --- delete case A: the list-back STILL shows the branch → the delete
        //     did not take effect → intent kept non-terminal (reaper retries). --
        let found = find_branch_intent(&store, provider, branch_id)
            .await
            .expect("find")
            .expect("intent present");
        assert_eq!(found.id, intent.id);
        let gone = terminate_branch_intent(&store, &found.id, || async {
            // Simulate a delete that returned but did NOT actually remove it.
            Ok(false)
        })
        .await
        .expect("terminate (still present)");
        assert!(!gone);
        let still = store.get(&intent.id).await.expect("get").expect("present");
        assert_eq!(
            still.state,
            ResourceIntentState::Terminating,
            "intent stays non-terminal while the list-back still shows the branch"
        );

        // --- delete case B: real delete + list-back confirms gone → terminal. --
        let mgr = manager.clone();
        let bid = branch_id.to_string();
        let gone = terminate_branch_intent(&store, &found.id, move || async move {
            mgr.delete(&bid);
            // The list-back (get ⇒ NotFound) is the evidence, not the delete
            // call returning.
            Ok(!mgr.get_present(&bid))
        })
        .await
        .expect("terminate (confirmed gone)");
        assert!(gone);
        let done = store.get(&intent.id).await.expect("get").expect("present");
        assert_eq!(
            done.state,
            ResourceIntentState::Terminated,
            "intent reaches terminal only after the control-transport list-back confirms gone"
        );
        assert!(
            !manager.get_present(branch_id),
            "the branch is actually gone"
        );
    }
}
