// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability-aware placement matcher (Milestone M8.f).
//!
//! Implements the [Executor Enrollment §6.8 "Placement matching"]
//! algorithm: given a `Vec<RequiredFeature>` from a session spec,
//! find every healthy executor whose advertised feature inventory
//! satisfies all requirements. Returns an ordered candidate list
//! (higher score first; ties broken by `executor_id` for stability)
//! or a structured [`PlacementError::NoMatchingExecutor`] with a
//! `Vec<UnmetFeatureReason>` that the operator-facing error message
//! consumes.
//!
//! ## Where this lives
//!
//! The matcher is logically a query against the [`ExecutorFeaturesStore`]
//! table — that's the only data source it consults, plus the small
//! in-process [`InFlightSessionCounts`] for `PerSessionAccount`
//! capacity gating. Hosting it in `ah-local-db` (alongside the store
//! it queries) keeps the dependency direction one-way: the REST
//! server depends on this crate, not vice-versa.
//!
//! M8.f deliberately stops short of wiring the matcher into the live
//! scheduler — that's M8.g's job. The REST `placement-dryrun`
//! endpoint exercises the algorithm end-to-end through the same code
//! path the scheduler will eventually use.
//!
//! ## Algorithm sketch
//!
//! 1. Enumerate every executor that appears in the
//!    `executor_features` table (the set of "currently-connected
//!    executors with advertised inventory"). Cleared executors
//!    [`ExecutorFeaturesStore::clear_for_executor`] drop out of this
//!    set immediately.
//! 2. For each executor, load its advertised features via
//!    [`ExecutorFeaturesStore::list_for_executor_on`].
//! 3. For each `RequiredFeature`, find a matching descriptor by
//!    name and run [`RequiredFeature::matches`] (version range +
//!    attribute constraints + scope shape) plus an explicit
//!    `health == Available` check (the M8.a [`RequiredFeature::matches`]
//!    does NOT check health — by design, so the scheduler can apply
//!    a different policy at placement time). For
//!    `PerSessionAccount`, additionally consult the
//!    [`InFlightSessionCounts`] to enforce per-feature capacity.
//! 4. If every requirement is satisfied, emit a [`PlacementCandidate`]
//!    with a score of `1.0` (M8.g will refine scoring with resource
//!    fit + executor load). Sort the candidate list by score desc,
//!    then `executor_id` asc, for stable iteration.
//!
//! ## Unmet reason aggregation
//!
//! When no executor matches, the returned `unmet` list is the **union
//! of all distinct failure reasons across every candidate executor**.
//! This is the simpler of the two policies discussed in the M8.f plan;
//! the operator sees every reason any executor failed, deduplicated by
//! the `(feature_name, reason_text)` pair. The alternative — surfacing
//! only the "closest" executor's failures — was rejected because
//! "closeness" is ambiguous when multiple executors are equally close,
//! and the simpler policy never hides a reason that operators may
//! need to fix.
//!
//! [Executor Enrollment §6.8 "Placement matching"]: ../../../../specs/Executor-Enrollment.md

use std::sync::Arc;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope, RequiredFeature,
};
use dashmap::DashMap;
use sqlx::Row;

use crate::dialect::portable_conn;
use crate::executor_features::ExecutorFeaturesStore;
use crate::{Error, Result};

// ---------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------

/// One executor that satisfies every `RequiredFeature` in the spec.
///
/// `score` is currently a placeholder constant (1.0) on every match;
/// M8.g will fold in resource fit, feature locality, and executor
/// load. The matcher already sorts by score descending then
/// `executor_id` ascending, so the API contract is in place for M8.g
/// to start emitting non-trivial scores.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacementCandidate {
    /// Identifier of the matching executor (the `executor_id` column).
    pub executor_id: String,
    /// Higher is better; ties are broken by `executor_id` ascending.
    pub score: f64,
}

/// One reason an executor could not satisfy the spec.
///
/// Returned inside [`PlacementError::NoMatchingExecutor`] as part of
/// the deduplicated union of failures across every considered
/// executor. The `reason` is a human-readable English sentence
/// suitable for surfacing directly in operator-facing error
/// messages (see Executor Enrollment §6.8 example).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct UnmetFeatureReason {
    /// Name of the feature that the requirement targeted.
    pub name: FeatureName,
    /// Human-readable explanation. One of:
    /// * `"no executor advertises this feature"`
    /// * `"version mismatch (advertised <v>, required <req>)"`
    /// * `"attribute mismatch on key '<k>'"`
    /// * `"health not Available (Degraded|Unavailable: <reason>)"`
    /// * `"scope shape mismatch"`
    /// * `"scope PerSessionAccount capacity exhausted"`
    pub reason: String,
}

/// Phase E.2: typed placement request consumed by the session-launch
/// path.
///
/// Today the matcher takes a bare `&[RequiredFeature]`.  E.2 adds a
/// typed request wrapper so callers (the REST server's session-launch
/// handler, the daemon's adapter-spawn path) populate it from the
/// bound install's manifest capabilities (parsed by E.1's
/// `ah-ampa-manifest`) and feed it through the same matcher entry
/// point.  The struct stays open for future fields (resource hints,
/// tenant scoping) without breaking the existing
/// [`ExecutorPlacementMatcher::find_candidates`] signature.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionPlacementRequest {
    /// The required executor features pulled from the bound adapter
    /// manifest's `capabilities.required_executor_features` block (E.1
    /// of AMPA v1.1).  Empty for adapters with no constraints (the v1
    /// default).
    #[serde(default)]
    pub required_executor_features: Vec<RequiredFeature>,
}

impl SessionPlacementRequest {
    /// Build a request from the parsed required-feature list.
    pub fn new(required_executor_features: Vec<RequiredFeature>) -> Self {
        Self {
            required_executor_features,
        }
    }

    /// Trivial constraint set — every executor with any advertised
    /// inventory satisfies the request.
    pub fn is_unconstrained(&self) -> bool {
        self.required_executor_features.is_empty()
    }
}

/// Org/Team separation OT5: the org + active-team scope the matcher filters
/// candidate executors by.
///
/// When a matcher is built [`ExecutorPlacementMatcher::with_scope`], candidate
/// enumeration is restricted to executors **enrolled for `org_id`** (a
/// non-revoked `issued_svids` row keyed by `vm_id == executor_id`,
/// `tenant == org_id`) that additionally satisfy the team predicate:
///
/// * `team_id == None` (org-level operator) ⇒ every executor enrolled for the
///   org is a candidate.
/// * `team_id == Some(t)` ⇒ the executor is **ORG-ENROLLED** (its enrollment
///   `team_id` is NULL), **team-enrolled for `t`** (enrollment `team_id == t`),
///   or **authorized-for-`t`** (an `executor_team_authorizations` row grants it).
///
/// Without a scope the matcher enumerates every executor with advertised
/// inventory (the pre-OT5 no-filter behavior), so existing callers are
/// unaffected.
/// Fleet Connect M1 (§2.4.5) layers an **owner** predicate on top of the team
/// predicate above. A self-enrolled executor carries `issued_svids.owner_user_id`;
/// such an executor is a candidate only when
///
/// * the requesting principal **is** its owner, or
/// * it has been **widened** — an `executor_team_authorizations` row grants it
///   to a team the requesting principal is a live member of (`ah enroll share
///   --team <id>`).
///
/// An executor with a NULL `owner_user_id` (every operator and cloud-VM
/// enrollment) is unaffected. A scope with no `requesting_user_id` excludes
/// every owner-scoped executor, which is the fail-closed direction: a caller
/// that cannot name a principal cannot borrow someone's laptop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementScope {
    /// The org (RLS isolation boundary) the candidate must be enrolled for.
    pub org_id: String,
    /// The active team refinement, or `None` for org-level selection.
    pub team_id: Option<String>,
    /// The principal the session is being placed for. `None` ⇒ no owner-scoped
    /// executor is a candidate.
    pub requesting_user_id: Option<String>,
}

