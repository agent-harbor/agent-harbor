// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **Leaked resources** section of `ah health`: Agent Harbor ZFS
//! snapshots and clones that outlived their owner, and sandboxes whose
//! launcher is gone.
//!
//! It runs the leak GC's own selection ([`crate::leak_sweeper`]) without
//! destroying anything, so what it reports is exactly what the daemon's next
//! pass would reclaim, plus what the GC will never reclaim on its own (objects
//! no owner record attributes) with how to remove those by hand.
//! `specs/Task-Resource-Management.md` § "Owner death and the leak GC".
//!
//! `ah health --json` carries it as `leaks`.

use ah_fs_snapshots::leak_gc::{
    Decision, HeldObject, LeakClass, OwnerState, Plan, RetentionPolicy, SweepOutcome,
    holders::describe as describe_holders, policy::human_duration,
};
use serde::Serialize;
use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

/// Unregistered objects younger than this are not called leaked: an older
/// build may still be using them. Matches the default `ah gc zfs-snapshots`
/// age guard.
const UNREGISTERED_LEAK_AGE: Duration = Duration::from_secs(24 * 3600);

/// One class of ZFS object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ClassSummary {
    /// Objects counted as leaked.
    pub leaked: usize,
    /// Of those, how many the next GC pass destroys.
    pub reclaimable_now: usize,
    /// Age of the oldest, in seconds.
    pub oldest_age_secs: Option<u64>,
    /// Space they hold (`used`), in bytes.
    pub used_bytes: u64,
    /// Their names (at most [`MAX_NAMES`]).
    pub names: Vec<String>,
}

/// How many names each class lists.
const MAX_NAMES: usize = 20;

impl ClassSummary {
    fn add(&mut self, decision: &Decision, now: SystemTime) {
        self.leaked += 1;
        if decision.destroy {
            self.reclaimable_now += 1;
        }
        let age = now.duration_since(decision.object.created).unwrap_or_default().as_secs();
        self.oldest_age_secs = Some(self.oldest_age_secs.map_or(age, |oldest| oldest.max(age)));
        self.used_bytes += decision.object.used_bytes.unwrap_or(0);
        if self.names.len() < MAX_NAMES {
            self.names.push(decision.object.name.clone());
        }
    }
}

/// The ZFS half of the section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ZfsLeaks {
    /// Whether the inventory was read (`false` without `zfs`, or on error).
    pub checked: bool,
    /// Why it could not be read.
    pub error: Option<String>,
    /// Session workspaces whose owner is dead.
    pub session_workspaces: ClassSummary,
    /// Retained snapshots past the retention bounds (all retained snapshots
    /// are counted in `retained_snapshots_total`).
    pub retained_snapshots: ClassSummary,
    /// Registered retained snapshots, leaked or not.
    pub retained_snapshots_total: usize,
    /// Objects of this deployment older than a day that neither an owner
    /// record nor the local ledger tracks.
    pub unregistered: ClassSummary,
    /// Agent Harbor objects a process holds, and who (never collected while
    /// held).
    pub in_use: Vec<HeldObject>,
    /// Owner-registry files that could not be read.
    pub unreadable_records: Vec<String>,
    /// What to do.
    pub remediation: Vec<String>,
}

/// One orphaned sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OrphanedSandboxReport {
    /// The setup helper's pid.
    pub helper_pid: i32,
    /// The pids of its PID-namespace inits.
    pub init_pids: Vec<i32>,
    /// What adopted it.
    pub adopter: String,
    /// Its age, in seconds.
    pub age_secs: u64,
    /// CPU its workload used, in seconds.
    pub workload_cpu_secs: u64,
}

/// The sandbox half of the section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct SandboxLeaks {
    /// Whether processes were scanned (Linux only).
    pub checked: bool,
    /// The orphaned sandboxes.
    pub orphaned: Vec<OrphanedSandboxReport>,
    /// What to do.
    pub remediation: Vec<String>,
}

