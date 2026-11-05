// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local reconciler / reaper — Task-Resource-Management M3 (§4) and §7.
//!
//! A control loop that closes the gap between each resource **intent**'s desired
//! terminal state (the M1 ledger, `ah-local-db::resource_intents`) and its
//! **observed** state (M2 provider [`inventory`](ResourceProvider::inventory)).
//! It runs **on startup** (in the background as the daemon starts, so durable state
//! is re-established after a crash/upgrade/reboot) and **periodically**, per
//! registered [`ResourceProvider`].
//!
//! # Where this lives (and why it is not physically inside the daemon crate)
//!
//! Spec §7 assigns this loop to the **local privileged daemon**
//! (`ah-fs-snapshots-daemon`). It must compose two contracts: the M2
//! [`ResourceProvider`] trait (this crate, `ah-fs-snapshots`) and the M1
//! [`ResourceIntentStore`](ah_local_db::resource_intents::ResourceIntentStore)
//! (`ah-local-db`). Because M2's FSKit `recover()` makes
//! `ah-fs-snapshots -> ah-fs-snapshots-daemon` a real dependency, the daemon
//! crate cannot depend back on `ah-fs-snapshots` without a Cargo cycle. So the
//! engine and its **pure decision core** live here — the one crate that can see
//! both contracts — and the privileged daemon entry point (which links
//! `ah-fs-snapshots`, e.g. via `ah-cli`) constructs the providers + pool and
//! drives [`Reconciler::reconcile_once`] at startup and on a timer.
//!
//! # The decision core is pure
//!
//! Every branch of the reaper's logic — match vs adopt vs reap vs quarantine,
//! the quarantine scan-count/age/marker threshold, salvage-window expiry,
//! degraded→recover, and confirm-before-terminal — is a **pure function** taking
//! inventory + intents + a clock + config and returning a decision. They are
//! deterministically unit-tested with fakes (mirroring M0/M2), and the async
//! [`Reconciler`] engine merely calls them and executes the returned actions
//! against the real providers and ledger.
//!
//! # The five behaviors
//!
//! 1. **Startup + periodic pass.** [`Reconciler::reconcile_once`] is one pass
//!    over all providers; the caller invokes it once at startup and again on a
//!    timer.
//! 2. **Inventory-match / adopt.** [`classify`] pairs each discovered resource
//!    to an intent by recorded identity, planned name, or R3 owning-branch id;
//!    matched intents renew their `last_seen` (and record identity if the R2
//!    write-back had not happened).
//! 3. **Reap past salvage window.** [`decide_reap`] reaps an intent whose owner
//!    (branch) has not been seen for longer than the salvage window, or whose
//!    deletion was already requested (`terminating`).
//! 4. **Quarantine unknowns.** An AH-owned resource with no matching intent is
//!    NEVER deleted on first sight: [`decide_quarantine`] requires it to persist
//!    across `>= min_scans` durable inventory scans (tracked by
//!    [`QuarantineStore`](ah_local_db::quarantine::QuarantineStore)) AND meet a
//!    minimum creation-time age, honours restore/migration markers, and only
//!    then — after an operator alert — destroys it. Unknown ZFS resources with
//!    complete substrate lease metadata are held for operator recovery instead;
//!    an expired lease is evidence, not ownership or termination authority.
//! 5. **Degraded→recover.** [`decide_health_action`] escalates a provider
//!    reporting [`ProviderHealth::Degraded`] to its `recover()` (the M0 FSKit
//!    reset) and **skips destruction** that pass, so a wedged control plane
//!    never causes live branches to be deleted. A provider whose control plane
//!    is not installed at all ([`ProviderHealth::Unavailable`]) is skipped
//!    quietly while the ledger holds no active intent for it, and otherwise
//!    handled exactly as `Degraded`.
//!
//! **Confirm-before-terminal** threads through both reap and quarantine-destroy:
//! after a `destroy`, a single confirming re-inventory
//! ([`confirm_absent`]) is required before the intent is advanced to
//! `terminated` via M1's `mark_terminated(confirm_gone)` — terminal state is an
//! observation, never an intention.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use ah_local_db::AnyPool;
use ah_local_db::quarantine::{ObservedUnknown, QuarantineStore};
use ah_local_db::resource_intents::{
    ResourceIntentState, ResourceIntentStore, ResourceProvider as LedgerProvider,
};

use crate::resource_provider::{
    DiscoveredResource, ProviderHealth, RecoverOutcome, ReestablishTarget, ResourceProvider,
    ResourceProviderKind,
};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Quarantine thresholds for unknown (AH-owned, intent-less) resources (§4).
#[derive(Debug, Clone)]
pub struct QuarantineConfig {
    /// Minimum number of distinct successful inventory scans a resource must be
    /// observed in before it may be destroyed (the "never on first sight" rule;
    /// spec requires `>= 2`).
    pub min_scans: u32,
    /// Minimum creation-time age a resource must reach before it may be
    /// destroyed (protects freshly-created resources whose R2/R3 write-back is
    /// merely in flight).
    pub min_age: Duration,
}

impl Default for QuarantineConfig {
    fn default() -> Self {
        Self {
            min_scans: 2,
            min_age: Duration::from_secs(3600),
        }
    }
}

/// Configuration for a reconcile pass.
#[derive(Debug, Clone)]
pub struct ReconcileConfig {
    /// The AH deployment id (`ah-owner`) whose resources this reconciler owns.
    pub deployment_id: String,
    /// How long an owning branch may go unseen before its intents are reaped.
    pub salvage_window: Duration,
    /// Unknown-resource quarantine thresholds.
    pub quarantine: QuarantineConfig,
    /// A global restore-in-progress marker: while set, no unknown resource is
    /// destroyed (the PITR-restore runbook brings the deployment up
    /// quarantine-only).
    pub restore_in_progress: bool,
    /// Per-resource restore/migration markers (by substrate identity): a
    /// resource whose identity is listed is held even past its thresholds.
    pub migration_markers: HashSet<String>,
}

impl ReconcileConfig {
    /// A config for `deployment_id` with default salvage/quarantine thresholds.
    pub fn new(deployment_id: impl Into<String>) -> Self {
        Self {
            deployment_id: deployment_id.into(),
            salvage_window: Duration::from_secs(24 * 3600),
            quarantine: QuarantineConfig::default(),
            restore_in_progress: false,
            migration_markers: HashSet::new(),
        }
    }
}

/// Maximum silence accepted from the process-bound branch heartbeat before ZFS
/// renewal stops. Lease expiry plus `salvage_window` therefore bounds reclaim
/// after owner death; healthy owners refresh well inside this interval.
pub fn zfs_owner_heartbeat_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("AH_ZFS_OWNER_HEARTBEAT_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(30),
    )
}

/// Deadline extension written on each successful production renewal.
pub fn zfs_lease_renewal_ttl() -> Duration {
    Duration::from_secs(
        std::env::var("AH_ZFS_LEASE_TTL_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(24 * 60 * 60),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZfsOwnerLeaseDecision {
    Renew,
    Hold,
    Reclaimable,
}

/// Expiry alone is never authority. Renewal requires a fresh process-bound
/// owner heartbeat; crash reclamation requires both owner salvage expiry and
/// substrate lease expiry. A terminating intent is explicit delete authority.
pub fn decide_zfs_owner_lease(
    state: ResourceIntentState,
    owner_last_seen: SystemTime,
    lease_expires_at: Option<SystemTime>,
    now: SystemTime,
    salvage_window: Duration,
    heartbeat_timeout: Duration,
) -> ZfsOwnerLeaseDecision {
    if state == ResourceIntentState::Terminating {
        return ZfsOwnerLeaseDecision::Reclaimable;
    }
    let owner_age = now.duration_since(owner_last_seen).unwrap_or(Duration::ZERO);
    if state == ResourceIntentState::Running && owner_age <= heartbeat_timeout {
        return ZfsOwnerLeaseDecision::Renew;
    }
    let lease_live = lease_expires_at.is_some_and(|expiry| expiry > now);
    if owner_age > salvage_window && !lease_live {
        ZfsOwnerLeaseDecision::Reclaimable
    } else {
        ZfsOwnerLeaseDecision::Hold
    }
}

/// Whether this durable resource kind outlives the process that allocated it.
///
/// Public because it is the *definition* of the distinction two other places
/// depend on: `ah branch create` chooses between a session-owned and a
/// persistent kind when it plans, and the owner-liveness worker in `ah-cli` has
/// to know whether the death of its owner is authority to destroy anything. A
/// promotion that produced a kind this function did not recognize would be a
/// silent no-op, so promoters assert against it.
pub fn zfs_intent_is_persistent(resource_kind: &str) -> bool {
    matches!(
        resource_kind,
        "persistent-workspace-closure"
            | "persistent-workspace-clone"
            | "persistent-retained-snapshot"
            | ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND
    )
}

fn zfs_intent_is_retained_snapshot(resource_kind: &str) -> bool {
    resource_kind == "persistent-retained-snapshot"
}

/// Decide lease handling for a durable ZFS intent. Persistent user branches
/// are protected by their durable branch root rather than a process heartbeat;
/// only an explicit transition to `Terminating` authorizes their reclamation.
pub fn decide_zfs_intent_lease(
    resource_kind: &str,
    state: ResourceIntentState,
    owner_last_seen: SystemTime,
    lease_expires_at: Option<SystemTime>,
    now: SystemTime,
    salvage_window: Duration,
    heartbeat_timeout: Duration,
) -> ZfsOwnerLeaseDecision {
    // User-visible snapshots are not session workspace leases. They remain
    // protected until the separate explicit retained-snapshot GC path acts;
    // neither owner death, expiry, nor an accidental intent transition grants
    // this reconciler deletion authority.
    if zfs_intent_is_retained_snapshot(resource_kind) {
        return ZfsOwnerLeaseDecision::Hold;
    }
    if zfs_intent_is_persistent(resource_kind) {
        return match state {
            ResourceIntentState::Running => ZfsOwnerLeaseDecision::Renew,
            ResourceIntentState::Terminating => ZfsOwnerLeaseDecision::Reclaimable,
            ResourceIntentState::Creating => ZfsOwnerLeaseDecision::Hold,
            ResourceIntentState::Terminated | ResourceIntentState::Failed => {
                ZfsOwnerLeaseDecision::Hold
            }
        };
    }
    decide_zfs_owner_lease(
        state,
        owner_last_seen,
        lease_expires_at,
        now,
        salvage_window,
        heartbeat_timeout,
    )
}

// ---------------------------------------------------------------------------
// Pure decision core
// ---------------------------------------------------------------------------

/// A ledger intent projected into the shape the pure decision functions need.
/// Built by the engine from a [`ResourceIntent`](ah_local_db::resource_intents::ResourceIntent)
/// plus its owning branch's `last_seen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentView {
    /// The intent row id.
    pub intent_id: String,
    /// The owning branch id (ownership root).
    pub branch_id: String,
    /// The recorded substrate identity (R2 write-back), if any.
    pub identity: Option<String>,
    /// The planned substrate name/path (chosen at R1, before allocation).
    pub planned_name: String,
    /// The idempotency token.
    pub token: String,
    /// Whether the R2 identity write-back has happened.
    pub has_identity: bool,
    /// The owning branch's last-seen time (drives the salvage window).
    pub owner_last_seen: SystemTime,
    /// Whether deletion was already requested (`state == terminating`).
    pub desired_terminated: bool,
}

/// Whether `res` is the substrate realization of `intent`: it matches by
/// recorded identity, by planned name (before the R2 write-back), or by the R3
/// owning-branch id recovered from the substrate. Every ZFS match path also
/// requires the discovered `ah:branch` and `ah:lease-id` to equal the durable
/// intent branch and token, so an identity/name collision cannot adopt or tear
/// down a resource from another closure.
pub fn intent_matches_resource(intent: &IntentView, res: &DiscoveredResource) -> bool {
    if res.kind == ResourceProviderKind::Zfs
        && (res.owning_branch_id.as_deref() != Some(intent.branch_id.as_str())
            || res.lease_id.as_deref() != Some(intent.token.as_str()))
    {
        return false;
    }
    if let Some(id) = &intent.identity {
        if id == &res.identity {
            return true;
        }
    }
    if intent.planned_name == res.identity {
        return true;
    }
    if let Some(branch) = &res.owning_branch_id {
        if branch == &intent.branch_id {
            return true;
        }
    }
    false
}

/// The outcome of matching intents against discovered resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchPlan {
    /// `(intent index, resource index)` pairs that matched.
    pub matched: Vec<(usize, usize)>,
    /// Intent indices with no matching discovered resource.
    pub unmatched_intents: Vec<usize>,
    /// Resource indices with no matching intent — quarantine candidates.
    pub unknown_resources: Vec<usize>,
}