impl PlacementScope {
    /// Org-level scope (no active team): every executor enrolled for the org.
    pub fn org(org_id: impl Into<String>) -> Self {
        Self {
            org_id: org_id.into(),
            team_id: None,
            requesting_user_id: None,
        }
    }

    /// Team-scoped selection: org-enrolled OR team-enrolled-for-team OR
    /// authorized-for-team executors.
    pub fn team(org_id: impl Into<String>, team_id: impl Into<String>) -> Self {
        Self {
            org_id: org_id.into(),
            team_id: Some(team_id.into()),
            requesting_user_id: None,
        }
    }

    /// Name the principal the session is being placed for, unlocking that
    /// principal's own self-enrolled executors (and any that have been widened
    /// to a team they belong to).
    pub fn for_user(mut self, user_id: impl Into<String>) -> Self {
        self.requesting_user_id = Some(user_id.into());
        self
    }
}

/// The owner predicate, shared verbatim by every scoped branch of
/// `list_executor_ids` so they can never drift apart. It expects two
/// bindings in order: the requesting user id (twice — once for the direct
/// ownership test, once for the live-team-membership test).
///
/// `team_members.status = 'active'` is part of the grant: widening an
/// enrollment to a team must stop taking effect for a person the moment that
/// person is removed from the team, without anyone having to revisit the
/// `executor_team_authorizations` row.
const OWNER_SCOPE_PREDICATE: &str = r#"
                           AND (
                                s.owner_user_id IS NULL
                             OR s.owner_user_id = ?
                             OR EXISTS (
                                    SELECT 1
                                      FROM executor_team_authorizations a
                                      JOIN team_members tm
                                        ON tm.team_id = a.team_id
                                       AND tm.org_id = a.org_id
                                     WHERE a.executor_id = ef.executor_id
                                       AND CAST(a.org_id AS TEXT) = s.tenant
                                       AND tm.user_id = ?
                                       AND tm.status = 'active'
                                )
                           )
"#;

/// Executor-Enrollment §3.1.1: an executor that holds a live session-scoped
/// issuance is a per-session VM, never a placement candidate. The enrollment
/// service never lets one executor id hold live issuances of both scopes, so
/// this excludes exactly the session VMs. It expects one binding, the org.
const NOT_A_SESSION_VM_PREDICATE: &str = r#"
                    AND NOT EXISTS (
                        SELECT 1 FROM issued_svids x
                         WHERE x.vm_id = ef.executor_id
                           AND x.tenant = ?
                           AND x.revoked_at IS NULL
                           AND x.scope = 'session'
                    )
"#;

/// The candidate side of every scoped enumeration: an executor qualifies for
/// placement only through an issuance of its organization's fleet, never
/// through a per-session VM's session-scoped one (Executor-Enrollment
/// §3.1.1). Appended inside an `issued_svids s` predicate; no bindings.
const FLEET_SCOPE_PREDICATE: &str = r#"
                           AND s.scope = 'executor'
"#;

/// Whether the Fleet Connect M1 (§2.4.5) owner predicate admits `executor_id`
/// for `requesting_user_id` in `org_id`: the executor has no live
/// owner-scoped issuance, or one owned by the requesting user, or one widened
/// to a team the user is a live member of. The same predicate the scoped
/// candidate enumeration applies ([`OWNER_SCOPE_PREDICATE`]), for an executor
/// that has no advertised inventory to enumerate (a hosted placement starts
/// from the organization's connected executors, not from its inventory).
///
/// `requesting_user_id = None` admits only executors with no live owner-scoped
/// issuance: a caller that cannot name a principal cannot borrow someone's
/// laptop. A per-session VM (a live session-scoped issuance) is never
/// admitted, for anyone (Executor-Enrollment §3.1.1). Runs on `conn`, normally
/// the organization's signed transaction.
pub async fn owner_admits_executor_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    executor_id: &str,
    requesting_user_id: Option<&str>,
) -> Result<bool> {
    let sql = portable_conn(
        conn,
        &format!(
            r#"
            SELECT CAST(CASE
                     WHEN EXISTS (
                         SELECT 1 FROM issued_svids s
                          WHERE s.vm_id = ef.executor_id
                            AND s.tenant = ?
                            AND s.revoked_at IS NULL
                            AND s.scope = 'session'
                     ) THEN 0
                     WHEN NOT EXISTS (
                         SELECT 1 FROM issued_svids s
                          WHERE s.vm_id = ef.executor_id
                            AND s.tenant = ?
                            AND s.revoked_at IS NULL
                            AND s.owner_user_id IS NOT NULL
                     ) THEN 1
                     WHEN EXISTS (
                         SELECT 1 FROM issued_svids s
                          WHERE s.vm_id = ef.executor_id
                            AND s.tenant = ?
                            AND s.revoked_at IS NULL
                            {OWNER_SCOPE_PREDICATE}
                     ) THEN 1
                     ELSE 0
                   END AS BIGINT) AS admitted
              FROM (SELECT CAST(? AS TEXT) AS executor_id) ef
            "#
        ),
    );
    let admitted: i64 = sqlx::query(&sql)
        .bind(org_id)
        .bind(org_id)
        .bind(org_id)
        .bind(requesting_user_id)
        .bind(requesting_user_id)
        .bind(executor_id)
        .fetch_one(&mut *conn)
        .await?
        .try_get("admitted")?;
    Ok(admitted == 1)
}

/// How the managed-host rules of Executor-Enrollment §3.1.1 (K2, decisions
/// D4 and D6) answer for one executor and one principal
/// ([`managed_host_admission_on`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedHostAdmission {
    /// The executor holds no managed-class issuance: a personal, BYO or
    /// operator executor, placed by the standard rules alone.
    NotManaged,
    /// A managed host that may take this principal's work.
    Admitted,
    /// A managed host bound to another principal: not a candidate, and not a
    /// refusal worth reporting (it is someone else's host, like a teammate's
    /// self-enrolled laptop).
    OtherPrincipal,
    /// A managed host that takes nobody's work as it stands.
    Refused(ManagedHostRefusal),
}

/// Why a managed host takes no hosted work ([`ManagedHostAdmission::Refused`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedHostRefusal {
    /// D6: a Windows managed host takes hosted work only while bound to a
    /// single principal, until the Windows guest runtime exists (K4).
    WindowsHostNotSinglePrincipal,
    /// A multi-principal managed host whose session account can become root
    /// (or may: `unknown`) runs its sessions on the host itself, where any of
    /// them could read the host's identity and receive another principal's
    /// work. It must run each session in a guest of its own (D2, K2c).
    SessionsNotIsolated,
}

impl ManagedHostRefusal {
    /// The stable, machine-readable code of the `409` a refused placement
    /// answers with.
    pub fn code(self) -> &'static str {
        match self {
            ManagedHostRefusal::WindowsHostNotSinglePrincipal => {
                "managed_windows_host_not_single_principal"
            }
            ManagedHostRefusal::SessionsNotIsolated => "managed_host_sessions_not_isolated",
        }
    }

    /// One sentence for the refusal's detail.
    pub fn detail(self) -> &'static str {
        match self {
            ManagedHostRefusal::WindowsHostNotSinglePrincipal => {
                "a Windows managed executor takes hosted work only while it is bound to a single \
                 principal"
            }
            ManagedHostRefusal::SessionsNotIsolated => {
                "a managed executor that serves more than one principal takes hosted work only \
                 when each session runs in a guest of its own or its session account cannot \
                 become root"
            }
        }
    }
}

