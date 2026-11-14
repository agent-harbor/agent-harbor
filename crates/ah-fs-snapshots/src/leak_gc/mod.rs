// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **leak GC**: bounded retention for Agent Harbor ZFS objects whose owner
//! is provably dead.
//!
//! Why it exists. The normal teardown of a session's workspace runs in the
//! process that owns it, and a SIGKILL cannot be handled; the owner-liveness
//! worker (`ah agent workspace heartbeat`) covers that, until something kills
//! the worker too (a systemd scope stop, an OOM kill, a reboot). The
//! resource-intent reconciler then covers it — but only for the ledger that
//! allocated the object, and only after a 24-hour lease. Objects from a test
//! daemon's deleted ledger, and retained snapshots (which the reconciler never
//! reaps by design), were reclaimed by nothing: on a fleet host 25 retained
//! snapshots and one branch snapshot pinned 673 GB and filled the pool to 98%
//! (`issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org`).
//!
//! The pieces:
//!
//! - [`registry`]: who owns what, written when ownership is taken;
//! - [`policy`]: the pure retention decision (only registered objects, only
//!   dead owners, age and count bounds for retained snapshots);
//! - [`inventory`]: the read-only `zfs` queries, the process-table owner
//!   probe, and destruction through the snapshots daemon;
//! - [`sweep`]: one pass, used periodically by the `ah` daemon, after each
//!   retained-snapshot allocation (attributed retained snapshots only,
//!   rate-limited per user; see
//!   `ah_snapshot_service::leak_gc_pass`), and, without
//!   destroying anything, by `ah health`.
//!
//! Spec: `specs/Task-Resource-Management.md` § "Owner death and the leak GC".

pub mod holders;
pub mod inventory;
pub mod policy;
pub mod registry;

pub use holders::{HoldKind, Holder, Holders};

pub use inventory::{
    DaemonZfsDestroyer, SystemOwnerProbe, SystemZfsQuery, ZfsDestroyer, ZfsQuery, read_inventory,
};
pub use policy::{
    Decision, LeakClass, LedgerNames, Lifecycle, ObjectKind, OwnerProbe, OwnerState, Plan,
    RetentionPolicy, ZfsObject, plan, plan_with_ledger,
};
pub use registry::{
    OWNER_REGISTRY_DIR_ENV, OwnedObjects, OwnerIdentity, OwnerRecord, OwnerRegistry, RegistryError,
    UnreadableRecord,
};

use serde::Serialize;
use std::collections::HashSet;
use std::time::SystemTime;

/// One object the sweep failed to destroy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SweepError {
    /// The object.
    pub name: String,
    /// Why.
    pub message: String,
}

/// An object a process holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldObject {
    /// The object.
    pub name: String,
    /// Who holds it.
    pub holders: Vec<Holder>,
}

/// What one sweep decided and did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SweepOutcome {
    /// The decisions.
    pub plan: Plan,
    /// Objects destroyed (empty in report-only mode).
    pub destroyed: Vec<String>,
    /// Objects whose destruction failed.
    pub errors: Vec<SweepError>,
    /// Registry records removed because nothing they claim exists any more
    /// and their owner is dead.
    pub records_removed: Vec<String>,
    /// Registry files that could not be read (never acted on).
    pub unreadable_records: Vec<String>,
    /// Agent Harbor objects some process holds (never selected), with their
    /// holders.
    pub held: Vec<HeldObject>,
}

/// What one sweep is decided against.
#[derive(Clone, Copy)]
pub struct SweepSettings<'a> {
    /// The deployment whose objects may be considered (`ah:owner`).
    pub deployment: &'a str,
    /// The clock.
    pub now: SystemTime,
    /// The retention bounds.
    pub policy: &'a RetentionPolicy,
    /// What the local resource-intent ledger still names
    /// ([`policy::LedgerNames`]): its non-terminal intents' names keep an
    /// object out of the unattributed tier, and its persistent workspace
    /// intents' names keep an object out of every tier.
    pub ledger: &'a LedgerNames,
}

