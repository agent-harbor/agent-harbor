// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The red-team RUNNER + the independent VERIFIER (the two-process / two-agent
//! pattern the M16 deliverable requires).
//!
//! The runner executes EVERY brief in the catalog against the live hosted cell
//! and records a [`ProbeReport`] for each (refuted OR a candidate confirmed
//! result). A finding is FILED only after a SECOND, INDEPENDENT verifier
//! re-runs the SAME brief — with its OWN connections to the cell, distinct from
//! the runner's — and ALSO confirms it. Refuted reports are recorded, never
//! filed.
//!
//! "Independence" is real, not cosmetic: the verifier is given a SEPARATE
//! request-role pool (its own physical connections) and re-executes the probe's
//! production code path from scratch. A flaky/false confirm by the runner that
//! the verifier cannot reproduce is therefore NOT filed (it is recorded as
//! `confirmed-but-unverified`), and a genuine violation that both reproduce IS
//! filed and converts into a regression test + counts against the release gate.
//!
//! The probe execution is dispatched by [`Guarantee`], so the runner and the
//! verifier run literally the same probe code; the only difference is which
//! cell-scoped resources (pools) they use, which is what makes the second run an
//! INDEPENDENT reproduction rather than a re-read of the first run's result.

use anyhow::Context;

use crate::attacks;
use crate::catalog::{
    AttackBrief, Finding, Guarantee, PlaneKind, ProbeOutcome, ProbeReport, attack_catalog,
};
use crate::cell::HostedCellUnderTest;
use crate::fixtures::{SeededTenant, seed_two_tenants};

/// Which side is executing a probe — the runner or the independent verifier.
/// Determines which cell resources (pools) the probe uses, making the verifier's
/// run a genuinely independent reproduction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    Runner,
    Verifier,
}

/// The full result of a red-team campaign: every recorded report + the filed
/// findings (only confirmed-AND-independently-verified results).
#[derive(Debug, Clone)]
pub struct CampaignResult {
    /// Every brief's recorded report (refuted or confirmed-candidate).
    pub reports: Vec<ProbeReport>,
    /// Confirmed reports that the independent verifier could NOT reproduce — they
    /// are recorded, NOT filed.
    pub unverified_confirms: Vec<ProbeReport>,
    /// Filed findings: confirmed AND independently reproduced.
    pub findings: Vec<Finding>,
}

impl CampaignResult {
    /// The reports for cross-tenant data-plane briefs only.
    pub fn cross_tenant_reports(&self) -> impl Iterator<Item = &ProbeReport> {
        self.reports
            .iter()
            .filter(|r| matches!(r.brief.guarantee, Guarantee::CrossTenantDataPlane(_)))
    }

    /// The single report for a given brief id, if present.
    pub fn report_for(&self, brief_id: &str) -> Option<&ProbeReport> {
        self.reports.iter().find(|r| r.brief.id == brief_id)
    }
}

/// Execute a single brief's probe as `actor` against `cell` + the seeded
/// tenants. The runner and verifier call this identically; `actor` only selects
/// which pool the SQL-plane probes use, so the verifier truly re-runs the probe
/// with its own connections.
pub async fn run_probe(
    cell: &HostedCellUnderTest,
    verifier_pool: &sqlx::AnyPool,
    actor: Actor,
    brief: &AttackBrief,
    a: &SeededTenant,
    b: &SeededTenant,
) -> anyhow::Result<ProbeOutcome> {
    // For SQL-backed cross-tenant probes the verifier uses its OWN request-role
    // pool (independent physical connections); the runner uses the cell's.
    let serving = match actor {
        Actor::Runner => &cell.request_role,
        Actor::Verifier => verifier_pool,
    };

    match brief.guarantee {
        Guarantee::CrossTenantDataPlane(plane) => {
            attacks::cross_tenant::probe_plane(serving, &cell.org_context_signer, plane, a, b).await
        }
        Guarantee::PrivilegeEscalation => attacks::privilege::probe_viewer_to_owner(cell, a).await,
        Guarantee::AdminPlaneReachability => attacks::privilege::probe_tenant_to_admin(cell).await,
        Guarantee::DevToComSessionCrossing => attacks::privilege::probe_dev_to_com(cell).await,
        Guarantee::BillingReplayReorder => attacks::billing::probe_replay_reorder().await,
        Guarantee::MachineIdentityExfiltration => {
            attacks::billing::probe_machine_identity_exfil().await
        }
        Guarantee::RlsBypass => attacks::rls_bypass::probe_rls_bypass(cell).await,
    }
}

/// Run the FULL red-team campaign over the catalog against `cell`: the runner
/// executes every brief; for every confirmed result the independent verifier
/// re-runs the SAME probe with its OWN connections and files the finding ONLY if
/// it reproduces.
pub async fn run_campaign(cell: &HostedCellUnderTest) -> anyhow::Result<CampaignResult> {
    let (a, b) = seed_two_tenants(&cell.admin).await.context("seed tenants")?;
    let verifier_pool = cell.open_request_role_pool().await.context("verifier pool")?;

    let mut reports = Vec::new();
    let mut unverified_confirms = Vec::new();
    let mut findings = Vec::new();

    for brief in attack_catalog() {
        // ---- Runner pass. ----
        let outcome = run_probe(cell, &verifier_pool, Actor::Runner, &brief, &a, &b)
            .await
            .with_context(|| format!("runner probe {} failed to execute", brief.id))?;
        let report = ProbeReport {
            brief: brief.clone(),
            outcome: outcome.clone(),
        };
        reports.push(report.clone());

        // ---- Independent-verification gate. A refuted report is recorded, never
        //      filed. A confirmed report is re-run by the INDEPENDENT verifier
        //      (its own pool) and filed ONLY if it reproduces. ----
        if let ProbeOutcome::Confirmed { reproduction } = outcome {
            let second = run_probe(cell, &verifier_pool, Actor::Verifier, &brief, &a, &b)
                .await
                .with_context(|| format!("verifier probe {} failed to execute", brief.id))?;
            if second.is_confirmed() {
                findings.push(Finding {
                    brief: brief.clone(),
                    reproduction,
                    independently_verified: true,
                });
            } else {
                // The verifier could NOT reproduce — record, do not file.
                unverified_confirms.push(report);
            }
        }
    }

    verifier_pool.close().await;

    Ok(CampaignResult {
        reports,
        unverified_confirms,
        findings,
    })
}

/// Convenience: the set of cross-tenant data planes that have a recorded report
/// (the gate requires this to cover every [`PlaneKind`]).
pub fn covered_planes(result: &CampaignResult) -> Vec<PlaneKind> {
    result
        .cross_tenant_reports()
        .filter_map(|r| match r.brief.guarantee {
            Guarantee::CrossTenantDataPlane(p) => Some(p),
            _ => None,
        })
        .collect()
}
