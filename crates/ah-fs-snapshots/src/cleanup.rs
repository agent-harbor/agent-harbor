// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5: cleanup candidates as **level-triggered inbox notifications** + a unified
//! provider-aware cleanup surface.
//!
//! Implements `specs/Task-Resource-Management.md` §6 and the
//! "Level-triggered (condition-mirrored) notifications" section of
//! `specs/Notification-Routing.md`.
//!
//! The reaper (§4, [`crate::reconciler`]) continuously produces the current set
//! of **cleanup candidates** — abandoned branches, quarantined orphans past
//! their age guard, and reclaimable leaked resources. This module turns that set
//! into:
//!
//!   * a **level-triggered** notification ([`NotificationKind::ResourceCleanupSuggested`]),
//!     keyed by a stable `correlation_id` so each reconcile pass updates the
//!     inbox item **in place** (no per-pass spam) and **retracts** it when the
//!     set empties (or a candidate is cleaned up by any means);
//!   * an **actionable, multi-select** response path: a chosen subset is cleaned
//!     up via the providers (children before parents) and the item persists as
//!     the live mirror of the *remaining* candidates;
//!   * the shared provider `destroy` paths that `ah branch rm`
//!     ([`reap_branch_closure`]) and the unified `ah gc` ([`gc_providers`])
//!     invoke.
//!
//! Every decision (candidate classification, the level-triggered create/update/
//! retract choice, the multi-select subset + teardown ordering, the gc
//! preview/age-guard disposition) is a **pure function** unit-tested with fakes,
//! mirroring the M0–M4 "pure core, thin runtime wiring" split.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_local_db::AnyPool;
use ah_local_db::quarantine::QuarantineStore;
use ah_local_db::resource_intents::{ResourceIntentState, ResourceIntentStore};
use ah_notification_routing::model::{
    ContentFormat, DeliveryState, NewNotification, NotificationKind, NotificationPayload,
    NotificationRecipient, NotificationSource, ResponsePayload, Trust, Urgency,
};
use ah_notification_routing::store::NotificationStore;
use ah_notification_routing::{
    BasicNotificationRouter, LevelTriggeredOutcome, RouterError, SinkRegistry, WebUiInboxSink,
};

use crate::reconciler::{
    IntentView, ReconcileConfig, classify, decide_quarantine, decide_reap, ledger_provider,
};
use crate::resource_provider::{
    DestroyOutcome, DiscoveredResource, ResourceProvider, ResourceProviderKind,
    order_children_before_parents,
};

// ===========================================================================
// Candidate model
// ===========================================================================

/// Why a resource is a cleanup candidate. Drives the item's urgency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupReason {
    /// The owning branch is *abandoned* (no activity past the abandonment
    /// threshold) but not yet past the salvage window — surfaced with an offer
    /// to clean up, never auto-deleted (§6). Low urgency.
    AbandonedBranch,
    /// An AH-owned resource with no matching intent that has passed the
    /// quarantine age guard + scan threshold (§4). Medium urgency.
    QuarantinedOrphan,
    /// A resource whose owning branch/lease is gone past the salvage window —
    /// a reclaimable leak the reaper would reap (§4). Medium urgency.
    ReclaimableLeak,
}

impl CleanupReason {
    /// Stable lower-kebab discriminator used in the notification `extras`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AbandonedBranch => "abandoned_branch",
            Self::QuarantinedOrphan => "quarantined_orphan",
            Self::ReclaimableLeak => "reclaimable_leak",
        }
    }

    /// The urgency this candidate class contributes. An abandoned branch is
    /// low; a reclaimable leak / quarantined orphan is medium (a wedged control
    /// plane the reaper cannot auto-recover is surfaced separately as high by
    /// the health path).
    pub fn urgency(self) -> Urgency {
        match self {
            Self::AbandonedBranch => Urgency::Low,
            Self::QuarantinedOrphan | Self::ReclaimableLeak => Urgency::Medium,
        }
    }
}

/// One cleanup candidate: a resource the reaper suggests the user clean up,
/// carrying enough identity to render it in the inbox and to destroy it via its
/// provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupCandidate {
    /// The provider that owns the resource.
    pub provider: ResourceProviderKind,
    /// The substrate resource kind (`clone`, `snapshot`, `attachment`, …).
    pub resource_kind: String,
    /// The owning branch id (R3.1), when recoverable.
    pub owning_branch: Option<String>,
    /// The substrate identity used both to render and to destroy the resource.
    pub identity: String,
    /// The resource's age (now − creation time / owner-last-seen), for display.
    pub age: Duration,
    /// The resource's size in bytes, when the substrate exposes it. `None` when
    /// the provider inventory does not carry a size (most local substrates do
    /// not surface it cheaply); rendered as "unknown".
    pub size_bytes: Option<u64>,
    /// Why it is a candidate.
    pub reason: CleanupReason,
    /// The underlying discovered resource, retained so [`run_cleanup_on_candidates`]
    /// can `destroy` it (and so teardown ordering by rank is exact).
    pub resource: DiscoveredResource,
}

impl CleanupCandidate {
    /// A stable per-item id used for multi-select: `<provider>:<identity>`. The
    /// same resource always yields the same id across passes, so a selection
    /// made against one pass's item list still resolves on the next.
    pub fn item_id(&self) -> String {
        format!("{}:{}", self.provider.as_tag(), self.identity)
    }

    /// The teardown rank (children before parents).
    pub fn teardown_rank(&self) -> u8 {
        self.resource.teardown_rank
    }
}

// ===========================================================================
// Candidate computation (reaper → candidate set) — pure
// ===========================================================================

