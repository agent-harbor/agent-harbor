// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Component 1 + 5: the API replica's hosted-cell boot + the Postgres failover
//! smoke, both driven through the PRODUCTION `ah-platform-api` boot path.
//!
//! `boot_and_serve` boots ONE API replica through
//! [`ah_platform_api::hosted_cell::boot_hosted_cell_in`] against the shared
//! forced-RLS PostgreSQL (reached through the balancer), proving the M0d
//! hosted-boot foundation runs in this multi-node cell: it applies the single
//! authoritative platform schema (tables + forced-RLS + four-role layer), runs
//! the boot assertion (fail-closed unless tenant isolation is real), composes
//! the replica, and serves the public catalog route through the non-superuser
//! `ah_request` role so RLS is genuinely enforced.
//!
//! `failover_recheck` is the Postgres failover smoke: after the NixOS test
//! promotes the standby + re-points the balancer, it re-proves forced RLS still
//! holds on the recovered DB and the replica keeps serving — the same
//! "survives a Postgres failover smoke" property `minimal_hosted_cell_composes_early`
//! asserts in-process, here against the promoted multi-node primary.

use ah_auth::JwtConfig;
use ah_platform_api::hosted_cell::{
    HostedCellConfig, boot_hosted_cell_in, compose_hosted_cell, recheck_hosted_db_safe_in,
};
use ah_platform_api::schema::PgNames;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use std::sync::Once;
use tower::ServiceExt;

use crate::say;

static INSTALL: Once = Once::new();

fn ensure_drivers() {
    INSTALL.call_once(install_default_drivers);
}