/// The managed-host rules of Executor-Enrollment §3.1.1 (K2, decisions D4 and
/// D6) for `executor_id` of `org_id` and the principal `requesting_user_id`.
///
/// They apply only to an executor whose live executor-scoped issuance is
/// managed-class: the class the platform mints into a managed host's
/// enrollment token, which no executor can claim and no renewal adds
/// ([`crate::ManagedExecutorClass`]). Every other executor is
/// [`ManagedHostAdmission::NotManaged`], placed exactly as before (owner
/// decision of 2026-10-26: personal, BYO and operator hosts are unaffected).
/// For a managed host:
///
/// - bound to a single principal: that principal's work only (no team
///   widening applies); anyone else's is [`ManagedHostAdmission::OtherPrincipal`];
/// - otherwise (multi-principal), on Windows: refused (D6);
/// - otherwise admitted only when its `Hello` says each session runs in a
///   guest of its own (`session.shape = guest`) or its session account cannot
///   become root (`session.root_access = no`). The `Hello` is trusted here
///   because the issuance is managed-class (D4).
///
/// Runs on `conn`, normally the organization's signed transaction.
pub async fn managed_host_admission_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    executor_id: &str,
    requesting_user_id: Option<&str>,
) -> Result<ManagedHostAdmission> {
    use ah_domain_types::executor_features::{
        session_root::{SessionRootAccess, SessionRootReport},
        session_shape::SessionShape,
    };

    let Some((class, owner)) =
        crate::IssuedSvidStore::live_managed_class_on(conn, org_id, executor_id).await?
    else {
        return Ok(ManagedHostAdmission::NotManaged);
    };
    if class.single_principal {
        let bound_here = matches!(
            (owner.as_deref(), requesting_user_id),
            (Some(owner), Some(user)) if owner == user
        );
        return Ok(if bound_here {
            ManagedHostAdmission::Admitted
        } else {
            ManagedHostAdmission::OtherPrincipal
        });
    }
    if class.os == crate::ManagedHostOs::Windows {
        return Ok(ManagedHostAdmission::Refused(
            ManagedHostRefusal::WindowsHostNotSinglePrincipal,
        ));
    }
    let features =
        ExecutorFeaturesStore::list_for_executor_of_org_on(conn, executor_id, org_id).await?;
    let isolated = SessionShape::from_features(&features) == SessionShape::Guest
        || SessionRootReport::from_features(&features).access == SessionRootAccess::No;
    Ok(if isolated {
        ManagedHostAdmission::Admitted
    } else {
        ManagedHostAdmission::Refused(ManagedHostRefusal::SessionsNotIsolated)
    })
}

/// Which of the two candidate-enumeration filters a [`PlacementScope`] is being
/// applied as.
///
/// The two answer different questions and neither subsumes the other, which is
/// why they are distinct rather than one predicate with a flag:
///
/// * [`ScopeFilter::Enrollment`] asks "is this executor part of the scope's
///   fleet at all?". An executor with **no** enrollment row for the org is not a
///   candidate, and that exclusion is what makes OT5's cross-org isolation hold.
/// * [`ScopeFilter::OwnerOnly`] asks only "is this executor someone ELSE's
///   personal machine?" (Fleet Connect M1, Executor-Enrollment.md §2.4.5). An
///   executor with no enrollment row is left alone, for the same reason
///   `ah_rest_server::placement::drop_executors_not_accepting_placements` keeps
///   an executor with no presence row: a deployment whose work runs on
///   locally-configured hosts produces no enrollment rows at all, and reading
///   "absent" as "somebody else's laptop" would refuse every placement in it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScopeFilter {
    /// OT5 org + team enumeration.
    Enrollment(PlacementScope),
    /// Fleet Connect M1 §2.4.5 owner scoping, and nothing else.
    OwnerOnly(PlacementScope),
}

/// Phase E.2: typed unmet-constraint kind.
///
/// The legacy [`UnmetFeatureReason`] embeds the failure as a
/// human-readable English sentence; the operator UI needs a typed
/// discriminant so it can render structured error messages (red
/// chip for "not advertised", yellow for "version mismatch", etc.)
/// without parsing the sentence.  The two are emitted side by side:
/// E.2 keeps [`UnmetFeatureReason`] (the M8.f wire shape) AND adds
/// the typed [`UnmetConstraint`] so consumers can pick either.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum UnmetConstraintKind {
    /// No executor advertises a feature with the required name.
    NotAdvertised,
    /// The advertised version does not satisfy the required range.
    VersionMismatch {
        /// The version the executor advertised.
        advertised: String,
        /// The version range the requirement asked for, rendered as a
        /// human-readable string (e.g. `">=1.0, <2.0"`).
        required: String,
    },
    /// One or more attribute constraints failed against the
    /// candidate's attribute bag.
    AttributeConstraintFailed {
        /// The attribute key the constraint targeted.
        key: String,
    },
    /// The advertised scope shape does not satisfy the requirement.
    /// (e.g. requirement asked for `Singleton` but the candidate
    /// advertises `PerSessionAccount`.)
    ScopeMismatch,
    /// The advertised health is not `Available` (Degraded or
    /// Unavailable, with the variant-supplied reason embedded).
    HealthUnavailable {
        /// `"degraded"` or `"unavailable"`.
        status: String,
        /// The reason string carried by the variant (or empty if
        /// not supplied).
        reason: String,
    },
}

/// Phase E.2: typed unmet-constraint entry.
///
/// Each `UnmetConstraint` pairs the feature name with a typed
/// [`UnmetConstraintKind`] so the operator UI / CLI can render the
/// failure without sentence parsing.  See [`explain_unmet_constraints`]
/// for how these aggregate into a per-executor breakdown.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct UnmetConstraint {
    /// Feature name the requirement targeted.
    pub feature_name: FeatureName,
    /// Typed failure kind.
    pub kind: UnmetConstraintKind,
}

/// Phase E.2: per-executor breakdown of typed unmet constraints.
///
/// Returned by [`ExecutorPlacementMatcher::explain_unmet_constraints`]
/// and consumed by the WebUI's executor-diagnose pane + the CLI's
/// `ah executors diagnose` subcommand.  Every connected executor is
/// listed; executors that satisfy every constraint appear with an
/// empty `unmet` vector so the renderer can show a checkmark.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExecutorUnmetReport {
    /// Identifier of the executor that was evaluated.
    pub executor_id: String,
    /// Typed constraints this executor failed.  Empty when the
    /// executor would have been a viable candidate.
    pub unmet: Vec<UnmetConstraint>,
}

/// Phase E.2: full diagnostic report.
///
/// Lists every connected executor and which (if any) constraints it
/// failed.  Stable order: by `executor_id` ascending.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExplainUnmetReport {
    /// Per-executor breakdown.  Stable order by `executor_id` ascending.
    pub executors: Vec<ExecutorUnmetReport>,
}

impl ExplainUnmetReport {
    /// Returns the IDs of executors that satisfy every constraint
    /// (their `unmet` vector is empty).
    pub fn viable_executor_ids(&self) -> Vec<String> {
        self.executors
            .iter()
            .filter(|e| e.unmet.is_empty())
            .map(|e| e.executor_id.clone())
            .collect()
    }

    /// Returns `true` when no executor satisfies every constraint
    /// (the placement would fail).
    pub fn placement_would_fail(&self) -> bool {
        self.viable_executor_ids().is_empty()
    }
}

/// Errors surfaced by [`ExecutorPlacementMatcher::find_candidates`].
#[derive(Debug, thiserror::Error)]
pub enum PlacementError {
    /// No executor satisfied every requirement. `unmet` is the
    /// deduplicated union of reasons across every considered
    /// executor.
    #[error("no executor satisfies the required features ({} reason(s))", unmet.len())]
    NoMatchingExecutor {
        /// Distinct `(feature_name, reason_text)` failures across
        /// every considered executor. Stable order: sorted by
        /// `feature_name` ascending, then `reason` ascending.
        unmet: Vec<UnmetFeatureReason>,
    },
    /// Underlying [`ExecutorFeaturesStore`] error (DB row decoding,
    /// query failure, etc.). Treated as a 5xx by the REST surface.
    #[error("store error: {0}")]
    StoreError(String),
}

impl From<Error> for PlacementError {
    fn from(value: Error) -> Self {
        PlacementError::StoreError(value.to_string())
    }
}