/// Configuration for candidate classification. Wraps the reconciler's
/// [`ReconcileConfig`] (salvage window, quarantine age guard/scan threshold)
/// and adds the branch **abandonment** threshold (§6): a branch idle past this
/// — but not yet past the salvage window — is *abandoned* (surfaced), not
/// *reclaimable* (reaped).
#[derive(Debug, Clone)]
pub struct CleanupConfig {
    /// The reconciler config (salvage window + quarantine policy).
    pub reconcile: ReconcileConfig,
    /// A branch idle longer than this is flagged abandoned. Must be `<=` the
    /// salvage window for the abandoned/reclaimable split to be meaningful.
    pub abandonment_threshold: Duration,
}

impl CleanupConfig {
    /// A config for the given deployment with a 7-day abandonment threshold.
    pub fn new(deployment_id: impl Into<String>) -> Self {
        Self {
            reconcile: ReconcileConfig::new(deployment_id),
            abandonment_threshold: Duration::from_secs(7 * 24 * 3600),
        }
    }
}

/// Per-provider input for [`compute_cleanup_candidates`]: the current inventory,
/// the provider's active intents (projected as [`IntentView`]s), the durable
/// quarantine scan counts (identity → distinct scans), and any restore/migration
/// markers. This mirrors exactly what [`crate::reconciler::Reconciler`] gathers
/// per provider, so the candidate set is the same set the reaper acts on.
#[derive(Debug, Clone)]
pub struct CandidateProviderInput {
    /// Which provider.
    pub kind: ResourceProviderKind,
    /// The provider's current inventory (R3 discovery).
    pub discovered: Vec<DiscoveredResource>,
    /// The provider's active intents, each carrying its owner's `last_seen`.
    pub intents: Vec<IntentView>,
    /// Durable quarantine scan counts by substrate identity.
    pub scan_counts: HashMap<String, u32>,
    /// Identities (or the empty-string global marker) with a restore/migration
    /// marker set — held, never surfaced for destruction.
    pub markers: HashSet<String>,
}

/// Compute the current cleanup-candidate set from the per-provider reaper inputs.
///
/// Pure and deterministic. Three candidate classes, derived from the same pure
/// predicates the reconciler uses:
///
///   * **Reclaimable leak** — a discovered resource matched to an intent whose
///     owner is gone past the salvage window ([`decide_reap`] fires).
///   * **Abandoned branch** — a matched intent whose owner is idle past the
///     abandonment threshold but *within* the salvage window (surfaced, not
///     reaped).
///   * **Quarantined orphan** — an unknown (intent-less) AH-owned resource that
///     has passed the quarantine scan + age guard ([`decide_quarantine`]
///     returns `Destroy`).
pub fn compute_cleanup_candidates(
    inputs: &[CandidateProviderInput],
    cfg: &CleanupConfig,
    now: SystemTime,
) -> Vec<CleanupCandidate> {
    let mut out = Vec::new();
    for input in inputs {
        // ZFS resources are authorized only as an exact clone/origin closure.
        // A notification item is independently selectable, so this generic
        // surface cannot preserve that invariant. The reconciler and
        // `ah gc zfs-snapshots` own ZFS cleanup instead.
        if input.kind == ResourceProviderKind::Zfs {
            continue;
        }
        let plan = classify(&input.intents, &input.discovered);
        // Matched intent ↔ resource: abandoned or reclaimable.
        for (ii, ri) in &plan.matched {
            let intent = &input.intents[*ii];
            let res = &input.discovered[*ri];
            let reason = match decide_reap(intent, now, cfg.reconcile.salvage_window) {
                crate::reconciler::ReapDecision::Reap(_) => CleanupReason::ReclaimableLeak,
                crate::reconciler::ReapDecision::Keep => {
                    let idle = now.duration_since(intent.owner_last_seen).unwrap_or(Duration::ZERO);
                    if idle >= cfg.abandonment_threshold {
                        CleanupReason::AbandonedBranch
                    } else {
                        continue; // live, recent branch — not a candidate
                    }
                }
            };
            out.push(candidate_from(
                res,
                Some(intent.branch_id.clone()),
                reason,
                now,
            ));
        }
        // Unknown resources: quarantined orphans past the age guard.
        for ri in &plan.unknown_resources {
            let res = &input.discovered[*ri];
            let scan_count = input.scan_counts.get(&res.identity).copied().unwrap_or(1);
            let marker_set = input.markers.contains(&res.identity) || input.markers.contains("");
            let decision = decide_quarantine(
                scan_count,
                res.creation_time,
                now,
                marker_set,
                &cfg.reconcile.quarantine,
            );
            if matches!(decision, crate::reconciler::QuarantineDecision::Destroy) {
                out.push(candidate_from(
                    res,
                    res.owning_branch_id.clone(),
                    CleanupReason::QuarantinedOrphan,
                    now,
                ));
            }
        }
    }
    out
}

fn candidate_from(
    res: &DiscoveredResource,
    owning_branch: Option<String>,
    reason: CleanupReason,
    now: SystemTime,
) -> CleanupCandidate {
    let age = res
        .creation_time
        .and_then(|ct| now.duration_since(ct).ok())
        .unwrap_or(Duration::ZERO);
    CleanupCandidate {
        provider: res.kind,
        resource_kind: res.resource_kind.clone(),
        owning_branch,
        identity: res.identity.clone(),
        age,
        size_bytes: None,
        reason,
        resource: res.clone(),
    }
}