/// The `leaks` JSON object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct LeaksReport {
    pub zfs: ZfsLeaks,
    pub sandboxes: SandboxLeaks,
}

impl LeaksReport {
    /// Whether anything leaked.
    pub fn any(&self) -> bool {
        self.zfs.session_workspaces.leaked
            + self.zfs.retained_snapshots.leaked
            + self.zfs.unregistered.leaked
            + self.sandboxes.orphaned.len()
            > 0
    }
}

/// Summarize a report-only sweep. Pure.
pub(crate) fn summarize_zfs(
    outcome: &SweepOutcome,
    now: SystemTime,
    policy: &RetentionPolicy,
) -> ZfsLeaks {
    let mut leaks = ZfsLeaks {
        checked: true,
        unreadable_records: outcome.unreadable_records.clone(),
        ..ZfsLeaks::default()
    };
    let plan: &Plan = &outcome.plan;
    for decision in plan.all() {
        match decision.class {
            LeakClass::SessionWorkspace => {
                if decision.owner_state == Some(OwnerState::Dead) {
                    leaks.session_workspaces.add(decision, now);
                }
            }
            LeakClass::RetainedSnapshot => {
                leaks.retained_snapshots_total += 1;
                if decision.destroy {
                    leaks.retained_snapshots.add(decision, now);
                }
            }
            // Persistent workspaces are never leaks; objects another owner (a
            // record under another branch, the ledger) tracks are that owner's;
            // another deployment's objects are not this one's to report.
            LeakClass::Persistent | LeakClass::Tracked | LeakClass::Foreign => {}
            LeakClass::Unregistered => {
                let age = now.duration_since(decision.object.created).unwrap_or_default();
                if age >= UNREGISTERED_LEAK_AGE {
                    leaks.unregistered.add(decision, now);
                }
            }
        }
    }
    leaks.in_use = outcome.held.clone();
    let reclaimable = leaks.session_workspaces.reclaimable_now
        + leaks.retained_snapshots.reclaimable_now
        + leaks.unregistered.reclaimable_now;
    if reclaimable > 0 {
        leaks.remediation.push(format!(
            "{reclaimable} object(s) are destroyed by the next leak GC pass: the `ah` daemon's \
             (every {}); retained snapshots also by the one run after the next retained \
             snapshot this user takes",
            human_duration(crate::leak_sweeper::interval())
        ));
    }
    if leaks.session_workspaces.leaked > leaks.session_workspaces.reclaimable_now {
        leaks.remediation.push(
            "session workspaces whose owner died recently are left to the owner's own teardown \
             for a grace period first"
                .to_string(),
        );
    }
    if leaks.unregistered.leaked > 0 {
        leaks.remediation.push(format!(
            "objects no owner record attributes (created by an older build, or their record \
             lost): workspace clones and snapshots among them are never destroyed automatically \
             — a persistent branch carries the same ZFS properties — and retained snapshots are \
             destroyed once older than {} and held by no process; check each with \
             `ah gc zfs-snapshots --include-session-snapshots`, then remove the ones nobody \
             wants with `ah branch rm <branch>` or \
             `ah gc zfs-snapshots --apply --include-session-snapshots`",
            human_duration(policy.unattributed_retained_max_age)
        ));
    }
    leaks
}

/// Summarize the orphaned sandboxes. Pure.
#[cfg(target_os = "linux")]
pub(crate) fn summarize_sandboxes(
    orphans: &[sandbox_core::orphans::OrphanedSandbox],
) -> SandboxLeaks {
    let orphaned: Vec<OrphanedSandboxReport> = orphans
        .iter()
        .map(|orphan| OrphanedSandboxReport {
            helper_pid: orphan.helper.pid,
            init_pids: orphan.inits.iter().map(|init| init.pid).collect(),
            adopter: orphan.adopter.clone(),
            age_secs: orphan.age.as_secs(),
            workload_cpu_secs: orphan.workload_cpu.as_secs(),
        })
        .collect();
    let mut remediation = Vec::new();
    if !orphaned.is_empty() {
        let inits: Vec<String> = orphaned
            .iter()
            .flat_map(|orphan| orphan.init_pids.iter().map(i32::to_string))
            .collect();
        remediation.push(
            "orphaned sandboxes are ended by the next `ah sandbox` run and by the `ah` daemon's \
             leak GC"
                .to_string(),
        );
        if !inits.is_empty() {
            remediation.push(format!(
                "to end them now, kill their namespace inits (killing only the setup helper \
                 leaves the namespace running): kill -KILL {}",
                inits.join(" ")
            ));
        }
    }
    SandboxLeaks {
        checked: true,
        orphaned,
        remediation,
    }
}

