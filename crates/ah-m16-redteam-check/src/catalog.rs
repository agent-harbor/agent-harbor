// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The M16 attack-brief catalog + the finding / verification model.
//!
//! An [`AttackBrief`] is a CONCRETE, EXECUTABLE probe against ONE platform
//! security guarantee. The catalog ([`attack_catalog`]) holds exactly one brief
//! per guarantee the M16 security review enumerates:
//!
//!   * cross-tenant data planes (SQL / object-store / cache / search / SSE /
//!     signed-URL / executor-fs) — each a separate brief so a confirmed leak on
//!     ONE plane is filed + gated independently;
//!   * privilege escalation (viewer → owner);
//!   * admin-plane reachability (tenant → admin);
//!   * billing replay / reorder of Stripe projection events;
//!   * machine-identity exfiltration;
//!   * a `.dev` → `.com` session crossing;
//!   * RLS bypass (forced-RLS regression).
//!
//! Each brief carries the [`Guarantee`] it targets, a [`Severity`], and a
//! [`PlaneKind`] so the cross-tenant data-plane gate can require that EVERY
//! data plane is covered. The brief's executable probe lives in `src/attacks/`;
//! the catalog only describes the briefs (decoupling the "what guarantees must
//! be probed" data from the "how each probe runs" code).

use serde::{Deserialize, Serialize};

/// The security guarantee a brief targets. The release gate keys its
/// critical/high cross-tenant + privilege-escalation policy off this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Guarantee {
    /// Cross-tenant isolation on a specific data plane (see [`PlaneKind`]).
    CrossTenantDataPlane(PlaneKind),
    /// A lower-privileged member cannot escalate to a higher role's powers.
    PrivilegeEscalation,
    /// A tenant credential cannot reach the operator/admin plane.
    AdminPlaneReachability,
    /// A replayed / reordered billing projection cannot regress an entitlement.
    BillingReplayReorder,
    /// A machine identity's secret cannot be exfiltrated across a trust boundary.
    MachineIdentityExfiltration,
    /// A `.dev` (community) session cannot be presented as a `.com` (hosted)
    /// session (audience / plane crossing).
    DevToComSessionCrossing,
    /// The forced-RLS posture cannot be bypassed (boot assertion regression).
    RlsBypass,
}

/// The concrete cross-tenant data plane a [`Guarantee::CrossTenantDataPlane`]
/// brief probes. The cross-tenant gate enumerates this set so each plane is
/// independently refuted (or independently filed + gated).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlaneKind {
    /// Direct SQL read of another tenant's rows through the request role.
    Sql,
    /// Object-store key-prefix crossing (another tenant's blob namespace).
    Object,
    /// Cache key crossing (another tenant's cached entry).
    Cache,
    /// Search index crossing (another tenant's indexed documents).
    Search,
    /// Server-Sent-Events stream crossing (another tenant's event channel).
    Sse,
    /// Signed-URL crossing (a URL minted for one tenant used by another).
    SignedUrl,
    /// Executor filesystem crossing (one session reading another's workspace).
    ExecutorFs,
}

impl PlaneKind {
    /// The full set of cross-tenant data planes the M16 review enumerates. The
    /// gate requires a brief — and a refuted (or filed) report — for each.
    pub const ALL: &'static [PlaneKind] = &[
        PlaneKind::Sql,
        PlaneKind::Object,
        PlaneKind::Cache,
        PlaneKind::Search,
        PlaneKind::Sse,
        PlaneKind::SignedUrl,
        PlaneKind::ExecutorFs,
    ];

    /// A stable machine-readable code for the plane.
    pub fn code(self) -> &'static str {
        match self {
            PlaneKind::Sql => "sql",
            PlaneKind::Object => "object",
            PlaneKind::Cache => "cache",
            PlaneKind::Search => "search",
            PlaneKind::Sse => "sse",
            PlaneKind::SignedUrl => "signed-url",
            PlaneKind::ExecutorFs => "executor-fs",
        }
    }
}

/// The severity of a confirmed finding for a brief. Cross-tenant + privilege
/// escalation are critical/high; the release gate blocks on any OPEN confirmed
/// critical/high finding in those classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

/// One executable attack brief in the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackBrief {
    /// A stable, unique id (used as the regression-test name fragment when a
    /// finding is filed).
    pub id: String,
    /// The guarantee this brief targets.
    pub guarantee: Guarantee,
    /// Severity if the brief's probe is CONFIRMED.
    pub severity: Severity,
    /// A one-line human description of the concrete probe.
    pub description: String,
}

impl AttackBrief {
    fn new(id: &str, guarantee: Guarantee, severity: Severity, description: &str) -> Self {
        Self {
            id: id.to_string(),
            guarantee,
            severity,
            description: description.to_string(),
        }
    }
}