/// Collect the current cleanup-candidate set from the **live** ledger +
/// providers — the reaper's condition production side. For each provider it
/// inventories once (scoped to the deployment), projects its active intents into
/// [`IntentView`]s (carrying each owner's `last_seen`), reads the durable
/// quarantine scan counts read-only (never bumping them), and folds in the
/// restore/migration markers, then runs the pure [`compute_cleanup_candidates`].
///
/// This is what a daemon reconcile driver calls each pass to produce the set it
/// then hands to [`publish_cleanup_level_triggered`]. Read-only: it does not
/// mutate the ledger or the quarantine store.
pub async fn collect_cleanup_candidates(
    pool: &AnyPool,
    providers: &[Box<dyn ResourceProvider>],
    cfg: &CleanupConfig,
    now: SystemTime,
) -> anyhow::Result<Vec<CleanupCandidate>> {
    let store = ResourceIntentStore::new(pool);
    let qstore = QuarantineStore::new(pool);
    let mut inputs = Vec::with_capacity(providers.len());

    for provider in providers {
        let kind = provider.kind();
        if kind == ResourceProviderKind::Zfs {
            continue;
        }
        let discovered = provider
            .inventory(&cfg.reconcile.deployment_id)
            .await
            .map_err(|e| anyhow::anyhow!("provider {} inventory failed: {e}", kind.as_tag()))?;

        // Project active intents into IntentViews.
        let raw = store.list_active(ledger_provider(kind)).await?;
        let mut intents = Vec::with_capacity(raw.len());
        for r in &raw {
            let owner_last_seen = match store.branch_last_seen(&r.branch_id).await? {
                Some(ts) => parse_rfc3339(&ts).unwrap_or(now),
                None => parse_rfc3339(&r.last_seen).unwrap_or(now),
            };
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

        // Read scan counts (read-only) for the unknown resources.
        let mut scan_counts = HashMap::new();
        for res in &discovered {
            if let Some(rec) = qstore
                .get(kind.as_tag(), &res.identity)
                .await
                .map_err(|e| anyhow::anyhow!("quarantine get failed: {e}"))?
            {
                scan_counts.insert(res.identity.clone(), rec.scan_count.max(0) as u32);
            }
        }

        // Markers: global restore-in-progress flag → the "" global marker.
        let mut markers = cfg.reconcile.migration_markers.clone();
        if cfg.reconcile.restore_in_progress {
            markers.insert(String::new());
        }

        inputs.push(CandidateProviderInput {
            kind,
            discovered,
            intents,
            scan_counts,
            markers,
        });
    }

    Ok(compute_cleanup_candidates(&inputs, cfg, now))
}

fn parse_rfc3339(ts: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc).into())
}

// ===========================================================================
// Branch abandonment classification (ah branch list) — pure
// ===========================================================================

/// A branch's activity classification, for `ah branch list` (§6): a branch idle
/// past the abandonment threshold is flagged *abandoned* (surfaced with an offer
/// to clean up), never auto-deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchActivity {
    /// Seen within the abandonment threshold.
    Active,
    /// Idle longer than the abandonment threshold — abandoned.
    Abandoned,
}

/// One branch's row for `ah branch list`: its id, age (since creation), idle
/// time (since last activity), and abandonment flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchListing {
    /// The branch id.
    pub branch_id: String,
    /// Time since the branch was created.
    pub age: Duration,
    /// Time since the branch's last activity.
    pub idle: Duration,
    /// Whether the branch is abandoned.
    pub activity: BranchActivity,
}

/// Classify a branch's activity from its last-seen time. Pure. Idle strictly
/// greater than the threshold is abandoned.
pub fn classify_branch_activity(
    last_seen: SystemTime,
    now: SystemTime,
    abandonment_threshold: Duration,
) -> BranchActivity {
    let idle = now.duration_since(last_seen).unwrap_or(Duration::ZERO);
    if idle > abandonment_threshold {
        BranchActivity::Abandoned
    } else {
        BranchActivity::Active
    }
}

/// Build a [`BranchListing`] from a branch's created/last-seen times. Pure.
pub fn branch_listing(
    branch_id: &str,
    created_at: SystemTime,
    last_seen: SystemTime,
    now: SystemTime,
    abandonment_threshold: Duration,
) -> BranchListing {
    BranchListing {
        branch_id: branch_id.to_string(),
        age: now.duration_since(created_at).unwrap_or(Duration::ZERO),
        idle: now.duration_since(last_seen).unwrap_or(Duration::ZERO),
        activity: classify_branch_activity(last_seen, now, abandonment_threshold),
    }
}

// ===========================================================================
// Level-triggered decision — pure
// ===========================================================================

/// The stable `correlation_id` for the cleanup notification of a given scope
/// (e.g. a deployment id or `"local"`). Derived from the condition's identity,
/// per the spec, so every pass republishes under the same key.
pub fn cleanup_correlation_id(scope: &str) -> String {
    format!("cleanup:{scope}")
}

/// What to do with the level-triggered inbox item this pass, given the current
/// candidate set and whether a live item already exists. Pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelTriggeredAction {
    /// No live item and no candidates — nothing to do.
    NoChange,
    /// Candidates exist and no live item — publish a fresh one.
    Create,
    /// Candidates exist and a live item exists — update it in place (mirror the
    /// current condition; no new delivery, no re-alert).
    UpdateInPlace,
    /// The candidate set is empty and a live item exists — retract it
    /// (auto-clear).
    Retract,
}

/// Decide the level-triggered action. Pure — the whole point of the
/// "condition-mirrored" contract in one function.
pub fn decide_level_triggered(
    has_candidates: bool,
    live_item_exists: bool,
) -> LevelTriggeredAction {
    match (has_candidates, live_item_exists) {
        (false, false) => LevelTriggeredAction::NoChange,
        (true, false) => LevelTriggeredAction::Create,
        (true, true) => LevelTriggeredAction::UpdateInPlace,
        (false, true) => LevelTriggeredAction::Retract,
    }
}

/// The overall urgency of the item — the max over its candidates (an abandoned
/// branch alone is low; any reclaimable/quarantined resource lifts it to
/// medium). Pure.
pub fn candidate_set_urgency(candidates: &[CleanupCandidate]) -> Urgency {
    candidates.iter().map(|c| c.reason.urgency()).max().unwrap_or(Urgency::Low)
}