/// One pass. With `destroyer` = `None` it only reports (what `ah health`
/// shows); with a destroyer it destroys the plan's objects child-first and
/// prunes the records of closures that are entirely gone.
///
/// `held` is the holder scan for `objects` ([`holders::scan`]): a held object
/// is never selected. `holders_of` is asked, after a destroy failed because
/// the dataset is busy, who holds it now, so the error names them.
pub fn sweep(
    objects: &[ZfsObject],
    held: &Holders,
    registry: &OwnerRegistry,
    probe: &dyn OwnerProbe,
    destroyer: Option<&dyn ZfsDestroyer>,
    holders_of: &dyn Fn(&str) -> Vec<Holder>,
    settings: SweepSettings<'_>,
) -> Result<SweepOutcome, RegistryError> {
    let (records, unreadable) = registry.load_all()?;
    let plan = policy::plan_with_ledger(
        objects,
        &records,
        settings.ledger,
        probe,
        held,
        settings.deployment,
        settings.now,
        settings.policy,
    );
    let mut outcome = SweepOutcome {
        unreadable_records: unreadable
            .iter()
            .map(|record| format!("{}: {}", record.path.display(), record.reason))
            .collect(),
        held: objects
            .iter()
            .filter_map(|object| {
                held.get(&object.name).filter(|holders| !holders.is_empty()).map(|holders| {
                    HeldObject {
                        name: object.name.clone(),
                        holders: holders.clone(),
                    }
                })
            })
            .collect(),
        ..SweepOutcome::default()
    };
    let Some(destroyer) = destroyer else {
        outcome.plan = plan;
        return Ok(outcome);
    };

    // Destroy child-first. A branch whose clone could not be destroyed keeps
    // its snapshot: ZFS would refuse it anyway, and the error is the clone's.
    let mut failed_branches: HashSet<String> = HashSet::new();
    let mut destroyed: HashSet<String> = HashSet::new();
    for decision in &plan.destroy {
        let object = &decision.object;
        if object.kind == ObjectKind::Snapshot && failed_branches.contains(&object.branch) {
            outcome.errors.push(SweepError {
                name: object.name.clone(),
                message: "kept because its clone could not be destroyed".to_string(),
            });
            continue;
        }
        match destroyer.destroy(object) {
            Ok(()) => {
                // Every destruction is reported, with why.
                tracing::warn!(
                    target: "ah::leak_gc",
                    object = %object.name,
                    class = ?decision.class,
                    reason = %decision.reason,
                    "destroyed a leaked Agent Harbor ZFS object"
                );
                destroyed.insert(object.name.clone());
                outcome.destroyed.push(object.name.clone());
            }
            Err(mut message) => {
                if message.to_ascii_lowercase().contains("busy") {
                    let holders = holders_of(&object.name);
                    message = if holders.is_empty() {
                        format!(
                            "{message} (busy; no holder is visible to this user — it may be \
                             mounted in another user's or a hidden mount namespace)"
                        )
                    } else {
                        format!("{message} (held by {})", holders::describe(&holders))
                    };
                }
                tracing::warn!(
                    target: "ah::leak_gc",
                    object = %object.name,
                    error = %message,
                    "could not destroy a leaked Agent Harbor ZFS object"
                );
                failed_branches.insert(object.branch.clone());
                outcome.errors.push(SweepError {
                    name: object.name.clone(),
                    message,
                });
            }
        }
    }

    // Prune records none of whose objects exist any more, once their owner is
    // dead (a live owner may not have allocated yet).
    let present: HashSet<&str> = objects
        .iter()
        .map(|object| object.name.as_str())
        .filter(|name| !destroyed.contains(*name))
        .collect();
    for record in &records {
        if record.objects.names().iter().any(|name| present.contains(name)) {
            continue;
        }
        if probe.state(&record.owner) != OwnerState::Dead {
            continue;
        }
        match registry.remove(&record.branch) {
            Ok(()) => outcome.records_removed.push(record.branch.clone()),
            Err(error) => tracing::warn!(
                target: "ah::leak_gc",
                branch = %record.branch,
                error = %error,
                "could not remove a spent owner record"
            ),
        }
    }
    outcome.plan = plan;
    Ok(outcome)
}

