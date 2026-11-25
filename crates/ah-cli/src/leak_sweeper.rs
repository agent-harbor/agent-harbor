// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The leak GC as the `ah` daemon runs it, and the read-only view `ah health`
//! reports from.
//!
//! Two kinds of leak, one pass (`specs/Task-Resource-Management.md`
//! § "Owner death and the leak GC"):
//!
//! - **ZFS objects** — session-workspace clones and snapshots, and retained
//!   snapshots — that this user's owner registry attributes to a provably dead
//!   owner and that are past the retention bounds
//!   ([`ah_fs_snapshots::leak_gc`]). Destroyed through the privileged snapshots
//!   daemon's exact operations. The pass itself lives in
//!   [`ah_snapshot_service::leak_gc_pass`], because every process that
//!   allocates a retained snapshot also runs it (rate-limited per user).
//! - **Orphaned sandboxes** — setup helpers whose launcher is gone
//!   ([`sandbox_core::orphans`]). Ended together with their PID namespaces.
//!
//! Where it runs: the `ah` daemon, every [`interval`] (default 10 minutes;
//! `AH_LEAK_GC_INTERVAL_SECS`); the ZFS half, limited to retained snapshots the
//! owner registry attributes, also after each retained-snapshot
//! allocation, at most once per interval per user; and — orphaned sandboxes
//! only, because that scan is a few milliseconds of `/proc` — at the start of
//! every `ah sandbox` run. `AH_LEAK_GC_ENABLED=0` turns all of them off.
//! `ah health` runs the same selection without destroying anything and prints
//! what it would do.
//!
//! Under the test harness the ZFS half, which inventories every dataset and
//! snapshot on the host, runs only when the test turned it on explicitly
//! (`AH_LEAK_GC_ENABLED=1`, [`zfs_pass_allowed`]); the orphaned-sandbox half
//! runs as before.

use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;

#[cfg(unix)]
pub use ah_snapshot_service::leak_gc_pass::{
    LEAK_GC_ENABLED_ENV, LEAK_GC_INTERVAL_ENV, deployment_id, enabled, interval, zfs_pass,
    zfs_pass_allowed,
};
/// How long an orphaned sandbox must have existed before it is ended.
pub const ORPHAN_MIN_AGE_ENV: &str = "AH_LEAK_GC_ORPHAN_MIN_AGE_SECS";

/// Whether the leak GC is enabled (non-unix builds have no ZFS pass).
#[cfg(not(unix))]
pub fn enabled() -> bool {
    std::env::var("AH_LEAK_GC_ENABLED")
        .map(|value| !matches!(value.trim(), "0" | "false" | "no" | "off"))
        .unwrap_or(true)
}

/// The minimum age of an orphaned sandbox before it is ended. Default 60 s: a
/// setup helper is never legitimately reparented, so this only absorbs the
/// moment between a launcher's death and its death signal's delivery.
pub fn orphan_min_age() -> Duration {
    Duration::from_secs(
        std::env::var(ORPHAN_MIN_AGE_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(60),
    )
}

/// End this user's orphaned sandboxes older than [`orphan_min_age`]. Logged;
/// never fails the caller.
#[cfg(target_os = "linux")]
pub fn sweep_orphaned_sandboxes() -> sandbox_core::orphans::SweepReport {
    let report = sandbox_core::orphans::sweep(orphan_min_age());
    for error in &report.errors {
        tracing::warn!(target: "ah::leak_gc", error = %error, "could not end an orphaned sandbox");
    }
    report
}

/// One full pass, destroying what the policy selects. `ledger` is `None` when
/// the ZFS half does not run ([`zfs_pass_allowed`]) or when the ledger could
/// not be read; `zfs` says which.
#[cfg(unix)]
fn run_pass(ledger: Option<&ah_fs_snapshots::leak_gc::LedgerNames>, zfs: bool) {
    #[cfg(target_os = "linux")]
    {
        let report = sweep_orphaned_sandboxes();
        if !report.reaped.is_empty() {
            tracing::warn!(
                target: "ah::leak_gc",
                reaped = ?report.reaped,
                "ended orphaned sandboxes"
            );
        }
    }
    if !zfs {
        return;
    }
    match zfs_pass(true, SystemTime::now(), ledger) {
        Ok(Some(outcome)) => ah_snapshot_service::leak_gc_pass::log_outcome(&outcome),
        Ok(None) => {}
        Err(error) => tracing::warn!(
            target: "ah::leak_gc",
            error = %error,
            "leak GC could not read the ZFS inventory; nothing destroyed this pass"
        ),
    }
}

/// Spawn the daemon's periodic pass. The first pass runs one interval after
/// startup, off the readiness path.
#[cfg(unix)]
pub fn spawn_periodic() -> Option<tokio::task::JoinHandle<()>> {
    if !enabled() {
        tracing::info!(target: "ah::leak_gc", "leak GC disabled via {LEAK_GC_ENABLED_ENV}");
        return None;
    }
    let every = interval();
    let zfs = zfs_pass_allowed();
    if !zfs {
        tracing::info!(
            target: "ah::leak_gc",
            "leak GC's host-wide ZFS pass off under the test harness (set {LEAK_GC_ENABLED_ENV}=1 to run it)"
        );
    }
    Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tick.tick().await;
            let ledger = if zfs { ledger_names().await } else { None };
            // HHP-M1: each pass is timed as the `gc` job.
            if let Err(error) = ah_hub_metrics::time_job(
                ah_hub_metrics::Job::Gc,
                tokio::task::spawn_blocking(move || run_pass(ledger.as_ref(), zfs)),
            )
            .await
            {
                tracing::warn!(target: "ah::leak_gc", error = %error, "leak GC pass panicked");
            }
        }
    }))
}