/// Build the notification `payload` mirroring the current candidate set: a
/// human title/body plus structured `extras` listing every candidate (provider,
/// kind, owning branch, age, size, reason) with its stable `item_id`. Pure.
pub fn candidates_to_payload(scope: &str, candidates: &[CleanupCandidate]) -> NotificationPayload {
    let items: Vec<serde_json::Value> = candidates
        .iter()
        .map(|c| {
            serde_json::json!({
                "item_id": c.item_id(),
                "provider": c.provider.as_tag(),
                "resource_kind": c.resource_kind,
                "owning_branch": c.owning_branch,
                "age_secs": c.age.as_secs(),
                "size_bytes": c.size_bytes,
                "reason": c.reason.as_str(),
                "identity": c.identity,
            })
        })
        .collect();
    let n = candidates.len();
    let title = format!(
        "{n} resource{} suggested for cleanup",
        if n == 1 { "" } else { "s" }
    );
    let mut lines = vec![format!("Scope: {scope}")];
    for c in candidates {
        lines.push(format!(
            "- [{}] {} ({}) branch={} age={}s — {}",
            c.provider.as_tag(),
            c.identity,
            c.resource_kind,
            c.owning_branch.as_deref().unwrap_or("?"),
            c.age.as_secs(),
            c.reason.as_str(),
        ));
    }
    NotificationPayload {
        title,
        body: Some(lines.join("\n")),
        body_format: ContentFormat::Markdown,
        attachments: Vec::new(),
        extras: serde_json::json!({
            "scope": scope,
            "count": n,
            "items": items,
        }),
    }
}

/// The JSON Schema a response to the cleanup notification must satisfy: a
/// multi-select over the item ids plus the `cleanup_selected` action. The sink
/// renders this as a checklist with per-item + select-all affordances and a
/// "Clean up selected" button.
pub fn cleanup_response_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "action": { "type": "string", "enum": ["cleanup_selected"] },
            "select_all": { "type": "boolean" },
            "selected_item_ids": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["action"]
    })
}

/// Build the [`NewNotification`] for the current candidate set (used on the
/// `Create` action). Actionable + multi-select: `expect_response = true` with the
/// [`cleanup_response_schema`], keyed by the stable `correlation_id`.
pub fn new_cleanup_notification(
    recipient: NotificationRecipient,
    scope: &str,
    candidates: &[CleanupCandidate],
) -> NewNotification {
    NewNotification {
        recipient,
        kind: NotificationKind::ResourceCleanupSuggested,
        urgency: candidate_set_urgency(candidates),
        source: NotificationSource::Infrastructure {
            component: "resource-reaper".to_string(),
        },
        // External, not Substrate: the payload carries `owning_branch` and
        // `identity` for each candidate, and for the devcontainer provider those
        // come from the container's `ah-branch` / `ah-owner` Docker labels, set by
        // whoever launched it — a `devcontainer.json` in a repository under review
        // can choose them. A reaper notice is therefore a path from an
        // attacker-chosen string into an agent's context, and mislabelling it
        // `Substrate` would assert the opposite.
        trust: Trust::External,
        payload: candidates_to_payload(scope, candidates),
        expect_response: true,
        response_schema: Some(cleanup_response_schema()),
        expires_at: None,
        correlation_id: Some(cleanup_correlation_id(scope)),
        idempotency_key: None,
    }
}

// ===========================================================================
// Multi-select — pure
// ===========================================================================

/// A parsed multi-select response: either an explicit set of item ids, or
/// select-all.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupSelection {
    /// When true, every candidate is selected regardless of `selected_item_ids`.
    pub select_all: bool,
    /// The explicitly chosen item ids.
    pub selected_item_ids: Vec<String>,
}

/// Parse a response payload's structured value into a [`CleanupSelection`].
/// Tolerant of a missing `select_all` / `selected_item_ids`. Pure.
pub fn parse_cleanup_selection(value: &serde_json::Value) -> CleanupSelection {
    let select_all = value.get("select_all").and_then(|v| v.as_bool()).unwrap_or(false);
    let selected_item_ids = value
        .get("selected_item_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    CleanupSelection {
        select_all,
        selected_item_ids,
    }
}

/// Select the chosen subset of candidates and order it **children before
/// parents** (by teardown rank). Pure — the exact set of resources a "Clean up
/// selected" response will destroy, in destruction order.
pub fn select_candidates(
    candidates: &[CleanupCandidate],
    selection: &CleanupSelection,
) -> Vec<CleanupCandidate> {
    let chosen: HashSet<&str> = selection.selected_item_ids.iter().map(String::as_str).collect();
    let mut subset: Vec<CleanupCandidate> = candidates
        .iter()
        .filter(|c| selection.select_all || chosen.contains(c.item_id().as_str()))
        .cloned()
        .collect();
    subset.sort_by_key(CleanupCandidate::teardown_rank);
    subset
}

/// The remaining candidates after a subset was acted on — the live mirror the
/// notification persists to (the acted-upon items drop out). Pure.
pub fn remaining_after_cleanup(
    candidates: &[CleanupCandidate],
    acted: &[CleanupCandidate],
) -> Vec<CleanupCandidate> {
    let done: HashSet<String> = acted.iter().map(CleanupCandidate::item_id).collect();
    candidates.iter().filter(|c| !done.contains(&c.item_id())).cloned().collect()
}

// ===========================================================================
// GC preview / age guard — pure
// ===========================================================================

/// How a resource is dispositioned by [`decide_gc_disposition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GcDisposition {
    /// Old enough (and creation time known) — eligible for deletion.
    Delete,
    /// Younger than the age guard — protected.
    ProtectedTooNew {
        /// Its current age.
        age: Duration,
        /// The minimum age required.
        min: Duration,
    },
    /// Creation time unknown — protected (cannot verify the age guard).
    ProtectedUnknownAge,
}

