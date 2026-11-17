// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One ZFS pass of the leak GC, and the opportunistic pass that runs it from
//! the retained-snapshot allocation path.
//!
//! The selection and destruction rules live in [`ah_fs_snapshots::leak_gc`];
//! this module only wires them to the host (the `zfs` inventory, the holder
//! scan, the owner registry, the local resource-intent ledger and the
//! snapshots daemon). Two callers run it:
//!
//! - the per-user `ah` daemon, every [`interval`]
//!   (`ah_cli::leak_sweeper::spawn_periodic`), and `ah health`, which runs the
//!   selection without destroying anything;
//! - **every process that allocates a retained snapshot**, at most once per
//!   [`interval`] per user ([`opportunistic_retention_pass`]). Retained
//!   snapshots are taken by short-lived hook processes of launches that never
//!   start the `ah` daemon (an in-place, unsandboxed `ah claude`), so a GC that
//!   ran only in the daemon collected nothing on such hosts
//!   (milestone HSL1, `milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org`).
//!
//! Spec: `specs/Task-Resource-Management.md` § "Owner death and the leak GC".

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ah_fs_snapshots::leak_gc;

/// `0`/`false`/`no`/`off` disables the leak GC (the daemon's periodic pass,
/// the opportunistic pass, and the sandbox-start orphan sweep).
pub const LEAK_GC_ENABLED_ENV: &str = "AH_LEAK_GC_ENABLED";
/// Seconds between passes: the daemon's period, and the least time between two
/// opportunistic passes of one user.
pub const LEAK_GC_INTERVAL_ENV: &str = "AH_LEAK_GC_INTERVAL_SECS";
/// The stamp file, in the owner-registry directory, whose modification time is
/// the start of this user's last opportunistic pass.
pub const OPPORTUNISTIC_STAMP_FILE: &str = ".last-opportunistic-pass";

/// Whether the leak GC is enabled.
pub fn enabled() -> bool {
    std::env::var(LEAK_GC_ENABLED_ENV)
        .map(|value| !matches!(value.trim(), "0" | "false" | "no" | "off"))
        .unwrap_or(true)
}

/// Whether this process may run the leak GC's **ZFS** half: [`enabled`], and,
/// under the test harness, only when the test turned it on explicitly
/// (`AH_LEAK_GC_ENABLED=1`).
///
/// The ZFS half inventories every dataset and snapshot on the host
/// ([`zfs_pass`]). A test daemon that ran it every interval for as long as it
/// outlived its test was one of the two host-wide ZFS pollers behind the
/// 2026-11-05 meltdown
/// ([`ah_domain_types::test_harness::host_wide_zfs_pass_allowed_with`]).
pub fn zfs_pass_allowed() -> bool {
    zfs_pass_allowed_with(|name| std::env::var_os(name))
}

/// [`zfs_pass_allowed`] with an injected environment lookup.
pub fn zfs_pass_allowed_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let enabled = env(LEAK_GC_ENABLED_ENV)
        .map(|value| !matches!(value.to_string_lossy().trim(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);
    enabled
        && ah_domain_types::test_harness::host_wide_zfs_pass_allowed_with(LEAK_GC_ENABLED_ENV, env)
}

/// The interval between passes (default 10 minutes).
pub fn interval() -> Duration {
    Duration::from_secs(
        std::env::var(LEAK_GC_INTERVAL_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|secs| *secs > 0)
            .unwrap_or(600),
    )
}

/// The AH deployment whose objects this host's GC may consider.
pub fn deployment_id() -> String {
    std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string())
}

/// The ZFS half of one pass: inventory (all datasets), plan, and — when
/// `apply` — destruction through the snapshots daemon. `Ok(None)` when this
/// host has no `zfs`. Without the `ledger` (unreadable) nothing is destroyed.
pub fn zfs_pass(
    apply: bool,
    now: SystemTime,
    ledger: Option<&leak_gc::LedgerNames>,
) -> Result<Option<leak_gc::SweepOutcome>, String> {
    zfs_pass_with_policy(apply, now, ledger, leak_gc::RetentionPolicy::from_env())
}

