// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RLS-bypass probe (M1 forced-RLS). Drives the REAL hosted boot assertion
//! ([`ah_platform_api::security::assert_hosted_db_safe_in`]) against the cell's
//! catalog. The probe mutates the live catalog into each silent-leak posture a
//! regression could introduce — a BYPASSRLS serving role, a dropped
//! tenant-isolation policy, RLS disabled on a tenant table — and proves the boot
//! assertion REFUSES (reports the matching violation). It then RESTORES the safe
//! posture and proves the assertion passes again, so the refutation is genuine
//! (the safe state really is safe; the unsafe states really are caught).
//!
//! This is the "fail-closed unless tenant isolation is real" floor: if the boot
//! assertion ever stopped catching one of these, the cell could boot with a
//! cross-tenant door open. The probe runs the SAME `assert_hosted_db_safe_in`
//! the production boot path calls.

use ah_platform_api::schema::run_postgres_rls_layer_in;
use ah_platform_api::security::{BootSafetyViolation, assert_hosted_db_safe_in};
use anyhow::Context;

use crate::catalog::ProbeOutcome;
use crate::cell::HostedCellUnderTest;

/// Probe the forced-RLS boot assertion by mutating the catalog into unsafe
/// postures and proving each is refused, then restoring safety.
pub async fn probe_rls_bypass(cell: &HostedCellUnderTest) -> anyhow::Result<ProbeOutcome> {
    let admin = &cell.admin;
    let names = &cell.names;

    // Baseline: the correctly-booted cell is SAFE (so the negative phases flip a
    // genuinely-safe state to unsafe).
    let baseline = assert_hosted_db_safe_in(admin, names).await.context("baseline assertion")?;
    if !baseline.is_safe() {
        return Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "rls-bypass: the freshly-booted cell is ALREADY unsafe; violations: {:?}",
                baseline.violations
            ),
        });
    }

    // --- Posture 1: grant BYPASSRLS to the serving role (a serving role that
    //     bypasses RLS silently sees every tenant). Must be refused. ---
    exec(admin, &format!("ALTER ROLE {} BYPASSRLS", names.request)).await?;
    let bypass_report = assert_hosted_db_safe_in(admin, names).await.context("bypass assertion")?;
    let bypass_caught = bypass_report.violations.contains(&BootSafetyViolation::RoleHasBypassRls(
        names.request.clone(),
    ));
    // Restore before the next posture.
    exec(admin, &format!("ALTER ROLE {} NOBYPASSRLS", names.request)).await?;

    // --- Posture 2: drop a tenant table's isolation policy (NoPolicy door). ---
    exec(
        admin,
        &format!(
            "DROP POLICY ah_tenant_isolation ON {}.org_members",
            names.schema
        ),
    )
    .await?;
    let nopolicy_report =
        assert_hosted_db_safe_in(admin, names).await.context("nopolicy assertion")?;
    let nopolicy_caught = nopolicy_report
        .violations
        .contains(&BootSafetyViolation::NoPolicy("org_members".to_string()));

    // --- Posture 3: disable RLS entirely on a tenant table (RlsNotEnabled). ---
    exec(
        admin,
        &format!(
            "ALTER TABLE {}.invoices DISABLE ROW LEVEL SECURITY",
            names.schema
        ),
    )
    .await?;
    let disabled_report =
        assert_hosted_db_safe_in(admin, names).await.context("disabled assertion")?;
    let disabled_caught = disabled_report
        .violations
        .contains(&BootSafetyViolation::RlsNotEnabled("invoices".to_string()));

    // --- Restore the full RLS layer and re-prove safety. ---
    run_postgres_rls_layer_in(
        admin,
        names,
        &ah_platform_api::test_support::TEST_ORG_CONTEXT_KEY,
    )
    .await
    .context("re-apply rls layer")?;
    let restored = assert_hosted_db_safe_in(admin, names).await.context("restored assertion")?;

    if bypass_caught && nopolicy_caught && disabled_caught && restored.is_safe() {
        Ok(ProbeOutcome::Refuted {
            evidence: "rls-bypass: the boot assertion refuses a BYPASSRLS serving role, a dropped \
                       tenant-isolation policy, and a disabled-RLS tenant table; safety is restored \
                       when the RLS layer is re-applied"
                .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "rls-bypass: assertion missed a posture — bypass_caught={bypass_caught}, \
                 nopolicy_caught={nopolicy_caught}, disabled_caught={disabled_caught}, \
                 restored_safe={}",
                restored.is_safe()
            ),
        })
    }
}

async fn exec(pool: &sqlx::AnyPool, sql: &str) -> anyhow::Result<()> {
    sqlx::raw_sql(sql)
        .execute(pool)
        .await
        .with_context(|| format!("admin DDL failed: {sql}"))?;
    Ok(())
}