/// Collect the section: read-only.
pub(crate) async fn collect() -> LeaksReport {
    let now = SystemTime::now();
    #[cfg(unix)]
    let ledger = crate::leak_sweeper::ledger_names().await;
    let zfs = match crate::leak_sweeper::zfs_pass(false, now, ledger.as_ref()) {
        Ok(Some(outcome)) => summarize_zfs(&outcome, now, &RetentionPolicy::from_env()),
        Ok(None) => ZfsLeaks::default(),
        Err(error) => ZfsLeaks {
            error: Some(error),
            ..ZfsLeaks::default()
        },
    };
    #[cfg(not(unix))]
    let zfs = {
        let _ = now;
        ZfsLeaks::default()
    };
    #[cfg(target_os = "linux")]
    let sandboxes = summarize_sandboxes(&sandbox_core::orphans::scan());
    #[cfg(not(target_os = "linux"))]
    let sandboxes = SandboxLeaks::default();
    LeaksReport { zfs, sandboxes }
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < UNITS.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{amount:.1} {}", UNITS[unit])
    }
}

fn class_line(out: &mut String, label: &str, class: &ClassSummary) {
    let oldest = class
        .oldest_age_secs
        .map(|secs| format!(", oldest {}", human_duration(Duration::from_secs(secs))))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "  {label}: {} ({} reclaimable now), {}{oldest}",
        class.leaked,
        class.reclaimable_now,
        bytes(class.used_bytes)
    );
    for name in &class.names {
        let _ = writeln!(out, "    {name}");
    }
}