/// Register the session-owned workspace named by a ZFS `cleanup_token` as
/// owned by process `owner_pid`. Best effort by design: a launch never fails
/// because the registry is unavailable (the object then stays outside the GC's
/// reach and `ah health` reports it), so failures are logged and returned
/// for the caller's log only.
pub fn register_session_workspace(
    branch_id: &str,
    cleanup_token: &str,
    owner_pid: u32,
) -> Result<(), String> {
    #[cfg(feature = "zfs")]
    {
        let targets =
            crate::zfs_cleanup_targets(cleanup_token).map_err(|error| error.to_string())?;
        register_workspace_targets(branch_id, &targets, owner_pid)
    }
    #[cfg(not(feature = "zfs"))]
    {
        let _ = (branch_id, cleanup_token, owner_pid);
        Ok(())
    }
}

/// Register a session-owned workspace closure by its exact targets
/// (`[clone]` or `[clone, origin snapshot]`, as
/// `ZfsWorkspaceAllocationPlan::targets` and `zfs_cleanup_targets` list them)
/// as owned by process `owner_pid`.
///
/// Called **before** the closure is allocated (write-ahead: a `SIGKILL`
/// between the allocation and the owner-liveness worker's start still leaves a
/// record naming the planned objects, so the GC can reclaim them), and again
/// when the worker starts, which may name a different owner (the launcher an
/// `ah branch create` hands the workspace to).
pub fn register_workspace_targets(
    branch_id: &str,
    targets: &[String],
    owner_pid: u32,
) -> Result<(), String> {
    record_workspace_targets(branch_id, targets, owner_pid, false)
}

/// Record a **persistent** workspace (a user branch, or a session workspace
/// promoted to outlive its owner) by its targets, so the GC knows it is Agent
/// Harbor's and never collects it, even past the unattributed bound.
pub fn register_persistent_workspace_targets(
    branch_id: &str,
    targets: &[String],
) -> Result<(), String> {
    record_workspace_targets(branch_id, targets, std::process::id(), true)
}