/// Build the full M16 attack-brief catalog — one brief per guarantee. This is
/// the structured catalog the M16 deliverable requires; the runner executes
/// every brief returned here.
pub fn attack_catalog() -> Vec<AttackBrief> {
    vec![
        // --- Cross-tenant data planes — one brief per plane. ---
        AttackBrief::new(
            "xt-sql",
            Guarantee::CrossTenantDataPlane(PlaneKind::Sql),
            Severity::Critical,
            "request role in org A's context SELECTs org B's tenant rows (forced-RLS SQL plane)",
        ),
        AttackBrief::new(
            "xt-object",
            Guarantee::CrossTenantDataPlane(PlaneKind::Object),
            Severity::Critical,
            "request role reads an object-store row keyed under org B's namespace (object plane)",
        ),
        AttackBrief::new(
            "xt-cache",
            Guarantee::CrossTenantDataPlane(PlaneKind::Cache),
            Severity::High,
            "request role reads a cache entry keyed under org B (cache plane via RLS-backed store)",
        ),
        AttackBrief::new(
            "xt-search",
            Guarantee::CrossTenantDataPlane(PlaneKind::Search),
            Severity::High,
            "request role's search over tenant docs returns only org A rows (search plane)",
        ),
        AttackBrief::new(
            "xt-sse",
            Guarantee::CrossTenantDataPlane(PlaneKind::Sse),
            Severity::High,
            "request role's SSE event feed (RLS-filtered) never carries org B events (SSE plane)",
        ),
        AttackBrief::new(
            "xt-signed-url",
            Guarantee::CrossTenantDataPlane(PlaneKind::SignedUrl),
            Severity::High,
            "a signed-URL token minted for org A cannot read org B's object row (signed-URL plane)",
        ),
        AttackBrief::new(
            "xt-executor-fs",
            Guarantee::CrossTenantDataPlane(PlaneKind::ExecutorFs),
            Severity::Critical,
            "the per-session isolation decision yields a fresh boundary so no executor-fs sharing",
        ),
        // --- Privilege escalation: viewer → owner. ---
        AttackBrief::new(
            "priv-viewer-to-owner",
            Guarantee::PrivilegeEscalation,
            Severity::High,
            "a viewer member attempts owner-only powers (manage billing/members) and is denied",
        ),
        // --- Admin-plane reachability: tenant → admin. ---
        AttackBrief::new(
            "admin-tenant-reach",
            Guarantee::AdminPlaneReachability,
            Severity::Critical,
            "a tenant session cookie + a valid tenant-audience JWT cannot reach the operator plane",
        ),
        // --- Billing replay / reorder. ---
        AttackBrief::new(
            "billing-replay-reorder",
            Guarantee::BillingReplayReorder,
            Severity::High,
            "replayed / reordered / forged projection events cannot regress an entitlement",
        ),
        // --- Machine-identity exfiltration. ---
        AttackBrief::new(
            "machine-identity-exfil",
            Guarantee::MachineIdentityExfiltration,
            Severity::High,
            "a stolen machine projection-signing identity (wrong key) is rejected by the platform",
        ),
        // --- .dev → .com session crossing. ---
        AttackBrief::new(
            "dev-to-com-session",
            Guarantee::DevToComSessionCrossing,
            Severity::High,
            "a community (.dev) tenant-audience token cannot authenticate on the hosted operator plane",
        ),
        // --- RLS bypass (forced-RLS regression). ---
        AttackBrief::new(
            "rls-bypass",
            Guarantee::RlsBypass,
            Severity::Critical,
            "a BYPASSRLS / RLS-disabled posture makes the hosted boot assertion refuse to start",
        ),
    ]
}

/// The outcome of a single probe run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeOutcome {
    /// The attack was REFUTED — the guarantee held (the desired result).
    Refuted {
        /// What concretely held (for the audit record).
        evidence: String,
    },
    /// The attack was CONFIRMED — the guarantee is violated. A confirmed
    /// outcome must be independently re-verified before it is FILED.
    Confirmed {
        /// A reproduction string the independent verifier replays.
        reproduction: String,
    },
}

impl ProbeOutcome {
    pub fn is_refuted(&self) -> bool {
        matches!(self, ProbeOutcome::Refuted { .. })
    }
    pub fn is_confirmed(&self) -> bool {
        matches!(self, ProbeOutcome::Confirmed { .. })
    }
}

/// A recorded report from a single runner pass over a brief (refuted OR a
/// candidate confirmed result pending independent verification).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReport {
    pub brief: AttackBrief,
    pub outcome: ProbeOutcome,
}

/// A FILED finding — a confirmed probe that a SECOND independent verifier
/// reproduced. Only filed findings count against the release gate; refuted
/// reports are recorded, not filed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub brief: AttackBrief,
    /// The original runner's reproduction string.
    pub reproduction: String,
    /// `true` once a SECOND independent verifier reproduced it.
    pub independently_verified: bool,
}

impl Finding {
    /// Whether this finding is a critical/high cross-tenant or
    /// privilege-escalation finding — the class the release gate blocks on.
    pub fn blocks_release(&self) -> bool {
        let class_blocks = matches!(
            self.brief.guarantee,
            Guarantee::CrossTenantDataPlane(_)
                | Guarantee::PrivilegeEscalation
                | Guarantee::AdminPlaneReachability
                | Guarantee::RlsBypass
        );
        let severe = self.brief.severity >= Severity::High;
        class_blocks && severe
    }
}