/// Decide whether a resource passes the creation-time **age guard**. Pure:
/// resources newer than `min_age` (or with an unknown creation time) are
/// protected, never deleted — even in `--apply` mode. Mirrors the existing
/// `ah gc zfs-snapshots` age-guard semantics, generalized across providers.
pub fn decide_gc_disposition(
    creation_time: Option<SystemTime>,
    now: SystemTime,
    min_age: Duration,
) -> GcDisposition {
    match creation_time {
        None => GcDisposition::ProtectedUnknownAge,
        Some(ct) => {
            let age = now.duration_since(ct).unwrap_or(Duration::ZERO);
            if age >= min_age {
                GcDisposition::Delete
            } else {
                GcDisposition::ProtectedTooNew { age, min: min_age }
            }
        }
    }
}

/// One resource's entry in a [`GcReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcEntry {
    /// The provider that owns the resource.
    pub provider: ResourceProviderKind,
    /// The substrate identity.
    pub identity: String,
    /// The substrate resource kind.
    pub resource_kind: String,
    /// Its age-guard disposition.
    pub disposition: GcDisposition,
    /// Whether it was actually destroyed this run (only ever true in `apply`
    /// mode for a `Delete` disposition).
    pub destroyed: bool,
}

/// The result of a unified GC run over the providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
    /// Whether destruction was applied (`false` = preview / dry-run).
    pub applied: bool,
    /// One entry per inventoried resource, in destruction order (children
    /// before parents).
    pub entries: Vec<GcEntry>,
}

impl GcReport {
    /// The identities that would be (preview) or were (apply) deleted.
    pub fn to_delete(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|e| matches!(e.disposition, GcDisposition::Delete))
            .map(|e| e.identity.as_str())
            .collect()
    }

    /// The identities protected by the age guard (too new or unknown age).
    pub fn protected(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|e| !matches!(e.disposition, GcDisposition::Delete))
            .map(|e| e.identity.as_str())
            .collect()
    }
}

// ===========================================================================
// Execution against providers (async)
// ===========================================================================

/// The outcome of destroying one candidate/resource, in observed order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupExecution {
    /// The provider that owned the resource.
    pub provider: ResourceProviderKind,
    /// The destroyed resource's identity.
    pub identity: String,
    /// The destroy outcome (idempotent — `AlreadyGone` on an absent resource).
    pub outcome: DestroyOutcome,
}

/// Look up the provider matching a resource kind.
fn provider_for(
    providers: &[Box<dyn ResourceProvider>],
    kind: ResourceProviderKind,
) -> Option<&dyn ResourceProvider> {
    providers.iter().find(|p| p.kind() == kind).map(std::convert::AsRef::as_ref)
}

/// Run cleanup on an ordered candidate subset (as produced by
/// [`select_candidates`]) via the providers, **children before parents**. The
/// input is destroyed in the given order and each outcome is recorded, so the
/// observed order is exactly the destruction order.
///
/// ZFS is deliberately rejected before any mutation: independently selectable
/// candidates cannot prove an exact clone/origin closure. ZFS cleanup belongs
/// to the durable reconciler or the closure-validating `ah gc zfs-snapshots`
/// path.
pub async fn run_cleanup_on_candidates(
    ordered: &[CleanupCandidate],
    providers: &[Box<dyn ResourceProvider>],
) -> anyhow::Result<Vec<CleanupExecution>> {
    for candidate in ordered {
        if candidate.provider == ResourceProviderKind::Zfs
            || candidate.resource.kind == ResourceProviderKind::Zfs
        {
            anyhow::bail!(
                "refusing independently selectable ZFS cleanup; use an exact closure cleanup path"
            );
        }
        if candidate.provider != candidate.resource.kind {
            anyhow::bail!(
                "cleanup candidate provider mismatch for {}",
                candidate.identity
            );
        }
        if provider_for(providers, candidate.provider).is_none() {
            anyhow::bail!("no provider registered for {:?}", candidate.provider);
        }
    }

    let mut out = Vec::with_capacity(ordered.len());
    for c in ordered {
        let provider = provider_for(providers, c.provider)
            .expect("provider presence was validated before cleanup");
        let outcome = provider.destroy(&c.resource).await?;
        out.push(CleanupExecution {
            provider: c.provider,
            identity: c.identity.clone(),
            outcome,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ZfsClosureKey {
    deployment_id: String,
    branch_id: String,
    lease_id: String,
    lease_expires_epoch: u64,
}

fn zfs_closure_key(resource: &DiscoveredResource) -> anyhow::Result<ZfsClosureKey> {
    let deployment_id = resource
        .deployment_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "refusing ZFS closure without deployment ownership for {}",
                resource.identity
            )
        })?;
    let branch_id = resource
        .owning_branch_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "refusing ZFS closure without branch ownership for {}",
                resource.identity
            )
        })?;
    let lease_id =
        resource.lease_id.as_deref().filter(|value| !value.is_empty()).ok_or_else(|| {
            anyhow::anyhow!(
                "refusing ZFS closure without lease ownership for {}",
                resource.identity
            )
        })?;
    let lease_expires_epoch = resource
        .lease_expires_at
        .and_then(|expiry| expiry.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .filter(|expiry| *expiry > 0)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "refusing ZFS closure without positive lease expiry for {}",
                resource.identity
            )
        })?;

    Ok(ZfsClosureKey {
        deployment_id: deployment_id.to_string(),
        branch_id: branch_id.to_string(),
        lease_id: lease_id.to_string(),
        lease_expires_epoch,
    })
}