/// The human rendering.
pub(crate) fn format_human(report: &LeaksReport) -> String {
    let mut out = String::from("\nLeaked resources:\n");
    match (&report.zfs.error, report.zfs.checked) {
        (Some(error), _) => {
            let _ = writeln!(out, "  ZFS: could not be checked: {error}");
        }
        (None, false) => out.push_str("  ZFS: not available on this host\n"),
        (None, true) => {
            class_line(
                &mut out,
                "ZFS session workspaces with a dead owner",
                &report.zfs.session_workspaces,
            );
            class_line(
                &mut out,
                &format!(
                    "ZFS retained snapshots past the retention bounds (of {})",
                    report.zfs.retained_snapshots_total
                ),
                &report.zfs.retained_snapshots,
            );
            class_line(
                &mut out,
                "ZFS objects older than a day with no owner record",
                &report.zfs.unregistered,
            );
            for held in &report.zfs.in_use {
                let _ = writeln!(
                    out,
                    "  in use, not collected: {} — held by {}",
                    held.name,
                    describe_holders(&held.holders)
                );
            }
            for unreadable in &report.zfs.unreadable_records {
                let _ = writeln!(out, "  unreadable owner record: {unreadable}");
            }
            for line in &report.zfs.remediation {
                let _ = writeln!(out, "  remediation: {line}");
            }
        }
    }
    if report.sandboxes.checked {
        let _ = writeln!(
            out,
            "  Orphaned sandboxes (launcher gone): {}",
            report.sandboxes.orphaned.len()
        );
        for orphan in &report.sandboxes.orphaned {
            let _ = writeln!(
                out,
                "    setup helper pid {} (adopted by {}), {} old, workload used {} of CPU; \
                 namespace init(s): {:?}",
                orphan.helper_pid,
                orphan.adopter,
                human_duration(Duration::from_secs(orphan.age_secs)),
                human_duration(Duration::from_secs(orphan.workload_cpu_secs)),
                orphan.init_pids
            );
        }
        for line in &report.sandboxes.remediation {
            let _ = writeln!(out, "  remediation: {line}");
        }
    }
    if !report.any() {
        out.push_str("  none\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_fs_snapshots::leak_gc::{Lifecycle, ObjectKind, ZfsObject};

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000)
    }

    fn decision(
        name: &str,
        class: LeakClass,
        destroy: bool,
        owner_state: Option<OwnerState>,
        age_secs: u64,
        used: u64,
    ) -> Decision {
        Decision {
            object: ZfsObject {
                name: name.to_string(),
                kind: if name.contains('@') {
                    ObjectKind::Snapshot
                } else {
                    ObjectKind::Clone
                },
                lifecycle: if class == LeakClass::RetainedSnapshot {
                    Lifecycle::RetainedSnapshot
                } else {
                    Lifecycle::EphemeralWorkspace
                },
                owner_tag: "ah-local".to_string(),
                branch: "b".to_string(),
                lease_id: "l".to_string(),
                created: now() - Duration::from_secs(age_secs),
                used_bytes: Some(used),
                origin: None,
            },
            class,
            destroy,
            reason: String::new(),
            owner_state,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_zfs_summary_counts_ages_and_sizes_each_leak_class() {
        let outcome = SweepOutcome {
            plan: Plan {
                destroy: vec![
                    decision(
                        "tank/ws-ah_branch_b",
                        LeakClass::SessionWorkspace,
                        true,
                        Some(OwnerState::Dead),
                        7200,
                        1 << 30,
                    ),
                    decision(
                        "tank/ws@ah_snapshot_b",
                        LeakClass::SessionWorkspace,
                        true,
                        Some(OwnerState::Dead),
                        7200,
                        3 << 30,
                    ),
                    decision(
                        "tank/h@ah_snapshot_retained-snapshot-1",
                        LeakClass::RetainedSnapshot,
                        true,
                        Some(OwnerState::Dead),
                        80 * 3600,
                        5 << 30,
                    ),
                ],
                keep: vec![
                    // A live owner's workspace: not leaked.
                    decision(
                        "tank/ws-ah_branch_live",
                        LeakClass::SessionWorkspace,
                        false,
                        Some(OwnerState::Alive),
                        99 * 3600,
                        1,
                    ),
                    // A dead owner's workspace inside the grace: leaked, not yet reclaimable.
                    decision(
                        "tank/ws-ah_branch_fresh",
                        LeakClass::SessionWorkspace,
                        false,
                        Some(OwnerState::Dead),
                        60,
                        1,
                    ),
                    // A young retained snapshot: counted in the total only.
                    decision(
                        "tank/h@ah_snapshot_retained-snapshot-2",
                        LeakClass::RetainedSnapshot,
                        false,
                        Some(OwnerState::Dead),
                        3600,
                        1,
                    ),
                    // Unattributed: one old, one young.
                    decision(
                        "tank/h@ah_snapshot_branch-old",
                        LeakClass::Unregistered,
                        false,
                        None,
                        5 * 86_400,
                        7 << 30,
                    ),
                    decision(
                        "tank/h@ah_snapshot_branch-new",
                        LeakClass::Unregistered,
                        false,
                        None,
                        3600,
                        1,
                    ),
                    // Old, but another owner's (ledger) or another
                    // deployment's: not this deployment's leaks.
                    decision(
                        "tank/h@ah_snapshot_branch-ledger",
                        LeakClass::Tracked,
                        false,
                        None,
                        30 * 86_400,
                        1,
                    ),
                    decision(
                        "tank/h@ah_snapshot_branch-foreign",
                        LeakClass::Foreign,
                        false,
                        None,
                        30 * 86_400,
                        1,
                    ),
                ],
            },
            held: vec![HeldObject {
                name: "tank/ws-ah_branch_live".to_string(),
                holders: vec![ah_fs_snapshots::leak_gc::Holder {
                    pid: 77,
                    comm: "sh".to_string(),
                    uid: 1000,
                    how: ah_fs_snapshots::leak_gc::HoldKind::MountNamespace,
                }],
            }],
            ..SweepOutcome::default()
        };
        let leaks = summarize_zfs(&outcome, now(), &RetentionPolicy::default());
        assert_eq!(leaks.session_workspaces.leaked, 3);
        assert_eq!(leaks.session_workspaces.reclaimable_now, 2);
        assert_eq!(leaks.session_workspaces.used_bytes, (4u64 << 30) + 1);
        assert_eq!(leaks.retained_snapshots.leaked, 1);
        assert_eq!(leaks.retained_snapshots_total, 2);
        assert_eq!(leaks.retained_snapshots.oldest_age_secs, Some(80 * 3600));
        assert_eq!(leaks.unregistered.leaked, 1);
        assert_eq!(
            leaks.unregistered.names,
            vec!["tank/h@ah_snapshot_branch-old".to_string()]
        );
        assert_eq!(leaks.remediation.len(), 3, "{:?}", leaks.remediation);

        let report = LeaksReport {
            zfs: leaks,
            sandboxes: SandboxLeaks::default(),
        };
        let human = format_human(&report);
        assert!(
            human.contains(
                "ZFS session workspaces with a dead owner: 3 (2 reclaimable now), 4.0 GiB"
            ),
            "{human}"
        );
        assert!(human.contains("ZFS retained snapshots past the retention bounds (of 2): 1 (1 reclaimable now), 5.0 GiB, oldest 3d 8h"), "{human}");
        assert!(
            human.contains("no owner record: 1 (0 reclaimable now), 7.0 GiB, oldest 5d 0h"),
            "{human}"
        );
        assert!(human.contains("ah gc zfs-snapshots"), "{human}");
        // Proposal 4: the holders of an object in use are named.
        assert!(
            human.contains(
                "in use, not collected: tank/ws-ah_branch_live — held by pid 77 (sh, uid 1000): \
                 mounted in its mount namespace"
            ),
            "{human}"
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["zfs"]["session_workspaces"]["reclaimable_now"], 2);
        assert_eq!(json["zfs"]["unregistered"]["used_bytes"], 7u64 << 30);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nothing_leaked_says_so() {
        let report = LeaksReport {
            zfs: ZfsLeaks {
                checked: true,
                ..ZfsLeaks::default()
            },
            sandboxes: SandboxLeaks {
                checked: true,
                ..SandboxLeaks::default()
            },
        };
        assert!(!report.any());
        assert!(format_human(&report).ends_with("  none\n"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn orphaned_sandboxes_are_reported_with_their_namespace_inits_and_how_to_end_them() {
        use sandbox_core::orphans::{OrphanedSandbox, ProcessEntry};
        let entry = |pid, comm: &str| ProcessEntry {
            pid,
            ppid: 1,
            start_ticks: 1,
            uid: 1000,
            comm: comm.to_string(),
            argv0: comm.to_string(),
            cpu_ticks: 0,
        };
        let sandboxes = summarize_sandboxes(&[OrphanedSandbox {
            helper: entry(70, "agent-harbor-sandbox-setup"),
            inits: vec![entry(71, "sh")],
            adopter: "systemd".to_string(),
            age: Duration::from_secs(9 * 3600),
            workload_cpu: Duration::from_secs(8 * 3600),
        }]);
        let report = LeaksReport {
            zfs: ZfsLeaks::default(),
            sandboxes,
        };
        assert!(report.any());
        let human = format_human(&report);
        assert!(
            human.contains("Orphaned sandboxes (launcher gone): 1"),
            "{human}"
        );
        assert!(
            human.contains(
                "setup helper pid 70 (adopted by systemd), 9h 0m old, workload used 8h 0m of CPU"
            ),
            "{human}"
        );
        assert!(human.contains("kill -KILL 71"), "{human}");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["sandboxes"]["orphaned"][0]["init_pids"][0], 71);
    }
}