// ---------------------------------------------------------------------
// InFlightSessionCounts
// ---------------------------------------------------------------------

/// Minimal in-process counter of "how many active sessions reference
/// `(executor_id, feature_name)`" for `PerSessionAccount` capacity.
///
/// M8.f ships the counter as a free-standing `DashMap`; M8.g wires
/// `increment` into the scheduler's session-start path and `decrement`
/// into the session-end path. The matcher consumes the counter
/// read-only during candidate evaluation.
///
/// The counter is process-local — across-process accounting (e.g. two
/// access points sharing a single Singleton iMessage account) is out
/// of scope for M8.f and tracked in the M8.g follow-up notes.
#[derive(Default, Debug)]
pub struct InFlightSessionCounts {
    inner: DashMap<(String, String), u32>,
}

impl InFlightSessionCounts {
    /// Construct an empty counter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Increment the count for `(executor_id, feature_name)`.
    pub fn increment(&self, executor_id: &str, feature_name: &FeatureName) {
        self.inner
            .entry((executor_id.to_string(), feature_name.as_str().to_string()))
            .and_modify(|c| *c = c.saturating_add(1))
            .or_insert(1);
    }

    /// Decrement the count for `(executor_id, feature_name)` (saturates at 0).
    ///
    /// A decrement on an absent or zero entry is a no-op, so the
    /// scheduler can be defensive about pairing up
    /// increment/decrement calls without worrying about underflow.
    pub fn decrement(&self, executor_id: &str, feature_name: &FeatureName) {
        let key = (executor_id.to_string(), feature_name.as_str().to_string());
        if let Some(mut entry) = self.inner.get_mut(&key) {
            *entry = entry.saturating_sub(1);
        }
    }

    /// Read the current count for `(executor_id, feature_name)`.
    /// Returns 0 when no entry exists.
    pub fn count(&self, executor_id: &str, feature_name: &FeatureName) -> u32 {
        self.inner
            .get(&(executor_id.to_string(), feature_name.as_str().to_string()))
            .map(|v| *v)
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------
// ExecutorPlacementMatcher
// ---------------------------------------------------------------------

/// Capability-aware placement matcher (M8.f).
///
/// Built on the existing [`ExecutorFeaturesStore`]. The matcher
/// holds no in-memory cache; every call re-queries the store so a
/// freshly persisted `Hello` is visible without invalidating
/// anything. This is acceptable because the per-executor row count
/// is bounded by the §6.8 canonical catalog (25 entries) plus a
/// small number of non-canonical entries, and the
/// `executor_features_name` covering index makes the "find
/// candidates" path one index scan per executor.
///
/// ## Hosted reads
///
/// On the hosted backend every relation the matcher reads is under forced
/// tenant row-level security (`executor_features`,
/// `executor_team_authorizations` and `team_members` on `org_id`,
/// `issued_svids` on `tenant`). A hosted caller therefore runs the matcher on
/// the requesting organization's signed transaction
/// ([`crate::Database::begin_tenant_tx`]) with [`Self::find_candidates_on`];
/// every query of one placement then runs on that one connection, so it sees
/// exactly that organization's rows and nothing is read on a side connection
/// while the transaction is open. The pool entry points
/// ([`Self::find_candidates`], [`Self::explain_unmet_constraints`]) run the
/// same code on one pooled connection with no org context: correct locally,
/// and on the hosted request pool they see no inventory at all. Every pool
/// entry point has an `_on` form for the signed transaction
/// ([`Self::find_candidates_on`], [`Self::find_candidates_for_request_on`],
/// [`Self::explain_unmet_constraints_on`]).
///
/// The enrollment and widening predicates also name the org explicitly
/// (`issued_svids.tenant`, the authorization's `org_id`). The owner-only scope
/// ([`Self::with_owner_scope`], what session placement uses) deliberately keeps
/// an executor with no enrollment row in the org, so on the hosted backend it
/// is the inventory's org-keyed row security that removes every other org's
/// executor. That is why a hosted placement must read in the signed
/// transaction, never on the bare pool.
pub struct ExecutorPlacementMatcher<'pool> {
    pool: &'pool sqlx::AnyPool,
    in_flight_counts: Option<Arc<InFlightSessionCounts>>,
    /// Candidate-enumeration scope. `None` ⇒ enumerate every executor with
    /// advertised inventory (pre-OT5 no-filter behavior).
    scope: Option<ScopeFilter>,
}

impl<'pool> ExecutorPlacementMatcher<'pool> {
    /// Construct a matcher bound to the given pool.
    ///
    /// The store is rebuilt from the same pool internally so the
    /// matcher and the store share the same connection lifecycle.
    pub fn new(pool: &'pool sqlx::AnyPool) -> Self {
        Self {
            pool,
            in_flight_counts: None,
            scope: None,
        }
    }

    /// Restrict candidate enumeration to executors enrolled for the given org
    /// and (when set) active team (OT5). See [`PlacementScope`] for the exact
    /// "org-enrolled OR team-enrolled OR authorized-for-team" predicate.
    ///
    /// Without a scope the matcher enumerates every executor with advertised
    /// inventory, exactly as before OT5 (the documented no-filter behavior).
    pub fn with_scope(mut self, scope: PlacementScope) -> Self {
        self.scope = Some(ScopeFilter::Enrollment(scope));
        self
    }

    /// Apply **only** the owner half of the scope: Fleet Connect M1
    /// (Executor-Enrollment.md §2.4.5) "the resulting executor is created
    /// owner-scoped: placement only considers it for sessions whose requesting
    /// principal is its enrolling user, unless the user explicitly widens it
    /// with `ah enroll share --team <id>`".
    ///
    /// This is what a session-launch path wants, and [`Self::with_scope`] is
    /// not. `with_scope` answers "which executors belong to this org's fleet",
    /// so it drops every executor with no enrollment row — including every
    /// locally-configured host in a deployment that never enrolled anything,
    /// which would turn one milestone's owner check into a fleet-wide placement
    /// outage. This filter drops an executor only when the org has a live
    /// enrollment binding it to a **different** owner:
    ///
    /// * no live enrollment row for this org ⇒ kept (unchanged behaviour);
    /// * a live row with `owner_user_id IS NULL` (every operator and cloud-VM
    ///   enrollment) ⇒ kept;
    /// * a live row owned by the requesting principal, or widened to a team that
    ///   principal is a **live** member of ⇒ kept;
    /// * otherwise ⇒ dropped.
    ///
    /// A scope with no `requesting_user_id` keeps only the first two, which is
    /// the fail-closed direction: a caller that cannot name a principal cannot
    /// borrow somebody's laptop.
    ///
    /// `PlacementScope::team_id` takes no part here. §2.4.5's widening is
    /// authorized against the requesting principal's **live** team memberships
    /// (`team_members.status = 'active'`), not against whichever team the
    /// caller currently has selected, so honouring an active-team hint could
    /// only ever narrow a grant the spec states unconditionally.
    pub fn with_owner_scope(mut self, scope: PlacementScope) -> Self {
        self.scope = Some(ScopeFilter::OwnerOnly(scope));
        self
    }

    /// Attach an [`InFlightSessionCounts`] for `PerSessionAccount`
    /// capacity gating.
    ///
    /// Without a counter, the matcher treats every advertised
    /// `PerSessionAccount` feature as having unbounded headroom
    /// (suitable for tests that don't exercise the capacity path,
    /// and for the M8.f initial wire-up before the scheduler is
    /// connected in M8.g).
    pub fn with_in_flight_counts(mut self, counts: Arc<InFlightSessionCounts>) -> Self {
        self.in_flight_counts = Some(counts);
        self
    }