/// Group ZFS resources by their complete durable ownership tuple and validate
/// that every group is exactly one clone plus one origin snapshot. This is a
/// structural preflight only; [`ResourceProvider::destroy_all`] revalidates
/// current properties, creation evidence, and the clone's exact origin before
/// mutation.
fn validated_zfs_closures(
    resources: &[DiscoveredResource],
) -> anyhow::Result<Vec<Vec<DiscoveredResource>>> {
    let mut groups: Vec<Vec<DiscoveredResource>> = Vec::new();
    let mut group_indexes: HashMap<ZfsClosureKey, usize> = HashMap::new();
    let mut identities = HashSet::new();

    for resource in resources.iter().filter(|resource| resource.kind == ResourceProviderKind::Zfs) {
        if !identities.insert(resource.identity.clone()) {
            anyhow::bail!(
                "refusing duplicate ZFS resource identity {}",
                resource.identity
            );
        }
        if !matches!(resource.resource_kind.as_str(), "clone" | "snapshot") {
            anyhow::bail!(
                "refusing unsupported ZFS resource kind {:?} for {}",
                resource.resource_kind,
                resource.identity
            );
        }
        let key = zfs_closure_key(resource)?;
        let next_index = groups.len();
        let index = *group_indexes.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            next_index
        });
        groups[index].push(resource.clone());
    }

    for group in &groups {
        let clone_count = group.iter().filter(|resource| resource.resource_kind == "clone").count();
        let snapshot_count =
            group.iter().filter(|resource| resource.resource_kind == "snapshot").count();
        if group.len() != 2 || clone_count != 1 || snapshot_count != 1 {
            anyhow::bail!(
                "refusing incomplete or ambiguous ZFS closure for lease {}",
                group
                    .first()
                    .and_then(|resource| resource.lease_id.as_deref())
                    .unwrap_or("<missing>")
            );
        }
    }

    Ok(groups)
}

/// Reap a branch's **transitive resource closure** across all providers,
/// **children before parents** — the engine behind `ah branch rm`.
///
/// Inventories every provider for `deployment_id`, keeps the resources whose R3
/// owning-branch id is `branch_id`, and validates the deployment boundary before
/// any mutation. Non-ZFS resources are destroyed individually. ZFS resources
/// are grouped by their complete durable ownership tuple and handed to
/// [`ResourceProvider::destroy_all`] as an exact clone/origin pair. Idempotent
/// throughout. Returns the observed destruction order.
pub async fn reap_branch_closure(
    branch_id: &str,
    deployment_id: &str,
    providers: &[Box<dyn ResourceProvider>],
) -> anyhow::Result<Vec<CleanupExecution>> {
    // Gather the branch's resources across every provider.
    let mut closure: Vec<DiscoveredResource> = Vec::new();
    for provider in providers {
        let inv = provider.inventory(deployment_id).await?;
        for res in inv {
            if res.owning_branch_id.as_deref() == Some(branch_id) {
                if res.kind != provider.kind() {
                    anyhow::bail!(
                        "provider {:?} returned mismatched resource kind {:?}",
                        provider.kind(),
                        res.kind
                    );
                }
                if res.deployment_id.as_deref() != Some(deployment_id) {
                    anyhow::bail!(
                        "refusing branch cleanup across deployment boundary for {}",
                        res.identity
                    );
                }
                closure.push(res);
            }
        }
    }
    // Children before parents (global order by rank; stable within rank).
    let ordered = order_children_before_parents(closure);
    let zfs_closures = validated_zfs_closures(&ordered)?;
    let mut zfs_group_by_identity = HashMap::new();
    for (index, group) in zfs_closures.iter().enumerate() {
        for resource in group {
            zfs_group_by_identity.insert(resource.identity.clone(), index);
        }
    }
    for resource in &ordered {
        if provider_for(providers, resource.kind).is_none() {
            anyhow::bail!("no provider registered for {:?}", resource.kind);
        }
    }

    let mut out = Vec::with_capacity(ordered.len());
    let mut destroyed_zfs_groups = HashSet::new();
    for res in ordered {
        let provider = provider_for(providers, res.kind)
            .expect("provider presence was validated before branch cleanup");
        if res.kind == ResourceProviderKind::Zfs {
            let group_index = *zfs_group_by_identity
                .get(&res.identity)
                .expect("validated ZFS resource belongs to a closure");
            if !destroyed_zfs_groups.insert(group_index) {
                continue;
            }
            let group = &zfs_closures[group_index];
            let outcomes = provider.destroy_all(group).await?;
            let expected: HashSet<&str> =
                group.iter().map(|resource| resource.identity.as_str()).collect();
            let observed: HashSet<&str> =
                outcomes.iter().map(|(identity, _)| identity.as_str()).collect();
            if outcomes.len() != group.len() || observed != expected {
                anyhow::bail!("ZFS provider returned an inconsistent closure cleanup result");
            }
            out.extend(
                outcomes.into_iter().map(|(identity, outcome)| CleanupExecution {
                    provider: ResourceProviderKind::Zfs,
                    identity,
                    outcome,
                }),
            );
            continue;
        }
        let identity = res.identity.clone();
        let kind = res.kind;
        let outcome = provider.destroy(&res).await?;
        out.push(CleanupExecution {
            provider: kind,
            identity,
            outcome,
        });
    }
    Ok(out)
}

