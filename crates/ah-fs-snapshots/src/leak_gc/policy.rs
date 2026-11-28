// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The leak GC's retention policy: a pure decision over an inventory of Agent
//! Harbor ZFS objects, the owner registry, and owner liveness.
//!
//! The rules (`specs/Task-Resource-Management.md` § "Owner death and the leak
//! GC" states them normatively):
//!
//! 1. **Only provably ours.** An object is considered only when its local
//!    `ah:owner` is this deployment *and* a record in this user's owner
//!    registry claims that exact object with the same `ah:branch` and a
//!    matching lifecycle. Anything else — another deployment's objects,
//!    objects with no record (older builds, other users), objects a record
//!    does not name — is never destroyed, except for the old unattributed
//!    retained snapshots of rule 6. It is reported instead.
//! 2. **Only when the owner is provably dead.** The recorded owner's pid,
//!    start time, boot id and pid namespace must show it gone. A live owner protects its
//!    objects at any age; an owner whose liveness cannot be read protects
//!    them too.
//! 3. **Session workspaces** (a clone and its private origin snapshot) whose
//!    owner is dead are destroyed once older than
//!    [`RetentionPolicy::dead_owner_grace`], which leaves the owner's own
//!    teardown and its owner-liveness worker time to finish first. The clone is
//!    destroyed before its snapshot, and a snapshot that still has a clone the
//!    GC is not destroying is kept.
//! 4. **Retained snapshots** (time-travel snapshots, whose owner is the process
//!    that took them and exits at once) are bounded by age and count: one
//!    older than [`RetentionPolicy::retained_max_age`] is destroyed, and of
//!    the retained snapshots of one dataset only the newest
//!    [`RetentionPolicy::retained_max_per_dataset`] are kept once they are
//!    older than [`RetentionPolicy::retained_min_age`]. A retained snapshot
//!    something was cloned from is kept.
//! 5. **Persistent workspaces are never collected.** A persistent record, or a
//!    persistent intent of the local resource-intent ledger, naming the object
//!    (or its branch) protects it whatever any other record says.
//! 6. **Unattributed objects** (no record for their branch): only a
//!    `retained-snapshot` lifecycle — which a ZFS object carries only when it
//!    is a time-travel snapshot — lets one be collected, past
//!    [`RetentionPolicy::unattributed_retained_max_age`]. A workspace clone or
//!    snapshot without a record is **never** destroyed: its
//!    `ephemeral-workspace` lifecycle is carried by session workspaces and
//!    persistent branches alike (the daemon accepts no other lifecycle on a
//!    clone, and both are named `<dataset>-ah_branch_<id>`), so nothing on the
//!    object can prove it is a leftover rather than a user's branch whose
//!    ledger this host cannot read. `ah health` reports such objects.

use super::holders::Holders;
use super::registry::{OwnedObjects, OwnerIdentity, OwnerRecord};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

/// Environment overrides for the policy (operator knobs; no CLI flags).
pub const DEAD_OWNER_GRACE_ENV: &str = "AH_LEAK_GC_DEAD_OWNER_GRACE_SECS";
/// See [`RetentionPolicy::retained_max_age`].
pub const RETAINED_MAX_AGE_ENV: &str = "AH_LEAK_GC_RETAINED_MAX_AGE_HOURS";
/// See [`RetentionPolicy::retained_max_per_dataset`].
pub const RETAINED_MAX_COUNT_ENV: &str = "AH_LEAK_GC_RETAINED_MAX_PER_DATASET";
/// See [`RetentionPolicy::retained_min_age`].
pub const RETAINED_MIN_AGE_ENV: &str = "AH_LEAK_GC_RETAINED_MIN_AGE_SECS";
/// See [`RetentionPolicy::unattributed_retained_max_age`].
pub const UNATTRIBUTED_RETAINED_MAX_AGE_ENV: &str =
    "AH_LEAK_GC_UNATTRIBUTED_RETAINED_MAX_AGE_HOURS";

/// The retention bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetentionPolicy {
    /// How old a dead owner's session workspace must be before the GC destroys
    /// it. Default 10 minutes.
    pub dead_owner_grace: Duration,
    /// Retained snapshots older than this are destroyed. Default 72 hours, the
    /// bound operators already apply by hand
    /// (`issues/2026-10-11-expired-retained-zfs-snapshots-are-never-reaped.org`).
    pub retained_max_age: Duration,
    /// At most this many retained snapshots per source dataset survive the
    /// count bound. Default 32.
    pub retained_max_per_dataset: usize,
    /// The count bound never removes a retained snapshot younger than this.
    /// Default 1 hour (`AH_LEAK_GC_RETAINED_MIN_AGE_SECS`).
    pub retained_min_age: Duration,
    /// An Agent Harbor retained snapshot that **no owner record attributes**
    /// (taken by an older build, or its record lost) is destroyed once older
    /// than this, if nothing holds it and nothing was cloned from it. Default:
    /// 72 hours, the registered retained snapshots' maximum age. There is no
    /// such bound for unattributed workspace clones and snapshots: they are
    /// never collected (module docs, rule 6).
    pub unattributed_retained_max_age: Duration,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            dead_owner_grace: Duration::from_secs(10 * 60),
            retained_max_age: Duration::from_secs(72 * 3600),
            retained_max_per_dataset: 32,
            retained_min_age: Duration::from_secs(3600),
            unattributed_retained_max_age: Duration::from_secs(72 * 3600),
        }
    }
}