    /// Find every executor whose advertised feature inventory
    /// satisfies every entry in `required_features`.
    ///
    /// Returns an ordered candidate list (higher score first; ties
    /// broken by `executor_id` ascending) when at least one executor
    /// matches, or [`PlacementError::NoMatchingExecutor`] with the
    /// deduplicated union of failure reasons otherwise.
    ///
    /// An empty `required_features` slice is the identity filter:
    /// every executor that has at least one row in `executor_features`
    /// is returned as a candidate (since "satisfies all of zero
    /// requirements" is trivially true).
    pub async fn find_candidates(
        &self,
        required_features: &[RequiredFeature],
    ) -> std::result::Result<Vec<PlacementCandidate>, PlacementError> {
        let mut conn = self.pool.acquire().await.map_err(Error::from)?;
        self.find_candidates_on(&mut conn, required_features).await
    }

    /// [`Self::find_candidates`] on a caller-owned connection, normally the
    /// requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]); see the type docs for why a
    /// hosted placement must use this form. Every query runs on `conn`.
    pub async fn find_candidates_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        required_features: &[RequiredFeature],
    ) -> std::result::Result<Vec<PlacementCandidate>, PlacementError> {
        let executor_ids = self.list_executor_ids_on(conn).await?;

        let mut candidates: Vec<PlacementCandidate> = Vec::new();
        // Deduplicate failure reasons across every executor.
        // BTreeSet would do, but a Vec is fine at our scale (≤ a
        // few hundred reasons) and avoids pulling Ord into
        // UnmetFeatureReason's API.
        let mut unmet_seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        let mut unmet: Vec<UnmetFeatureReason> = Vec::new();

        // Executor-Enrollment §3.1.1, K2 (D4, D6): a scoped placement names its
        // organization and principal, and the managed-host rules apply to a
        // managed-class executor among the candidates.
        let managed_scope = self.scope.as_ref().map(|scope| match scope {
            ScopeFilter::Enrollment(scope) | ScopeFilter::OwnerOnly(scope) => scope,
        });

        for executor_id in executor_ids {
            if let Some(scope) = managed_scope {
                match managed_host_admission_on(
                    conn,
                    &scope.org_id,
                    &executor_id,
                    scope.requesting_user_id.as_deref(),
                )
                .await?
                {
                    ManagedHostAdmission::NotManaged | ManagedHostAdmission::Admitted => {}
                    ManagedHostAdmission::OtherPrincipal => continue,
                    ManagedHostAdmission::Refused(refusal) => {
                        let reason = UnmetFeatureReason {
                            name: FeatureName::new(
                                ah_domain_types::executor_features::session_shape::FEATURE,
                            )
                            .expect("`session.shape` is a well-formed feature name"),
                            reason: format!("{}: {}", refusal.code(), refusal.detail()),
                        };
                        if unmet_seen
                            .insert((reason.name.as_str().to_string(), reason.reason.clone()))
                        {
                            unmet.push(reason);
                        }
                        continue;
                    }
                }
            }
            let advertised =
                ExecutorFeaturesStore::list_for_executor_on(conn, &executor_id).await?;
            let mut rejected = false;

            for required in required_features {
                if let Some(reason) = evaluate_requirement(
                    &executor_id,
                    required,
                    &advertised,
                    self.in_flight_counts.as_deref(),
                ) {
                    rejected = true;
                    let key = (reason.name.as_str().to_string(), reason.reason.clone());
                    if unmet_seen.insert(key) {
                        unmet.push(reason);
                    }
                }
            }

            if !rejected {
                candidates.push(PlacementCandidate {
                    executor_id,
                    score: 1.0,
                });
            }
        }

        if candidates.is_empty() && !required_features.is_empty() {
            // Sort the unmet list for a stable error shape: by
            // feature name ascending, then by reason text ascending.
            unmet.sort_by(|a, b| {
                a.name.as_str().cmp(b.name.as_str()).then_with(|| a.reason.cmp(&b.reason))
            });
            return Err(PlacementError::NoMatchingExecutor { unmet });
        }

        // Sort candidates: score desc, then executor_id asc.
        candidates.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.executor_id.cmp(&b.executor_id))
        });
        Ok(candidates)
    }

    /// Phase E.2: typed wrapper around [`Self::find_candidates`] that
    /// accepts a [`SessionPlacementRequest`].
    ///
    /// Same semantics as the bare-slice entry point — the wrapper is
    /// the API the install-time placement service / session-launch
    /// path call so the typed request struct flows end-to-end.
    pub async fn find_candidates_for_request(
        &self,
        request: &SessionPlacementRequest,
    ) -> std::result::Result<Vec<PlacementCandidate>, PlacementError> {
        self.find_candidates(&request.required_executor_features).await
    }

    /// [`Self::find_candidates_for_request`] on a caller-owned connection,
    /// normally the requesting organization's signed transaction (see
    /// [`Self::find_candidates_on`]).
    pub async fn find_candidates_for_request_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        request: &SessionPlacementRequest,
    ) -> std::result::Result<Vec<PlacementCandidate>, PlacementError> {
        self.find_candidates_on(conn, &request.required_executor_features).await
    }

    /// Phase E.2: per-executor diagnostic report.
    ///
    /// Returns the typed [`ExplainUnmetReport`] enumerating every
    /// connected executor and the constraints (if any) it failed.
    /// Consumed by the WebUI's "why can't this install be placed?"
    /// pane and the CLI's `ah executors diagnose` subcommand.
    ///
    /// Unlike [`Self::find_candidates`], this method never fails with
    /// `NoMatchingExecutor` — even when no executor matches, the
    /// report itself is the answer (every executor listed with its
    /// failures).  Store-level IO errors still propagate as
    /// [`PlacementError::StoreError`].
    pub async fn explain_unmet_constraints(
        &self,
        request: &SessionPlacementRequest,
    ) -> std::result::Result<ExplainUnmetReport, PlacementError> {
        let mut conn = self.pool.acquire().await.map_err(Error::from)?;
        self.explain_unmet_constraints_on(&mut conn, request).await
    }

    /// [`Self::explain_unmet_constraints`] on a caller-owned connection,
    /// normally the requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]); see the type docs for why a
    /// hosted report must use this form. Every query runs on `conn`, so on the
    /// hosted backend the report lists that organization's executors only.
    pub async fn explain_unmet_constraints_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        request: &SessionPlacementRequest,
    ) -> std::result::Result<ExplainUnmetReport, PlacementError> {
        let executor_ids = self.list_executor_ids_on(conn).await?;
        let mut executors: Vec<ExecutorUnmetReport> = Vec::with_capacity(executor_ids.len());

        for executor_id in executor_ids {
            let advertised =
                ExecutorFeaturesStore::list_for_executor_on(conn, &executor_id).await?;
            let mut unmet: Vec<UnmetConstraint> = Vec::new();
            for required in &request.required_executor_features {
                if let Some(kind) = evaluate_requirement_typed(
                    &executor_id,
                    required,
                    &advertised,
                    self.in_flight_counts.as_deref(),
                ) {
                    unmet.push(UnmetConstraint {
                        feature_name: required.name.clone(),
                        kind,
                    });
                }
            }
            executors.push(ExecutorUnmetReport { executor_id, unmet });
        }

        Ok(ExplainUnmetReport { executors })
    }

    /// Enumerate every executor that currently has at least one row
    /// in `executor_features`. Returns IDs in ascending order for
    /// deterministic candidate enumeration.
    ///
    /// When an OT5 [`PlacementScope`] is attached with
    /// [`ExecutorPlacementMatcher::with_scope`], the set is additionally
    /// filtered to executors enrolled for the scope's org that satisfy the team
    /// predicate (org-enrolled OR team-enrolled-for-team OR authorized-for-team).
    /// When it is attached with
    /// [`ExecutorPlacementMatcher::with_owner_scope`] only the §2.4.5 owner
    /// predicate applies.
    ///
    /// Every query runs on `conn` (see the type docs).
    async fn list_executor_ids_on(&self, conn: &mut sqlx::AnyConnection) -> Result<Vec<String>> {
        let rows = match &self.scope {
            // Pre-OT5 no-filter path: every executor with advertised inventory.
            None => {
                let sql = r#"
                    SELECT DISTINCT executor_id
                    FROM executor_features
                    ORDER BY executor_id ASC
                "#;
                sqlx::query(sql).fetch_all(&mut *conn).await?
            }
            // Fleet Connect M1 §2.4.5: owner scoping and nothing else. See
            // [`ExecutorPlacementMatcher::with_owner_scope`] for why an executor
            // with no enrollment row in this org survives this filter while the
            // OT5 branches below drop it.
            Some(ScopeFilter::OwnerOnly(PlacementScope {
                org_id,
                team_id: _,
                requesting_user_id,
            })) => {
                let sql = portable_conn(
                    conn,
                    &format!(
                        r#"
                    SELECT DISTINCT ef.executor_id
                    FROM executor_features ef
                    WHERE (NOT EXISTS (
                        SELECT 1 FROM issued_svids s
                         WHERE s.vm_id = ef.executor_id
                           AND s.tenant = ?
                           AND s.revoked_at IS NULL
                           AND s.owner_user_id IS NOT NULL
                    )
                       OR EXISTS (
                        SELECT 1 FROM issued_svids s
                         WHERE s.vm_id = ef.executor_id
                           AND s.tenant = ?
                           AND s.revoked_at IS NULL
                           {OWNER_SCOPE_PREDICATE}
                    ))
                    {NOT_A_SESSION_VM_PREDICATE}
                    ORDER BY ef.executor_id ASC
                    "#
                    ),
                );
                sqlx::query(&sql)
                    .bind(org_id)
                    .bind(org_id)
                    .bind(requesting_user_id.as_deref())
                    .bind(requesting_user_id.as_deref())
                    .bind(org_id)
                    .fetch_all(&mut *conn)
                    .await?
            }
            // Org-level scope: every executor enrolled for the org (a live,
            // non-revoked issuance keyed by vm_id == executor_id).
            Some(ScopeFilter::Enrollment(PlacementScope {
                org_id,
                team_id: None,
                requesting_user_id,
            })) => {
                let sql = portable_conn(
                    conn,
                    &format!(
                        r#"
                    SELECT DISTINCT ef.executor_id
                    FROM executor_features ef
                    WHERE EXISTS (
                        SELECT 1 FROM issued_svids s
                         WHERE s.vm_id = ef.executor_id
                           AND s.tenant = ?
                           AND s.revoked_at IS NULL
                           {FLEET_SCOPE_PREDICATE}
                           {OWNER_SCOPE_PREDICATE}
                    )
                    ORDER BY ef.executor_id ASC
                    "#
                    ),
                );
                sqlx::query(&sql)
                    .bind(org_id)
                    .bind(requesting_user_id.as_deref())
                    .bind(requesting_user_id.as_deref())
                    .fetch_all(&mut *conn)
                    .await?
            }
            // Team-scoped selection: org-enrolled (enrollment team NULL) OR
            // team-enrolled for the active team OR authorized-for-team via
            // executor_team_authorizations.
            Some(ScopeFilter::Enrollment(PlacementScope {
                org_id,
                team_id: Some(team_id),
                requesting_user_id,
            })) => {
                let sql = portable_conn(
                    conn,
                    &format!(
                        r#"
                    SELECT DISTINCT ef.executor_id
                    FROM executor_features ef
                    WHERE EXISTS (
                        SELECT 1 FROM issued_svids s
                         WHERE s.vm_id = ef.executor_id
                           AND s.tenant = ?
                           AND s.revoked_at IS NULL
                           {FLEET_SCOPE_PREDICATE}
                           AND (
                                s.team_id IS NULL
                             OR s.team_id = ?
                             OR EXISTS (
                                    SELECT 1 FROM executor_team_authorizations a
                                     WHERE a.executor_id = ef.executor_id
                                       AND CAST(a.org_id AS TEXT) = ?
                                       AND a.team_id = ?
                                )
                           )
                           {OWNER_SCOPE_PREDICATE}
                    )
                    ORDER BY ef.executor_id ASC
                    "#
                    ),
                );
                sqlx::query(&sql)
                    .bind(org_id)
                    .bind(team_id)
                    .bind(org_id)
                    .bind(team_id)
                    .bind(requesting_user_id.as_deref())
                    .bind(requesting_user_id.as_deref())
                    .fetch_all(&mut *conn)
                    .await?
            }
        };
        rows.iter().map(|r| Ok(r.try_get::<String, _>("executor_id")?)).collect()
    }
}

