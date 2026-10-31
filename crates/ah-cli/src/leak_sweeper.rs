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
//!   daemon's exact operations.
//! - **Orphaned sandboxes** — setup helpers whose launcher is gone
//!   ([`sandbox_core::orphans`]). Ended together with their PID namespaces.
//!
//! Where it runs: the `ah` daemon, every [`interval`] (default 10 minutes;
//! `AH_LEAK_GC_INTERVAL_SECS`), and — orphaned sandboxes only, because that
//! scan is a few milliseconds of `/proc` — at the start of every `ah sandbox`
//! run. `AH_LEAK_GC_ENABLED=0` turns both off. `ah health` runs the same
//! selection without destroying anything and prints what it would do.

use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;

/// `0`/`false`/`no`/`off` disables the leak GC (both the daemon's periodic
/// pass and the sandbox-start orphan sweep).
pub const LEAK_GC_ENABLED_ENV: &str = "AH_LEAK_GC_ENABLED";
/// Seconds between the daemon's passes.
pub const LEAK_GC_INTERVAL_ENV: &str = "AH_LEAK_GC_INTERVAL_SECS";
/// How long an orphaned sandbox must have existed before it is ended.
pub const ORPHAN_MIN_AGE_ENV: &str = "AH_LEAK_GC_ORPHAN_MIN_AGE_SECS";

/// Whether the leak GC is enabled.
pub fn enabled() -> bool {
    std::env::var(LEAK_GC_ENABLED_ENV)
        .map(|value| !matches!(value.trim(), "0" | "false" | "no" | "off"))
        .unwrap_or(true)
}

/// The daemon's interval between passes.
pub fn interval() -> Duration {
    Duration::from_secs(
        std::env::var(LEAK_GC_INTERVAL_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|secs| *secs > 0)
            .unwrap_or(600),
    )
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

/// The AH deployment whose objects this host's GC may consider.
pub fn deployment_id() -> String {
    std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string())
}

/// The ZFS half of one pass: inventory (all datasets), plan, and — when
/// `apply` — destruction through the snapshots daemon. `Ok(None)` when this
/// host has no `zfs`.
#[cfg(unix)]
pub fn zfs_pass(
    apply: bool,
    now: SystemTime,
    ledger: Option<&ah_fs_snapshots::leak_gc::LedgerNames>,
) -> Result<Option<ah_fs_snapshots::leak_gc::SweepOutcome>, String> {
    use ah_fs_snapshots::leak_gc;
    if which::which("zfs").is_err() {
        return Ok(None);
    }
    let objects = leak_gc::read_inventory(&leak_gc::SystemZfsQuery, &[])?;
    // Who holds any of them: a held object is never selected, and `ah health`
    // names the holders.
    let names: std::collections::HashSet<String> =
        objects.iter().map(|object| object.name.clone()).collect();
    let held = leak_gc::holders::scan(&names);
    let destroyer = leak_gc::DaemonZfsDestroyer::new();
    let deployment = deployment_id();
    let mut policy = leak_gc::RetentionPolicy::from_env();
    let unreadable_ledger = leak_gc::LedgerNames::default();
    let (ledger, apply) = match ledger {
        Some(ledger) => (ledger, apply),
        None => {
            // Without the ledger, neither a retained snapshot it still tracks
            // nor a persistent workspace it records (and the owner registry
            // missed) can be recognized: this pass destroys nothing, and
            // reports no unattributed object as reclaimable (fail closed).
            policy.unattributed_retained_max_age = std::time::Duration::MAX;
            if apply {
                tracing::warn!(
                    target: "ah::leak_gc",
                    "the resource-intent ledger is unreadable; this leak GC pass destroys nothing"
                );
            }
            (&unreadable_ledger, false)
        }
    };
    leak_gc::sweep(
        &objects,
        &held,
        &leak_gc::OwnerRegistry::default_location(),
        &leak_gc::SystemOwnerProbe::default(),
        apply.then_some(&destroyer as &dyn leak_gc::ZfsDestroyer),
        &|name: &str| {
            let one: std::collections::HashSet<String> = [name.to_string()].into();
            leak_gc::holders::scan(&one).remove(name).unwrap_or_default()
        },
        leak_gc::SweepSettings {
            deployment: &deployment,
            now,
            policy: &policy,
            ledger,
        },
    )
    .map(Some)
    .map_err(|error| error.to_string())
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

/// One full pass, destroying what the policy selects.
#[cfg(unix)]
fn run_pass(ledger: Option<&ah_fs_snapshots::leak_gc::LedgerNames>) {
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
    match zfs_pass(true, SystemTime::now(), ledger) {
        Ok(Some(outcome)) => {
            if !outcome.destroyed.is_empty() || !outcome.errors.is_empty() {
                tracing::warn!(
                    target: "ah::leak_gc",
                    destroyed = ?outcome.destroyed,
                    errors = outcome.errors.len(),
                    "leak GC pass over Agent Harbor ZFS objects"
                );
            }
            for error in &outcome.errors {
                tracing::warn!(
                    target: "ah::leak_gc",
                    object = %error.name,
                    error = %error.message,
                    "leak GC could not destroy an object"
                );
            }
        }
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
    Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tick.tick().await;
            let ledger = ledger_names().await;
            if let Err(error) = tokio::task::spawn_blocking(move || run_pass(ledger.as_ref())).await
            {
                tracing::warn!(target: "ah::leak_gc", error = %error, "leak GC pass panicked");
            }
        }
    }))
}