/// What the local resource-intent ledger still names, or `None` when the
/// ledger cannot be read — which makes the pass destroy nothing
/// ([`ah_snapshot_service::leak_gc_pass::ledger_names`]).
#[cfg(unix)]
pub async fn ledger_names() -> Option<ah_fs_snapshots::leak_gc::LedgerNames> {
    let db = match crate::agent::branch::open_branch_intent_db().await {
        Ok(db) => db,
        Err(error) => {
            tracing::warn!(target: "ah::leak_gc", error = %error, "the resource-intent ledger is unreadable; the leak GC destroys nothing");
            return None;
        }
    };
    ah_snapshot_service::leak_gc_pass::ledger_names(&db).await
}

#[cfg(all(test, unix))]
mod tests {
    use ah_local_db::{ResourceIntent, ResourceIntentState, ResourceProvider};

    fn intent(branch: &str, kind: &str, planned: &str) -> ResourceIntent {
        ResourceIntent {
            id: format!("intent-{branch}"),
            branch_id: branch.to_string(),
            provider: ResourceProvider::Zfs,
            resource_kind: kind.to_string(),
            planned_name: planned.to_string(),
            idempotency_token: format!("token-{branch}"),
            state: ResourceIntentState::Running,
            resource_identity: Some(planned.to_string()),
            created_at: "2026-10-27T00:00:00.000Z".to_string(),
            last_seen: "2026-10-27T00:00:00.000Z".to_string(),
        }
    }

    /// Persistent workspace intents protect their objects from every leak-GC
    /// tier; session intents and retained snapshots (which the ledger files
    /// as hold-only persistent intents) only from the unattributed tier.
    #[test]
    #[serial_test::parallel(env)]
    fn only_persistent_workspace_intents_are_protected_from_every_tier() {
        let ledger = ah_snapshot_service::leak_gc_pass::ledger_names_of(&[
            intent(
                "b-user",
                "persistent-workspace-closure",
                "tank/ws-ah_branch_b-user",
            ),
            intent(
                "b-start",
                ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND,
                "tank/ws-ah_branch_b-start",
            ),
            intent(
                "b-session",
                "workspace-closure",
                "tank/ws-ah_branch_b-session",
            ),
            intent(
                "retained-snapshot-x",
                "persistent-retained-snapshot",
                "tank/ws@ah_snapshot_retained-snapshot-x",
            ),
        ]);
        for name in [
            "b-user",
            "tank/ws-ah_branch_b-user",
            "b-start",
            "tank/ws-ah_branch_b-start",
        ] {
            assert!(ledger.persistent.contains(name), "{name}: {ledger:?}");
            assert!(ledger.all.contains(name), "{name}: {ledger:?}");
        }
        for name in [
            "b-session",
            "tank/ws-ah_branch_b-session",
            "retained-snapshot-x",
            "tank/ws@ah_snapshot_retained-snapshot-x",
        ] {
            assert!(!ledger.persistent.contains(name), "{name}: {ledger:?}");
            assert!(ledger.all.contains(name), "{name}: {ledger:?}");
        }
    }
}