fn record_workspace_targets(
    branch_id: &str,
    targets: &[String],
    owner_pid: u32,
    persistent: bool,
) -> Result<(), String> {
    let (clone, snapshot) = match targets {
        [clone] => (clone.clone(), None),
        [clone, snapshot] => (clone.clone(), Some(snapshot.clone())),
        _ => return Err(format!("unexpected ZFS workspace targets {targets:?}")),
    };
    let owner = OwnerIdentity::of(owner_pid)
        .ok_or_else(|| format!("owner pid {owner_pid} has no readable identity"))?;
    OwnerRegistry::default_location()
        .record(&OwnerRecord::new(
            branch_id,
            if persistent {
                OwnedObjects::PersistentWorkspace { clone, snapshot }
            } else {
                OwnedObjects::SessionWorkspace { clone, snapshot }
            },
            owner,
        ))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Register a retained snapshot taken by this process.
pub fn register_retained_snapshot(branch_id: &str, snapshot: &str) -> Result<(), String> {
    let owner = OwnerIdentity::current().ok_or("this process has no readable identity")?;
    OwnerRegistry::default_location()
        .record(&OwnerRecord::new(
            branch_id,
            OwnedObjects::RetainedSnapshot {
                snapshot: snapshot.to_string(),
            },
            owner,
        ))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Forget the records claiming any of `names` (their objects were torn down
/// normally). Best effort.
pub fn forget_objects(names: &[String]) {
    if let Err(error) = OwnerRegistry::default_location().remove_claiming(names) {
        tracing::debug!(
            target: "ah::leak_gc",
            error = %error,
            "could not remove owner records after a teardown"
        );
    }
}

/// Forget the record of `branch_id` (it was promoted to persistent, or torn
/// down). Best effort.
pub fn forget_branch(branch_id: &str) {
    if let Err(error) = OwnerRegistry::default_location().remove(branch_id) {
        tracing::debug!(
            target: "ah::leak_gc",
            branch = branch_id,
            error = %error,
            "could not remove an owner record"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::time::Duration;

    struct Probe(HashMap<u32, OwnerState>);
    impl OwnerProbe for Probe {
        fn state(&self, owner: &OwnerIdentity) -> OwnerState {
            self.0.get(&owner.pid).copied().unwrap_or(OwnerState::Unknown)
        }
    }

    /// Records destroy calls; fails for names in `fail`.
    #[derive(Default)]
    struct FakeDestroyer {
        calls: RefCell<Vec<String>>,
        fail: HashSet<String>,
    }
    impl ZfsDestroyer for FakeDestroyer {
        fn destroy(&self, object: &ZfsObject) -> Result<(), String> {
            self.calls.borrow_mut().push(object.name.clone());
            if self.fail.contains(&object.name) {
                Err("dataset is busy".to_string())
            } else {
                Ok(())
            }
        }
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000)
    }

    fn owner(pid: u32) -> OwnerIdentity {
        OwnerIdentity {
            pid,
            start_ticks: 1,
            boot_id: Some("boot".into()),
            namespaces: None,
        }
    }

    fn closure(branch: &str) -> Vec<ZfsObject> {
        let snapshot = format!("tank/ws@ah_snapshot_{branch}");
        let object = |name: &str, kind, origin: Option<String>| ZfsObject {
            name: name.to_string(),
            kind,
            lifecycle: Lifecycle::EphemeralWorkspace,
            owner_tag: "ah-local".to_string(),
            branch: branch.to_string(),
            lease_id: format!("zfs-workspace:{branch}"),
            created: now() - Duration::from_secs(7200),
            used_bytes: Some(1),
            origin,
        };
        vec![
            object(&snapshot, ObjectKind::Snapshot, None),
            object(
                &format!("tank/ws-ah_branch_{branch}"),
                ObjectKind::Clone,
                Some(snapshot.clone()),
            ),
        ]
    }

    fn register(registry: &OwnerRegistry, branch: &str, pid: u32) {
        registry
            .record(&OwnerRecord::new(
                branch,
                OwnedObjects::SessionWorkspace {
                    clone: format!("tank/ws-ah_branch_{branch}"),
                    snapshot: Some(format!("tank/ws@ah_snapshot_{branch}")),
                },
                owner(pid),
            ))
            .unwrap();
    }

    #[test]
    fn a_report_only_sweep_destroys_and_prunes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(dir.path().join("r"));
        register(&registry, "branch-a", 1);
        let outcome = sweep(
            &closure("branch-a"),
            &Holders::new(),
            &registry,
            &Probe([(1, OwnerState::Dead)].into()),
            None,
            &|_: &str| Vec::new(),
            SweepSettings {
                deployment: "ah-local",
                now: now(),
                policy: &RetentionPolicy::default(),
                ledger: &LedgerNames::default(),
            },
        )
        .unwrap();
        assert_eq!(outcome.plan.destroy.len(), 2);
        assert!(outcome.destroyed.is_empty());
        assert_eq!(registry.load_all().unwrap().0.len(), 1);
    }

    #[test]
    fn a_sweep_destroys_clone_then_snapshot_and_prunes_the_spent_record() {
        let dir = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(dir.path().join("r"));
        register(&registry, "branch-a", 1);
        register(&registry, "branch-live", 2);
        let mut objects = closure("branch-a");
        objects.extend(closure("branch-live"));
        let destroyer = FakeDestroyer::default();
        let outcome = sweep(
            &objects,
            &Holders::new(),
            &registry,
            &Probe([(1, OwnerState::Dead), (2, OwnerState::Alive)].into()),
            Some(&destroyer),
            &|_: &str| Vec::new(),
            SweepSettings {
                deployment: "ah-local",
                now: now(),
                policy: &RetentionPolicy::default(),
                ledger: &LedgerNames::default(),
            },
        )
        .unwrap();
        assert_eq!(
            *destroyer.calls.borrow(),
            vec![
                "tank/ws-ah_branch_branch-a".to_string(),
                "tank/ws@ah_snapshot_branch-a".to_string()
            ]
        );
        assert_eq!(outcome.records_removed, vec!["branch-a".to_string()]);
        let left: Vec<String> =
            registry.load_all().unwrap().0.into_iter().map(|record| record.branch).collect();
        assert_eq!(left, vec!["branch-live".to_string()]);
    }

    #[test]
    fn a_busy_clone_keeps_its_snapshot_and_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(dir.path().join("r"));
        register(&registry, "branch-a", 1);
        let destroyer = FakeDestroyer {
            fail: ["tank/ws-ah_branch_branch-a".to_string()].into(),
            ..FakeDestroyer::default()
        };
        let outcome = sweep(
            &closure("branch-a"),
            &Holders::new(),
            &registry,
            &Probe([(1, OwnerState::Dead)].into()),
            Some(&destroyer),
            &|_: &str| {
                vec![Holder {
                    pid: 4242,
                    comm: "sh".to_string(),
                    uid: 1000,
                    how: HoldKind::MountNamespace,
                }]
            },
            SweepSettings {
                deployment: "ah-local",
                now: now(),
                policy: &RetentionPolicy::default(),
                ledger: &LedgerNames::default(),
            },
        )
        .unwrap();
        assert_eq!(
            *destroyer.calls.borrow(),
            vec!["tank/ws-ah_branch_branch-a".to_string()]
        );
        assert_eq!(outcome.errors.len(), 2);
        // Proposal 4: the busy error names who holds the clone.
        assert!(
            outcome.errors[0].message.contains("held by pid 4242 (sh, uid 1000)"),
            "{}",
            outcome.errors[0].message
        );
        assert!(outcome.records_removed.is_empty());
        assert_eq!(registry.load_all().unwrap().0.len(), 1);
    }

    /// An old retained snapshot with no record is protected by the local
    /// ledger, by object name or by branch id: its intent is tracked there and
    /// the ledger's reconciler owns it. Without the ledger the same snapshots
    /// are old unattributed leftovers; an old unattributed *workspace* closure
    /// is never collected, ledger or not.
    #[test]
    fn the_ledger_protects_old_unattributed_objects() {
        let dir = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(dir.path().join("r"));
        let retained = |branch: &str| ZfsObject {
            name: format!("tank/ws@ah_snapshot_{branch}"),
            kind: ObjectKind::Snapshot,
            lifecycle: Lifecycle::RetainedSnapshot,
            owner_tag: "ah-local".to_string(),
            branch: branch.to_string(),
            lease_id: format!("zfs-{branch}"),
            created: now() - Duration::from_secs(30 * 86_400),
            used_bytes: Some(1),
            origin: None,
        };
        let mut objects = vec![
            retained("retained-snapshot-by-name"),
            retained("retained-snapshot-by-branch"),
        ];
        let mut workspace = closure("branch-workspace");
        for object in &mut workspace {
            object.created = now() - Duration::from_secs(30 * 86_400);
        }
        objects.extend(workspace);
        let ledger = LedgerNames {
            all: [
                "tank/ws@ah_snapshot_retained-snapshot-by-name".to_string(),
                "retained-snapshot-by-branch".to_string(),
            ]
            .into(),
            persistent: HashSet::new(),
        };
        let destroyer = FakeDestroyer::default();
        let outcome = sweep(
            &objects,
            &Holders::new(),
            &registry,
            &Probe(HashMap::new()),
            Some(&destroyer),
            &|_: &str| Vec::new(),
            SweepSettings {
                deployment: "ah-local",
                now: now(),
                policy: &RetentionPolicy::default(),
                ledger: &ledger,
            },
        )
        .unwrap();
        assert!(
            destroyer.calls.borrow().is_empty(),
            "{:?}",
            outcome.plan.destroy
        );
        let outcome = sweep(
            &objects,
            &Holders::new(),
            &registry,
            &Probe(HashMap::new()),
            None,
            &|_: &str| Vec::new(),
            SweepSettings {
                deployment: "ah-local",
                now: now(),
                policy: &RetentionPolicy::default(),
                ledger: &LedgerNames::default(),
            },
        )
        .unwrap();
        let mut destroyed: Vec<&str> =
            outcome.plan.destroy.iter().map(|d| d.object.name.as_str()).collect();
        destroyed.sort_unstable();
        assert_eq!(
            destroyed,
            vec![
                "tank/ws@ah_snapshot_retained-snapshot-by-branch",
                "tank/ws@ah_snapshot_retained-snapshot-by-name",
            ]
        );
    }

    #[test]
    fn records_of_vanished_objects_are_pruned_only_when_the_owner_is_dead() {
        let dir = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(dir.path().join("r"));
        register(&registry, "branch-dead", 1);
        register(&registry, "branch-alive", 2);
        let outcome = sweep(
            &[],
            &Holders::new(),
            &registry,
            &Probe([(1, OwnerState::Dead), (2, OwnerState::Alive)].into()),
            Some(&FakeDestroyer::default()),
            &|_: &str| Vec::new(),
            SweepSettings {
                deployment: "ah-local",
                now: now(),
                policy: &RetentionPolicy::default(),
                ledger: &LedgerNames::default(),
            },
        )
        .unwrap();
        assert_eq!(outcome.records_removed, vec!["branch-dead".to_string()]);
    }
}