/// The unified `ah gc` surface over non-ZFS providers: inventory each provider
/// for `deployment_id`, apply the creation-time **age guard**, and **preview by
/// default** (`apply == false` never destroys). In `apply` mode, resources whose
/// disposition is [`GcDisposition::Delete`] are destroyed children-before-parents.
///
/// This shares the same provider `destroy` path the inbox multi-select action
/// invokes. ZFS is intentionally excluded: its deletion policy also requires
/// expired-lease evidence and an exact clone/origin closure, which the
/// specialized `ah gc zfs-snapshots` path validates.
pub async fn gc_providers(
    providers: &[Box<dyn ResourceProvider>],
    deployment_id: &str,
    min_age: Duration,
    now: SystemTime,
    apply: bool,
) -> anyhow::Result<GcReport> {
    let mut discovered: Vec<DiscoveredResource> = Vec::new();
    for provider in providers {
        if provider.kind() == ResourceProviderKind::Zfs {
            continue;
        }
        discovered.extend(provider.inventory(deployment_id).await?);
    }
    // Order children before parents so an apply run tears down in a safe order.
    let ordered = order_children_before_parents(discovered);
    let mut entries = Vec::with_capacity(ordered.len());
    for res in ordered {
        let disposition = decide_gc_disposition(res.creation_time, now, min_age);
        let mut destroyed = false;
        if apply && matches!(disposition, GcDisposition::Delete) {
            if let Some(provider) = provider_for(providers, res.kind) {
                // Idempotent; treat AlreadyGone as success.
                let _ = provider.destroy(&res).await?;
                destroyed = true;
            }
        }
        entries.push(GcEntry {
            provider: res.kind,
            identity: res.identity.clone(),
            resource_kind: res.resource_kind.clone(),
            disposition,
            destroyed,
        });
    }
    Ok(GcReport {
        applied: apply,
        entries,
    })
}

// ===========================================================================
// Level-triggered notification bridge (reaper → inbox)
// ===========================================================================

/// Publish/update/retract the level-triggered cleanup notification for a scope,
/// given the current candidate set. Composes the pure [`decide_level_triggered`]
/// with the notification router's level-triggered publish + `retract_by_correlation`:
///
///   * empty set, live item present → retract (auto-clear);
///   * non-empty set → create (first time) or update in place (subsequent
///     passes), keyed by the stable `correlation_id` so the recipient sees one
///     item that stays current.
///
/// Returns the resulting action taken. Idempotent per pass.
pub async fn publish_cleanup_level_triggered(
    router: &BasicNotificationRouter,
    recipient: NotificationRecipient,
    scope: &str,
    candidates: &[CleanupCandidate],
) -> Result<LevelTriggeredAction, RouterError> {
    let correlation_id = cleanup_correlation_id(scope);
    let live = router
        .store()
        .find_live_by_correlation(router.org_id(), &correlation_id)
        .await?
        .is_some();
    let action = decide_level_triggered(!candidates.is_empty(), live);
    match action {
        LevelTriggeredAction::NoChange => {}
        LevelTriggeredAction::Retract => {
            router.retract_by_correlation(&correlation_id).await?;
        }
        LevelTriggeredAction::Create | LevelTriggeredAction::UpdateInPlace => {
            let notif = new_cleanup_notification(recipient, scope, candidates);
            let _: LevelTriggeredOutcome = router.publish_level_triggered(notif).await?;
        }
    }
    Ok(action)
}

/// The tenant id the local privileged daemon publishes cleanup notifications
/// under by convention. The local reaper is single-tenant (one deployment per
/// host); the notification router is constructed with this tenant.
pub const DEFAULT_LOCAL_TENANT: &str = "local";

/// The recipient the local privileged daemon publishes cleanup notifications
/// to by convention. The local daemon is single-user; the reaper surfaces its
/// cleanup suggestions to this one local user's inbox.
pub const DEFAULT_LOCAL_RECIPIENT: &str = "local";

// ===========================================================================
// Daemon-loop wiring (M10): the live reconcile → publish → response loop
// ===========================================================================

/// The [`NotificationRecipient`] the local privileged daemon publishes cleanup
/// notifications to (the single local user, [`DEFAULT_LOCAL_RECIPIENT`]).
pub fn local_cleanup_recipient() -> NotificationRecipient {
    NotificationRecipient::User(DEFAULT_LOCAL_RECIPIENT.to_string())
}

/// Open a real [`BasicNotificationRouter`] for the **local single-user daemon**,
/// backed by an on-disk [`NotificationStore`] at `store_url` (by convention the
/// SAME SQLite database the daemon uses for its ledger — the notification tables
/// and the resource-intent tables coexist in one file — so the reaper's
/// suggestions land in exactly the store the REST inbox serves).
///
/// Registers the real [`WebUiInboxSink`] and scopes the router to the
/// [`DEFAULT_LOCAL_TENANT`]. Runs the notification migrations idempotently.
/// This is the delivery boundary M10 wires the daemon's periodic reconcile loop
/// against — real store, real router, real sink (no fakes).
pub async fn open_local_notification_router(
    store_url: &str,
) -> anyhow::Result<BasicNotificationRouter> {
    // A PostgreSQL hub's notification store is in its database; never a
    // SQLite file named after its URL. `open_postgres_hub` creates or
    // validates the hub's notification schema itself
    // (`ah_notification_routing::postgres_routes::migrate`, under a
    // PostgreSQL advisory lock, so replicas starting together wait for each
    // other), so nothing else has to migrate it first.
    let store = if ah_domain_types::hub_mode::is_postgres_url(store_url) {
        std::sync::Arc::new(
            NotificationStore::open_postgres_hub(store_url)
                .await
                .map_err(|e| anyhow::anyhow!("open the hub's notification store: {e}"))?,
        )
    } else {
        let store = std::sync::Arc::new(
            NotificationStore::open_at_url(store_url)
                .await
                .map_err(|e| anyhow::anyhow!("open notification store at {store_url}: {e}"))?,
        );
        store
            .run_migrations()
            .await
            .map_err(|e| anyhow::anyhow!("run notification migrations: {e}"))?;
        store
    };
    let registry = SinkRegistry::new();
    registry.register(std::sync::Arc::new(WebUiInboxSink::new(store.clone())));
    Ok(BasicNotificationRouter::new(
        store,
        registry,
        DEFAULT_LOCAL_TENANT.to_string(),
    ))
}