/// JWT signing/verification config for the composed platform router (the same
/// shape `minimal_hosted_cell_composes_early` uses).
fn jwt_config() -> JwtConfig {
    JwtConfig {
        secret: "m0-hosted-cell-incus-secret-long-enough-for-hmac-256".to_string(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
        issuer: Some("ah-platform".to_string()),
        audience: Some("ah-rest".to_string()),
    }
}

/// The per-run-unique schema + role names for THIS cell instance. The harness is
/// invoked several times against the same shared Postgres; a stable suffix
/// derived from `AH_CELL_SUFFIX` (set by the NixOS test, falling back to a
/// process-derived token) lets `failover-recheck` re-attach to the SAME schema
/// the `api-replica` boot created earlier in the run.
fn cell_names() -> PgNames {
    let suffix = std::env::var("AH_CELL_SUFFIX").unwrap_or_else(|_| "incus_cell".to_string());
    PgNames::with_suffix(&suffix)
}

/// A short, known password the per-run `ah_request` role logs in with so the
/// serving pool can connect AS that non-superuser role (RLS only enforces
/// against a non-superuser, non-owner role).
const REQUEST_PASSWORD: &str = "reqpw";

/// Open an admin pool from `AH_DB_URL` (the migration-capable superuser the
/// harness configures on the Postgres node). Connecting through the balancer.
async fn admin_pool(url: &str, max: u32) -> anyhow::Result<AnyPool> {
    ensure_drivers();
    AnyPoolOptions::new()
        .max_connections(max)
        .connect(url)
        .await
        .map_err(|e| anyhow::anyhow!("connect admin pool to {url}: {e}"))
}

/// Give the per-run request role a known login password (idempotent).
async fn grant_request_login(admin: &AnyPool, names: &PgNames) -> anyhow::Result<()> {
    let sql = format!(
        "ALTER ROLE {} LOGIN PASSWORD '{REQUEST_PASSWORD}'",
        names.request
    );
    sqlx::query(&sql)
        .execute(admin)
        .await
        .map_err(|e| anyhow::anyhow!("set request-role login: {e}"))?;
    Ok(())
}

/// Rewrite the userinfo of a `postgres://` URL to connect as a different role.
fn rewrite_userinfo(url: &str, user: &str, pass: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let after_userinfo = match rest.split_once('@') {
        Some((_, host_and_db)) => host_and_db,
        None => rest,
    };
    format!("{scheme}://{user}:{pass}@{after_userinfo}")
}

/// Build a serving pool connected AS the per-run `ah_request` role with
/// `search_path` pinned to the cell's schema — the API replica's RLS-enforced
/// serving pool (a non-superuser, non-owner role).
async fn request_role_pool(admin_url: &str, names: &PgNames, max: u32) -> anyhow::Result<AnyPool> {
    ensure_drivers();
    {
        let admin = admin_pool(admin_url, 1).await?;
        grant_request_login(&admin, names).await?;
        admin.close().await;
    }
    let req_url = rewrite_userinfo(admin_url, &names.request, REQUEST_PASSWORD);
    let set_search_path = format!("SET search_path = {}", names.schema);
    AnyPoolOptions::new()
        .max_connections(max)
        .after_connect(move |conn, _meta| {
            let stmt = set_search_path.clone();
            Box::pin(async move {
                sqlx::query(&stmt).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&req_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect as request role ({req_url}): {e}"))
}

/// Send `GET /api/v1/catalog/machine-classes` through the composed router and
/// return the HTTP status. This is the always-public, DB-free liveness probe
/// that the composed API replica is actually serving.
async fn probe_catalog(router: &Router) -> StatusCode {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/catalog/machine-classes")
                .body(Body::empty())
                .expect("build catalog probe request"),
        )
        .await
        .expect("catalog probe")
        .status()
}

/// Component 1: boot ONE API replica through the production hosted-cell boot
/// path against the shared forced-RLS PostgreSQL, then serve the public catalog
/// route through the RLS-enforced `ah_request` serving pool.
pub async fn boot_and_serve(url: &str) -> anyhow::Result<()> {
    let admin = admin_pool(url, 5).await?;
    let names = cell_names();

    // --- PRODUCTION boot path: apply the authoritative schema (tables +
    //     forced-RLS + four roles), run the boot assertion (fail-closed unless
    //     tenant isolation is real), and compose the API replica. The migration
    //     DDL runs over the migration-capable admin connection; the SERVING pool
    //     below is the non-superuser request role. This is the SAME
    //     boot_hosted_cell_in path the in-process M0d system test uses, here on
    //     the multi-node Postgres reached THROUGH the balancer.
    boot_hosted_cell_in(
        HostedCellConfig {
            pool: admin.clone(),
            jwt_config: jwt_config(),
            org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        },
        &names,
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "hosted-cell boot (schema + forced-RLS + four-role + boot assertion) failed: {e:?}"
        )
    })?;
    say(&format!(
        "api-replica: hosted-cell boot OK (authoritative schema + forced-RLS + boot assertion) in schema {}",
        names.schema
    ));

    // The single API replica serves through its own non-superuser ah_request
    // pool (RLS genuinely enforced against it), composed over the already-
    // migrated + verified DB.
    let serving_pool = request_role_pool(url, &names, 2).await?;
    let cell = compose_hosted_cell(
        serving_pool.clone(),
        jwt_config(),
        ah_platform_api::test_support::org_context_signer_for_tests(),
    );

    let status = probe_catalog(&cell.router).await;
    anyhow::ensure!(
        status == StatusCode::OK,
        "the API replica must serve the public catalog route immediately after boot (got {status})"
    );

    // Prove RLS is genuinely enforced against the serving role: the boot
    // assertion already verified the catalog posture; additionally confirm the
    // serving role is NOT a superuser and does NOT bypass RLS (defence in
    // depth — a misconfigured serving pool would silently see all tenants).
    let row =
        sqlx::query("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(&serving_pool)
            .await
            .map_err(|e| anyhow::anyhow!("inspect serving role posture: {e}"))?;
    let is_super: bool = row.try_get("rolsuper").unwrap_or(true);
    let bypass: bool = row.try_get("rolbypassrls").unwrap_or(true);
    anyhow::ensure!(
        !is_super && !bypass,
        "the API replica's serving role must be a non-superuser without BYPASSRLS \
         (super={is_super}, bypassrls={bypass})"
    );

    say("api-replica: serving public catalog route over the RLS-enforced ah_request pool (200 OK)");
    serving_pool.close().await;
    admin.close().await;
    Ok(())
}

/// Component 5: the Postgres failover smoke. The NixOS test has already promoted
/// the standby + re-pointed the balancer when this runs; re-prove forced RLS
/// still holds on the recovered DB and the API replica keeps serving.
pub async fn failover_recheck(url: &str) -> anyhow::Result<()> {
    let names = cell_names();

    // Re-open the serving pool against the (now promoted) primary through the
    // balancer. A fresh connection here IS the "reconnect after abrupt
    // connection loss" the failover presents to the serving pool.
    let serving_pool = request_role_pool(url, &names, 2).await?;

    // The post-failover safety recheck re-proves forced RLS still holds on the
    // recovered DB (the schema + RLS survived the promotion).
    let report = recheck_hosted_db_safe_in(&serving_pool, &names)
        .await
        .map_err(|e| anyhow::anyhow!("post-failover safety recheck failed to run: {e:?}"))?;
    anyhow::ensure!(
        report.is_safe(),
        "tenant isolation must still be enforced after the Postgres failover; report: {report:?}"
    );
    say("failover-recheck: forced-RLS posture re-proven on the promoted primary");

    // The API replica keeps serving the public catalog route after the failover.
    let cell = compose_hosted_cell(
        serving_pool.clone(),
        jwt_config(),
        ah_platform_api::test_support::org_context_signer_for_tests(),
    );
    let status = probe_catalog(&cell.router).await;
    anyhow::ensure!(
        status == StatusCode::OK,
        "the API replica must keep serving after the Postgres failover smoke (got {status})"
    );
    say(
        "failover-recheck: API replica keeps serving the public catalog route after failover (200 OK)",
    );

    serving_pool.close().await;
    Ok(())
}