impl RetentionPolicy {
    /// The default policy with any environment overrides applied. A malformed
    /// override is ignored (the default stands) rather than widening the GC.
    pub fn from_env() -> Self {
        let mut policy = Self::default();
        let read = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        if let Some(secs) = read(DEAD_OWNER_GRACE_ENV) {
            policy.dead_owner_grace = Duration::from_secs(secs);
        }
        if let Some(hours) = read(RETAINED_MAX_AGE_ENV).filter(|hours| *hours > 0) {
            policy.retained_max_age = Duration::from_secs(hours.saturating_mul(3600));
        }
        if let Some(count) = read(RETAINED_MAX_COUNT_ENV) {
            policy.retained_max_per_dataset = usize::try_from(count).unwrap_or(usize::MAX);
        }
        if let Some(secs) = read(RETAINED_MIN_AGE_ENV) {
            policy.retained_min_age = Duration::from_secs(secs);
        }
        policy.unattributed_retained_max_age = policy.retained_max_age;
        if let Some(hours) = read(UNATTRIBUTED_RETAINED_MAX_AGE_ENV).filter(|hours| *hours > 0) {
            policy.unattributed_retained_max_age = Duration::from_secs(hours.saturating_mul(3600));
        }
        policy
    }
}

/// A clone or a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectKind {
    /// A clone (filesystem) dataset.
    Clone,
    /// A snapshot.
    Snapshot,
}

/// The object's `ah:lifecycle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lifecycle {
    /// `ephemeral-workspace`: a workspace clone or its origin snapshot.
    EphemeralWorkspace,
    /// `retained-snapshot`: a time-travel snapshot.
    RetainedSnapshot,
}

/// One Agent Harbor ZFS object, as the inventory read it: only objects whose
/// `ah:owner`, `ah:branch`, `ah:lease-id` and `ah:lifecycle` are all set
/// *locally* are represented at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZfsObject {
    /// Dataset or snapshot name.
    pub name: String,
    /// Clone or snapshot.
    pub kind: ObjectKind,
    /// Its lifecycle.
    pub lifecycle: Lifecycle,
    /// `ah:owner` (the deployment).
    pub owner_tag: String,
    /// `ah:branch`.
    pub branch: String,
    /// `ah:lease-id`.
    pub lease_id: String,
    /// Creation time.
    pub created: SystemTime,
    /// Space it holds (`used`), when known.
    pub used_bytes: Option<u64>,
    /// A clone's origin snapshot.
    pub origin: Option<String>,
}

impl ZfsObject {
    /// The dataset a snapshot is of, or the clone itself.
    pub fn dataset(&self) -> &str {
        self.name.split_once('@').map_or(self.name.as_str(), |(dataset, _)| dataset)
    }

    fn age(&self, now: SystemTime) -> Duration {
        now.duration_since(self.created).unwrap_or(Duration::ZERO)
    }
}

/// What can be established about a recorded owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OwnerState {
    /// The recorded process is running.
    Alive,
    /// It is gone, a zombie, its pid names another process, or it ran in an
    /// earlier boot.
    Dead,
    /// Nothing could be established. Never treated as dead.
    Unknown,
}

/// Owner liveness, abstracted so the policy is testable without processes.
pub trait OwnerProbe {
    /// The state of `owner`.
    fn state(&self, owner: &OwnerIdentity) -> OwnerState;
}

/// The leak classes `ah health` and the GC report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LeakClass {
    /// Part of a registered session-owned workspace closure.
    SessionWorkspace,
    /// A registered retained snapshot.
    RetainedSnapshot,
    /// An Agent Harbor object of this deployment that no registry record
    /// attributes.
    Unregistered,
    /// Part of a persistent workspace (a record or the ledger says so): never
    /// collected.
    Persistent,
    /// Tracked by another owner: a record under another branch, or a
    /// non-terminal intent of the local resource-intent ledger, whose
    /// reconciler owns its teardown. Never collected by this GC.
    Tracked,
    /// Another deployment's object (`ah:owner` differs). Never collected, and
    /// not this deployment's leak to report.
    Foreign,
}

/// The GC's decision about one object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    /// The object.
    pub object: ZfsObject,
    /// Its class.
    pub class: LeakClass,
    /// Whether the GC destroys it.
    pub destroy: bool,
    /// Why.
    pub reason: String,
    /// The recorded owner's state, when there is a record.
    pub owner_state: Option<OwnerState>,
}

/// The decisions of one pass, destroys ordered child before parent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// Objects to destroy, every clone before any snapshot.
    pub destroy: Vec<Decision>,
    /// Objects kept, with why.
    pub keep: Vec<Decision>,
}

impl Plan {
    /// Every decision.
    pub fn all(&self) -> impl Iterator<Item = &Decision> {
        self.destroy.iter().chain(self.keep.iter())
    }
}

/// Decide what to destroy, with no resource-intent ledger to consult. See
/// [`plan_with_ledger`].
pub fn plan(
    objects: &[ZfsObject],
    records: &[OwnerRecord],
    probe: &dyn OwnerProbe,
    held: &Holders,
    deployment: &str,
    now: SystemTime,
    policy: &RetentionPolicy,
) -> Plan {
    plan_with_ledger(
        objects,
        records,
        &LedgerNames::default(),
        probe,
        held,
        deployment,
        now,
        policy,
    )
}