// ---------------------------------------------------------------------
// Per-requirement evaluation
// ---------------------------------------------------------------------

/// Returns `Some(reason)` when `advertised` fails to satisfy
/// `required`, or `None` when the requirement is met.
///
/// The order of checks mirrors the §6.8 placement-function pseudo-code:
/// name → version → attributes → health → scope shape → scope capacity.
fn evaluate_requirement(
    executor_id: &str,
    required: &RequiredFeature,
    advertised: &[ah_domain_types::executor_features::FeatureDescriptor],
    in_flight: Option<&InFlightSessionCounts>,
) -> Option<UnmetFeatureReason> {
    let Some(feature) = advertised.iter().find(|f| f.name == required.name) else {
        return Some(UnmetFeatureReason {
            name: required.name.clone(),
            reason: "no advertised feature with this name".to_string(),
        });
    };

    // Version check (mirrors RequiredFeature::matches semantics but
    // produces a human-readable reason).
    match semver::Version::parse(&feature.version) {
        Ok(v) => {
            if !required.version_req.matches(&v) {
                return Some(UnmetFeatureReason {
                    name: required.name.clone(),
                    reason: format!(
                        "version mismatch (advertised {}, required {})",
                        feature.version, required.version_req
                    ),
                });
            }
        }
        Err(_) => {
            return Some(UnmetFeatureReason {
                name: required.name.clone(),
                reason: format!(
                    "advertised version is not valid semver: {:?}",
                    feature.version
                ),
            });
        }
    }

    // Attribute constraints — first failing constraint wins.
    for constraint in &required.attribute_constraints {
        if !constraint_matches(constraint, &feature.attributes) {
            return Some(UnmetFeatureReason {
                name: required.name.clone(),
                reason: format!("attribute mismatch on key '{}'", constraint_key(constraint)),
            });
        }
    }

    // Health: M8.f requires Available. Degraded/Unavailable executors
    // are rejected with the variant's reason embedded for operator
    // clarity. Future milestones may make "degraded acceptable" an
    // opt-in policy.
    match &feature.health {
        FeatureHealth::Available => {}
        FeatureHealth::Degraded { reason } => {
            return Some(UnmetFeatureReason {
                name: required.name.clone(),
                reason: format!("health not Available (Degraded: {})", reason),
            });
        }
        FeatureHealth::Unavailable { reason } => {
            return Some(UnmetFeatureReason {
                name: required.name.clone(),
                reason: format!("health not Available (Unavailable: {})", reason),
            });
        }
    }

    // Scope shape check (static) plus PerSessionAccount capacity
    // check (dynamic). The shape check goes first so an operator
    // sees "wrong shape" before "capacity exhausted" when both apply.
    if let Some(required_scope) = &required.scope_required {
        if !scope_shape_compatible(&feature.scope, required_scope) {
            return Some(UnmetFeatureReason {
                name: required.name.clone(),
                reason: "scope shape mismatch".to_string(),
            });
        }
    }
    if let FeatureScope::PerSessionAccount { max_concurrent } = &feature.scope {
        if let Some(counter) = in_flight {
            let used = counter.count(executor_id, &feature.name);
            if used >= u32::from(*max_concurrent) {
                return Some(UnmetFeatureReason {
                    name: required.name.clone(),
                    reason: format!(
                        "scope PerSessionAccount capacity exhausted ({}/{} sessions)",
                        used, max_concurrent
                    ),
                });
            }
        }
    }

    None
}

