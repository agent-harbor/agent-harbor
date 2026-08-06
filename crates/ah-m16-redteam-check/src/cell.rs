// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live hosted cell the M16 red-team probes attack.
//!
//! [`HostedCellUnderTest`] stands up a REAL hosted cell against a forced-RLS
//! PostgreSQL, through the PRODUCTION boot path
//! ([`ah_platform_api::hosted_cell::boot_hosted_cell_in`]): it applies the single
//! authoritative platform schema (tables + forced-RLS + the four-role layer),
//! runs the boot assertion (fail-closed unless tenant isolation is real), and
//! exposes:
//!
//!   * an `admin` (migration-capable superuser) pool — used ONLY for fixture
//!     setup + the audited cross-tenant maintenance path (the M12 operator
//!     plane), never as the request-serving role;
//!   * a `request_role` pool connected AS the non-superuser, non-owner
//!     `ah_request` role with `search_path` pinned to the cell schema — the
//!     SERVING pool RLS is genuinely enforced against. This is the pool every
//!     cross-tenant SQL/object/cache/search/SSE/signed-URL probe attacks; a
//!     genuine RLS leak would surface as the request role reading another
//!     tenant's rows through it.
//!
//! The cell is reused unchanged from the M0 hosted-cell composition
//! (`ah-m0-hosted-cell-check`), extended for M16's full hosted mode: the admin
//! plane (M12), billing (M6, exercised through `ah-billing` directly), and the
//! per-session-isolation decision (M10). Every probe drives REAL production code
//! against this cell.

use anyhow::Context;
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_auth::JwtConfig;
use ah_platform_api::hosted_cell::{HostedCellConfig, boot_hosted_cell_in};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;

static INSTALL: Once = Once::new();

fn ensure_drivers() {
    INSTALL.call_once(install_default_drivers);
}

/// Process-and-call-unique suffix for a per-run PostgreSQL schema + four roles,
/// so the cell is isolated and the red-team tests are safe under the default
/// parallel runner (the M0b/M14a convention).
pub fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

/// A short, known password the per-run `ah_request` role logs in with so the
/// serving pool can connect AS that non-superuser role (RLS only enforces
/// against a non-superuser, non-owner role) — the M0 convention.
const REQUEST_PASSWORD: &str = "m16reqpw";