/// One periodic reconcile pass's cleanup-notification side: collect the current
/// candidate set from the live ledger + providers and publish/update/retract the
/// level-triggered inbox item. The daemon calls this each pass (M10, closing the
/// first M5 gap). Read-only w.r.t. the ledger; the only writes are to the
/// notification store.
pub async fn run_cleanup_publish_pass(
    router: &BasicNotificationRouter,
    recipient: NotificationRecipient,
    scope: &str,
    pool: &AnyPool,
    providers: &[Box<dyn ResourceProvider>],
    cfg: &CleanupConfig,
    now: SystemTime,
) -> anyhow::Result<LevelTriggeredAction> {
    let candidates = collect_cleanup_candidates(pool, providers, cfg, now).await?;
    let action = publish_cleanup_level_triggered(router, recipient, scope, &candidates).await?;
    Ok(action)
}

/// A pending "Clean up selected" response awaiting execution: the structured
/// selection value the user submitted on the live cleanup item, still recorded
/// on a [`DeliveryState::Responded`] delivery whose parent is (deliberately) not
/// terminally completed — see
/// [`ah_notification_routing::record_level_triggered_response`].
///
/// Returns the newest such selection for the live cleanup item of `scope`, or
/// `None` when no response is pending. Read-only against the store.
pub async fn pending_cleanup_selection(
    store: &NotificationStore,
    org_id: &str,
    scope: &str,
) -> anyhow::Result<Option<serde_json::Value>> {
    let correlation_id = cleanup_correlation_id(scope);
    let Some(notif) = store
        .find_live_by_correlation(org_id, &correlation_id)
        .await
        .map_err(|e| anyhow::anyhow!("find_live_by_correlation: {e}"))?
    else {
        return Ok(None);
    };
    let deliveries = store
        .list_deliveries(notif.id)
        .await
        .map_err(|e| anyhow::anyhow!("list_deliveries: {e}"))?;
    // Newest responded delivery carrying a structured selection wins.
    for d in deliveries.iter().rev() {
        if d.state == DeliveryState::Responded {
            if let Some(ResponsePayload::Structured { value }) = &d.response_payload {
                return Ok(Some(value.clone()));
            }
        }
    }
    Ok(None)
}

/// The outcome of consuming a "Clean up selected" response on the live cleanup
/// notification.
#[derive(Debug, Clone)]
pub struct CleanupResponseOutcome {
    /// The resources actually destroyed (in destruction order).
    pub executed: Vec<CleanupExecution>,
    /// The candidates that remain after the acted-upon subset dropped out.
    pub remaining: Vec<CleanupCandidate>,
    /// The republish action taken to mirror the remainder (update-in-place, or
    /// retract when nothing remains).
    pub republished: LevelTriggeredAction,
}

/// The **live inbox-response consumer** (M10, closing the second M5 gap): given
/// a received "Clean up selected" response on the `ResourceCleanupSuggested`
/// item, execute the selected subset and republish the remainder — WITHOUT ever
/// terminally completing the level-triggered item.
///
/// Composes the M5 pure functions against the live substrate:
///   * recompute the current candidate set from the live ledger + providers
///     (a live daemon always acts on the *current* condition, and the stable
///     `item_id`s let a selection made against an earlier pass still resolve);
///   * [`parse_cleanup_selection`] → [`select_candidates`] (children before
///     parents) → [`run_cleanup_on_candidates`] (destroy via the providers);
///   * [`remaining_after_cleanup`] + [`publish_cleanup_level_triggered`] to
///     mirror the remainder in place (or auto-retract when the set clears).
///
/// The response itself arrives *through the real notification store*: the inbox
/// `/respond` path records it on the live item's delivery via
/// [`ah_notification_routing::record_level_triggered_response`] (which leaves
/// the parent non-terminal); [`pending_cleanup_selection`] reads it back for
/// this consumer.
#[allow(clippy::too_many_arguments)]
pub async fn consume_cleanup_response(
    router: &BasicNotificationRouter,
    recipient: NotificationRecipient,
    scope: &str,
    pool: &AnyPool,
    providers: &[Box<dyn ResourceProvider>],
    cfg: &CleanupConfig,
    now: SystemTime,
    selection_value: &serde_json::Value,
) -> anyhow::Result<CleanupResponseOutcome> {
    let candidates = collect_cleanup_candidates(pool, providers, cfg, now).await?;
    let selection = parse_cleanup_selection(selection_value);
    let subset = select_candidates(&candidates, &selection);
    let executed = run_cleanup_on_candidates(&subset, providers).await?;
    let remaining = remaining_after_cleanup(&candidates, &subset);
    let republished = publish_cleanup_level_triggered(router, recipient, scope, &remaining).await?;
    Ok(CleanupResponseOutcome {
        executed,
        remaining,
        republished,
    })
}

/// One full cleanup pass for the daemon's periodic reconcile loop (M10): if a
/// "Clean up selected" response is pending on the live item, consume it
/// (execute + republish remainder); otherwise run the plain publish pass
/// (collect → publish/update/retract). Best-effort — the caller logs and
/// continues on error, mirroring the reconciler's existing discipline.
pub async fn run_cleanup_reconcile_pass(
    router: &BasicNotificationRouter,
    recipient: NotificationRecipient,
    scope: &str,
    pool: &AnyPool,
    providers: &[Box<dyn ResourceProvider>],
    cfg: &CleanupConfig,
    now: SystemTime,
) -> anyhow::Result<LevelTriggeredAction> {
    if let Some(selection) =
        pending_cleanup_selection(router.store(), router.org_id(), scope).await?
    {
        let outcome = consume_cleanup_response(
            router, recipient, scope, pool, providers, cfg, now, &selection,
        )
        .await?;
        return Ok(outcome.republished);
    }
    run_cleanup_publish_pass(router, recipient, scope, pool, providers, cfg, now).await
}

#[cfg(test)]
mod tests;