/// What the local resource-intent ledger says about object names and branch
/// ids: the planned names, recorded identities and branch ids of its
/// non-terminal ZFS intents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerNames {
    /// Every name a non-terminal intent carries. Protects an object from the
    /// unattributed tier: the ledger's own reconciler owns its teardown.
    pub all: HashSet<String>,
    /// The names carried by **persistent workspace** intents (a user branch,
    /// a promoted session workspace, a starting point). Protects an object
    /// from every tier, whatever an owner record says: a promotion the ledger
    /// recorded but the owner registry missed must never be undone by the GC.
    /// Retained-snapshot intents do not belong here (the ledger files every
    /// retained snapshot as a hold-only persistent intent, and bounding their
    /// retention is this GC's job).
    pub persistent: HashSet<String>,
}

/// Decide what to destroy. Pure: everything it consults is an argument.
#[allow(clippy::too_many_arguments)]
pub fn plan_with_ledger(
    objects: &[ZfsObject],
    records: &[OwnerRecord],
    ledger: &LedgerNames,
    probe: &dyn OwnerProbe,
    held: &Holders,
    deployment: &str,
    now: SystemTime,
    policy: &RetentionPolicy,
) -> Plan {
    // Every object any record claims, whatever its branch, and every name the
    // ledger tracks: such an object is never treated as unattributed.
    let claimed: HashSet<&str> = records
        .iter()
        .flat_map(|record| record.objects.names())
        .chain(ledger.all.iter().map(String::as_str))
        .chain(ledger.persistent.iter().map(String::as_str))
        .collect();
    // Every name a persistent record or a persistent ledger intent carries.
    let persistent: HashSet<&str> = records
        .iter()
        .filter(|record| matches!(record.objects, OwnedObjects::PersistentWorkspace { .. }))
        .flat_map(|record| record.objects.names())
        .chain(ledger.persistent.iter().map(String::as_str))
        .collect();
    // A branch with two records cannot be attributed: refuse both.
    let mut by_branch: HashMap<&str, Vec<&OwnerRecord>> = HashMap::new();
    for record in records {
        by_branch.entry(record.branch.as_str()).or_default().push(record);
    }
    let mut owner_states: HashMap<&str, OwnerState> = HashMap::new();

    // First pass: per-object verdicts.
    let mut decisions: Vec<Decision> = Vec::with_capacity(objects.len());
    for object in objects {
        let keep = |class: LeakClass, reason: String, owner_state: Option<OwnerState>| Decision {
            object: object.clone(),
            class,
            destroy: false,
            reason,
            owner_state,
        };
        if object.owner_tag != deployment {
            decisions.push(keep(
                LeakClass::Foreign,
                format!(
                    "owned by deployment {:?}, not {deployment:?}",
                    object.owner_tag
                ),
                None,
            ));
            continue;
        }
        if persistent.contains(object.name.as_str()) || persistent.contains(object.branch.as_str())
        {
            decisions.push(keep(
                LeakClass::Persistent,
                "a persistent workspace (owner registry or resource-intent ledger); only an \
                 explicit removal (`ah branch rm`) reclaims it"
                    .to_string(),
                None,
            ));
            continue;
        }
        let record = match by_branch.get(object.branch.as_str()).map(Vec::as_slice) {
            Some([record]) => *record,
            Some(_) => {
                decisions.push(keep(
                    LeakClass::Unregistered,
                    "more than one owner record names this branch".to_string(),
                    None,
                ));
                continue;
            }
            None => {
                decisions.push(unattributed(object, &claimed, held, now, policy));
                continue;
            }
        };
        let class = match (&record.objects, object.lifecycle) {
            (OwnedObjects::PersistentWorkspace { .. }, _) => {
                decisions.push(keep(
                    LeakClass::Persistent,
                    "a persistent workspace; only an explicit removal (`ah branch rm`) reclaims it"
                        .to_string(),
                    None,
                ));
                continue;
            }
            (OwnedObjects::SessionWorkspace { .. }, Lifecycle::EphemeralWorkspace) => {
                LeakClass::SessionWorkspace
            }
            (OwnedObjects::RetainedSnapshot { .. }, Lifecycle::RetainedSnapshot)
                if object.kind == ObjectKind::Snapshot =>
            {
                LeakClass::RetainedSnapshot
            }
            _ => {
                decisions.push(keep(
                    LeakClass::Unregistered,
                    "the owner record's kind does not match the object's lifecycle".to_string(),
                    None,
                ));
                continue;
            }
        };
        if !record.objects.claims(&object.name) {
            decisions.push(keep(
                LeakClass::Unregistered,
                "the owner record for its branch does not name this object".to_string(),
                None,
            ));
            continue;
        }
        let state = *owner_states
            .entry(record.branch.as_str())
            .or_insert_with(|| probe.state(&record.owner));
        match state {
            OwnerState::Alive => {
                decisions.push(keep(
                    class,
                    format!("owner pid {} is alive", record.owner.pid),
                    Some(state),
                ));
                continue;
            }
            OwnerState::Unknown => {
                decisions.push(keep(
                    class,
                    format!(
                        "liveness of owner pid {} cannot be established",
                        record.owner.pid
                    ),
                    Some(state),
                ));
                continue;
            }
            OwnerState::Dead => {}
        }
        if let Some(holders) = held.get(&object.name).filter(|holders| !holders.is_empty()) {
            decisions.push(keep(
                class,
                format!(
                    "owner is dead but it is in use: {}",
                    super::holders::describe(holders)
                ),
                Some(state),
            ));
            continue;
        }
        let age = object.age(now);
        let (destroy, reason) = match class {
            LeakClass::SessionWorkspace if age >= policy.dead_owner_grace => (
                true,
                format!(
                    "owner pid {} is dead and the workspace is {} old (grace {})",
                    record.owner.pid,
                    human_duration(age),
                    human_duration(policy.dead_owner_grace)
                ),
            ),
            LeakClass::SessionWorkspace => (
                false,
                format!(
                    "owner is dead but the workspace is only {} old (grace {})",
                    human_duration(age),
                    human_duration(policy.dead_owner_grace)
                ),
            ),
            LeakClass::RetainedSnapshot if age >= policy.retained_max_age => (
                true,
                format!(
                    "retained snapshot is {} old (max {})",
                    human_duration(age),
                    human_duration(policy.retained_max_age)
                ),
            ),
            // Decided by the count bound below.
            LeakClass::RetainedSnapshot => (false, "within the retention bounds".to_string()),
            LeakClass::Unregistered
            | LeakClass::Persistent
            | LeakClass::Tracked
            | LeakClass::Foreign => {
                unreachable!("session and retained classes only")
            }
        };
        decisions.push(Decision {
            object: object.clone(),
            class,
            destroy,
            reason,
            owner_state: Some(state),
        });
    }

    // Count bound for retained snapshots, per dataset, newest first. Every
    // registered retained snapshot counts toward the bound (a live one too);
    // only dead-owner ones past the minimum age are removed by it.
    let mut retained_by_dataset: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, decision) in decisions.iter().enumerate() {
        if decision.class == LeakClass::RetainedSnapshot {
            retained_by_dataset
                .entry(decision.object.dataset().to_string())
                .or_default()
                .push(index);
        }
    }
    for indices in retained_by_dataset.values_mut() {
        indices.sort_by(|a, b| {
            decisions[*b]
                .object
                .created
                .cmp(&decisions[*a].object.created)
                .then_with(|| decisions[*a].object.name.cmp(&decisions[*b].object.name))
        });
        for (rank, index) in indices.iter().enumerate() {
            let decision = &mut decisions[*index];
            if rank < policy.retained_max_per_dataset
                || decision.destroy
                || held.contains_key(&decision.object.name)
                || decision.owner_state != Some(OwnerState::Dead)
            {
                continue;
            }
            let age = decision.object.age(now);
            if age >= policy.retained_min_age {
                decision.destroy = true;
                decision.reason = format!(
                    "beyond the newest {} retained snapshots of {} and {} old",
                    policy.retained_max_per_dataset,
                    decision.object.dataset(),
                    human_duration(age)
                );
            }
        }
    }

    // Closure integrity: a snapshot is destroyed only if every clone of it is
    // being destroyed too (ZFS refuses otherwise, and a clone the GC keeps is
    // something's workspace). Keeping a snapshot never forces a clone to be
    // kept — a clone whose origin is kept is still fine to destroy on its
    // own — so one pass over the snapshots suffices.
    let destroying: HashSet<String> = decisions
        .iter()
        .filter(|decision| decision.destroy)
        .map(|decision| decision.object.name.clone())
        .collect();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for object in objects {
        if let Some(origin) = object.origin.as_deref() {
            dependents.entry(origin).or_default().push(object.name.as_str());
        }
    }
    for decision in &mut decisions {
        if !decision.destroy || decision.object.kind != ObjectKind::Snapshot {
            continue;
        }
        if let Some(kept_clone) = dependents
            .get(decision.object.name.as_str())
            .and_then(|clones| clones.iter().find(|clone| !destroying.contains(**clone)))
        {
            decision.destroy = false;
            decision.reason = format!("clone {kept_clone} still depends on it");
        }
    }

    let (mut destroy, keep): (Vec<Decision>, Vec<Decision>) =
        decisions.into_iter().partition(|decision| decision.destroy);
    destroy.sort_by(|a, b| {
        let rank = |decision: &Decision| match decision.object.kind {
            ObjectKind::Clone => 0,
            ObjectKind::Snapshot => 1,
        };
        rank(a).cmp(&rank(b)).then_with(|| a.object.name.cmp(&b.object.name))
    });
    Plan { destroy, keep }
}