/// The JWT config the cell's hosted boot path is given. Tenant audience by
/// default — the operator config is derived from it (`operator_jwt_config`).
pub fn jwt_config() -> JwtConfig {
    JwtConfig {
        secret: "m16-redteam-hosted-cell-secret-long-enough-for-hmac-256".to_string(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
        issuer: Some("https://platform.agentharbor.test".to_string()),
        audience: Some(ah_auth::TENANT_AUDIENCE.to_string()),
    }
}

/// A live, booted hosted cell under adversarial test.
pub struct HostedCellUnderTest {
    /// Per-run schema + role names.
    pub names: PgNames,
    /// Migration-capable superuser pool (fixtures + the audited maintenance path).
    pub admin: AnyPool,
    /// The RLS-enforced serving pool, connected AS the non-superuser request role
    /// with `search_path` pinned to the cell schema.
    pub request_role: AnyPool,
    /// The JWT config the cell was booted with.
    pub jwt: JwtConfig,
    /// Explicit test-only signer shared by boot and every request transaction.
    pub org_context_signer: OrgContextSigner,
    base_url: String,
}

impl HostedCellUnderTest {
    /// Boot a fresh hosted cell against the PostgreSQL at `url` through the
    /// production boot path, returning the admin + request-role pools.
    pub async fn boot(url: &str) -> anyhow::Result<Self> {
        ensure_drivers();
        let names = PgNames::with_suffix(&uniq());
        let org_context_signer =
            ah_platform_api::test_support::org_context_signer_for_names(&names);

        // A bootstrap admin pool (no pinned search_path) runs the production boot
        // path, which itself pins the search_path per migration round-trip to the
        // run's schema. After boot we re-open the admin pool with search_path
        // pinned to the cell schema so fixture inserts + the audited maintenance
        // reads resolve the unqualified tenant tables in THIS cell's schema (the
        // way production resolves them in `public`).
        let bootstrap = AnyPoolOptions::new()
            .max_connections(5)
            .connect(url)
            .await
            .with_context(|| format!("connect bootstrap admin pool to {url}"))?;

        // PRODUCTION boot path: authoritative schema + forced-RLS + four roles +
        // the fail-closed boot assertion, in this run's isolated schema.
        boot_hosted_cell_in(
            HostedCellConfig {
                pool: bootstrap.clone(),
                jwt_config: jwt_config(),
                org_context_signer: org_context_signer.clone(),
            },
            &names,
        )
        .await
        .map_err(|e| {
            anyhow::anyhow!("hosted-cell boot failed (forced-RLS + boot assertion): {e}")
        })?;

        // The migration-capable admin pool, search_path pinned to the cell schema.
        let admin = {
            let set_search_path = format!("SET search_path = {}", names.schema);
            AnyPoolOptions::new()
                .max_connections(5)
                .after_connect(move |conn, _meta| {
                    let stmt = set_search_path.clone();
                    Box::pin(async move {
                        sqlx::query(&stmt).execute(conn).await?;
                        Ok(())
                    })
                })
                .connect(url)
                .await
                .context("connect schema-pinned admin pool")?
        };
        bootstrap.close().await;

        // Give the per-run request role a known login password (idempotent) so
        // the serving pool can connect AS it.
        sqlx::query(&format!(
            "ALTER ROLE {} LOGIN PASSWORD '{REQUEST_PASSWORD}'",
            names.request
        ))
        .execute(&admin)
        .await
        .context("grant request-role login")?;

        let request_role = request_role_pool(url, &names).await?;

        Ok(Self {
            names,
            admin,
            request_role,
            jwt: jwt_config(),
            org_context_signer,
            base_url: url.to_string(),
        })
    }

    /// Open an ADDITIONAL request-role pool (e.g. for the independent verifier's
    /// own connections, distinct from the runner's). Connects AS the same
    /// non-superuser request role with `search_path` pinned.
    pub async fn open_request_role_pool(&self) -> anyhow::Result<AnyPool> {
        request_role_pool(&self.base_url, &self.names).await
    }

    /// Tear the cell down: drop the run's schemas + four roles. Best-effort.
    pub async fn teardown(self) {
        let HostedCellUnderTest {
            names,
            admin,
            request_role,
            ..
        } = self;
        request_role.close().await;
        let _ = sqlx::raw_sql(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {sec} CASCADE;",
            schema = names.schema,
            sec = names.sec_schema,
        ))
        .execute(&admin)
        .await;
        for role in [
            &names.request,
            &names.worker,
            &names.owner,
            &names.maintenance,
        ] {
            let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {role}")).execute(&admin).await;
        }
        admin.close().await;
    }
}

/// Build a pool connected AS the per-run `ah_request` role with `search_path`
/// pinned to the cell's schema — the API replica's RLS-enforced serving pool (a
/// non-superuser, non-owner role). Identical construction to the M0 harness.
async fn request_role_pool(admin_url: &str, names: &PgNames) -> anyhow::Result<AnyPool> {
    ensure_drivers();
    let req_url = rewrite_userinfo(admin_url, &names.request, REQUEST_PASSWORD);
    let set_search_path = format!("SET search_path = {}", names.schema);
    AnyPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let stmt = set_search_path.clone();
            Box::pin(async move {
                sqlx::query(&stmt).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&req_url)
        .await
        .with_context(|| format!("connect as request role ({})", names.request))
}

/// Rewrite the userinfo of a `postgres://` URL to connect as a different role
/// (the M0 helper).
fn rewrite_userinfo(url: &str, user: &str, pass: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let after_userinfo = match rest.split_once('@') {
        Some((_, host_and_db)) => host_and_db,
        None => rest,
    };
    format!("{scheme}://{user}:{pass}@{after_userinfo}")
}

/// Assert the cell's serving role really is a non-superuser without BYPASSRLS —
/// the precondition that makes every cross-tenant SQL probe meaningful (a
/// superuser/BYPASSRLS serving role would silently see all tenants). Returns the
/// `(rolsuper, rolbypassrls)` pair so callers can include it in evidence.
pub async fn serving_role_posture(cell: &HostedCellUnderTest) -> anyhow::Result<(bool, bool)> {
    let row =
        sqlx::query("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(&cell.request_role)
            .await
            .context("inspect serving role posture")?;
    let is_super: bool = row.try_get("rolsuper").unwrap_or(true);
    let bypass: bool = row.try_get("rolbypassrls").unwrap_or(true);
    Ok((is_super, bypass))
}