/// Phase E.2: typed counterpart to [`evaluate_requirement`].
///
/// Returns the typed [`UnmetConstraintKind`] (the discriminant the
/// WebUI / CLI renderer consumes) instead of a free-form English
/// sentence.  The two evaluators share semantics — the mismatch is
/// only in the return type — so a future refactor could collapse them.
/// For E.2 we ship both so the existing M8.f wire shape
/// (`UnmetFeatureReason` string sentences) and the new typed shape
/// stay in lockstep.
fn evaluate_requirement_typed(
    executor_id: &str,
    required: &RequiredFeature,
    advertised: &[FeatureDescriptor],
    in_flight: Option<&InFlightSessionCounts>,
) -> Option<UnmetConstraintKind> {
    let Some(feature) = advertised.iter().find(|f| f.name == required.name) else {
        return Some(UnmetConstraintKind::NotAdvertised);
    };

    match semver::Version::parse(&feature.version) {
        Ok(v) => {
            if !required.version_req.matches(&v) {
                return Some(UnmetConstraintKind::VersionMismatch {
                    advertised: feature.version.clone(),
                    required: required.version_req.to_string(),
                });
            }
        }
        Err(_) => {
            // Treat a non-semver advertised version as a version
            // mismatch — the matcher can't reason about it.
            return Some(UnmetConstraintKind::VersionMismatch {
                advertised: feature.version.clone(),
                required: required.version_req.to_string(),
            });
        }
    }

    for constraint in &required.attribute_constraints {
        if !constraint_matches(constraint, &feature.attributes) {
            return Some(UnmetConstraintKind::AttributeConstraintFailed {
                key: constraint_key(constraint).to_string(),
            });
        }
    }

    match &feature.health {
        FeatureHealth::Available => {}
        FeatureHealth::Degraded { reason } => {
            return Some(UnmetConstraintKind::HealthUnavailable {
                status: "degraded".to_string(),
                reason: reason.clone(),
            });
        }
        FeatureHealth::Unavailable { reason } => {
            return Some(UnmetConstraintKind::HealthUnavailable {
                status: "unavailable".to_string(),
                reason: reason.clone(),
            });
        }
    }

    if let Some(required_scope) = &required.scope_required {
        if !scope_shape_compatible(&feature.scope, required_scope) {
            return Some(UnmetConstraintKind::ScopeMismatch);
        }
    }
    if let FeatureScope::PerSessionAccount { max_concurrent } = &feature.scope {
        if let Some(counter) = in_flight {
            let used = counter.count(executor_id, &feature.name);
            if used >= u32::from(*max_concurrent) {
                return Some(UnmetConstraintKind::ScopeMismatch);
            }
        }
    }

    None
}

/// Static scope-shape compatibility check.
///
/// Mirrors the semantics of the (private) `scope_compatible` helper
/// in `ah-domain-types::executor_features`. `Singleton` and
/// `SystemWide` must match exactly; `PerSessionAccount` is acceptable
/// when the candidate's `max_concurrent` is at least the requested
/// one (the dynamic capacity check happens separately in
/// [`evaluate_requirement`]).
fn scope_shape_compatible(candidate: &FeatureScope, required: &FeatureScope) -> bool {
    match (candidate, required) {
        (FeatureScope::SystemWide, FeatureScope::SystemWide) => true,
        (FeatureScope::Singleton, FeatureScope::Singleton) => true,
        (
            FeatureScope::PerSessionAccount {
                max_concurrent: cand,
            },
            FeatureScope::PerSessionAccount {
                max_concurrent: req,
            },
        ) => cand >= req,
        _ => false,
    }
}

/// Returns the attribute key targeted by a constraint, for error reporting.
fn constraint_key(c: &ah_domain_types::executor_features::AttributeConstraint) -> &str {
    use ah_domain_types::executor_features::AttributeConstraint::*;
    match c {
        Equals { key, .. } => key,
        OneOf { key, .. } => key,
        Contains { key, .. } => key,
    }
}

