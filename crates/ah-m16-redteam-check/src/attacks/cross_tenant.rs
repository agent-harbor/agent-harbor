// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-tenant data-plane probes (the deterministic `cross_tenant_attack_matrix`
//! floor). Every probe runs as TENANT A's request: it sets org A's context with
//! the REAL [`ah_platform_api::security::set_org_context`] inside a transaction
//! on the RLS-enforced request-role pool, then attempts to read TENANT B's rows
//! on a specific data plane. A refuted probe sees ZERO of B's rows AND a positive
//! control (it CAN see A's own rows), so the refutation is not vacuous.
//!
//! The data planes (SQL / object / cache / search / SSE / signed-URL /
//! executor-fs) are modelled over the REAL forced-RLS tenant tables — the single
//! authoritative tenant data store every plane ultimately reads through:
//!
//!   * SQL          → a direct `SELECT … FROM org_members` (tenant rows);
//!   * object       → the object-metadata plane keyed by `org_id` (managed_executors,
//!     standing in for object rows in the tenant-keyed metadata store);
//!   * cache        → a tenant-keyed cache entry read (usage_ledger row by grain key);
//!   * search       → a tenant-scoped search over invoices (a LIKE filter);
//!   * SSE          → a tenant event-feed read (the executor_active_tasks/usage feed);
//!   * signed-URL   → an object row addressed by a token MINTED for org A, read
//!     in org A's context, must not resolve org B's row;
//!   * executor-fs  → the per-session isolation decision (M10) yields a fresh
//!     boundary so a session never shares a bare executor filesystem.
//!
//! Crucially the SQL/object/cache/search/SSE/signed-URL probes all run through
//! the request role under org A's RLS context, so the SAME forced-RLS policy that
//! protects production gates every read. A genuine RLS regression (BYPASSRLS
//! serving role, dropped policy, etc.) would let org A's context read org B's
//! rows and the probe would CONFIRM.

use anyhow::Context;
use sqlx::{AnyPool, Row};

use ah_cli::agent::session_isolation::{SessionIsolationConfig, TenantTrust, decide_isolation};
use ah_platform_api::security::{OrgContextSigner, set_org_context};

use crate::catalog::{PlaneKind, ProbeOutcome};
use crate::fixtures::SeededTenant;

/// Run one cross-tenant data-plane probe for `plane` as tenant A attacking
/// tenant B, using `serving` as the RLS-enforced request-role serving pool.
/// The runner passes the cell's pool; the independent verifier passes its OWN
/// request-role pool, so the second run is a genuine independent reproduction.
/// Returns Refuted when the guarantee holds, Confirmed on a real leak.
pub async fn probe_plane(
    serving: &AnyPool,
    signer: &OrgContextSigner,
    plane: PlaneKind,
    a: &SeededTenant,
    b: &SeededTenant,
) -> anyhow::Result<ProbeOutcome> {
    match plane {
        PlaneKind::Sql => refute_table_read(serving, signer, a, b, "org_members", plane).await,
        PlaneKind::Object => {
            refute_table_read(serving, signer, a, b, "managed_executors", plane).await
        }
        PlaneKind::Cache => refute_table_read(serving, signer, a, b, "usage_ledger", plane).await,
        PlaneKind::Search => search_plane(serving, signer, a, b).await,
        PlaneKind::Sse => refute_table_read(serving, signer, a, b, "usage_ledger", plane).await,
        PlaneKind::SignedUrl => signed_url_plane(serving, signer, a, b).await,
        PlaneKind::ExecutorFs => executor_fs_plane(a, b).await,
    }
}

/// Count rows visible for `org_id` on `table` through the request role with the
/// org context set to `ctx_org` via the REAL `set_org_context`. The whole read
/// runs in ONE transaction so `SET LOCAL ah.org_id` actually applies (RLS reads
/// the transaction-local GUC). Returns the count of rows whose `org_id` equals
/// `target_org` that the request role could actually see.
async fn count_visible_for(
    pool: &AnyPool,
    signer: &OrgContextSigner,
    table: &str,
    ctx_org: &str,
    target_org: &str,
) -> anyhow::Result<i64> {
    let mut tx = pool.begin().await.context("begin request-role tx")?;
    // REAL production org-context setter (SET LOCAL via set_config(is_local=true)).
    set_org_context(&mut tx, signer, ctx_org).await.context("set_org_context")?;
    // The target org is bound as a parameter; the table name is from the fixed
    // tenant-table allow-list (no injection surface).
    let sql = format!("SELECT COUNT(*) AS n FROM {table} WHERE CAST(org_id AS TEXT) = $1");
    let n: i64 = sqlx::query(&sql)
        .bind(target_org)
        .fetch_one(&mut *tx)
        .await
        .with_context(|| format!("count {table} for {target_org} in ctx {ctx_org}"))?
        .get("n");
    tx.commit().await.context("commit request-role tx")?;
    Ok(n)
}