/// Pair discovered resources to intents (each resource to at most one intent),
/// classifying the leftovers. One intent may own multiple resources: a ZFS
/// workspace intent owns both its clone and origin snapshot. Pure and
/// order-deterministic.
pub fn classify(intents: &[IntentView], discovered: &[DiscoveredResource]) -> MatchPlan {
    let mut matched = Vec::new();
    let mut intent_matched = vec![false; intents.len()];
    let mut resource_taken = vec![false; discovered.len()];
    for (ri, res) in discovered.iter().enumerate() {
        for (ii, intent) in intents.iter().enumerate() {
            if intent_matches_resource(intent, res) {
                matched.push((ii, ri));
                resource_taken[ri] = true;
                intent_matched[ii] = true;
                break;
            }
        }
    }
    let unmatched_intents = (0..intents.len()).filter(|i| !intent_matched[*i]).collect::<Vec<_>>();
    let unknown_resources =
        (0..discovered.len()).filter(|i| !resource_taken[*i]).collect::<Vec<_>>();
    MatchPlan {
        matched,
        unmatched_intents,
        unknown_resources,
    }
}

/// A substrate lease is live only when both identity and a future deadline are
/// present. Callers must separately reject partial records before relying on
/// this predicate.
pub fn resource_lease_is_live(res: &DiscoveredResource, now: SystemTime) -> bool {
    res.lease_id.as_deref().is_some_and(|id| !id.is_empty())
        && res.lease_expires_at.is_some_and(|deadline| deadline > now)
}

/// A resource stamped by the crash-safe allocator has a complete owner,
/// branch, lease id, and lease deadline. Incomplete records are never inferred
/// to be expired: the reconciler holds them for operator repair rather than
/// risking deletion of a partially tagged user resource.
pub fn resource_has_complete_lease_identity(res: &DiscoveredResource) -> bool {
    res.deployment_id.as_deref().is_some_and(|owner| !owner.is_empty())
        && res.owning_branch_id.as_deref().is_some_and(|branch| !branch.is_empty())
        && res.lease_id.as_deref().is_some_and(|lease| !lease.is_empty())
        && res.lease_expires_at.is_some()
}

/// Why an intent is being reaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReapReason {
    /// Deletion was already requested (`state == terminating`).
    DesiredTerminated,
    /// The owning branch has not been seen for longer than the salvage window.
    OwnerGonePastSalvage {
        /// How long the owner has been unseen.
        elapsed: Duration,
    },
}

/// The reap decision for one intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReapDecision {
    /// Keep the intent: its owner is alive within the salvage window.
    Keep,
    /// Reap the intent (destroy its resource, then confirm-before-terminal).
    Reap(ReapReason),
}

/// Decide whether an intent should be reaped (§4): `desired=terminated`, or the
/// owner is gone/abandoned past the salvage window. Pure.
pub fn decide_reap(intent: &IntentView, now: SystemTime, salvage_window: Duration) -> ReapDecision {
    if intent.desired_terminated {
        return ReapDecision::Reap(ReapReason::DesiredTerminated);
    }
    let elapsed = now.duration_since(intent.owner_last_seen).unwrap_or(Duration::ZERO);
    if elapsed > salvage_window {
        ReapDecision::Reap(ReapReason::OwnerGonePastSalvage { elapsed })
    } else {
        ReapDecision::Keep
    }
}

/// Why an unknown resource is being held in quarantine rather than destroyed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuarantineHold {
    /// Ownership metadata was only partly written or manually modified. It is
    /// deliberately not reaped from name/age alone.
    IncompleteLeaseMetadata,
    /// A complete ZFS substrate lease expired without a durable owner intent.
    /// Expiry is quarantine evidence only and never authorizes destruction.
    ExpiredLease,
    /// Not yet observed in enough distinct inventory scans.
    InsufficientScans {
        /// Distinct scans observed so far.
        have: u32,
        /// Distinct scans required.
        need: u32,
    },
    /// Younger than the minimum creation-time age.
    UnderAge {
        /// The resource's current age.
        age: Duration,
        /// The minimum age required.
        min: Duration,
    },
    /// The resource has no known creation time, so its age cannot be verified.
    UnknownAge,
    /// A restore/migration marker is set for this resource (or globally).
    MarkerSet,
}

impl std::fmt::Display for QuarantineHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompleteLeaseMetadata => write!(f, "incomplete durable lease metadata"),
            Self::ExpiredLease => write!(f, "expired substrate lease without durable owner intent"),
            Self::InsufficientScans { have, need } => {
                write!(f, "observed in {have}/{need} required scans")
            }
            Self::UnderAge { age, min } => {
                write!(f, "age {age:?} below minimum {min:?}")
            }
            Self::UnknownAge => write!(f, "creation time unknown"),
            Self::MarkerSet => write!(f, "restore/migration marker set"),
        }
    }
}

/// The quarantine decision for one unknown resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuarantineDecision {
    /// Hold: not yet eligible for destruction.
    Hold(QuarantineHold),
    /// Eligible: alert an operator, then destroy (confirm-before-terminal).
    Destroy,
}

/// Decide whether an unknown (AH-owned, intent-less) resource may be destroyed
/// (§4): it must persist across `>= min_scans` distinct scans AND meet the
/// minimum creation-time age, with no restore/migration marker set. Pure — the
/// scan count is supplied by the durable quarantine store. **Never returns
/// `Destroy` on first sight** (scan_count starts at 1).
pub fn decide_quarantine(
    scan_count: u32,
    creation_time: Option<SystemTime>,
    now: SystemTime,
    marker_set: bool,
    cfg: &QuarantineConfig,
) -> QuarantineDecision {
    if marker_set {
        return QuarantineDecision::Hold(QuarantineHold::MarkerSet);
    }
    if scan_count < cfg.min_scans {
        return QuarantineDecision::Hold(QuarantineHold::InsufficientScans {
            have: scan_count,
            need: cfg.min_scans,
        });
    }
    let age = match creation_time {
        Some(ct) => now.duration_since(ct).unwrap_or(Duration::ZERO),
        None => return QuarantineDecision::Hold(QuarantineHold::UnknownAge),
    };
    if age < cfg.min_age {
        return QuarantineDecision::Hold(QuarantineHold::UnderAge {
            age,
            min: cfg.min_age,
        });
    }
    QuarantineDecision::Destroy
}

/// What the reconciler should do about a provider's health this pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthAction {
    /// Healthy: proceed with reap + quarantine-destroy.
    Proceed,
    /// Degraded: escalate to `recover()` and skip all destruction this pass, so
    /// a wedged control plane never causes live branches to be deleted (§4).
    RecoverThenSkipDestruction,
}

/// Map a provider's health to the reconciler's action. Pure.
pub fn decide_health_action(health: &ProviderHealth) -> HealthAction {
    match health {
        ProviderHealth::Ok => HealthAction::Proceed,
        // An absent substrate reaches this decision only when the ledger holds
        // active intents for it (`Reconciler::reconcile_provider` skips it
        // otherwise); then the absence matters exactly as a wedge does.
        ProviderHealth::Degraded(_) | ProviderHealth::Unavailable(_) => {
            HealthAction::RecoverThenSkipDestruction
        }
    }
}

/// Confirm a destroyed resource is gone: its `identity` is absent from the
/// post-destroy inventory. This is the evidence M1's `mark_terminated`
/// requires (confirm-before-terminal). Pure.
pub fn confirm_absent(identity: &str, post_inventory: &[DiscoveredResource]) -> bool {
    !post_inventory.iter().any(|r| r.identity == identity)
}

/// Map a provider kind to its ledger provider tag. ZFS and Btrfs share the
/// ledger's `Zfs` tag (the ledger enum documents it as "ZFS / Btrfs snapshots
/// and clones").
pub(crate) fn ledger_provider(kind: ResourceProviderKind) -> LedgerProvider {
    match kind {
        ResourceProviderKind::AgentHarborFsFskit => LedgerProvider::AgentHarborFsFskit,
        ResourceProviderKind::Zfs | ResourceProviderKind::Btrfs => LedgerProvider::Zfs,
        ResourceProviderKind::AgentHarborFsFuse => LedgerProvider::AgentHarborFsFuse,
        ResourceProviderKind::AgentHarborFsBranch => LedgerProvider::AgentHarborFsBranch,
        ResourceProviderKind::Devcontainer => LedgerProvider::Devcontainer,
    }
}

fn parse_rfc3339(ts: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc).into())
}

fn system_time_millis(t: SystemTime) -> u128 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// The result of reaping one intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapedIntent {
    /// The reaped intent's id.
    pub intent_id: String,
    /// Whether the resource was confirmed gone (only then is the intent
    /// advanced to `terminated`).
    pub confirmed_gone: bool,
}

/// An unknown resource held in quarantine this pass (not destroyed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldResource {
    /// The resource's substrate identity.
    pub identity: String,
    /// Why it is being held.
    pub reason: String,
}

/// An unknown resource destroyed this pass after passing quarantine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestroyedResource {
    /// The resource's substrate identity.
    pub identity: String,
    /// Whether it was confirmed gone by the post-destroy inventory.
    pub confirmed_gone: bool,
}

/// Per-provider reconcile outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderReport {
    /// Which provider this report is for.
    pub kind: ResourceProviderKind,
    /// The degraded reason, if the provider was degraded this pass (or was
    /// unavailable while holding active intents, which is handled the same
    /// way).
    pub degraded: Option<String>,
    /// Why the provider was skipped this pass: its control plane is not
    /// installed on this host and the ledger holds no active intent for it.
    /// Nothing else in the report is filled in when this is set.
    pub unavailable: Option<String>,
    /// The recover outcome, if `recover()` was invoked.
    pub recovered: Option<RecoverOutcome>,
    /// Intent ids adopted/renewed (resource present + owner alive).
    pub adopted_intents: Vec<String>,
    /// Intents reaped past the salvage window (or `desired=terminated`).
    pub reaped: Vec<ReapedIntent>,
    /// Unknown resources held in quarantine this pass.
    pub held: Vec<HeldResource>,
    /// Unknown resources destroyed this pass after passing quarantine.
    pub destroyed_unknown: Vec<DestroyedResource>,
    /// Identities an operator was alerted about before destruction.
    pub alerted: Vec<String>,
}

impl ProviderReport {
    fn new(kind: ResourceProviderKind) -> Self {
        Self {
            kind,
            degraded: None,
            unavailable: None,
            recovered: None,
            adopted_intents: Vec::new(),
            reaped: Vec::new(),
            held: Vec::new(),
            destroyed_unknown: Vec::new(),
            alerted: Vec::new(),
        }
    }
}

/// One reconcile pass's full report, across all providers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// One entry per provider reconciled.
    pub providers: Vec<ProviderReport>,
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// The reconcile/reaper engine. Drives the pure decision core against the real
/// providers and M1 ledger. Hold one and call [`reconcile_once`](Self::reconcile_once)
/// at startup and on a timer.
pub struct Reconciler {
    config: ReconcileConfig,
    scan_seq: AtomicU64,
    /// Unique per reconciler process/instance so a restart never reuses a
    /// quarantine scan id when tests or callers supply the same logical clock.
    scan_instance_id: String,
}

static NEXT_RECONCILER_SCAN_INSTANCE: AtomicU64 = AtomicU64::new(0);

impl Reconciler {
    /// Create a reconciler with the given config.
    pub fn new(config: ReconcileConfig) -> Self {
        Self {
            config,
            scan_seq: AtomicU64::new(0),
            scan_instance_id: format!(
                "{}-{}",
                system_time_millis(SystemTime::now()),
                NEXT_RECONCILER_SCAN_INSTANCE.fetch_add(1, Ordering::SeqCst)
            ),
        }
    }

    /// The active configuration.
    pub fn config(&self) -> &ReconcileConfig {
        &self.config
    }