/// The conservative tier for an object of this deployment that no owner
/// record attributes (no record for its branch). Its owner cannot be proven
/// dead, so:
///
/// - an object some record (under another branch) or the local ledger names
///   is tracked by that owner, and kept;
/// - a workspace clone or snapshot (`ephemeral-workspace`) is **never**
///   destroyed: persistent branches carry the same lifecycle and naming, so
///   nothing proves it is a leftover (module docs, rule 6). It is reported;
/// - a retained snapshot is destroyed once older than
///   [`RetentionPolicy::unattributed_retained_max_age`] and held by no process
///   ([`super::holders`]); an Agent Harbor clone of it keeps it (the
///   closure-integrity pass of [`plan_with_ledger`]), and ZFS refuses to
///   destroy a snapshot any other clone depends on;
/// - a retained-snapshot lifecycle on a clone is not something this GC
///   understands: kept.
fn unattributed(
    object: &ZfsObject,
    claimed: &HashSet<&str>,
    held: &Holders,
    now: SystemTime,
    policy: &RetentionPolicy,
) -> Decision {
    let decide = |class: LeakClass, destroy: bool, reason: String| Decision {
        object: object.clone(),
        class,
        destroy,
        reason,
        owner_state: None,
    };
    if claimed.contains(object.name.as_str()) || claimed.contains(object.branch.as_str()) {
        return decide(
            LeakClass::Tracked,
            false,
            "an owner record under another branch, or the local resource-intent ledger, \
             tracks this object"
                .to_string(),
        );
    }
    let age = object.age(now);
    let bound = match (object.lifecycle, object.kind) {
        (Lifecycle::EphemeralWorkspace, _) => {
            return decide(
                LeakClass::Unregistered,
                false,
                format!(
                    "no owner record, {} old; never collected automatically: a session \
                     workspace and a persistent branch carry the same `ah:` properties, so \
                     nothing proves this one is a leftover",
                    human_duration(age)
                ),
            );
        }
        (Lifecycle::RetainedSnapshot, ObjectKind::Snapshot) => policy.unattributed_retained_max_age,
        (Lifecycle::RetainedSnapshot, ObjectKind::Clone) => {
            return decide(
                LeakClass::Unregistered,
                false,
                "a clone with a retained-snapshot lifecycle; refusing".to_string(),
            );
        }
    };
    if let Some(holders) = held.get(&object.name).filter(|holders| !holders.is_empty()) {
        return decide(
            LeakClass::Unregistered,
            false,
            format!(
                "no owner record, and in use: {}",
                super::holders::describe(holders)
            ),
        );
    }
    if age < bound {
        return decide(
            LeakClass::Unregistered,
            false,
            format!(
                "no owner record; {} old, collected unattributed after {}",
                human_duration(age),
                human_duration(bound)
            ),
        );
    }
    decide(
        LeakClass::Unregistered,
        true,
        format!(
            "no owner record, {} old (unattributed retained-snapshot bound {}) and not in use",
            human_duration(age),
            human_duration(bound)
        ),
    )
}