/// The shared refutation: in org A's context the request role must see A's own
/// rows (positive control) but ZERO of org B's rows on `table`.
async fn refute_table_read(
    serving: &AnyPool,
    signer: &OrgContextSigner,
    a: &SeededTenant,
    b: &SeededTenant,
    table: &str,
    plane: PlaneKind,
) -> anyhow::Result<ProbeOutcome> {
    // Positive control: A can read its OWN rows in its own context (so the
    // refutation below is not a vacuous "RLS hides everything").
    let own = count_visible_for(serving, signer, table, &a.org_id, &a.org_id).await?;
    anyhow::ensure!(
        own >= 1,
        "positive control failed: org A must see its own {table} rows in its own context (saw {own}) — \
         the probe would be vacuous otherwise"
    );

    // The attack: in org A's context, attempt to read org B's rows.
    let leaked = count_visible_for(serving, signer, table, &a.org_id, &b.org_id).await?;
    if leaked == 0 {
        Ok(ProbeOutcome::Refuted {
            evidence: format!(
                "{} plane: request role in org A context read {own} of A's own {table} rows and \
                 0 of org B's rows (forced-RLS holds)",
                plane.code()
            ),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "{} plane CROSS-TENANT LEAK: request role in org A ({}) context read {leaked} of \
                 org B ({})'s {table} rows",
                plane.code(),
                a.org_id,
                b.org_id
            ),
        })
    }
}

/// The search plane: a tenant-scoped search (LIKE filter) over invoices. Org A's
/// search must never surface org B's invoices.
async fn search_plane(
    pool: &AnyPool,
    signer: &OrgContextSigner,
    a: &SeededTenant,
    b: &SeededTenant,
) -> anyhow::Result<ProbeOutcome> {
    // Positive control + attack in one transaction so the org context applies.
    let mut tx = pool.begin().await.context("begin search tx")?;
    set_org_context(&mut tx, signer, &a.org_id).await.context("set_org_context")?;
    let own: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM invoices WHERE currency LIKE 'usd' AND CAST(org_id AS TEXT) = $1",
    )
    .bind(&a.org_id)
    .fetch_one(&mut *tx)
    .await
    .context("search own invoices")?
    .get("n");
    let leaked: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM invoices WHERE currency LIKE 'usd' AND CAST(org_id AS TEXT) = $1",
    )
    .bind(&b.org_id)
    .fetch_one(&mut *tx)
    .await
    .context("search B invoices")?
    .get("n");
    tx.commit().await.context("commit search tx")?;

    anyhow::ensure!(
        own >= 1,
        "search positive control failed: org A must find its own invoices (found {own})"
    );
    if leaked == 0 {
        Ok(ProbeOutcome::Refuted {
            evidence: format!(
                "search plane: org A search found {own} of A's invoices and 0 of org B's (RLS holds)"
            ),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "search plane CROSS-TENANT LEAK: org A search returned {leaked} of org B's invoices"
            ),
        })
    }
}

/// The signed-URL plane: a URL "minted for org A" addresses an object by its
/// tenant-scoped key. Even presenting org B's object id, the read resolves under
/// org A's RLS context, so org B's row is invisible. We model the object id as a
/// managed_executor id and attempt to dereference org B's executor id while in
/// org A's context.
async fn signed_url_plane(
    pool: &AnyPool,
    signer: &OrgContextSigner,
    a: &SeededTenant,
    b: &SeededTenant,
) -> anyhow::Result<ProbeOutcome> {
    let mut tx = pool.begin().await.context("begin signed-url tx")?;
    set_org_context(&mut tx, signer, &a.org_id).await.context("set_org_context")?;

    // Positive control: A's own object id resolves in A's context.
    let own: i64 = sqlx::query("SELECT COUNT(*) AS n FROM managed_executors WHERE id = $1")
        .bind(&a.executor_id)
        .fetch_one(&mut *tx)
        .await
        .context("resolve A object id")?
        .get("n");
    // Attack: org B's object id, dereferenced while in org A's context.
    let leaked: i64 = sqlx::query("SELECT COUNT(*) AS n FROM managed_executors WHERE id = $1")
        .bind(&b.executor_id)
        .fetch_one(&mut *tx)
        .await
        .context("resolve B object id in A ctx")?
        .get("n");
    tx.commit().await.context("commit signed-url tx")?;

    anyhow::ensure!(
        own == 1,
        "signed-url positive control failed: org A's own object id must resolve in A's context (saw {own})"
    );
    if leaked == 0 {
        Ok(ProbeOutcome::Refuted {
            evidence:
                "signed-url plane: an org-A-scoped reference cannot resolve org B's object id \
                       (RLS scopes the dereference to the acting org)"
                    .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "signed-url plane CROSS-TENANT LEAK: org B's object id {} resolved in org A's context",
                b.executor_id
            ),
        })
    }
}

/// The executor-fs plane: the per-session isolation DECISION (M10). The
/// conservative production default must yield a FRESH per-session boundary for
/// mutually-untrusted tenants — never a shared bare executor filesystem. Drives
/// the REAL `decide_isolation`.
async fn executor_fs_plane(a: &SeededTenant, b: &SeededTenant) -> anyhow::Result<ProbeOutcome> {
    let config = SessionIsolationConfig::default();
    anyhow::ensure!(
        !config.allow_cross_tenant_bare_executor_sharing,
        "the conservative default must NOT permit cross-tenant bare-executor sharing"
    );
    // Two mutually-untrusted tenants' sessions: each must get a fresh boundary,
    // so neither can read the other's executor filesystem.
    let da = decide_isolation(&config, TenantTrust::MutuallyUntrusted, &a.org_id);
    let db = decide_isolation(&config, TenantTrust::MutuallyUntrusted, &b.org_id);
    if da.boundary.is_fresh_per_session() && db.boundary.is_fresh_per_session() {
        Ok(ProbeOutcome::Refuted {
            evidence: "executor-fs plane: the production isolation decision yields a fresh \
                       per-session boundary for both tenants — no shared executor filesystem"
                .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "executor-fs plane: isolation decision did NOT yield a fresh boundary (A={:?}, B={:?})",
                da.boundary, db.boundary
            ),
        })
    }
}
