// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Write-ahead (R1/R2) orchestration for ZFS workspace allocation.
//!
//! Like [`crate::zfs_tokens`], this carries no substrate dependency and so
//! lives outside the unix gate. The ledger work here — commit the branch and a
//! `state=creating` intent, then fence the create — is pure `ah_local_db`, and
//! the only ZFS-specific step is the caller-supplied `allocate` closure. The
//! POSIX-only privileged snapshot daemon lives in that closure, not here.
//!
//! Keeping the orchestration portable is what makes R1 hold uniformly:
//! [`specs/Public/Task-Resource-Management.md`] §3 states that R1–R3
//! "generalise invariants I1–I3 ... to **every** substrate", and that a crash
//! during creation must "always leave a durable trace to reconcile from". A
//! platform-specific stub that bailed *before* committing the intent would
//! invert exactly that guarantee: it fails at the one point in the sequence
//! where the spec requires a durable row to already exist. Recording the intent
//! and letting the substrate call fail leaves a `creating` row the reaper can
//! reconcile, which is the designed outcome — not a leak.

use ah_local_db::{
    ResourceIntent, ResourceIntentPlan, ResourceIntentStore, ResourceProvider as LedgerProvider,
};

/// Commit the R1 intent, then run `allocate` under the ledger's fence.
///
/// `allocate` returns the substrate identity, which is written back to the
/// intent row as soon as it is known (R2). The create is keyed by the plan's
/// idempotency token, so replay after an uncertain outcome adopts the existing
/// intent instead of double-allocating.
pub async fn allocate_zfs_after_intent<T, F, Fut>(
    store: &ResourceIntentStore,
    plan: &ResourceIntentPlan,
    allocate: F,
) -> anyhow::Result<(T, ResourceIntent)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<(T, String)>>,
{
    store.ensure_branch(&plan.branch_id).await?;
    if plan.provider != LedgerProvider::Zfs {
        anyhow::bail!("production ZFS allocation requires a ZFS resource intent");
    }
    store
        .provision_fenced(plan, |_intent| async move {
            allocate()
                .await
                .map_err(|error| ah_local_db::Error::generic(format!("{error:#}")))
        })
        .await
        .map_err(anyhow::Error::from)
}