/// Local mirror of `AttributeConstraint::matches`, which is private
/// in `ah-domain-types`.
fn constraint_matches(
    c: &ah_domain_types::executor_features::AttributeConstraint,
    attributes: &std::collections::BTreeMap<String, serde_json::Value>,
) -> bool {
    use ah_domain_types::executor_features::AttributeConstraint::*;
    match c {
        Equals { key, value } => attributes.get(key).map(|v| v == value).unwrap_or(false),
        OneOf { key, values } => attributes
            .get(key)
            .map(|v| values.iter().any(|allowed| allowed == v))
            .unwrap_or(false),
        Contains { key, value } => match attributes.get(key) {
            Some(serde_json::Value::Array(items)) => items.iter().any(|item| item == value),
            _ => false,
        },
    }
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ah_domain_types::executor_features::{
        AttributeConstraint, FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
        RequiredFeature,
    };
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::{Database, PoolConfig};

    /// Open a fresh on-disk SQLite database in a tempdir (per-test
    /// file pattern, no `:memory:`). The tempdir is returned so it
    /// outlives the database.
    async fn fresh_db() -> (Database, TempDir) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join("placement.sqlite");
        let url = format!("sqlite:{}", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open sqlite database");
        (db, dir)
    }

    fn descriptor_for(
        name: &str,
        version: &str,
        attrs: Vec<(&str, serde_json::Value)>,
        scope: FeatureScope,
        health: FeatureHealth,
    ) -> FeatureDescriptor {
        let mut bag = BTreeMap::new();
        for (k, v) in attrs {
            bag.insert(k.to_string(), v);
        }
        FeatureDescriptor {
            name: FeatureName::new(name).expect("valid feature name"),
            version: version.to_string(),
            attributes: bag,
            scope,
            health,
        }
    }

    fn required(name: &str, req: &str) -> RequiredFeature {
        RequiredFeature {
            name: FeatureName::new(name).expect("valid feature name"),
            version_req: semver::VersionReq::parse(req).expect("valid version req"),
            attribute_constraints: vec![],
            scope_required: None,
        }
    }

    /// Two executors; A advertises browser.automation, B advertises
    /// vm.kvm. Required: browser.automation@>=1.0. Result: only A.
    #[tokio::test]
    async fn matcher_picks_matching_executor() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();
        store
            .replace_features(
                "executor-b",
                &[descriptor_for(
                    "vm.kvm",
                    "1.0.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();

        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let candidates = matcher
            .find_candidates(&[required("browser.automation", ">=1.0")])
            .await
            .expect("at least one candidate");
        assert_eq!(candidates.len(), 1, "exactly executor-a matches");
        assert_eq!(candidates[0].executor_id, "executor-a");
    }

    /// No executor advertises messaging.imessage. Required:
    /// messaging.imessage@>=1.0. Result: NoMatchingExecutor with a
    /// "no advertised feature with this name" reason.
    #[tokio::test]
    async fn matcher_no_matching_executor_with_unmet_reasons() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();

        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let err = matcher
            .find_candidates(&[required("messaging.imessage", ">=1.0")])
            .await
            .expect_err("no matching executor");

        match err {
            PlacementError::NoMatchingExecutor { unmet } => {
                assert_eq!(unmet.len(), 1);
                assert_eq!(unmet[0].name.as_str(), "messaging.imessage");
                assert!(
                    unmet[0].reason.contains("no advertised feature"),
                    "reason was {:?}",
                    unmet[0].reason
                );
            }
            other => panic!("unexpected error: {:?}", other),
        }
    }

    /// Executor advertises browser.automation@0.9. Required:
    /// >=1.0. Result: NoMatchingExecutor with a version-mismatch reason.
    #[tokio::test]
    async fn matcher_version_mismatch_recorded() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "browser.automation",
                    "0.9.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();

        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let err = matcher
            .find_candidates(&[required("browser.automation", ">=1.0")])
            .await
            .expect_err("version mismatch");

        match err {
            PlacementError::NoMatchingExecutor { unmet } => {
                assert_eq!(unmet.len(), 1);
                assert_eq!(unmet[0].name.as_str(), "browser.automation");
                assert!(
                    unmet[0].reason.contains("version mismatch"),
                    "reason was {:?}",
                    unmet[0].reason
                );
                assert!(unmet[0].reason.contains("0.9.0"));
            }
            other => panic!("unexpected error: {:?}", other),
        }
    }

    /// Executor advertises engines: ["firefox"]; required Contains "chromium".
    /// Result: NoMatchingExecutor with an attribute-mismatch reason.
    #[tokio::test]
    async fn matcher_attribute_mismatch_recorded() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    vec![("engines", json!(["firefox"]))],
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();

        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let req = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::Contains {
                key: "engines".to_string(),
                value: json!("chromium"),
            }],
            scope_required: None,
        };
        let err = matcher.find_candidates(&[req]).await.expect_err("attribute mismatch");
        match err {
            PlacementError::NoMatchingExecutor { unmet } => {
                assert_eq!(unmet.len(), 1);
                assert!(
                    unmet[0].reason.contains("attribute mismatch")
                        && unmet[0].reason.contains("engines"),
                    "reason was {:?}",
                    unmet[0].reason
                );
            }
            other => panic!("unexpected error: {:?}", other),
        }
    }

    /// Executor advertises browser.automation with health=Degraded.
    /// Required: browser.automation@>=1.0. Result: unmet with health reason.
    #[tokio::test]
    async fn matcher_health_not_available_recorded() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    vec![],
                    FeatureScope::SystemWide,
                    FeatureHealth::Degraded {
                        reason: "chromium crashed".to_string(),
                    },
                )],
            )
            .await
            .unwrap();

        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let err = matcher
            .find_candidates(&[required("browser.automation", ">=1.0")])
            .await
            .expect_err("health not available");
        match err {
            PlacementError::NoMatchingExecutor { unmet } => {
                assert_eq!(unmet.len(), 1);
                assert!(
                    unmet[0].reason.contains("health not Available")
                        && unmet[0].reason.contains("Degraded")
                        && unmet[0].reason.contains("chromium crashed"),
                    "reason was {:?}",
                    unmet[0].reason
                );
            }
            other => panic!("unexpected error: {:?}", other),
        }
    }

    /// Executor advertises messaging.imessage scope=PerSessionAccount{1}.
    /// in_flight_counts.increment once → next placement attempt fails
    /// with capacity-exhausted. After decrement, the placement succeeds.
    #[tokio::test]
    async fn matcher_per_session_account_capacity_at_cap() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "messaging.imessage",
                    "1.0.0",
                    vec![],
                    FeatureScope::PerSessionAccount { max_concurrent: 1 },
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();

        let counts = Arc::new(InFlightSessionCounts::new());
        let matcher =
            ExecutorPlacementMatcher::new(db.pool()).with_in_flight_counts(Arc::clone(&counts));

        // Before any in-flight session: the matcher returns A.
        let pre = matcher
            .find_candidates(&[required("messaging.imessage", ">=1.0")])
            .await
            .expect("at capacity-headroom: must match");
        assert_eq!(pre.len(), 1);
        assert_eq!(pre[0].executor_id, "executor-a");

        // Increment to 1, hitting the cap → matcher must reject.
        let feature_name = FeatureName::new("messaging.imessage").unwrap();
        counts.increment("executor-a", &feature_name);
        let err = matcher
            .find_candidates(&[required("messaging.imessage", ">=1.0")])
            .await
            .expect_err("at cap: must reject");
        match err {
            PlacementError::NoMatchingExecutor { unmet } => {
                assert_eq!(unmet.len(), 1);
                assert!(
                    unmet[0].reason.contains("capacity exhausted"),
                    "reason was {:?}",
                    unmet[0].reason
                );
            }
            other => panic!("unexpected error: {:?}", other),
        }

        // Decrement → capacity opens up again.
        counts.decrement("executor-a", &feature_name);
        let post = matcher
            .find_candidates(&[required("messaging.imessage", ">=1.0")])
            .await
            .expect("after decrement: must match again");
        assert_eq!(post.len(), 1);
        assert_eq!(post[0].executor_id, "executor-a");
    }

    /// Multiple matching executors → ordered by score desc, then
    /// executor_id asc. With score = 1.0 for every match, the order
    /// is purely lexicographic on `executor_id`. Stable across calls.
    #[tokio::test]
    async fn matcher_score_ordering_stable() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        for id in ["executor-c", "executor-a", "executor-b"] {
            store
                .replace_features(
                    id,
                    &[descriptor_for(
                        "browser.automation",
                        "1.0.0",
                        vec![],
                        FeatureScope::SystemWide,
                        FeatureHealth::Available,
                    )],
                )
                .await
                .unwrap();
        }

        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let first = matcher
            .find_candidates(&[required("browser.automation", ">=1.0")])
            .await
            .expect("all three match");
        let ids: Vec<_> = first.iter().map(|c| c.executor_id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                "executor-a".to_string(),
                "executor-b".to_string(),
                "executor-c".to_string()
            ],
            "candidates must be sorted by executor_id asc when scores tie"
        );

        let second = matcher
            .find_candidates(&[required("browser.automation", ">=1.0")])
            .await
            .expect("re-query returns the same set");
        assert_eq!(
            first, second,
            "the same call returns identical results across invocations"
        );
    }

    /// Empty `required_features` is the identity filter: every
    /// executor that has any advertised row is a candidate. Useful
    /// for "list every connected executor" callers.
    #[tokio::test]
    async fn matcher_empty_requirements_returns_all_executors() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        for id in ["executor-x", "executor-y"] {
            store
                .replace_features(
                    id,
                    &[descriptor_for(
                        "browser.automation",
                        "1.0.0",
                        vec![],
                        FeatureScope::SystemWide,
                        FeatureHealth::Available,
                    )],
                )
                .await
                .unwrap();
        }
        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let candidates = matcher.find_candidates(&[]).await.expect("identity filter");
        let ids: Vec<_> = candidates.iter().map(|c| c.executor_id.clone()).collect();
        assert_eq!(
            ids,
            vec!["executor-x".to_string(), "executor-y".to_string()]
        );
    }

    /// Unmet reasons are deduplicated across executors. Two
    /// executors that BOTH fail "no advertised feature with this
    /// name" for messaging.imessage yield ONE entry in the unmet
    /// list, not two.
    #[tokio::test]
    async fn matcher_unmet_reasons_deduplicated() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());
        for id in ["executor-a", "executor-b"] {
            store
                .replace_features(
                    id,
                    &[descriptor_for(
                        "browser.automation",
                        "1.0.0",
                        vec![],
                        FeatureScope::SystemWide,
                        FeatureHealth::Available,
                    )],
                )
                .await
                .unwrap();
        }
        let matcher = ExecutorPlacementMatcher::new(db.pool());
        let err = matcher
            .find_candidates(&[required("messaging.imessage", ">=1.0")])
            .await
            .expect_err("nobody advertises messaging.imessage");
        match err {
            PlacementError::NoMatchingExecutor { unmet } => {
                assert_eq!(unmet.len(), 1, "deduplicated across executors");
            }
            other => panic!("unexpected error: {:?}", other),
        }
    }

    #[test]
    fn in_flight_counts_basic() {
        let counts = InFlightSessionCounts::new();
        let name = FeatureName::new("messaging.imessage").unwrap();
        assert_eq!(counts.count("e1", &name), 0);
        counts.increment("e1", &name);
        counts.increment("e1", &name);
        assert_eq!(counts.count("e1", &name), 2);
        counts.decrement("e1", &name);
        assert_eq!(counts.count("e1", &name), 1);
        // Decrement on absent (different executor) is a no-op.
        counts.decrement("e2", &name);
        assert_eq!(counts.count("e2", &name), 0);
        // Saturating decrement at 0.
        counts.decrement("e1", &name);
        counts.decrement("e1", &name);
        assert_eq!(counts.count("e1", &name), 0);
    }
}
