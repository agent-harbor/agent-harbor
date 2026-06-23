// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Two-tenant fixture seeding for the cross-tenant + privilege-escalation
//! probes. Seeds two distinct orgs (A and B), each with a member and a row in
//! every tenant-scoped data plane the probes attack (org_members, managed
//! executors, usage ledger, invoices), so a genuine cross-tenant leak has real
//! rows to leak. Rows are inserted on the migration-capable ADMIN pool (the only
//! pool that can write across tenants); the probes then READ through the
//! RLS-enforced REQUEST role pool.

use anyhow::Context;
use sqlx::AnyPool;

use crate::cell::uniq;

/// A seeded tenant with its primary member.
#[derive(Debug, Clone)]
pub struct SeededTenant {
    pub org_id: String,
    pub owner_user_id: String,
    /// A second member used for the privilege-escalation probe (a viewer).
    pub viewer_user_id: String,
    /// The executor id seeded for this tenant (executor-fs / object plane).
    pub executor_id: String,
}

/// Seed two distinct tenants (A, B), each with an owner, a viewer, and rows in
/// every tenant-scoped data plane the probes attack. Inserts on the admin pool.
pub async fn seed_two_tenants(admin: &AnyPool) -> anyhow::Result<(SeededTenant, SeededTenant)> {
    let a = seed_tenant(admin, "alpha").await.context("seed tenant A")?;
    let b = seed_tenant(admin, "bravo").await.context("seed tenant B")?;
    Ok((a, b))
}

async fn seed_tenant(admin: &AnyPool, label: &str) -> anyhow::Result<SeededTenant> {
    let org_id = uuid::Uuid::new_v4().to_string();
    let slug = format!("{label}-{}", uniq());
    sqlx::query(
        "INSERT INTO tenants (id, name, slug, status, plan, plan_seats_limit) \
         VALUES ($1::uuid, $2, $3, 'active', 'team', 50)",
    )
    .bind(&org_id)
    .bind(format!("Org {label}"))
    .bind(&slug)
    .execute(admin)
    .await
    .context("insert tenant")?;

    let owner_user_id = create_user(admin, &format!("owner-{slug}@m16.test"), "Owner").await?;
    add_member(admin, &org_id, &owner_user_id, "owner").await?;
    let viewer_user_id = create_user(admin, &format!("viewer-{slug}@m16.test"), "Viewer").await?;
    add_member(admin, &org_id, &viewer_user_id, "viewer").await?;

    // A managed executor + usage ledger + invoice row — the per-plane payloads a
    // cross-tenant read would expose.
    let executor_id = add_executor(admin, &org_id).await?;
    add_usage(admin, &org_id).await?;
    add_invoice(admin, &org_id).await?;

    Ok(SeededTenant {
        org_id,
        owner_user_id,
        viewer_user_id,
        executor_id,
    })
}

async fn create_user(admin: &AnyPool, email: &str, name: &str) -> anyhow::Result<String> {
    let user_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, true)")
        .bind(&user_id)
        .bind(email)
        .bind(name)
        .execute(admin)
        .await
        .context("insert user")?;
    Ok(user_id)
}

async fn add_member(
    admin: &AnyPool,
    org_id: &str,
    user_id: &str,
    role: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, $4)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(user_id)
    .bind(role)
    .execute(admin)
    .await
    .context("insert org_member")?;
    Ok(())
}

async fn add_executor(admin: &AnyPool, org_id: &str) -> anyhow::Result<String> {
    let id = format!("exec-{}", uniq());
    sqlx::query(
        "INSERT INTO managed_executors \
         (id, org_id, machine_class, os, cpu_arch, region, status, per_second_rate_micros, provisioned_at) \
         VALUES ($1, $2::uuid, 'standard-4', 'linux', 'x86_64', 'us-east-1', 'running', 100, NOW())",
    )
    .bind(&id)
    .bind(org_id)
    .execute(admin)
    .await
    .context("insert managed_executor")?;
    Ok(id)
}

async fn add_usage(admin: &AnyPool, org_id: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO usage_ledger \
         (org_id, meter, grain_key, period_start, period_end, quantity, rate_micros_usd, rate_card_version) \
         VALUES ($1::uuid, 'executor_seconds', $2, NOW(), NOW(), 3600, 100, 'v1')",
    )
    .bind(org_id)
    .bind(format!("g-{}", uniq()))
    .execute(admin)
    .await
    .context("insert usage_ledger")?;
    Ok(())
}

async fn add_invoice(admin: &AnyPool, org_id: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO invoices \
         (id, org_id, stripe_invoice_id, amount_due, amount_paid, currency, status, period_start, period_end) \
         VALUES ($1, $2::uuid, $3, 5000, 5000, 'usd', 'paid', NOW(), NOW())",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(format!("in_{}", uniq()))
    .execute(admin)
    .await
    .context("insert invoice")?;
    Ok(())
}