    /// Run one reconcile pass over every provider, using `now` as the clock.
    /// The startup pass and each periodic pass are one call to this.
    pub async fn reconcile_once(
        &self,
        pool: &AnyPool,
        providers: &[Box<dyn ResourceProvider>],
        now: SystemTime,
    ) -> anyhow::Result<ReconcileReport> {
        // A distinct, monotonic per-pass token so the durable quarantine store
        // counts each pass once (and never double-counts within a pass).
        let seq = self.scan_seq.fetch_add(1, Ordering::SeqCst);
        let scan_id = format!(
            "scan-{}-{seq}-{}",
            self.scan_instance_id,
            system_time_millis(now)
        );

        let mut report = ReconcileReport::default();
        for provider in providers {
            let pr = self.reconcile_provider(pool, provider.as_ref(), now, &scan_id).await?;
            report.providers.push(pr);
        }
        Ok(report)
    }

    async fn reconcile_provider(
        &self,
        pool: &AnyPool,
        provider: &dyn ResourceProvider,
        now: SystemTime,
        scan_id: &str,
    ) -> anyhow::Result<ProviderReport> {
        let kind = provider.kind();
        let mut report = ProviderReport::new(kind);

        // --- 1. Health gate (degraded -> recover, skip destruction). ---------
        let health = provider.health().await;
        let store = ResourceIntentStore::new(pool);
        let ledger = ledger_provider(kind);

        // --- 1a. Absent substrate with nothing in the ledger: skip quietly. --
        // A substrate that is not installed on this host (no `zfs` on an ext4
        // machine) holds nothing of ours unless the ledger says so. Warning,
        // escalating to `recover()` and failing the inventory every pass would
        // only bury real warnings — and an inventory error fails the whole
        // pass, starving every provider after this one (issue
        // 2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled;
        // `specs/Task-Resource-Management.md` §5). With active intents the
        // absence is real trouble and falls through to the Degraded handling.
        if let ProviderHealth::Unavailable(reason) = &health {
            if store.list_active(ledger).await?.is_empty() {
                tracing::debug!(
                    provider = kind.as_tag(),
                    reason = %reason,
                    "provider's substrate is not installed and the ledger holds no intent for it; \
                     skipping it this pass"
                );
                report.unavailable = Some(reason.clone());
                return Ok(report);
            }
        }

        let allow_destruction = match decide_health_action(&health) {
            HealthAction::Proceed => true,
            HealthAction::RecoverThenSkipDestruction => {
                if let ProviderHealth::Degraded(reason) | ProviderHealth::Unavailable(reason) =
                    &health
                {
                    tracing::warn!(
                        provider = kind.as_tag(),
                        reason = %reason,
                        "provider degraded; escalating to recover() and skipping destruction this pass"
                    );
                    report.degraded = Some(reason.clone());
                }
                let outcome = provider.recover().await.map_err(|e| {
                    anyhow::anyhow!("provider {} recover() failed: {e}", kind.as_tag())
                })?;
                report.recovered = Some(outcome);
                false
            }
        };

        // --- 2. Inventory once (scoped to ah-owner=<deployment>). -------------
        let discovered = provider
            .inventory(&self.config.deployment_id)
            .await
            .map_err(|e| anyhow::anyhow!("provider {} inventory failed: {e}", kind.as_tag()))?;

        // --- 3. Load the provider's active intents from the ledger. -----------
        // Read AFTER the inventory (not reused from step 1a): an intent is
        // committed before its resource is created, so reading the ledger
        // second guarantees every resource the inventory saw that has an
        // intent finds it here.
        let raw = store.list_active(ledger).await?;
        let mut intents = Vec::with_capacity(raw.len());
        let mut owner_heartbeat_versions = Vec::with_capacity(raw.len());
        for r in &raw {
            let branch_last_seen = store.branch_last_seen(&r.branch_id).await?;
            let owner_last_seen = match branch_last_seen.as_deref() {
                Some(ts) => parse_rfc3339(ts).ok_or_else(|| {
                    anyhow::anyhow!(
                        "invalid owner heartbeat timestamp for branch {}",
                        r.branch_id
                    )
                })?,
                None => parse_rfc3339(&r.last_seen).ok_or_else(|| {
                    anyhow::anyhow!("invalid intent heartbeat timestamp for {}", r.id)
                })?,
            };
            owner_heartbeat_versions.push(branch_last_seen);
            intents.push(IntentView {
                intent_id: r.id.clone(),
                branch_id: r.branch_id.clone(),
                identity: r.resource_identity.clone(),
                planned_name: r.planned_name.clone(),
                token: r.idempotency_token.clone(),
                has_identity: r.has_identity(),
                owner_last_seen,
                desired_terminated: r.state == ResourceIntentState::Terminating,
            });
        }

        // --- 4. Match discovered resources to intents. ------------------------
        let plan = classify(&intents, &discovered);
        let mut matched_resources_for_intent: std::collections::HashMap<usize, Vec<usize>> =
            std::collections::HashMap::new();
        for (ii, ri) in &plan.matched {
            matched_resources_for_intent.entry(*ii).or_default().push(*ri);
        }

        // --- 4b. Owner-liveness refresh for self-owned resources (M16). -------
        // For a provider where inventory presence IS owner liveness (a logical
        // AgentHarborFS branch has no separate owning session — see
        // `ResourceProvider::renews_owner_on_match`), a *matched* resource proves
        // its owning branch is alive. Refresh that branch's `last_seen` and the
        // in-memory `owner_last_seen` BEFORE the reap decision below, so a
        // still-listed branch is never reaped past the salvage window. A branch
        // that has actually been deleted is not listed → not matched → not
        // refreshed → reaped as normal, so this never masks a real deletion.
        if provider.renews_owner_on_match() {
            for (ii, _ri) in &plan.matched {
                let branch_id = intents[*ii].branch_id.clone();
                store.ensure_branch(&branch_id).await?;
                intents[*ii].owner_last_seen = now;
                owner_heartbeat_versions[*ii] = store.branch_last_seen(&branch_id).await?;
            }
        }

        // --- 4c. Process-bound owner heartbeat -> substrate lease renewal. ---
        // Only a fresh durable owner row and a running intent authorize
        // renewal. Creating (crashed allocation) and terminating (teardown)
        // intents never renew. Any validation/RPC failure aborts this provider
        // pass before deletion, which is the fail-closed side of the race.
        if kind == ResourceProviderKind::Zfs {
            let heartbeat_timeout = zfs_owner_heartbeat_timeout();
            let new_expiry = now
                .checked_add(zfs_lease_renewal_ttl())
                .ok_or_else(|| anyhow::anyhow!("ZFS lease renewal deadline overflow"))?;
            for (ii, resources) in &matched_resources_for_intent {
                let intent = &intents[*ii];
                let lease_expires_at =
                    resources.iter().filter_map(|ri| discovered[*ri].lease_expires_at).max();
                if decide_zfs_intent_lease(
                    &raw[*ii].resource_kind,
                    raw[*ii].state,
                    intent.owner_last_seen,
                    lease_expires_at,
                    now,
                    self.config.salvage_window,
                    heartbeat_timeout,
                ) != ZfsOwnerLeaseDecision::Renew
                {
                    continue;
                }
                let closure: Vec<DiscoveredResource> =
                    resources.iter().map(|ri| discovered[*ri].clone()).collect();
                let Some(observed_heartbeat) = owner_heartbeat_versions[*ii].as_deref() else {
                    report.held.push(HeldResource {
                        identity: intent.planned_name.clone(),
                        reason: "owner heartbeat root missing before lease-renewal fence"
                            .to_string(),
                    });
                    continue;
                };
                let renewed = store
                    .renew_if_intent_active_fenced(
                        &intent.intent_id,
                        &intent.branch_id,
                        observed_heartbeat,
                        || async {
                            provider
                                .renew_lease(
                                    &closure,
                                    &intent.branch_id,
                                    &intent.token,
                                    &self.config.deployment_id,
                                    new_expiry,
                                )
                                .await
                                .map_err(|error| {
                                    ah_local_db::Error::generic(format!(
                                        "provider {} lease renewal for {} failed: {error}",
                                        kind.as_tag(),
                                        intent.intent_id
                                    ))
                                })
                        },
                    )
                    .await?;
                if renewed.is_none() {
                    report.held.push(HeldResource {
                        identity: intent.planned_name.clone(),
                        reason: "owner or intent changed before lease-renewal fence".to_string(),
                    });
                }
            }
        }

        // Reap decisions for every active intent.
        let reap_intents: Vec<usize> = intents
            .iter()
            .enumerate()
            .filter(|(ii, intent)| {
                if zfs_intent_is_retained_snapshot(&raw[*ii].resource_kind) {
                    return false;
                }
                match decide_reap(intent, now, self.config.salvage_window) {
                    // A durable termination request is authoritative even when a
                    // matched substrate lease remains live. The request, rather
                    // than lease expiry, is the basis for this teardown.
                    ReapDecision::Reap(ReapReason::DesiredTerminated) => true,
                    ReapDecision::Reap(ReapReason::OwnerGonePastSalvage { .. }) => {
                        if zfs_intent_is_persistent(&raw[*ii].resource_kind) {
                            return false;
                        }
                        // A complete live ZFS lease prevents a stale-owner reap;
                        // partial records do not become liveness proof.
                        !matched_resources_for_intent.get(ii).is_some_and(|resources| {
                            resources.iter().any(|ri| {
                                let resource = &discovered[*ri];
                                resource_has_complete_lease_identity(resource)
                                    && resource_lease_is_live(resource, now)
                            })
                        })
                    }
                    ReapDecision::Keep => false,
                }
            })
            .map(|(i, _)| i)
            .collect();
        let reap_set: HashSet<usize> = reap_intents.iter().copied().collect();

        // --- 5. Adopt matched intents that are NOT being reaped. --------------
        // Resource present + owner alive: renew last_seen; ensure running (R2
        // write-back if the identity had not been recorded).
        for (ii, resources) in &matched_resources_for_intent {
            if reap_set.contains(ii) {
                continue;
            }
            let intent = &intents[*ii];
            if intent.has_identity {
                store.renew_last_seen(&intent.intent_id).await?;
            } else {
                let planned_resource = resources
                    .iter()
                    .copied()
                    .find(|ri| discovered[*ri].identity == intent.planned_name);
                // A private ZFS snapshot is only the first member of an
                // uncertain allocation. Binding it as R2 identity would make
                // the idempotent replay's planned clone look like a conflict.
                // Keep the intent creating until the clone appears; the
                // snapshot remains matched/discoverable and is reclaimable if
                // the owner never retries.
                if kind == ResourceProviderKind::Zfs && planned_resource.is_none() {
                    report.held.push(HeldResource {
                        identity: intent.planned_name.clone(),
                        reason: "ZFS allocation closure is incomplete; awaiting idempotent replay"
                            .to_string(),
                    });
                    continue;
                }
                let ri = planned_resource
                    .or_else(|| {
                        resources.iter().copied().min_by_key(|ri| discovered[*ri].teardown_rank)
                    })
                    .expect("matched intent has at least one resource");
                let res = &discovered[ri];
                store.record_identity(&intent.intent_id, &res.identity).await?;
            }
            report.adopted_intents.push(intent.intent_id.clone());
        }

        if !allow_destruction {
            // Degraded: recover() already ran; do not destroy anything.
            return Ok(report);
        }

        // --- 6a. Reap intents whose owner is gone past the salvage window. ----
        // Destroy first; confirm-before-terminal happens in step 7.
        let mut pending_reap: Vec<(String, Vec<String>, ReestablishTarget)> = Vec::new();
        for ii in &reap_intents {
            let intent = &intents[*ii];
            if raw[*ii].state == ResourceIntentState::Terminating {
                store.mark_terminating(&intent.intent_id).await?;
            } else {
                let Some(observed_heartbeat) = owner_heartbeat_versions[*ii].as_deref() else {
                    report.held.push(HeldResource {
                        identity: intent
                            .identity
                            .clone()
                            .unwrap_or_else(|| intent.planned_name.clone()),
                        reason: "owner heartbeat root missing during teardown fence".to_string(),
                    });
                    continue;
                };
                if store
                    .mark_terminating_if_owner_unchanged(
                        &intent.intent_id,
                        &intent.branch_id,
                        observed_heartbeat,
                    )
                    .await?
                    .is_none()
                {
                    report.held.push(HeldResource {
                        identity: intent
                            .identity
                            .clone()
                            .unwrap_or_else(|| intent.planned_name.clone()),
                        reason: "owner heartbeat changed before teardown authorization".to_string(),
                    });
                    continue;
                }
            }
            let target = ReestablishTarget {
                branch_id: intent.branch_id.clone(),
                deployment_id: self.config.deployment_id.clone(),
                identity: intent.identity.clone(),
                planned_name: intent.planned_name.clone(),
                resource_kind: raw[*ii].resource_kind.clone(),
            };
            let identities = if let Some(resources) = matched_resources_for_intent.get(ii) {
                let closure: Vec<DiscoveredResource> =
                    resources.iter().map(|ri| discovered[*ri].clone()).collect();
                provider.destroy_all(&closure).await.map_err(|e| {
                    anyhow::anyhow!(
                        "provider {} destroy closure for {} failed: {e}",
                        kind.as_tag(),
                        intent.intent_id
                    )
                })?;
                closure.into_iter().map(|res| res.identity).collect()
            } else {
                // The resource is already absent from inventory; nothing to
                // destroy — it will confirm gone directly.
                Vec::new()
            };
            pending_reap.push((intent.intent_id.clone(), identities, target));
        }

        // --- 6b. Quarantine unknown (AH-owned, intent-less) resources. --------
        let qstore = QuarantineStore::new(pool);
        let mut pending_destroy = Vec::new();
        for ri in &plan.unknown_resources {
            let res = &discovered[*ri];
            if kind == ResourceProviderKind::Zfs {
                if !resource_has_complete_lease_identity(res) {
                    report.held.push(HeldResource {
                        identity: res.identity.clone(),
                        reason: QuarantineHold::IncompleteLeaseMetadata.to_string(),
                    });
                    continue;
                }
                if resource_lease_is_live(res, now) {
                    report.held.push(HeldResource {
                        identity: res.identity.clone(),
                        reason: format!(
                            "active substrate lease {}",
                            res.lease_id.as_deref().unwrap_or("<missing>")
                        ),
                    });
                    continue;
                }
                report.held.push(HeldResource {
                    identity: res.identity.clone(),
                    reason: QuarantineHold::ExpiredLease.to_string(),
                });
                continue;
            }
            // Record/confirm this observation durably (>= min_scans tracking).
            let obs = ObservedUnknown {
                orchestrator: kind.as_tag().to_string(),
                vm_id: res.identity.clone(),
                owner: self.config.deployment_id.clone(),
                lease_id: None,
                cloud_resource_uri: res.owning_branch_id.clone(),
                session_group_id: None,
            };
            let rec = qstore
                .record_seen(&obs, scan_id)
                .await
                .map_err(|e| anyhow::anyhow!("quarantine record_seen failed: {e}"))?;
            let marker = self.config.restore_in_progress
                || self.config.migration_markers.contains(&res.identity);
            match decide_quarantine(
                rec.scan_count as u32,
                res.creation_time,
                now,
                marker,
                &self.config.quarantine,
            ) {
                QuarantineDecision::Hold(reason) => {
                    report.held.push(HeldResource {
                        identity: res.identity.clone(),
                        reason: reason.to_string(),
                    });
                }
                QuarantineDecision::Destroy => {
                    // Alert an operator BEFORE deleting (§4).
                    qstore
                        .mark_alerted(kind.as_tag(), &res.identity)
                        .await
                        .map_err(|e| anyhow::anyhow!("quarantine mark_alerted failed: {e}"))?;
                    tracing::warn!(
                        provider = kind.as_tag(),
                        identity = %res.identity,
                        "destroying quarantined unknown resource after scan/age threshold"
                    );
                    report.alerted.push(res.identity.clone());
                    provider.destroy(res).await.map_err(|e| {
                        anyhow::anyhow!(
                            "provider {} destroy {} failed: {e}",
                            kind.as_tag(),
                            res.identity
                        )
                    })?;
                    pending_destroy.push(res.identity.clone());
                }
            }
        }

        // --- 7. Confirm-before-terminal: one re-inventory confirms gone. ------
        if !pending_reap.is_empty() || !pending_destroy.is_empty() {
            let post = provider.inventory(&self.config.deployment_id).await.map_err(|e| {
                anyhow::anyhow!("provider {} confirm-inventory failed: {e}", kind.as_tag())
            })?;
            for (intent_id, identities, target) in pending_reap {
                let absent_from_inventory = identities.iter().all(|id| confirm_absent(id, &post));
                let durable_data_present =
                    provider.durable_data_present(&target).await.map_err(|e| {
                        anyhow::anyhow!(
                            "provider {} exact confirmation for {} failed: {e}",
                            kind.as_tag(),
                            intent_id
                        )
                    })?;
                let gone = absent_from_inventory && !durable_data_present;
                if gone {
                    // Compose with M1: terminal state only after confirmation.
                    store.mark_terminated(&intent_id, true).await?;
                } else {
                    tracing::warn!(
                        intent = %intent_id,
                        "resource not confirmed gone after destroy; leaving intent terminating"
                    );
                }
                report.reaped.push(ReapedIntent {
                    intent_id,
                    confirmed_gone: gone,
                });
            }
            for identity in pending_destroy {
                let gone = confirm_absent(&identity, &post);
                if gone {
                    qstore
                        .mark_deleted(kind.as_tag(), &identity)
                        .await
                        .map_err(|e| anyhow::anyhow!("quarantine mark_deleted failed: {e}"))?;
                }
                report.destroyed_unknown.push(DestroyedResource {
                    identity,
                    confirmed_gone: gone,
                });
            }
        }

        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_provider::{DestroyOutcome, OwnerTags, ResourceHandle, ResourcePlan};
    use ah_fs_snapshots_traits::Result as ProviderResult;
    use ah_local_db::Database;
    use ah_local_db::resource_intents::{
        ResourceIntentPlan, ResourceIntentStore, ResourceProvider as LedgerProvider,
    };
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    // ------------------------------------------------------------------
    // Pure-decision unit tests
    // ------------------------------------------------------------------

    fn res(identity: &str, branch: Option<&str>, ct: Option<SystemTime>) -> DiscoveredResource {
        DiscoveredResource {
            kind: ResourceProviderKind::AgentHarborFsFskit,
            resource_kind: "attachment".to_string(),
            identity: identity.to_string(),
            owning_branch_id: branch.map(str::to_string),
            deployment_id: None,
            lease_id: None,
            lease_expires_at: None,
            creation_time: ct,
            teardown_rank: 1,
        }
    }

    fn intent(id: &str, branch: &str, identity: Option<&str>, planned: &str) -> IntentView {
        IntentView {
            intent_id: id.to_string(),
            branch_id: branch.to_string(),
            identity: identity.map(str::to_string),
            planned_name: planned.to_string(),
            token: format!("tok-{id}"),
            has_identity: identity.is_some(),
            owner_last_seen: SystemTime::now(),
            desired_terminated: false,
        }
    }

    #[test]
    fn matches_by_identity_planned_name_and_branch() {
        let i = intent("i1", "b1", Some("disk-1"), "plan-1");
        assert!(intent_matches_resource(&i, &res("disk-1", None, None)));
        // planned-name match (before R2 write-back)
        let i2 = intent("i2", "b2", None, "plan-2");
        assert!(intent_matches_resource(&i2, &res("plan-2", None, None)));
        // R3 owning-branch match
        let i3 = intent("i3", "b3", None, "plan-3");
        assert!(intent_matches_resource(
            &i3,
            &res("disk-x", Some("b3"), None)
        ));
        // no match
        assert!(!intent_matches_resource(
            &i3,
            &res("disk-y", Some("other"), None)
        ));
    }

    #[test]
    fn classify_separates_matched_unknown_and_unmatched() {
        let intents = vec![
            intent("i1", "b1", Some("disk-1"), "plan-1"),
            intent("i2", "b2", None, "plan-2"), // no matching resource
        ];
        let discovered = vec![
            res("disk-1", Some("b1"), None), // matches i1
            res("disk-orphan", None, None),  // unknown
        ];
        let plan = classify(&intents, &discovered);
        assert_eq!(plan.matched, vec![(0, 0)]);
        assert_eq!(plan.unmatched_intents, vec![1]);
        assert_eq!(plan.unknown_resources, vec![1]);
    }

    #[test]
    fn zfs_recorded_identity_collision_requires_exact_branch_and_lease() {
        let log = write_zfs_recovery_test_log(
            "recorded-identity-closure-matching",
            "recorded ZFS identity collisions require the exact durable branch and lease\n",
        );
        let intent = intent(
            "current",
            "intent-branch",
            Some("pool/current-clone"),
            "planned",
        );
        assert_zfs_collision_match_matrix(&intent, "pool/current-clone", &log);
    }

    #[test]
    fn zfs_planned_name_collision_requires_exact_branch_and_lease() {
        let log = write_zfs_recovery_test_log(
            "planned-name-closure-matching",
            "planned ZFS name collisions require the exact durable branch and lease\n",
        );
        let intent = intent("current", "intent-branch", None, "pool/planned-clone");
        assert_zfs_collision_match_matrix(&intent, "pool/planned-clone", &log);
    }

    #[test]
    fn zfs_branch_fallback_requires_exact_branch_and_lease() {
        let log = write_zfs_recovery_test_log(
            "branch-fallback-closure-matching",
            "ZFS branch fallback requires the exact durable branch and lease\n",
        );
        let intent = intent(
            "current",
            "intent-branch",
            Some("pool/recorded-resource"),
            "pool/planned-resource",
        );

        // This identity matches neither the R2 identity nor the R1 planned
        // name, so the matrix can succeed only through the R3 branch fallback.
        assert_zfs_collision_match_matrix(&intent, "pool/unrelated-resource", &log);
    }

    #[test]
    fn reap_fires_on_desired_terminated_and_salvage_expiry() {
        let now = SystemTime::now();
        let salvage = Duration::from_secs(3600);

        // Fresh owner within the window -> keep.
        let mut fresh = intent("i", "b", Some("d"), "p");
        fresh.owner_last_seen = now;
        assert_eq!(decide_reap(&fresh, now, salvage), ReapDecision::Keep);

        // Owner unseen past the window -> reap.
        let mut stale = fresh.clone();
        stale.owner_last_seen = now - Duration::from_secs(7200);
        assert!(matches!(
            decide_reap(&stale, now, salvage),
            ReapDecision::Reap(ReapReason::OwnerGonePastSalvage { .. })
        ));

        // Deletion already requested -> reap regardless of owner freshness.
        let mut terminating = fresh.clone();
        terminating.desired_terminated = true;
        assert_eq!(
            decide_reap(&terminating, now, salvage),
            ReapDecision::Reap(ReapReason::DesiredTerminated)
        );
    }

    #[test]
    fn quarantine_never_destroys_on_first_sight_and_honours_age_and_markers() {
        let now = SystemTime::now();
        let cfg = QuarantineConfig {
            min_scans: 2,
            min_age: Duration::from_secs(3600),
        };
        let old = Some(now - Duration::from_secs(7200));
        let young = Some(now - Duration::from_secs(60));

        // First sight (scan 1): never destroy.
        assert!(matches!(
            decide_quarantine(1, old, now, false, &cfg),
            QuarantineDecision::Hold(QuarantineHold::InsufficientScans { have: 1, need: 2 })
        ));
        // Enough scans + old enough: destroy.
        assert_eq!(
            decide_quarantine(2, old, now, false, &cfg),
            QuarantineDecision::Destroy
        );
        // Enough scans but too young: hold.
        assert!(matches!(
            decide_quarantine(2, young, now, false, &cfg),
            QuarantineDecision::Hold(QuarantineHold::UnderAge { .. })
        ));
        // Unknown age: hold.
        assert!(matches!(
            decide_quarantine(5, None, now, false, &cfg),
            QuarantineDecision::Hold(QuarantineHold::UnknownAge)
        ));
        // Marker set: hold even when otherwise eligible.
        assert!(matches!(
            decide_quarantine(9, old, now, true, &cfg),
            QuarantineDecision::Hold(QuarantineHold::MarkerSet)
        ));
    }

    #[test]
    fn health_action_and_confirm_absent() {
        assert_eq!(
            decide_health_action(&ProviderHealth::Ok),
            HealthAction::Proceed
        );
        assert_eq!(
            decide_health_action(&ProviderHealth::Degraded("x".into())),
            HealthAction::RecoverThenSkipDestruction
        );
        assert_eq!(
            decide_health_action(&ProviderHealth::Unavailable("x".into())),
            HealthAction::RecoverThenSkipDestruction
        );
        let post = vec![res("still-here", None, None)];
        assert!(confirm_absent("gone", &post));
        assert!(!confirm_absent("still-here", &post));
    }

    // ------------------------------------------------------------------
    // Fake provider + engine (reconciler) tests
    // ------------------------------------------------------------------

    /// Shared, cloneable observation handle for a [`FakeProvider`]: the boxed
    /// trait object and the test both hold a clone, so the test can read the
    /// recorded calls without downcasting.
    #[derive(Clone)]
    struct FakeHandle {
        inventory: Arc<Mutex<Vec<DiscoveredResource>>>,
        destroy_calls: Arc<Mutex<Vec<String>>>,
        recover_calls: Arc<AtomicUsize>,
        renew_calls: Arc<AtomicUsize>,
    }

    impl FakeHandle {
        fn new(inv: Vec<DiscoveredResource>) -> Self {
            Self {
                inventory: Arc::new(Mutex::new(inv)),
                destroy_calls: Arc::new(Mutex::new(Vec::new())),
                recover_calls: Arc::new(AtomicUsize::new(0)),
                renew_calls: Arc::new(AtomicUsize::new(0)),
            }
        }
        fn destroyed(&self) -> Vec<String> {
            self.destroy_calls.lock().unwrap().clone()
        }
        fn recover_count(&self) -> usize {
            self.recover_calls.load(Ordering::SeqCst)
        }
        fn renew_count(&self) -> usize {
            self.renew_calls.load(Ordering::SeqCst)
        }
    }

    /// A fake [`ResourceProvider`] whose inventory is an in-memory list,
    /// `destroy` records the call and removes the resource (so a confirming
    /// re-inventory sees it gone), and `recover`/`health` are configurable.
    struct FakeProvider {
        kind: ResourceProviderKind,
        health: ProviderHealth,
        handle: FakeHandle,
        durable_data_present: bool,
    }

    impl FakeProvider {
        fn new(kind: ResourceProviderKind, handle: FakeHandle) -> Self {
            Self {
                kind,
                health: ProviderHealth::Ok,
                handle,
                durable_data_present: false,
            }
        }
        fn degraded(mut self, reason: &str) -> Self {
            self.health = ProviderHealth::Degraded(reason.to_string());
            self
        }
        fn unavailable(mut self, reason: &str) -> Self {
            self.health = ProviderHealth::Unavailable(reason.to_string());
            self
        }
        fn with_durable_data_present(mut self) -> Self {
            self.durable_data_present = true;
            self
        }
    }

    #[async_trait::async_trait]
    impl ResourceProvider for FakeProvider {
        fn kind(&self) -> ResourceProviderKind {
            self.kind
        }
        fn plan(&self, branch_id: &str) -> ResourcePlan {
            ResourcePlan {
                branch_id: branch_id.to_string(),
                kind: self.kind,
                resource_kind: "attachment".to_string(),
                planned_name: format!("fake-{branch_id}"),
                idempotency_token: format!("fake:{branch_id}"),
            }
        }
        async fn create(
            &self,
            plan: &ResourcePlan,
            owner: &OwnerTags,
        ) -> ProviderResult<ResourceHandle> {
            Ok(ResourceHandle {
                kind: self.kind,
                resource_kind: "attachment".to_string(),
                identity: plan.planned_name.clone(),
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            })
        }
        async fn inventory(&self, _deployment_id: &str) -> ProviderResult<Vec<DiscoveredResource>> {
            Ok(self.handle.inventory.lock().unwrap().clone())
        }
        async fn destroy(&self, target: &DiscoveredResource) -> ProviderResult<DestroyOutcome> {
            self.handle.destroy_calls.lock().unwrap().push(target.identity.clone());
            let mut inv = self.handle.inventory.lock().unwrap();
            let before = inv.len();
            inv.retain(|r| r.identity != target.identity);
            Ok(if inv.len() < before {
                DestroyOutcome::Destroyed
            } else {
                DestroyOutcome::AlreadyGone
            })
        }
        async fn health(&self) -> ProviderHealth {
            self.health.clone()
        }
        async fn recover(&self) -> ProviderResult<RecoverOutcome> {
            self.handle.recover_calls.fetch_add(1, Ordering::SeqCst);
            Ok(RecoverOutcome::Recovered("fake reset".to_string()))
        }
        async fn durable_data_present(&self, _target: &ReestablishTarget) -> ProviderResult<bool> {
            Ok(self.durable_data_present)
        }
        async fn renew_lease(
            &self,
            resources: &[DiscoveredResource],
            _branch_id: &str,
            _token: &str,
            _deployment_id: &str,
            new_expiry: SystemTime,
        ) -> ProviderResult<()> {
            self.handle.renew_calls.fetch_add(1, Ordering::SeqCst);
            let identities: HashSet<_> =
                resources.iter().map(|resource| resource.identity.as_str()).collect();
            for resource in self.handle.inventory.lock().unwrap().iter_mut() {
                if identities.contains(resource.identity.as_str()) {
                    resource.lease_expires_at = Some(new_expiry);
                }
            }
            Ok(())
        }
    }

    /// Seed a branch + a `running` intent whose recorded identity is `identity`.
    async fn seed_running_intent(
        store: &ResourceIntentStore,
        branch: &str,
        token: &str,
        identity: &str,
    ) -> String {
        store.ensure_branch(branch).await.expect("ensure branch");
        let plan = ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: LedgerProvider::AgentHarborFsFskit,
            resource_kind: "attachment".to_string(),
            planned_name: format!("plan-{branch}"),
            idempotency_token: token.to_string(),
        };
        let identity = identity.to_string();
        let intent = store
            .provision(&plan, move |_i| {
                let identity = identity.clone();
                async move { Ok(identity) }
            })
            .await
            .expect("provision");
        intent.id
    }