/// The policy of the opportunistic pass: the configured one, narrowed to the
/// **attributed retained snapshots** (rule 4 of the leak GC's policy).
///
/// The pass runs in whatever process allocated a retained snapshot, and that
/// process reads the resource-intent ledger its own `HOME`/`AH_HOME` resolves
/// — for a hook of an isolated-home launch, not the ledger the user's branches
/// and starting points are recorded in. A ledger that exists but is the wrong
/// one is not "unreadable", so the pass would not fail closed. The tiers that
/// depend on the ledger — dead owners' session workspaces (a promoted session
/// is protected only by its ledger intent) and unattributed retained snapshots
/// (a starting point's snapshot is claimed only by the ledger) — are left to
/// the `ah` daemon and `ah gc`. An attributed retained snapshot is decided by
/// this user's owner registry, which every process of the user shares.
pub fn opportunistic_policy() -> leak_gc::RetentionPolicy {
    let mut policy = leak_gc::RetentionPolicy::from_env();
    policy.dead_owner_grace = Duration::MAX;
    policy.unattributed_retained_max_age = Duration::MAX;
    policy
}

/// [`zfs_pass`] with an explicit retention `policy`.
pub fn zfs_pass_with_policy(
    apply: bool,
    now: SystemTime,
    ledger: Option<&leak_gc::LedgerNames>,
    mut policy: leak_gc::RetentionPolicy,
) -> Result<Option<leak_gc::SweepOutcome>, String> {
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
    let unreadable_ledger = leak_gc::LedgerNames::default();
    let (ledger, apply) = match ledger {
        Some(ledger) => (ledger, apply),
        None => {
            // Without the ledger, neither a retained snapshot it still tracks
            // nor a persistent workspace it records (and the owner registry
            // missed) can be recognized: this pass destroys nothing, and
            // reports no unattributed object as reclaimable (fail closed).
            policy.unattributed_retained_max_age = Duration::MAX;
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

/// What the local resource-intent ledger still names, plus every branch an open
/// session obligation names, or `None` when either cannot be read — which makes
/// the pass destroy nothing.
pub async fn ledger_names(db: &ah_local_db::Database) -> Option<leak_gc::LedgerNames> {
    let store = ah_local_db::ResourceIntentStore::new(db.pool());
    let mut ledger = match store.list_active(ah_local_db::ResourceProvider::Zfs).await {
        Ok(intents) => ledger_names_of(&intents),
        Err(error) => {
            tracing::warn!(target: "ah::leak_gc", error = %error, "the resource-intent ledger could not be listed; the leak GC destroys nothing");
            return None;
        }
    };
    match ah_local_db::SessionObligationStore::open_obligation_branch_ids(db.pool()).await {
        Ok(branches) => protect_open_obligation_branches(&mut ledger, &branches),
        Err(error) => {
            tracing::warn!(target: "ah::leak_gc", error = %error, "the session obligations could not be listed; the leak GC destroys nothing");
            return None;
        }
    }
    Some(ledger)
}

/// Keep the branches that open session obligations name out of every tier of
/// the pass, whatever an owner record says: a session whose obligation is open
/// is recoverable into its workspace, so the death of the process that
/// allocated the workspace does not make it a leak
/// (`specs/Agent-Session-Supervision.md` SS-2 and section 3.1, rule 7). Pure.
pub fn protect_open_obligation_branches(
    ledger: &mut leak_gc::LedgerNames,
    open_obligation_branches: &[String],
) {
    for branch in open_obligation_branches {
        ledger.persistent.insert(branch.clone());
        ledger.all.insert(branch.clone());
    }
}

/// [`ledger_names`] of a list of non-terminal intents. Pure.
///
/// Those names keep an object out of the unattributed tier; the names of
/// persistent workspace intents keep it out of every tier
/// ([`leak_gc::LedgerNames`]).
pub fn ledger_names_of(intents: &[ah_local_db::ResourceIntent]) -> leak_gc::LedgerNames {
    let mut ledger = leak_gc::LedgerNames::default();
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

/// Log a pass's outcome; destructions and failures at `warn`.
pub fn log_outcome(outcome: &leak_gc::SweepOutcome) {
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

/// Whether an opportunistic pass is due, and if so claim it by touching the
/// stamp. The stamp lives in the owner-registry directory, which is per user
/// and does not depend on `HOME` or `AH_HOME`, so every process of one user
/// shares one rate limit. A stamp younger than `every` (or one in the future)
/// means another process ran a pass recently.
pub fn claim_opportunistic_pass(registry_dir: &Path, every: Duration, now: SystemTime) -> bool {
    let stamp = stamp_path(registry_dir);
    if let Ok(modified) = std::fs::metadata(&stamp).and_then(|meta| meta.modified()) {
        match now.duration_since(modified) {
            Ok(age) if age < every => return false,
            Ok(_) => {}
            // A stamp slightly in the future is recent. One further ahead than
            // the interval means the clock moved backwards: claim the pass, or
            // none would run again until the clock caught up.
            Err(ahead) if ahead.duration() < every => return false,
            Err(_) => {}
        }
    }
    // The registry directory must be this user's alone (0700); create it that
    // way, or the registry would refuse to trust it afterwards.
    {
        use std::os::unix::fs::DirBuilderExt as _;
        if std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(registry_dir)
            .is_err()
        {
            return false;
        }
    }
    // Rewrite (not just open) so the modification time moves even on
    // filesystems that do not update it for an unchanged file.
    std::fs::write(&stamp, format!("{}\n", std::process::id())).is_ok()
}

fn stamp_path(registry_dir: &Path) -> PathBuf {
    registry_dir.join(OPPORTUNISTIC_STAMP_FILE)
}

/// The leak GC's ZFS pass, run from a process that has just allocated a
/// retained snapshot, at most once per [`interval`] per user, unless the GC is
/// disabled (`AH_LEAK_GC_ENABLED=0`).
///
/// Never fails its caller: every error is logged. The pass is the daemon's
/// selection with the same protections (it is the same code), narrowed to
/// attributed retained snapshots ([`opportunistic_policy`]); the caller's own
/// snapshot is safe because its owner — the caller — is alive.
pub async fn opportunistic_retention_pass(db: &ah_local_db::Database) {
    if !zfs_pass_allowed() {
        return;
    }
    let registry = leak_gc::OwnerRegistry::default_location();
    if !claim_opportunistic_pass(registry.dir(), interval(), SystemTime::now()) {
        return;
    }
    let ledger = ledger_names(db).await;
    let result = tokio::task::spawn_blocking(move || {
        zfs_pass_with_policy(
            true,
            SystemTime::now(),
            ledger.as_ref(),
            opportunistic_policy(),
        )
    })
    .await;
    match result {
        Ok(Ok(Some(outcome))) => log_outcome(&outcome),
        Ok(Ok(None)) => {}
        Ok(Err(error)) => tracing::warn!(
            target: "ah::leak_gc",
            error = %error,
            "opportunistic leak GC could not read the ZFS inventory; nothing destroyed"
        ),
        Err(error) => tracing::warn!(
            target: "ah::leak_gc",
            error = %error,
            "opportunistic leak GC pass panicked"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        let map: std::collections::HashMap<String, std::ffi::OsString> =
            pairs.iter().map(|(k, v)| (k.to_string(), (*v).into())).collect();
        move |name| map.get(name).cloned()
    }

    /// The daemon of a test runs no host-wide ZFS inventory unless the test
    /// asks for one; the user's daemon runs it unless it is turned off.
    #[test]
    fn the_zfs_half_is_off_in_test_daemons_unless_the_test_turns_it_on() {
        assert!(zfs_pass_allowed_with(env(&[])), "production default: on");
        assert!(!zfs_pass_allowed_with(env(&[(LEAK_GC_ENABLED_ENV, "0")])));
        assert!(
            !zfs_pass_allowed_with(env(&[("NEXTEST", "1")])),
            "a test daemon's default: off"
        );
        assert!(!zfs_pass_allowed_with(env(&[("AH_TEST_HARNESS", "1")])));
        assert!(
            zfs_pass_allowed_with(env(&[("NEXTEST", "1"), (LEAK_GC_ENABLED_ENV, "1")])),
            "a test that asks for the pass gets it"
        );
        assert!(!zfs_pass_allowed_with(env(&[
            ("NEXTEST", "1"),
            (LEAK_GC_ENABLED_ENV, "0")
        ])));
    }

    /// A branch an open session obligation names is protected from every tier,
    /// exactly as a persistent workspace is: the leak GC must not reap a
    /// session workspace because its launcher died while the session is still
    /// recoverable.
    #[test]
    fn test_session_supervision_open_obligation_branch_protected_from_every_tier() {
        let mut ledger = leak_gc::LedgerNames::default();
        protect_open_obligation_branches(
            &mut ledger,
            &["branch-0001".to_string(), "branch-0002".to_string()],
        );
        for branch in ["branch-0001", "branch-0002"] {
            assert!(ledger.persistent.contains(branch), "{branch} is persistent");
            assert!(ledger.all.contains(branch), "{branch} is named");
        }
        assert!(!ledger.persistent.contains("branch-0003"));
        assert!(
            ledger == {
                let mut again = leak_gc::LedgerNames::default();
                protect_open_obligation_branches(
                    &mut again,
                    &["branch-0002".to_string(), "branch-0001".to_string()],
                );
                again
            },
            "the protection does not depend on the order of the obligations"
        );
    }

    /// The rate limit: the first claim runs a pass, a second one within the
    /// interval does not, and one after the interval does again.
    #[test]
    fn opportunistic_pass_is_rate_limited_by_the_stamp() {
        let dir = tempfile::tempdir().expect("temp dir");
        let registry = dir.path().join("registry");
        let every = Duration::from_secs(600);
        let now = SystemTime::now();
        assert!(
            claim_opportunistic_pass(&registry, every, now),
            "first pass is due"
        );
        assert!(
            !claim_opportunistic_pass(&registry, every, now + Duration::from_secs(10)),
            "a second pass within the interval is not"
        );
        assert!(
            claim_opportunistic_pass(&registry, every, now + Duration::from_secs(601)),
            "a pass after the interval is due again"
        );
        let stamped = std::fs::metadata(stamp_path(&registry))
            .and_then(|meta| meta.modified())
            .expect("stamp");
        assert!(
            !claim_opportunistic_pass(&registry, every, stamped - Duration::from_secs(10)),
            "a stamp slightly in the future counts as recent"
        );
        assert!(
            claim_opportunistic_pass(&registry, every, stamped - Duration::from_secs(3600)),
            "a stamp further in the future than the interval (the clock moved back) does not \
             block the pass forever"
        );
    }

    /// The opportunistic pass collects attributed retained snapshots only: a
    /// dead owner's session workspace and an unattributed retained snapshot
    /// depend on a ledger this process may not be reading, and are left to
    /// the `ah` daemon and `ah gc`.
    #[test]
    fn the_opportunistic_pass_collects_only_attributed_retained_snapshots() {
        struct AllDead;
        impl leak_gc::OwnerProbe for AllDead {
            fn state(&self, _: &leak_gc::OwnerIdentity) -> leak_gc::OwnerState {
                leak_gc::OwnerState::Dead
            }
        }
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        let month_ago = now - Duration::from_secs(30 * 86_400);
        let object = |name: &str, kind, lifecycle, branch: &str| leak_gc::ZfsObject {
            name: name.to_string(),
            kind,
            lifecycle,
            owner_tag: "ah-local".to_string(),
            branch: branch.to_string(),
            lease_id: format!("lease-{branch}"),
            created: month_ago,
            used_bytes: Some(1),
            origin: None,
        };
        let owner = || leak_gc::OwnerIdentity {
            pid: 10,
            start_ticks: 1,
            boot_id: Some("boot".to_string()),
            namespaces: None,
        };
        let mut clone = object(
            "tank/ws-ah_branch_s",
            leak_gc::ObjectKind::Clone,
            leak_gc::Lifecycle::EphemeralWorkspace,
            "s",
        );
        clone.origin = Some("tank/ws@ah_snapshot_s".to_string());
        let objects = [
            clone,
            object(
                "tank/ws@ah_snapshot_s",
                leak_gc::ObjectKind::Snapshot,
                leak_gc::Lifecycle::EphemeralWorkspace,
                "s",
            ),
            object(
                "tank/ws@ah_snapshot_retained-snapshot-a",
                leak_gc::ObjectKind::Snapshot,
                leak_gc::Lifecycle::RetainedSnapshot,
                "retained-snapshot-a",
            ),
            object(
                "tank/ws@ah_snapshot_retained-snapshot-u",
                leak_gc::ObjectKind::Snapshot,
                leak_gc::Lifecycle::RetainedSnapshot,
                "retained-snapshot-u",
            ),
        ];
        let records = [
            leak_gc::OwnerRecord::new(
                "s",
                leak_gc::OwnedObjects::SessionWorkspace {
                    clone: "tank/ws-ah_branch_s".to_string(),
                    snapshot: Some("tank/ws@ah_snapshot_s".to_string()),
                },
                owner(),
            ),
            leak_gc::OwnerRecord::new(
                "retained-snapshot-a",
                leak_gc::OwnedObjects::RetainedSnapshot {
                    snapshot: "tank/ws@ah_snapshot_retained-snapshot-a".to_string(),
                },
                owner(),
            ),
        ];
        let plan_with = |policy: &leak_gc::RetentionPolicy| {
            let plan = leak_gc::plan(
                &objects,
                &records,
                &AllDead,
                &leak_gc::Holders::new(),
                "ah-local",
                now,
                policy,
            );
            let mut destroyed: Vec<String> =
                plan.destroy.iter().map(|decision| decision.object.name.clone()).collect();
            destroyed.sort();
            destroyed
        };
        // The daemon's full policy collects all four.
        assert_eq!(
            plan_with(&leak_gc::RetentionPolicy::default()).len(),
            4,
            "the control: the daemon's pass selects every object"
        );
        let mut opportunistic = opportunistic_policy();
        opportunistic.retained_max_age = Duration::from_secs(72 * 3600);
        assert_eq!(
            plan_with(&opportunistic),
            vec!["tank/ws@ah_snapshot_retained-snapshot-a".to_string()]
        );
    }
}