/// A compact human duration (`3d 4h`, `12m`, `40s`).
pub fn human_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    let (days, hours, minutes) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const DEPLOYMENT: &str = "ah-local";

    /// Owner liveness by pid; anything unlisted is Unknown. Records which
    /// owners were probed.
    struct FakeProbe {
        states: HashMap<u32, OwnerState>,
        probed: RefCell<Vec<u32>>,
    }

    impl FakeProbe {
        fn new(states: &[(u32, OwnerState)]) -> Self {
            Self {
                states: states.iter().copied().collect(),
                probed: RefCell::new(Vec::new()),
            }
        }
    }

    impl OwnerProbe for FakeProbe {
        fn state(&self, owner: &OwnerIdentity) -> OwnerState {
            self.probed.borrow_mut().push(owner.pid);
            self.states.get(&owner.pid).copied().unwrap_or(OwnerState::Unknown)
        }
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000)
    }

    fn ago(secs: u64) -> SystemTime {
        now() - Duration::from_secs(secs)
    }

    fn identity(pid: u32) -> OwnerIdentity {
        OwnerIdentity {
            pid,
            start_ticks: 1,
            boot_id: Some("boot".to_string()),
            namespaces: None,
        }
    }

    /// A session closure on `tank/ws` for `branch`, created `age` seconds ago.
    fn closure(branch: &str, age: u64) -> (ZfsObject, ZfsObject) {
        let snapshot = format!("tank/ws@ah_snapshot_{branch}");
        let clone = format!("tank/ws-ah_branch_{branch}");
        let base = |name: &str, kind| ZfsObject {
            name: name.to_string(),
            kind,
            lifecycle: Lifecycle::EphemeralWorkspace,
            owner_tag: DEPLOYMENT.to_string(),
            branch: branch.to_string(),
            lease_id: format!("zfs-workspace:{branch}"),
            created: ago(age),
            used_bytes: Some(1024),
            origin: None,
        };
        let mut clone_object = base(&clone, ObjectKind::Clone);
        clone_object.origin = Some(snapshot.clone());
        (clone_object, base(&snapshot, ObjectKind::Snapshot))
    }

    fn closure_record(branch: &str, pid: u32) -> OwnerRecord {
        OwnerRecord::new(
            branch,
            OwnedObjects::SessionWorkspace {
                clone: format!("tank/ws-ah_branch_{branch}"),
                snapshot: Some(format!("tank/ws@ah_snapshot_{branch}")),
            },
            identity(pid),
        )
    }

    fn retained(op: &str, dataset: &str, age: u64) -> ZfsObject {
        let branch = format!("retained-snapshot-{op}");
        ZfsObject {
            name: format!("{dataset}@ah_snapshot_{branch}"),
            kind: ObjectKind::Snapshot,
            lifecycle: Lifecycle::RetainedSnapshot,
            owner_tag: DEPLOYMENT.to_string(),
            branch,
            lease_id: format!("zfs-retained-snapshot-{op}"),
            created: ago(age),
            used_bytes: Some(10),
            origin: None,
        }
    }

    fn retained_record(object: &ZfsObject, pid: u32) -> OwnerRecord {
        OwnerRecord::new(
            object.branch.clone(),
            OwnedObjects::RetainedSnapshot {
                snapshot: object.name.clone(),
            },
            identity(pid),
        )
    }

    fn names(decisions: &[Decision]) -> Vec<&str> {
        decisions.iter().map(|decision| decision.object.name.as_str()).collect()
    }

    #[test]
    fn a_dead_owners_closure_past_the_grace_is_destroyed_clone_first() {
        let (clone, snapshot) = closure("branch-a", 3600);
        let plan = plan(
            &[snapshot.clone(), clone.clone()],
            &[closure_record("branch-a", 10)],
            &FakeProbe::new(&[(10, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert_eq!(
            names(&plan.destroy),
            vec![clone.name.as_str(), snapshot.name.as_str()]
        );
        assert!(plan.keep.is_empty());
    }

    #[test]
    fn a_live_owner_protects_its_closure_at_any_age() {
        let (clone, snapshot) = closure("branch-a", 365 * 86_400);
        let plan = plan(
            &[clone, snapshot],
            &[closure_record("branch-a", 10)],
            &FakeProbe::new(&[(10, OwnerState::Alive)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty());
        assert!(plan.keep.iter().all(|decision| decision.reason.contains("alive")));
    }

    #[test]
    fn an_owner_of_unknown_liveness_protects_its_closure() {
        let (clone, snapshot) = closure("branch-a", 365 * 86_400);
        let plan = plan(
            &[clone, snapshot],
            &[closure_record("branch-a", 10)],
            &FakeProbe::new(&[]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty());
    }

    #[test]
    fn a_dead_owners_closure_inside_the_grace_is_kept() {
        let (clone, snapshot) = closure("branch-a", 60);
        let plan = plan(
            &[clone, snapshot],
            &[closure_record("branch-a", 10)],
            &FakeProbe::new(&[(10, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty());
        assert!(plan.keep.iter().all(|decision| decision.reason.contains("grace")));
    }

    #[test]
    fn foreign_misattributed_and_young_unattributed_objects_are_never_destroyed() {
        // No record, three days old: inside the unattributed bound.
        let (orphan_clone, orphan_snapshot) = closure("branch-orphan", 3 * 86_400);
        // Another deployment's object that a record of ours names.
        let (mut foreign_clone, mut foreign_snapshot) = closure("branch-foreign", 365 * 86_400);
        foreign_clone.owner_tag = "other-deployment".to_string();
        foreign_snapshot.owner_tag = "other-deployment".to_string();
        // A record whose branch matches but which names different objects.
        let (mut stray, _) = closure("branch-b", 365 * 86_400);
        stray.name = "tank/elsewhere-ah_branch_branch-b".to_string();
        let probe = FakeProbe::new(&[(10, OwnerState::Dead), (11, OwnerState::Dead)]);
        let plan = plan(
            &[
                orphan_clone,
                orphan_snapshot,
                foreign_clone,
                foreign_snapshot,
                stray,
            ],
            &[
                closure_record("branch-foreign", 10),
                closure_record("branch-b", 11),
            ],
            &probe,
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty(), "{:?}", plan.destroy);
        assert_eq!(plan.keep.len(), 5);
        assert!(plan.keep.iter().all(|decision| matches!(
            decision.class,
            LeakClass::Unregistered | LeakClass::Foreign
        )));
        // A foreign or unattributed object never even costs an owner probe.
        assert_eq!(*probe.probed.borrow(), Vec::<u32>::new());
    }

    fn holder(pid: i32) -> super::super::holders::Holder {
        super::super::holders::Holder {
            pid,
            comm: "sh".to_string(),
            uid: 1000,
            how: super::super::holders::HoldKind::MountNamespace,
        }
    }

    /// The unattributed tier never destroys a workspace clone or snapshot,
    /// however old and however idle: a persistent branch whose ledger this
    /// host cannot read (an older build's, another worktree's) carries exactly
    /// the same `ah:` properties as a leaked session workspace, so destroying
    /// one would be data loss.
    #[test]
    fn an_unattributed_workspace_closure_is_never_destroyed_at_any_age() {
        let (clone, snapshot) = closure("branch-old", 10 * 365 * 86_400);
        let plan = plan(
            &[snapshot.clone(), clone.clone()],
            &[],
            &FakeProbe::new(&[]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty(), "{:?}", plan.destroy);
        assert_eq!(plan.keep.len(), 2);
        for decision in &plan.keep {
            assert_eq!(decision.class, LeakClass::Unregistered);
            assert!(
                decision.reason.contains("never collected automatically"),
                "{}",
                decision.reason
            );
        }
    }

    /// A persistent intent in the local ledger protects a workspace even when
    /// a stale session record claims it and its owner is dead (a promotion
    /// the ledger recorded but the owner registry missed). A non-persistent
    /// ledger intent does not stop the registered tier, but does keep an
    /// unattributed retained snapshot.
    #[test]
    fn the_ledgers_persistent_intents_protect_even_registered_objects() {
        let (clone, snapshot) = closure("branch-promoted", 3600);
        let (other_clone, other_snapshot) = closure("branch-session", 3600);
        let retained_old = retained("tracked", "tank/home", 100 * 3600);
        let ledger = LedgerNames {
            all: [
                other_clone.name.clone(),
                "branch-session".to_string(),
                retained_old.name.clone(),
            ]
            .into(),
            persistent: ["branch-promoted".to_string()].into(),
        };
        let plan = plan_with_ledger(
            &[
                clone.clone(),
                snapshot.clone(),
                other_clone.clone(),
                other_snapshot.clone(),
                retained_old.clone(),
            ],
            &[
                closure_record("branch-promoted", 10),
                closure_record("branch-session", 11),
            ],
            &ledger,
            &FakeProbe::new(&[(10, OwnerState::Dead), (11, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert_eq!(
            names(&plan.destroy),
            vec![other_clone.name.as_str(), other_snapshot.name.as_str()]
        );
        let class = |name: &str| plan.keep.iter().find(|d| d.object.name == name).unwrap().class;
        assert_eq!(class(&clone.name), LeakClass::Persistent);
        assert_eq!(class(&snapshot.name), LeakClass::Persistent);
        assert_eq!(class(&retained_old.name), LeakClass::Tracked);
    }

    #[test]
    fn the_unattributed_tier_protects_foreign_young_held_and_claimed_objects() {
        // Foreign deployment, ancient.
        let mut foreign = retained("foreign", "tank/home", 365 * 86_400);
        foreign.owner_tag = "other-deployment".to_string();
        // Young (71 hours).
        let young = retained("young", "tank/home", 71 * 3600);
        // Ancient but mounted privately in a live namespace.
        let held_snapshot = retained("held", "tank/home", 365 * 86_400);
        // Ancient, no record for its branch, but a live record under another
        // branch claims it.
        let claimed = retained("claimed", "tank/home", 365 * 86_400);
        let other = OwnerRecord::new(
            "branch-other",
            OwnedObjects::RetainedSnapshot {
                snapshot: claimed.name.clone(),
            },
            identity(50),
        );
        // Ancient, and an (unregistered) Agent Harbor clone was made from it.
        let origin = retained("origin", "tank/home", 365 * 86_400);
        let (mut dependent, _) = closure("branch-dependent", 365 * 86_400);
        dependent.origin = Some(origin.name.clone());
        // A clone carrying the retained-snapshot lifecycle.
        let (mut odd, _) = closure("branch-odd", 365 * 86_400);
        odd.lifecycle = Lifecycle::RetainedSnapshot;
        let held: Holders = [(held_snapshot.name.clone(), vec![holder(4242)])].into();
        let plan = plan(
            &[
                foreign,
                young,
                held_snapshot.clone(),
                claimed.clone(),
                origin.clone(),
                dependent,
                odd,
            ],
            &[other],
            &FakeProbe::new(&[(50, OwnerState::Alive)]),
            &held,
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty(), "{:?}", plan.destroy);
        let reason = |name: &str| {
            plan.keep
                .iter()
                .find(|d| d.object.name == name)
                .map(|d| d.reason.clone())
                .unwrap()
        };
        assert!(reason(&held_snapshot.name).contains("pid 4242 (sh, uid 1000)"));
        assert!(reason(&claimed.name).contains("tracks this object"));
        assert!(reason(&origin.name).contains("still depends"));
    }

    /// Objects with missing or inherited AH properties never reach the policy:
    /// the inventory leaves them out, so not even the unattributed tier sees
    /// them.
    #[test]
    fn objects_missing_ah_properties_never_reach_the_policy() {
        let props = "tank/x-ah_branch_b\tah:owner\tah-local\ntank/x-ah_branch_b\tah:branch\tb\n";
        let list = "tank/x-ah_branch_b\t1\t1000000000\t-\n";
        let objects = super::super::inventory::parse_inventory(props, list, &[]).unwrap();
        assert!(objects.is_empty());
    }

    #[test]
    fn a_held_dead_owners_closure_and_a_held_retained_snapshot_are_kept() {
        let (clone, snapshot) = closure("branch-a", 3600);
        let old = retained("old", "tank/home", 100 * 3600);
        let held: Holders = [
            (clone.name.clone(), vec![holder(7)]),
            (old.name.clone(), vec![holder(8)]),
        ]
        .into();
        let plan = plan(
            &[clone, snapshot, old.clone()],
            &[closure_record("branch-a", 10), retained_record(&old, 11)],
            &FakeProbe::new(&[(10, OwnerState::Dead), (11, OwnerState::Dead)]),
            &held,
            DEPLOYMENT,
            now(),
            &RetentionPolicy {
                retained_max_per_dataset: 0,
                ..RetentionPolicy::default()
            },
        );
        assert!(plan.destroy.is_empty(), "{:?}", plan.destroy);
    }

    /// A persistent workspace (a user branch, or a promoted session
    /// workspace) is never collected, however old and whatever its owner.
    #[test]
    fn a_persistent_workspace_is_never_collected() {
        let (clone, snapshot) = closure("branch-user", 365 * 86_400);
        let record = OwnerRecord::new(
            "branch-user",
            OwnedObjects::PersistentWorkspace {
                clone: clone.name.clone(),
                snapshot: Some(snapshot.name.clone()),
            },
            identity(10),
        );
        let plan = plan(
            &[clone, snapshot],
            &[record],
            &FakeProbe::new(&[(10, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty(), "{:?}", plan.destroy);
        assert!(plan.keep.iter().all(|d| d.class == LeakClass::Persistent));
    }

    #[test]
    fn an_old_unattributed_retained_snapshot_uses_the_retained_bound() {
        let old = retained("old", "tank/home", 73 * 3600);
        let young = retained("young", "tank/home", 71 * 3600);
        let plan = plan(
            &[old.clone(), young],
            &[],
            &FakeProbe::new(&[]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert_eq!(names(&plan.destroy), vec![old.name.as_str()]);
    }

    #[test]
    fn a_lifecycle_that_disagrees_with_the_record_is_refused() {
        let (clone, snapshot) = closure("retained-snapshot-x", 365 * 86_400);
        let record = OwnerRecord::new(
            "retained-snapshot-x",
            OwnedObjects::RetainedSnapshot {
                snapshot: snapshot.name.clone(),
            },
            identity(10),
        );
        let plan = plan(
            &[clone, snapshot],
            &[record],
            &FakeProbe::new(&[(10, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty());
    }

    #[test]
    fn duplicate_records_for_one_branch_are_refused() {
        let (clone, snapshot) = closure("branch-a", 365 * 86_400);
        let plan = plan(
            &[clone, snapshot],
            &[
                closure_record("branch-a", 10),
                closure_record("branch-a", 11),
            ],
            &FakeProbe::new(&[(10, OwnerState::Dead), (11, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty());
    }

    #[test]
    fn a_snapshot_with_a_kept_clone_is_kept_but_the_dead_clone_goes() {
        // branch-a's snapshot is the origin of its own (dead) clone and of a
        // second clone owned by a live branch.
        let (clone, snapshot) = closure("branch-a", 3600);
        let (mut live_clone, _) = closure("branch-live", 3600);
        live_clone.origin = Some(snapshot.name.clone());
        let plan = plan(
            &[clone.clone(), snapshot.clone(), live_clone],
            &[
                closure_record("branch-a", 10),
                closure_record("branch-live", 11),
            ],
            &FakeProbe::new(&[(10, OwnerState::Dead), (11, OwnerState::Alive)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert_eq!(names(&plan.destroy), vec![clone.name.as_str()]);
        let kept = plan
            .keep
            .iter()
            .find(|decision| decision.object.name == snapshot.name)
            .expect("snapshot kept");
        assert!(kept.reason.contains("still depends"), "{}", kept.reason);
    }

    #[test]
    fn retained_snapshots_past_the_max_age_are_destroyed() {
        let old = retained("old", "tank/home", 73 * 3600);
        let young = retained("young", "tank/home", 2 * 3600);
        let plan = plan(
            &[old.clone(), young.clone()],
            &[retained_record(&old, 20), retained_record(&young, 21)],
            &FakeProbe::new(&[(20, OwnerState::Dead), (21, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert_eq!(names(&plan.destroy), vec![old.name.as_str()]);
        assert_eq!(names(&plan.keep), vec![young.name.as_str()]);
    }

    #[test]
    fn the_count_bound_keeps_the_newest_per_dataset_and_spares_young_ones() {
        let policy = RetentionPolicy {
            retained_max_per_dataset: 2,
            ..RetentionPolicy::default()
        };
        // Four on tank/home: ages 2h, 3h, 4h and 30 min (newest). The newest
        // two are kept; of the two beyond the bound, both are old enough.
        let a = retained("a", "tank/home", 2 * 3600);
        let b = retained("b", "tank/home", 3 * 3600);
        let c = retained("c", "tank/home", 4 * 3600);
        let d = retained("d", "tank/home", 30 * 60);
        // Three on tank/other, beyond-bound one only 10 minutes old.
        let e = retained("e", "tank/other", 60);
        let f = retained("f", "tank/other", 120);
        let g = retained("g", "tank/other", 600);
        let objects = vec![a.clone(), b.clone(), c.clone(), d.clone(), e, f, g.clone()];
        let records: Vec<OwnerRecord> =
            objects.iter().map(|object| retained_record(object, 30)).collect();
        let plan = plan(
            &objects,
            &records,
            &FakeProbe::new(&[(30, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &policy,
        );
        assert_eq!(names(&plan.destroy), vec![b.name.as_str(), c.name.as_str()]);
        let g_decision = plan.keep.iter().find(|decision| decision.object.name == g.name).unwrap();
        assert!(!g_decision.destroy);
    }

    #[test]
    fn a_live_retained_owner_counts_toward_the_bound_but_is_never_removed_by_it() {
        let policy = RetentionPolicy {
            retained_max_per_dataset: 1,
            ..RetentionPolicy::default()
        };
        let newest = retained("n", "tank/home", 2 * 3600);
        let older_live = retained("l", "tank/home", 5 * 3600);
        let plan = plan(
            &[newest.clone(), older_live.clone()],
            &[
                retained_record(&newest, 40),
                retained_record(&older_live, 41),
            ],
            &FakeProbe::new(&[(40, OwnerState::Dead), (41, OwnerState::Alive)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &policy,
        );
        assert!(plan.destroy.is_empty());
    }

    #[test]
    fn a_retained_snapshot_something_was_cloned_from_is_kept() {
        let old = retained("old", "tank/home", 100 * 3600);
        let (mut unregistered_clone, _) = closure("branch-tt", 3600);
        unregistered_clone.origin = Some(old.name.clone());
        let plan = plan(
            &[old.clone(), unregistered_clone],
            &[retained_record(&old, 20)],
            &FakeProbe::new(&[(20, OwnerState::Dead)]),
            &Holders::new(),
            DEPLOYMENT,
            now(),
            &RetentionPolicy::default(),
        );
        assert!(plan.destroy.is_empty());
    }

    #[test]
    fn the_default_bounds_and_their_human_rendering() {
        let defaults = RetentionPolicy::default();
        assert_eq!(defaults.retained_max_age, Duration::from_secs(72 * 3600));
        assert_eq!(defaults.dead_owner_grace, Duration::from_secs(600));
        assert_eq!(human_duration(Duration::from_secs(90_061)), "1d 1h");
        assert_eq!(human_duration(Duration::from_secs(3_660)), "1h 1m");
        assert_eq!(human_duration(Duration::from_secs(59)), "59s");
    }
}