/// What the local resource-intent ledger still names (planned and recorded
/// substrate names and branch ids of its non-terminal ZFS intents), or `None`
/// when the ledger cannot be read — which makes the pass destroy nothing.
/// Those names keep an object out of the unattributed tier; the names of
/// persistent workspace intents keep it out of every tier
/// ([`ah_fs_snapshots::leak_gc::LedgerNames`]).
#[cfg(unix)]
pub async fn ledger_names() -> Option<ah_fs_snapshots::leak_gc::LedgerNames> {
    let db = match crate::agent::branch::open_branch_intent_db().await {
        Ok(db) => db,
        Err(error) => {
            tracing::warn!(target: "ah::leak_gc", error = %error, "the resource-intent ledger is unreadable; the leak GC destroys nothing");
            return None;
        }
    };
    let store = ah_local_db::ResourceIntentStore::new(db.pool());
    match store.list_active(ah_local_db::ResourceProvider::Zfs).await {
        Ok(intents) => Some(ledger_names_of(&intents)),
        Err(error) => {
            tracing::warn!(target: "ah::leak_gc", error = %error, "the resource-intent ledger could not be listed; the leak GC destroys nothing");
            None
        }
    }
}

/// [`ledger_names`] of a list of non-terminal intents. Pure.
#[cfg(unix)]
fn ledger_names_of(
    intents: &[ah_local_db::ResourceIntent],
) -> ah_fs_snapshots::leak_gc::LedgerNames {
    let mut ledger = ah_fs_snapshots::leak_gc::LedgerNames::default();
    for intent in intents {
        let names = [
            Some(intent.planned_name.clone()),
            intent.resource_identity.clone(),
            Some(intent.branch_id.clone()),
        ]
        .into_iter()
        .flatten();
        // Every retained snapshot is filed as a hold-only persistent intent;
        // bounding those is the GC's job, so only persistent *workspaces*
        // (branches, promoted sessions, starting points) are protected from
        // every tier.
        let persistent_workspace =
            ah_fs_snapshots::reconciler::zfs_intent_is_persistent(&intent.resource_kind)
                && intent.resource_kind != "persistent-retained-snapshot";
        for name in names {
            if persistent_workspace {
                ledger.persistent.insert(name.clone());
            }
            ledger.all.insert(name);
        }
    }
    ledger
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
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
        let ledger = ledger_names_of(&[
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