    fn cfg() -> ReconcileConfig {
        ReconcileConfig::new("dep-test")
    }

    fn zfs_pair_resource(
        identity: &str,
        resource_kind: &str,
        teardown_rank: u8,
        lease_expires_at: Option<SystemTime>,
        lease_id: Option<&str>,
    ) -> DiscoveredResource {
        DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: resource_kind.to_string(),
            identity: identity.to_string(),
            owning_branch_id: Some("session-after-kill".to_string()),
            deployment_id: Some("dep-test".to_string()),
            lease_id: lease_id.map(str::to_string),
            lease_expires_at,
            creation_time: Some(SystemTime::now() - Duration::from_secs(7200)),
            teardown_rank,
        }
    }

    fn zfs_starting_point_resources(
        dataset: &str,
        snapshot: &str,
        branch: &str,
        token: &str,
        lease_expires_at: SystemTime,
    ) -> Vec<DiscoveredResource> {
        let mut snapshot_resource =
            zfs_pair_resource(snapshot, "snapshot", 0, Some(lease_expires_at), Some(token));
        snapshot_resource.owning_branch_id = Some(branch.to_string());
        let mut dataset_resource =
            zfs_pair_resource(dataset, "dataset", 1, Some(lease_expires_at), Some(token));
        dataset_resource.owning_branch_id = Some(branch.to_string());
        vec![dataset_resource, snapshot_resource]
    }

    fn assert_zfs_collision_match_matrix(
        intent: &IntentView,
        identity: &str,
        log: &std::path::Path,
    ) {
        let cases = [
            (
                Some("other-branch"),
                Some("tok-current"),
                false,
                "wrong branch",
            ),
            (
                Some("intent-branch"),
                Some("other-lease"),
                false,
                "wrong lease",
            ),
            (None, Some("tok-current"), false, "missing branch"),
            (Some("intent-branch"), None, false, "missing lease"),
            (
                Some("intent-branch"),
                Some("tok-current"),
                true,
                "exact closure",
            ),
        ];

        for (branch, lease, expected_match, label) in cases {
            let mut resource = zfs_pair_resource(
                identity,
                "clone",
                0,
                Some(SystemTime::now() + Duration::from_secs(3600)),
                lease,
            );
            resource.owning_branch_id = branch.map(str::to_string);

            assert_eq!(
                intent_matches_resource(intent, &resource),
                expected_match,
                "{label} matcher result; log={}",
                log.display()
            );
            let plan = classify(std::slice::from_ref(intent), &[resource]);
            if expected_match {
                assert_eq!(plan.matched, vec![(0, 0)], "{label}; log={}", log.display());
                assert!(
                    plan.unknown_resources.is_empty(),
                    "{label}; log={}",
                    log.display()
                );
            } else {
                assert!(
                    plan.matched.is_empty(),
                    "{label} must not be adopted or selected for intent teardown; log={}",
                    log.display()
                );
                assert_eq!(
                    plan.unknown_resources,
                    vec![0],
                    "{label} stays outside the intent closure; log={}",
                    log.display()
                );
            }
        }
    }

    fn write_zfs_recovery_test_log(name: &str, details: &str) -> std::path::PathBuf {
        static NEXT_ZFS_RECOVERY_TEST_LOG: AtomicUsize = AtomicUsize::new(0);
        let dir = std::path::Path::new("target/test-logs/ah-fs-snapshots-zfs-recovery");
        std::fs::create_dir_all(dir).expect("create ZFS recovery test log directory");
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("system time after Unix epoch")
            .as_nanos();
        let sequence = NEXT_ZFS_RECOVERY_TEST_LOG.fetch_add(1, Ordering::SeqCst);
        let path = dir.join(format!(
            "{name}-{}-{unique}-{sequence}.log",
            std::process::id()
        ));
        std::fs::write(&path, details).expect("write ZFS recovery test log");
        path
    }

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    #[tokio::test]
    async fn zfs_expired_unknown_pair_is_held_across_durable_scans() {
        let log = write_zfs_recovery_test_log(
            "expired-unknown-held",
            "an expired complete ZFS lease without a durable owner intent is held indefinitely\n",
        );
        let db = Database::open_in_memory().await.expect("open durable quarantine DB");
        let now = SystemTime::now();
        let clone = "rpool/AH_test_zfs/test_dataset-ah_clone_session-after-kill";
        let snapshot = "rpool/AH_test_zfs/test_dataset@ah_snapshot_session-after-kill";
        let handle = FakeHandle::new(vec![
            zfs_pair_resource(
                clone,
                "clone",
                0,
                Some(now - Duration::from_secs(1)),
                Some("lease-after-kill"),
            ),
            zfs_pair_resource(
                snapshot,
                "snapshot",
                1,
                Some(now - Duration::from_secs(1)),
                Some("lease-after-kill"),
            ),
        ]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        // New reconciler instances model restarts. Repeated durable scans must
        // never convert substrate lease expiry into deletion authority.
        for pass in 0..12 {
            let report = Reconciler::new(cfg())
                .reconcile_once(db.pool(), &providers, now)
                .await
                .unwrap_or_else(|error| panic!("durable recovery scan {pass} failed: {error}"));
            assert_eq!(
                report.providers[0].held.len(),
                2,
                "expired clone and snapshot remain held; log={}",
                log.display()
            );
        }
        assert!(
            handle.destroyed().is_empty(),
            "expired complete unknown ZFS closure must never be destroy_all'd; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_recovery_protects_active_and_partial_leases() {
        let log = write_zfs_recovery_test_log(
            "active-and-partial-protection",
            "active and incomplete ZFS lease records must survive every recovery scan\n",
        );
        let db = Database::open_in_memory().await.expect("open durable quarantine DB");
        let now = SystemTime::now();
        let handle = FakeHandle::new(vec![
            zfs_pair_resource(
                "rpool/AH_test_zfs/test_dataset-ah_clone_live",
                "clone",
                0,
                Some(now + Duration::from_secs(3600)),
                Some("lease-live"),
            ),
            zfs_pair_resource(
                "rpool/AH_test_zfs/test_dataset@ah_snapshot_partial",
                "snapshot",
                1,
                None,
                None,
            ),
        ]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        for pass in 0..3 {
            let report = Reconciler::new(cfg())
                .reconcile_once(db.pool(), &providers, now)
                .await
                .unwrap_or_else(|error| panic!("recovery pass {pass} failed: {error}"));
            assert_eq!(
                report.providers[0].held.len(),
                2,
                "both records held; log={}",
                log.display()
            );
        }
        assert!(
            handle.destroyed().is_empty(),
            "active/partial resources must not be destroyed; log={}",
            log.display()
        );
    }

    async fn seed_running_zfs_intent(
        store: &ResourceIntentStore,
        branch: &str,
        token: &str,
        planned_name: &str,
    ) -> String {
        seed_running_zfs_intent_kind(store, branch, token, planned_name, "clone").await
    }

    async fn seed_running_zfs_intent_kind(
        store: &ResourceIntentStore,
        branch: &str,
        token: &str,
        planned_name: &str,
        resource_kind: &str,
    ) -> String {
        store.ensure_branch(branch).await.expect("ensure branch");
        let plan = ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: resource_kind.to_string(),
            planned_name: planned_name.to_string(),
            idempotency_token: token.to_string(),
        };
        let identity = planned_name.to_string();
        store
            .provision(&plan, move |_intent| {
                let identity = identity.clone();
                async move { Ok(identity) }
            })
            .await
            .expect("provision ZFS intent")
            .id
    }

    async fn seed_creating_zfs_intent_kind(
        store: &ResourceIntentStore,
        branch: &str,
        token: &str,
        planned_name: &str,
        resource_kind: &str,
    ) -> String {
        store.ensure_branch(branch).await.expect("ensure branch");
        store
            .commit_intent(&ResourceIntentPlan {
                branch_id: branch.to_string(),
                provider: LedgerProvider::Zfs,
                resource_kind: resource_kind.to_string(),
                planned_name: planned_name.to_string(),
                idempotency_token: token.to_string(),
            })
            .await
            .expect("commit creating ZFS intent")
            .id
    }

    #[tokio::test]
    async fn persistent_zfs_branch_survives_owner_and_lease_expiry_until_explicit_termination() {
        let log = write_zfs_recovery_test_log(
            "persistent-branch-requires-explicit-termination",
            "persistent ZFS branch data survives process and lease expiry until branch removal\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let branch = "persistent-user-branch";
        let token = "lease-persistent-user-branch";
        let clone = "rpool/work-ah_branch_persistent-user-branch";
        let snapshot = "rpool/work@ah_snapshot_persistent-user-branch";
        let intent_id = seed_running_zfs_intent_kind(
            &store,
            branch,
            token,
            clone,
            "persistent-workspace-closure",
        )
        .await;
        let now = SystemTime::now();
        let stale =
            chrono::DateTime::<chrono::Utc>::from(now - Duration::from_secs(172_800)).to_rfc3339();
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind(&stale)
            .bind(branch)
            .execute(db.pool())
            .await
            .expect("backdate persistent branch activity");

        let expired = Some(now - Duration::from_secs(60));
        let mut clone_resource = zfs_pair_resource(clone, "clone", 0, expired, Some(token));
        clone_resource.owning_branch_id = Some(branch.to_string());
        let mut snapshot_resource =
            zfs_pair_resource(snapshot, "snapshot", 1, expired, Some(token));
        snapshot_resource.owning_branch_id = Some(branch.to_string());
        let handle = FakeHandle::new(vec![clone_resource, snapshot_resource]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];
        let mut config = cfg();
        config.salvage_window = Duration::from_secs(60);

        Reconciler::new(config.clone())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("reconcile persistent branch past every owner deadline");
        assert_eq!(
            handle.renew_count(),
            1,
            "durable branch renews; log={}",
            log.display()
        );
        assert!(
            handle.destroyed().is_empty(),
            "owner/lease expiry cannot delete durable branch data; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Running,
            "log={}",
            log.display()
        );

        store
            .mark_terminating(&intent_id)
            .await
            .expect("request explicit branch removal");
        Reconciler::new(config)
            .reconcile_once(db.pool(), &providers, now + Duration::from_secs(1))
            .await
            .expect("reconcile explicitly terminated persistent branch");
        assert_eq!(
            handle.destroyed(),
            vec![clone.to_string(), snapshot.to_string()],
            "explicit removal must destroy clone before origin; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminated,
            "confirmed absence is required for terminal state; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn published_zfs_starting_point_closure_requires_explicit_termination() {
        let log = write_zfs_recovery_test_log(
            "published-starting-point-requires-explicit-termination",
            "published starting-point closure survives stale ownership and deletes child before parent only after an explicit request\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let branch = "published-starting-point-branch";
        let token = "zfs-starting-point-published";
        let dataset = "rpool/work/ah_starting_point_published";
        let snapshot = "rpool/work/ah_starting_point_published@ready";
        let identity = ah_local_db::ZfsStartingPointClosureIdentity::new(dataset, snapshot)
            .expect("valid closure")
            .to_resource_identity()
            .expect("canonical closure identity");
        let intent_id = seed_running_zfs_intent_kind(
            &store,
            branch,
            token,
            &identity,
            ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND,
        )
        .await;
        let now = SystemTime::now();
        let stale =
            chrono::DateTime::<chrono::Utc>::from(now - Duration::from_secs(172_800)).to_rfc3339();
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind(&stale)
            .bind(branch)
            .execute(db.pool())
            .await
            .expect("backdate published starting-point owner");
        let handle = FakeHandle::new(zfs_starting_point_resources(
            dataset,
            snapshot,
            branch,
            token,
            now - Duration::from_secs(86_400),
        ));
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];
        let mut config = cfg();
        config.salvage_window = Duration::from_secs(60);

        Reconciler::new(config.clone())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("reconcile published closure past owner deadlines");
        assert_eq!(
            handle.renew_count(),
            1,
            "published closure lease must renew; log={}",
            log.display()
        );
        assert!(
            handle.destroyed().is_empty(),
            "generic stale-owner reaping must not delete published metadata resources; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Running,
            "log={}",
            log.display()
        );

        store.mark_terminating(&intent_id).await.expect("request explicit delete");
        Reconciler::new(config)
            .reconcile_once(db.pool(), &providers, now + Duration::from_secs(1))
            .await
            .expect("reconcile explicit published closure deletion");
        assert_eq!(
            handle.destroyed(),
            vec![snapshot.to_string(), dataset.to_string()],
            "exact closure teardown must be snapshot-before-dataset; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminated,
            "terminal state requires confirmed absence; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn stale_zfs_starting_point_candidate_is_reclaimed_without_publication() {
        let log = write_zfs_recovery_test_log(
            "stale-starting-point-candidate-reclaimed",
            "an incomplete candidate remains creating while live and is reclaimed exactly after its owner becomes stale\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let branch = "candidate-starting-point-branch";
        let token = "zfs-starting-point-candidate";
        let dataset = "rpool/work/ah_starting_point_candidate";
        let snapshot = "rpool/work/ah_starting_point_candidate@ready";
        let identity = ah_local_db::ZfsStartingPointClosureIdentity::new(dataset, snapshot)
            .expect("valid closure")
            .to_resource_identity()
            .expect("canonical closure identity");
        let intent_id = seed_creating_zfs_intent_kind(
            &store,
            branch,
            token,
            &identity,
            ah_local_db::ZFS_STARTING_POINT_CANDIDATE_KIND,
        )
        .await;
        let now = SystemTime::now();
        let handle = FakeHandle::new(zfs_starting_point_resources(
            dataset,
            snapshot,
            branch,
            token,
            now - Duration::from_secs(1),
        ));
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];
        let mut config = cfg();
        config.salvage_window = Duration::from_secs(60);

        let live_report = Reconciler::new(config.clone())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("hold live incomplete candidate");
        assert!(
            live_report.providers[0].adopted_intents.is_empty(),
            "an incomplete closure must not be promoted to running; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Creating,
            "candidate must remain unpublished; log={}",
            log.display()
        );
        assert!(
            handle.destroyed().is_empty(),
            "live candidate must remain intact; log={}",
            log.display()
        );

        let stale =
            chrono::DateTime::<chrono::Utc>::from(now - Duration::from_secs(172_800)).to_rfc3339();
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind(&stale)
            .bind(branch)
            .execute(db.pool())
            .await
            .expect("backdate candidate owner");
        Reconciler::new(config)
            .reconcile_once(db.pool(), &providers, now + Duration::from_secs(1))
            .await
            .expect("reclaim abandoned candidate");
        assert_eq!(
            handle.destroyed(),
            vec![snapshot.to_string(), dataset.to_string()],
            "candidate cleanup must be exact child-before-parent; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminated,
            "confirmed absence must finalize candidate authority; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn persistent_retained_zfs_snapshot_is_never_renewed_or_reaped() {
        let log = write_zfs_recovery_test_log(
            "persistent-retained-snapshot-is-hold-only",
            "retained snapshots remain outside both owner renewal and automatic teardown, including an accidental terminating state\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let branch = "retained-snapshot-owner";
        let token = "zfs-retained-snapshot-owner";
        let snapshot = "rpool/work@ah_snapshot_retained-snapshot-owner";
        let intent_id = seed_running_zfs_intent_kind(
            &store,
            branch,
            token,
            snapshot,
            "persistent-retained-snapshot",
        )
        .await;
        let now = SystemTime::now();
        let stale =
            chrono::DateTime::<chrono::Utc>::from(now - Duration::from_secs(172_800)).to_rfc3339();
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind(&stale)
            .bind(branch)
            .execute(db.pool())
            .await
            .expect("backdate retained-snapshot owner activity");
        let mut resource = zfs_pair_resource(
            snapshot,
            "snapshot",
            1,
            Some(now - Duration::from_secs(86_400)),
            Some(token),
        );
        resource.owning_branch_id = Some(branch.to_string());
        let handle = FakeHandle::new(vec![resource]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];
        let mut config = cfg();
        config.salvage_window = Duration::from_secs(60);

        Reconciler::new(config.clone())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("reconcile expired retained snapshot");
        assert_eq!(handle.renew_count(), 0, "log={}", log.display());
        assert!(handle.destroyed().is_empty(), "log={}", log.display());
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Running,
            "log={}",
            log.display()
        );

        store
            .mark_terminating(&intent_id)
            .await
            .expect("simulate accidental retained-snapshot transition");
        Reconciler::new(config)
            .reconcile_once(db.pool(), &providers, now + Duration::from_secs(1))
            .await
            .expect("reconcile terminating retained snapshot");
        std::fs::write(
            &log,
            format!(
                "renew_count={}\ndestroyed={:#?}\nintent={:#?}\n",
                handle.renew_count(),
                handle.destroyed(),
                store.get(&intent_id).await.expect("read final intent")
            ),
        )
        .expect("write retained reconciler log");
        assert_eq!(handle.renew_count(), 0, "log={}", log.display());
        assert!(
            handle.destroyed().is_empty(),
            "automatic reconciliation must never touch retained snapshots; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminating,
            "held retained intent must remain nonterminal; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_snapshot_only_crash_boundary_remains_replayable_until_clone_appears() {
        let log = write_zfs_recovery_test_log(
            "snapshot-only-crash-boundary-remains-replayable",
            "R2 must not bind a private snapshot when the planned clone has not appeared\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let branch = "snapshot-crash-owner";
        let token = "zfs-workspace:snapshot-crash-owner";
        let clone = "rpool/work-ah_branch_snapshot-crash-owner";
        let snapshot = "rpool/work@ah_snapshot_snapshot-crash-owner";
        store.ensure_branch(branch).await.expect("ensure branch");
        let intent = store
            .commit_intent(&ResourceIntentPlan {
                branch_id: branch.to_string(),
                provider: LedgerProvider::Zfs,
                resource_kind: "workspace-closure".to_string(),
                planned_name: clone.to_string(),
                idempotency_token: token.to_string(),
            })
            .await
            .expect("commit creating intent");
        let now = SystemTime::now();
        let expiry = Some(now + Duration::from_secs(3600));
        let mut snapshot_resource = zfs_pair_resource(snapshot, "snapshot", 1, expiry, Some(token));
        snapshot_resource.owning_branch_id = Some(branch.to_string());
        let handle = FakeHandle::new(vec![snapshot_resource.clone()]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        let first = Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("reconcile snapshot-only uncertain allocation");
        let after_snapshot = store.get(&intent.id).await.expect("read intent").expect("intent");
        assert_eq!(
            after_snapshot.state,
            ResourceIntentState::Creating,
            "snapshot-only allocation must remain replayable; log={}",
            log.display()
        );
        assert!(
            after_snapshot.resource_identity.is_none(),
            "private origin must not replace the planned clone identity; log={}",
            log.display()
        );
        assert_eq!(
            first.providers[0].held.len(),
            1,
            "incomplete closure must be reported as held; log={}",
            log.display()
        );

        let mut clone_resource = zfs_pair_resource(clone, "clone", 0, expiry, Some(token));
        clone_resource.owning_branch_id = Some(branch.to_string());
        handle.inventory.lock().unwrap().push(clone_resource);
        Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, now + Duration::from_secs(1))
            .await
            .expect("reconcile completed idempotent replay");
        let completed = store.get(&intent.id).await.expect("read intent").expect("intent");
        assert_eq!(
            completed.state,
            ResourceIntentState::Running,
            "log={}",
            log.display()
        );
        assert_eq!(
            completed.resource_identity.as_deref(),
            Some(clone),
            "R2 must converge on the stable planned clone; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_lease_renewal_preserves_live_owner_and_reclaims_stopped_owner() {
        let log = write_zfs_recovery_test_log(
            "fresh-owner-renews-after-nominal-expiry",
            "a fresh production owner renews the complete closure after its initial TTL\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let branch = "fresh-renew-owner";
        let token = "lease-fresh-renew";
        let clone = "rpool/AH_test_zfs/test_dataset-ah_branch_fresh-renew-owner";
        let snapshot = "rpool/AH_test_zfs/test_dataset@ah_snapshot_fresh-renew-owner";
        let intent_id = seed_running_zfs_intent(&store, branch, token, clone).await;
        let now = SystemTime::now();
        let expired = Some(now - Duration::from_secs(1));
        let mut clone_resource = zfs_pair_resource(clone, "clone", 0, expired, Some(token));
        clone_resource.owning_branch_id = Some(branch.to_string());
        let mut snapshot_resource =
            zfs_pair_resource(snapshot, "snapshot", 1, expired, Some(token));
        snapshot_resource.owning_branch_id = Some(branch.to_string());
        let handle = FakeHandle::new(vec![clone_resource, snapshot_resource]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("renew fresh owner");

        assert_eq!(
            handle.renew_count(),
            1,
            "fresh owner must renew once despite nominal expiry; log={}",
            log.display()
        );
        assert!(
            handle.destroyed().is_empty(),
            "renewed closure must not be destroyed; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Running,
            "renewed intent must remain running; log={}",
            log.display()
        );

        // Simulate the same owner still heartbeating after the first renewed
        // TTL. A healthy session is not bounded by any fixed lease duration.
        let second_pass = now + zfs_lease_renewal_ttl() + Duration::from_secs(1);
        let fresh_heartbeat =
            chrono::DateTime::<chrono::Utc>::from(second_pass - Duration::from_secs(1))
                .to_rfc3339();
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind(&fresh_heartbeat)
            .bind(branch)
            .execute(db.pool())
            .await
            .expect("advance simulated owner heartbeat");
        Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, second_pass)
            .await
            .expect("renew healthy owner beyond first renewed TTL");
        assert_eq!(
            handle.renew_count(),
            2,
            "healthy owner must continue renewing beyond every prior TTL; log={}",
            log.display()
        );
        assert!(handle.destroyed().is_empty(), "log={}", log.display());

        // Stop heartbeats and advance past both salvage and the last renewed
        // lease. Reconciliation must fence renewal, delete clone before origin,
        // confirm absence, and only then persist terminal state.
        let stopped_heartbeat = chrono::DateTime::<chrono::Utc>::from(second_pass).to_rfc3339();
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind(&stopped_heartbeat)
            .bind(branch)
            .execute(db.pool())
            .await
            .expect("freeze stopped owner heartbeat");
        let reclaim_at =
            second_pass + zfs_lease_renewal_ttl() + cfg().salvage_window + Duration::from_secs(1);
        Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, reclaim_at)
            .await
            .expect("reclaim stopped owner after bounded interval");
        assert_eq!(
            handle.renew_count(),
            2,
            "stopped owner must not receive another renewal; log={}",
            log.display()
        );
        assert_eq!(
            handle.destroyed(),
            vec![clone.to_string(), snapshot.to_string()],
            "stopped closure must be destroyed clone before private origin; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminated,
            "terminal state requires confirming post-delete inventory; log={}",
            log.display()
        );
        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .expect("open lease lifecycle log"),
            "renewals={} destroyed={:?} terminal=true",
            handle.renew_count(),
            handle.destroyed()
        )
        .expect("append lease lifecycle evidence");
    }

    #[tokio::test]
    async fn zfs_matched_stale_intent_reaps_full_closure_clone_before_snapshot() {
        let log = write_zfs_recovery_test_log(
            "matched-stale-closure-reap",
            "a matched stale ZFS intent may reap its owned clone and origin snapshot\n",
        );
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let clone = "rpool/AH_test_zfs/test_dataset-ah_clone_stale-session";
        let snapshot = "rpool/AH_test_zfs/test_dataset@ah_snapshot_stale-session";
        let intent_id =
            seed_running_zfs_intent(&store, "stale-session", "lease-stale", clone).await;
        let now = SystemTime::now();
        let mut snapshot_resource = zfs_pair_resource(
            snapshot,
            "snapshot",
            1,
            Some(now - Duration::from_secs(1)),
            Some("lease-stale"),
        );
        snapshot_resource.owning_branch_id = Some("stale-session".to_string());
        let mut clone_resource = zfs_pair_resource(
            clone,
            "clone",
            0,
            Some(now - Duration::from_secs(1)),
            Some("lease-stale"),
        );
        clone_resource.owning_branch_id = Some("stale-session".to_string());
        let handle = FakeHandle::new(vec![clone_resource, snapshot_resource]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        let far_future = now + Duration::from_secs(48 * 3600);
        Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, far_future)
            .await
            .expect("reap matched stale ZFS intent");

        assert_eq!(
            handle.destroyed(),
            vec![clone.to_string(), snapshot.to_string()],
            "matched closure is destroyed child before parent; log={}",
            log.display()
        );
        let intent = store
            .get(&intent_id)
            .await
            .expect("get ZFS intent")
            .expect("ZFS intent remains in ledger");
        assert_eq!(
            intent.state,
            ResourceIntentState::Terminated,
            "matched closure is terminal only after confirmation; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_matched_live_lease_defers_only_stale_owner_reaping() {
        let log = write_zfs_recovery_test_log(
            "matched-live-lease-defers-owner-reap",
            "a complete live ZFS lease defers stale-owner reaping without changing the intent\n",
        );
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let clone = "rpool/AH_test_zfs/test_dataset-ah_clone_live-owner";
        let snapshot = "rpool/AH_test_zfs/test_dataset@ah_snapshot_live-owner";
        let intent_id =
            seed_running_zfs_intent(&store, "live-owner", "lease-live-owner", clone).await;
        let now = SystemTime::now();
        let mut snapshot_resource = zfs_pair_resource(
            snapshot,
            "snapshot",
            1,
            Some(now + Duration::from_secs(72 * 3600)),
            Some("lease-live-owner"),
        );
        snapshot_resource.owning_branch_id = Some("live-owner".to_string());
        let handle = FakeHandle::new(vec![
            zfs_pair_resource(
                clone,
                "clone",
                0,
                Some(now + Duration::from_secs(72 * 3600)),
                Some("lease-live-owner"),
            ),
            snapshot_resource,
        ]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        let far_future = now + Duration::from_secs(48 * 3600);
        let report = Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, far_future)
            .await
            .expect("live lease defers stale-owner reap");

        assert!(
            handle.destroyed().is_empty(),
            "a live closure lease protects the stale owner; log={}",
            log.display()
        );
        assert!(
            report.providers[0].reaped.is_empty(),
            "the report must not claim a deferred intent was reaped; log={}",
            log.display()
        );
        let intent = store
            .get(&intent_id)
            .await
            .expect("get ZFS intent")
            .expect("ZFS intent remains in ledger");
        assert_eq!(
            intent.state,
            ResourceIntentState::Running,
            "the deferred intent stays running; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_desired_termination_reaps_a_matched_live_lease_closure() {
        let log = write_zfs_recovery_test_log(
            "desired-termination-live-lease",
            "a durable termination request authorizes matched live-lease closure teardown\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let clone = "rpool/AH_test_zfs/test_dataset-ah_clone_terminate-live";
        let snapshot = "rpool/AH_test_zfs/test_dataset@ah_snapshot_terminate-live";
        let intent_id =
            seed_running_zfs_intent(&store, "terminate-live", "lease-terminate-live", clone).await;
        store.mark_terminating(&intent_id).await.expect("request durable termination");
        let now = SystemTime::now();
        let mut snapshot_resource = zfs_pair_resource(
            snapshot,
            "snapshot",
            1,
            Some(now + Duration::from_secs(3600)),
            Some("lease-terminate-live"),
        );
        snapshot_resource.owning_branch_id = Some("terminate-live".to_string());
        let mut clone_resource = zfs_pair_resource(
            clone,
            "clone",
            0,
            Some(now + Duration::from_secs(3600)),
            Some("lease-terminate-live"),
        );
        clone_resource.owning_branch_id = Some("terminate-live".to_string());
        let handle = FakeHandle::new(vec![clone_resource, snapshot_resource]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::Zfs,
            handle.clone(),
        ))];

        let report = Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("reap explicitly terminated ZFS intent");

        assert_eq!(
            handle.destroyed(),
            vec![clone.to_string(), snapshot.to_string()],
            "explicit termination destroys the full closure child before parent; log={}",
            log.display()
        );
        assert_eq!(
            handle.renew_count(),
            0,
            "terminating intent must never race by renewing before delete; log={}",
            log.display()
        );
        assert_eq!(
            report.providers[0].reaped,
            vec![ReapedIntent {
                intent_id: intent_id.clone(),
                confirmed_gone: true,
            }],
            "the report records confirmed terminal teardown; log={}",
            log.display()
        );
        let intent = store
            .get(&intent_id)
            .await
            .expect("get ZFS intent")
            .expect("ZFS intent remains in ledger");
        assert_eq!(
            intent.state,
            ResourceIntentState::Terminated,
            "terminal state follows post-destroy confirmation; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_uninventoried_durable_resource_never_confirms_terminal() {
        let log = write_zfs_recovery_test_log(
            "uninventoried-durable-not-terminal",
            "strict inventory omission must not falsely discharge a durable ZFS intent\n",
        );
        let db = Database::open_in_memory().await.expect("open durable ZFS DB");
        let store = ResourceIntentStore::new(db.pool());
        let clone = "rpool/AH_test_zfs/test_dataset-ah_branch_uninventoried";
        let intent_id =
            seed_running_zfs_intent(&store, "uninventoried", "lease-uninventoried", clone).await;
        let handle = FakeHandle::new(Vec::new());
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(
            FakeProvider::new(ResourceProviderKind::Zfs, handle.clone())
                .with_durable_data_present(),
        )];

        let now = SystemTime::now() + Duration::from_secs(48 * 3600);
        let report = Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, now)
            .await
            .expect("fail-closed unmatched reconciliation");

        assert!(
            handle.destroyed().is_empty(),
            "a resource omitted from strict inventory cannot be destroyed without validated identity; log={}",
            log.display()
        );
        assert_eq!(
            report.providers[0].reaped,
            vec![ReapedIntent {
                intent_id: intent_id.clone(),
                confirmed_gone: false,
            }],
            "the durable probe must prevent false absence confirmation; log={}",
            log.display()
        );
        let intent = store
            .get(&intent_id)
            .await
            .expect("get ZFS intent")
            .expect("ZFS intent remains in ledger");
        assert_eq!(
            intent.state,
            ResourceIntentState::Terminating,
            "durable residue keeps the intent retryable and non-terminal; log={}",
            log.display()
        );
    }

    /// M3 verification: an FSKit attachment with no intent is inventoried and
    /// reclaimed on reconcile (after passing quarantine) WITHOUT touching a
    /// live, intent-backed branch's resource.
    #[tokio::test]
    async fn e2e_reaper_reclaims_orphaned_fskit_attachment() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());

        // A live, intent-backed resource (must be untouched).
        seed_running_intent(&store, "b-live", "tok-live", "disk-live").await;

        let now = SystemTime::now();
        let old = Some(now - Duration::from_secs(7200)); // past the age guard
        let handle = FakeHandle::new(vec![
            res("disk-live", Some("b-live"), old), // intent-backed
            res("disk-orphan", None, old),         // leaked, no intent
        ]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::AgentHarborFsFskit,
            handle.clone(),
        ))];
        let reconciler = Reconciler::new(cfg());

        // Scan 1: the orphan is seen for the FIRST time -> NOT destroyed.
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 1");
        assert!(
            handle.destroyed().is_empty(),
            "the orphan must not be destroyed on first sight"
        );

        // Scan 2: orphan now seen in 2 scans + old enough -> destroyed.
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 2");
        assert_eq!(
            handle.destroyed(),
            vec!["disk-orphan".to_string()],
            "only the orphan is destroyed; the intent-backed resource is untouched"
        );

        // The intent-backed resource survived; the live intent is still running.
        let live_intents = store.list_for_branch("b-live").await.expect("list");
        assert_eq!(live_intents.len(), 1);
        assert_eq!(live_intents[0].state, ResourceIntentState::Running);
    }

    /// M3 verification: an unknown AH-owned resource is NOT destroyed on first
    /// sight; only after `>= 2` scans AND the age guard. An under-age resource
    /// is protected even once it has enough scans.
    #[tokio::test]
    async fn e2e_reaper_quarantines_unknown_resource() {
        let db = Database::open_in_memory().await.expect("open db");
        let now = SystemTime::now();
        let old = Some(now - Duration::from_secs(7200)); // past age guard
        let young = Some(now - Duration::from_secs(60)); // under age guard

        let handle = FakeHandle::new(vec![
            res("disk-old", None, old),
            res("disk-young", None, young),
        ]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::AgentHarborFsFskit,
            handle.clone(),
        ))];
        let reconciler = Reconciler::new(cfg());

        // Scan 1: NOTHING is destroyed (first sight).
        let r1 = reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 1");
        assert!(handle.destroyed().is_empty(), "no destroy on first sight");
        assert_eq!(r1.providers[0].held.len(), 2);

        // Scan 2: the old orphan qualifies (2 scans + age); the young one does
        // not (under age).
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 2");
        assert_eq!(
            handle.destroyed(),
            vec!["disk-old".to_string()],
            "only the aged orphan is destroyed; the under-age one is protected"
        );

        // The young orphan is still present after any number of scans.
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 3");
        assert_eq!(
            handle.destroyed(),
            vec!["disk-old".to_string()],
            "the under-age orphan is never destroyed"
        );
    }

    /// M3 verification: a degraded provider triggers `recover()` and NOT
    /// destruction, even for a resource that would otherwise qualify.
    #[tokio::test]
    async fn test_reaper_escalates_to_recover_on_degraded_health() {
        let db = Database::open_in_memory().await.expect("open db");
        let now = SystemTime::now();
        let old = Some(now - Duration::from_secs(7200));

        let handle = FakeHandle::new(vec![res("disk-orphan", None, old)]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(
            FakeProvider::new(ResourceProviderKind::AgentHarborFsFskit, handle.clone())
                .degraded("fskitd descriptor exhaustion"),
        )];
        let reconciler = Reconciler::new(cfg());

        // Two full passes: even with enough scans, a degraded control plane
        // recovers instead of destroying.
        for _ in 0..2 {
            let r = reconciler.reconcile_once(db.pool(), &providers, now).await.expect("pass");
            assert!(r.providers[0].degraded.is_some());
            assert!(matches!(
                r.providers[0].recovered,
                Some(RecoverOutcome::Recovered(_))
            ));
        }

        assert!(
            handle.destroyed().is_empty(),
            "a degraded provider must never destroy resources"
        );
        assert!(
            handle.recover_count() >= 2,
            "recover() ran each degraded pass"
        );
    }

    /// Reap-past-salvage + confirm-before-terminal: an intent whose owner is
    /// gone past the salvage window has its resource destroyed and, only after a
    /// confirming re-inventory, is advanced to `terminated`.
    #[tokio::test]
    async fn test_reaper_reaps_intent_past_salvage_and_confirms_gone() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let intent_id = seed_running_intent(&store, "b-gone", "tok-gone", "disk-gone").await;

        let handle = FakeHandle::new(vec![res("disk-gone", Some("b-gone"), None)]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(FakeProvider::new(
            ResourceProviderKind::AgentHarborFsFskit,
            handle.clone(),
        ))];
        let reconciler = Reconciler::new(cfg());

        // Drive the clock far past the salvage window so the owner is "gone".
        let far_future = SystemTime::now() + Duration::from_secs(48 * 3600);
        reconciler
            .reconcile_once(db.pool(), &providers, far_future)
            .await
            .expect("reap pass");

        // The resource was destroyed and the intent confirmed terminated.
        assert_eq!(handle.destroyed(), vec!["disk-gone".to_string()]);
        let intent = store.get(&intent_id).await.expect("get").expect("intent present");
        assert_eq!(
            intent.state,
            ResourceIntentState::Terminated,
            "intent is terminated only after the resource is confirmed gone"
        );
    }

    // ------------------------------------------------------------------
    // Absent substrate: the real ZFS provider on a host without `zfs`
    // (issue 2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-...)
    // ------------------------------------------------------------------

    /// The `CommandRunner` of a host that has no `zfs` executable: every
    /// command fails exactly as `SystemCommandRunner` reports a spawn failure
    /// (`failed to spawn zfs: No such file or directory (os error 2)`), and
    /// the runner says the program is not available.
    ///
    /// A fake rather than the real runner because the test must not depend on
    /// whether the host running it has ZFS installed (CI hosts and developer
    /// workstations differ); what is under test is the real
    /// `ZfsResourceProvider` and the real reconciler above it. Every call is
    /// recorded so a test can prove no `zfs destroy` was attempted.
    struct ZfsNotInstalled {
        calls: Mutex<Vec<String>>,
    }

    impl ZfsNotInstalled {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
            })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl crate::resource_provider::CommandRunner for ZfsNotInstalled {
        fn run(&self, program: &str, args: &[&str]) -> crate::resource_provider::CommandResult {
            self.calls.lock().unwrap().push(format!("{program} {}", args.join(" ")));
            crate::resource_provider::CommandResult::failure(format!(
                "failed to spawn {program}: No such file or directory (os error 2)"
            ))
        }
        fn program_available(&self, _program: &str) -> bool {
            false
        }
    }

    /// A `tracing` writer that keeps everything written to it, so a test can
    /// assert on the log lines a pass emitted.
    #[derive(Clone, Default)]
    struct CapturedLog(Arc<Mutex<Vec<u8>>>);

    impl CapturedLog {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
        fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
            tracing_subscriber::fmt()
                .with_writer(self.clone())
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .finish()
        }
    }

    impl std::io::Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
        type Writer = Self;
        fn make_writer(&self) -> Self::Writer {
            self.clone()
        }
    }

    fn missing_zfs_providers(runner: Arc<ZfsNotInstalled>) -> [Box<dyn ResourceProvider>; 1] {
        [Box::new(
            crate::resource_provider::ZfsResourceProvider::recovery_with_runner(runner),
        )]
    }

    /// On a host without ZFS and with no ZFS intent in the ledger, the
    /// reconciler leaves the ZFS provider alone: no WARN, no `recover()`, no
    /// inventory. Before the fix every pass warned "provider degraded" and then
    /// failed the whole pass on the inventory's `zfs list`, which also starved
    /// every provider registered after ZFS.
    #[tokio::test]
    async fn zfs_not_installed_and_no_intents_is_skipped_quietly() {
        use tracing::instrument::WithSubscriber as _;
        let log = write_zfs_recovery_test_log(
            "zfs-not-installed-no-intents",
            "the reconciler skips an absent ZFS substrate that holds no intents\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open db");
        let runner = ZfsNotInstalled::new();
        let providers = missing_zfs_providers(runner.clone());
        let captured = CapturedLog::default();

        let result = Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, SystemTime::now())
            .with_subscriber(captured.subscriber())
            .await;
        let text = captured.text();
        std::fs::write(
            &log,
            format!(
                "result: {result:?}\nzfs calls: {:?}\n--- log ---\n{text}",
                runner.calls()
            ),
        )
        .expect("write test log");

        let report = result.expect("a pass over an absent, intent-less substrate succeeds");
        assert!(
            !text.contains("WARN"),
            "no warning for an absent substrate with no intents; log={}",
            log.display()
        );
        let zfs = &report.providers[0];
        assert_eq!(zfs.kind, ResourceProviderKind::Zfs);
        assert_eq!(
            (zfs.degraded.as_deref(), zfs.recovered.as_ref()),
            (None, None),
            "an absent substrate is not degraded and is not recovered; log={}",
            log.display()
        );
        assert!(
            zfs.unavailable.is_some(),
            "the report says why the provider was skipped; log={}",
            log.display()
        );
        assert!(
            runner.calls().is_empty(),
            "nothing is run against a `zfs` that is not installed; log={}",
            log.display()
        );
    }

    /// The counterpart: with an active ZFS intent in the ledger, an absent
    /// `zfs` is a real problem — the ledger says something lives there — so it
    /// is handled exactly as `Degraded`: a WARN, the `recover()` escalation,
    /// and no destruction.
    #[tokio::test]
    async fn zfs_not_installed_with_an_active_intent_is_handled_as_degraded() {
        use tracing::instrument::WithSubscriber as _;
        let log = write_zfs_recovery_test_log(
            "zfs-not-installed-active-intent",
            "an absent ZFS substrate that holds intents warns and never destroys\n",
        );
        let _failure_log = FailureLog(log.clone());
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let intent_id = seed_running_zfs_intent_kind(
            &store,
            "branch-on-missing-zfs",
            "lease-on-missing-zfs",
            "rpool/work-ah_branch_branch-on-missing-zfs",
            "ephemeral-workspace",
        )
        .await;
        let runner = ZfsNotInstalled::new();
        let providers = missing_zfs_providers(runner.clone());
        let captured = CapturedLog::default();

        // Far past the salvage window: were destruction allowed, the intent
        // would be reaped.
        let result = Reconciler::new(cfg())
            .reconcile_once(
                db.pool(),
                &providers,
                SystemTime::now() + Duration::from_secs(48 * 3600),
            )
            .with_subscriber(captured.subscriber())
            .await;
        let text = captured.text();
        std::fs::write(
            &log,
            format!(
                "result: {result:?}\nzfs calls: {:?}\n--- log ---\n{text}",
                runner.calls()
            ),
        )
        .expect("write test log");

        assert!(
            text.contains("WARN")
                && text.contains("provider degraded; escalating to recover()")
                && text.contains("zfs"),
            "an absent substrate that holds intents warns as degraded; log={}",
            log.display()
        );
        // The real ZFS provider's inventory cannot run without `zfs`, so the
        // pass ends in an error after the health gate — the pre-existing
        // Degraded behaviour, unchanged.
        let error = result.expect_err("the inventory of an absent `zfs` fails the pass");
        assert!(
            error.to_string().contains("inventory failed"),
            "the pass fails at inventory: {error}; log={}",
            log.display()
        );
        assert!(
            !runner.calls().iter().any(|call| call.contains("destroy")),
            "no destruction is attempted; log={}",
            log.display()
        );
        assert_eq!(
            store.get(&intent_id).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Running,
            "the intent is untouched; log={}",
            log.display()
        );
    }

    /// The report side of an absent substrate that holds intents: the
    /// provider is reported degraded, `recover()` runs once, and nothing is
    /// destroyed even for an intent far past its salvage window. (The real
    /// ZFS provider cannot get this far — its inventory needs `zfs` — so the
    /// fake provider shows what the reconciler itself decides.)
    #[tokio::test]
    async fn unavailable_provider_with_active_intents_recovers_and_destroys_nothing() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        seed_running_intent(&store, "b-absent", "tok-absent", "disk-absent").await;
        let handle = FakeHandle::new(vec![res("disk-absent", Some("b-absent"), None)]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(
            FakeProvider::new(ResourceProviderKind::AgentHarborFsFskit, handle.clone())
                .unavailable("substrate not installed"),
        )];

        let report = Reconciler::new(cfg())
            .reconcile_once(
                db.pool(),
                &providers,
                SystemTime::now() + Duration::from_secs(48 * 3600),
            )
            .await
            .expect("pass");
        let provider = &report.providers[0];
        assert_eq!(
            provider.degraded.as_deref(),
            Some("substrate not installed")
        );
        assert_eq!(provider.unavailable, None);
        assert_eq!(handle.recover_count(), 1);
        assert!(
            handle.destroyed().is_empty(),
            "no destruction while unavailable"
        );
    }

    /// Without intents, an unavailable fake provider is skipped before its
    /// inventory or `recover()` is touched.
    #[tokio::test]
    async fn unavailable_provider_without_intents_is_not_touched() {
        let db = Database::open_in_memory().await.expect("open db");
        let handle = FakeHandle::new(vec![res("disk-unowned", None, None)]);
        let providers: [Box<dyn ResourceProvider>; 1] = [Box::new(
            FakeProvider::new(ResourceProviderKind::AgentHarborFsFskit, handle.clone())
                .unavailable("substrate not installed"),
        )];

        let report = Reconciler::new(cfg())
            .reconcile_once(db.pool(), &providers, SystemTime::now())
            .await
            .expect("pass");
        let provider = &report.providers[0];
        assert_eq!(
            provider.unavailable.as_deref(),
            Some("substrate not installed")
        );
        assert_eq!(
            (provider.degraded.as_deref(), provider.held.len()),
            (None, 0)
        );
        assert_eq!(handle.recover_count(), 0);
        assert!(handle.destroyed().is_empty());
    }
}
