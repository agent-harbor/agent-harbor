// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// eprintln! skip-notes + direct DDL match the access_point_rls_runtime_pg / m0b
// convention; they are fine in a test.
#![allow(clippy::disallowed_methods)]

//! The REAL `ah-rest-server` hosted surface serves the DB-backed
//! `ah_platform_api::platform_router` over a forced-RLS PostgreSQL request pool,
//! behind the M15-G1 front-door layer, WITHOUT losing its agent-execution routes.
//!
//! These tests drive the unified hosted surface (the `ah-rest-server` production
//! binary now serves the real platform plane instead of its in-memory
//! `hosted_platform` harness). They prove, against a real PostgreSQL:
//!
//!   * [`rest_server_forced_rls_bites_through_served_platform_router`] (part a) —
//!     two orgs are isolated through the served `platform_router` over the genuine
//!     `ah_request` serving pool: a member of org A reads only A's executors, AND
//!     a deliberately filter-BYPASSED probe (no app-side `WHERE org_id`) STILL
//!     returns only A's rows. That proves forced RLS under the request role + the
//!     per-request org context — not the app filter — scopes the read. Mirrors
//!     `access_point_rls_runtime_pg::rls_alone_blocks_cross_tenant_over_ah_request`
//!     but over the cell the `ah-rest-server` boot path produces.
//!
//!   * [`rest_server_front_door_enforces_worker_contract`] (part b) — the
//!     front-door layer the real boot wraps the app with enforces the normative
//!     behaviors: an alias host `308`-redirects to the canonical origin; an
//!     uncredentialed browser navigation to an app route is redirected to the
//!     marketing site with a signed return-target; an unauthenticated protected
//!     `/api/v1/...` request gets a JSON `401` (the router's, reached through the
//!     pass-through layer — never an HTML redirect); and a `Bearer`-credentialed
//!     `/api/*` request passes through to the router.
//!
//!   * [`rest_server_agent_execution_routes_stay_reachable`] (part c) — the
//!     agent-execution routes (`/api/v1/version`, `/vm-sessions/launch`) are NOT
//!     bounced by the front-door layer: they reach their handlers (the front-door
//!     passes `/api/*` and bare agent-execution paths through), proving the
//!     unification kept the durable-HA / agent-execution surface intact. It also
//!     proves a real platform cookie resolves through the forced-RLS request pool
//!     and can reach `/api/v1/tasks`; the in-memory readiness store is not involved.
//!
//! All three boot through the SAME shared forced-RLS path the production
//! `ah-rest-server` uses (`ah_platform_api::hosted_boot::boot_hosted_serving_cell`
//! — for (a)/(b) directly with the front-door wrap the server applies; for (c) the
//! full `ah_rest_server::Server`). Parts (a)/(b) use `oneshot` for hermetic,
//! deterministic request injection; part (c) binds a real socket.
//!
//! PostgreSQL gating: PANIC-not-skip is NOT used here — like the access-point PG
//! tests these no-op (with a printed note) when `DATABASE_URL` is absent, and use
//! a per-run-unique `PgNames` schema + role set so they run under the default
//! parallel runner. A genuine failure when a PostgreSQL URL IS configured is a
//! real failure.

use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_auth::{AccessTokenClaims, JwtConfig, create_access_token};
use ah_platform_api::front_door::{
    DEFAULT_CANONICAL_ORIGIN, FrontDoorConfig, derive_signing_key, front_door_layer,
};
use ah_platform_api::hosted_boot::{HostedServingParams, boot_hosted_serving_cell};
use ah_platform_api::hosted_cell::HostedCell;
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support;
use ah_rest_server::config::PlatformConfig;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use tower::ServiceExt;

static INSTALL: Once = Once::new();

fn ensure_drivers() {
    INSTALL.call_once(install_default_drivers);
}

fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

fn postgres_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if url.starts_with("postgres:") || url.starts_with("postgresql:") {
        Some(url)
    } else {
        None
    }
}

const TEST_JWT_SECRET: &str = "hosted-boot-pg-test-secret-long-enough-for-hmac-256-bits";

fn trusted_jwt() -> JwtConfig {
    JwtConfig {
        secret: TEST_JWT_SECRET.to_string(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
        issuer: Some("https://platform.agentharbor.test".to_string()),
        audience: Some("agent-harbor-rest".to_string()),
    }
}

async fn admin_pool(url: &str) -> AnyPool {
    ensure_drivers();
    AnyPoolOptions::new()
        .max_connections(5)
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("DATABASE_URL set ({url}) but connecting failed: {e}"))
}

/// A pool whose connections pin the test schema's search_path (used for seeding +
/// readback on the OWNER/superuser connection).
async fn schema_pool(url: &str, names: &PgNames) -> AnyPool {
    ensure_drivers();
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
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect with search_path failed: {e}"))
}

/// Rewrite the database name (the URL path segment) so the returned URL points at
/// `dbname` on the same host/credentials as `admin_url`.
fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has scheme");
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((head, q)) => (head, Some(q)),
        None => (rest, None),
    };
    let authority = authority_and_path
        .rsplit_once('/')
        .map(|(a, _)| a)
        .unwrap_or(authority_and_path);
    match query {
        Some(q) => format!("{scheme}://{authority}/{dbname}?{q}"),
        None => format!("{scheme}://{authority}/{dbname}"),
    }
}

/// Create a fresh, empty database for one test and return its connection URL. The
/// full `Server` boot runs ah-local-db migrations on this database's `public`
/// schema, so each Server-booting test gets its own database to avoid `public`
/// contention under the parallel runner.
async fn create_test_database(admin_url: &str, dbname: &str) -> String {
    let admin = admin_pool(admin_url).await;
    sqlx::raw_sql(format!("CREATE DATABASE {dbname}").as_str())
        .execute(&admin)
        .await
        .unwrap_or_else(|e| panic!("CREATE DATABASE {dbname} failed: {e}"));
    admin.close().await;
    url_with_database(admin_url, dbname)
}

/// Drop a test database (terminating any lingering backends first).
async fn drop_test_database(admin_url: &str, dbname: &str) {
    let admin = admin_pool(admin_url).await;
    let _ = sqlx::raw_sql(
        format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = '{dbname}' AND pid <> pg_backend_pid()"
        )
        .as_str(),
    )
    .execute(&admin)
    .await;
    let _ = sqlx::raw_sql(format!("DROP DATABASE IF EXISTS {dbname}").as_str())
        .execute(&admin)
        .await;
    admin.close().await;
}

async fn teardown(admin: &AnyPool, names: &PgNames) {
    let _ = sqlx::raw_sql(&format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {sec} CASCADE;",
        schema = names.schema,
        sec = names.sec_schema,
    ))
    .execute(admin)
    .await;
    for role in [
        &names.request,
        &names.worker,
        &names.owner,
        &names.maintenance,
    ] {
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {role}")).execute(admin).await;
    }
}

fn bearer_for(user_id: &str, email: &str) -> String {
    let config = trusted_jwt();
    let claims = AccessTokenClaims {
        sub: user_id.to_string(),
        email: email.to_string(),
        org_id: None,
        tenant_id: None,
        role: None,
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        exp: chrono::Utc::now().timestamp() + 900,
        iat: chrono::Utc::now().timestamp(),
    };
    format!("Bearer {}", create_access_token(&config, &claims).unwrap())
}

async fn create_user(pool: &AnyPool, email: &str) -> String {
    let user_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, true)")
        .bind(&user_id)
        .bind(email)
        .bind("Hosted Boot User")
        .execute(pool)
        .await
        .unwrap();
    user_id
}

/// Create an active org and add `owner_id` as `owner`. Returns the org id.
async fn create_org(pool: &AnyPool, slug: &str, owner_id: &str) -> String {
    let org_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO tenants (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(&org_id)
    .bind("Hosted Boot Org")
    .bind(slug)
    .execute(pool)
    .await
    .unwrap();
    let member_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'owner')",
    )
    .bind(&member_id)
    .bind(&org_id)
    .bind(owner_id)
    .execute(pool)
    .await
    .unwrap();
    org_id
}

/// Seed one managed_executors row for an org; returns its id.
async fn add_executor(pool: &AnyPool, org_id: &str) -> String {
    let id = format!("exec-{}", uniq());
    sqlx::query(
        "INSERT INTO managed_executors \
         (id, org_id, machine_class, os, cpu_arch, region, status, per_second_rate_micros, provisioned_at) \
         VALUES ($1, $2::uuid, 'standard', 'linux', 'x86_64', 'us-east', 'running', 139, NOW())",
    )
    .bind(&id)
    .bind(org_id)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn body_json(body: Body) -> serde_json::Value {
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// The 32-byte test KEK (fixed, NEVER production) — mirrors
/// `AccessPointConfig::test_sso_kek`.
fn test_sso_kek() -> (Vec<u8>, String) {
    (vec![0x42u8; 32], "hosted-boot-test-kek-v1".to_string())
}

/// Boot the SHARED forced-RLS hosted serving cell through the SAME path the
/// `ah-rest-server` real-hosted boot uses, with a dedicated `ah_request` serving
/// pool + the maintenance pool. Then wrap the cell router with the front-door
/// layer EXACTLY as `Server::build_app`'s real-hosted branch does, returning the
/// served app + the cell (for the RLS-alone probe + state assertions).
async fn boot_unified_app(url: &str, names: &PgNames) -> (Router, HostedCell) {
    // First boot uses the migration (superuser) URL for both roles so the schema /
    // RLS / roles exist and the request role is created.
    let migration_params = HostedServingParams {
        migration_url: url.to_string(),
        serving_url: None,
        jwt_config: trusted_jwt(),
        sso_kek: test_sso_kek(),
        names: Some(names.clone()),
        accrual_interval: Duration::from_secs(60),
        drain_interval: Duration::from_secs(60),
        billing_client_override: None,
    };
    let _ = boot_hosted_serving_cell(migration_params)
        .await
        .expect("ah-rest-server hosted boot must succeed against a forced-RLS Postgres");

    // Provision the request-role login, then boot the full production shape with a
    // dedicated request-role serving pool + the maintenance pool.
    let admin = admin_pool(url).await;
    let serving_url = test_support::prepare_request_login(&admin, url, names).await;
    let params = HostedServingParams {
        migration_url: url.to_string(),
        serving_url: Some(serving_url),
        jwt_config: trusted_jwt(),
        sso_kek: test_sso_kek(),
        names: Some(names.clone()),
        accrual_interval: Duration::from_secs(60),
        drain_interval: Duration::from_secs(60),
        billing_client_override: None,
    };
    let cell = boot_hosted_serving_cell(params).await.expect(
        "ah-rest-server hosted boot must succeed with a dedicated request-role serving pool",
    );

    // Wrap with the front-door layer exactly as `Server::build_app` does for the
    // real-hosted branch: production config + the JWT-derived signing key.
    let signing_key = derive_signing_key(TEST_JWT_SECRET.as_bytes());
    let front_door = FrontDoorConfig::production(DEFAULT_CANONICAL_ORIGIN.to_string(), signing_key);
    let app = front_door_layer(front_door, cell.router.clone());
    (app, cell)
}

// ============================================================================
// (a) forced-RLS bites through the served platform_router over ah_request.
// ============================================================================

#[tokio::test]
async fn rest_server_forced_rls_bites_through_served_platform_router() {
    let Some(url) = postgres_url() else {
        eprintln!(
            "rest_server_forced_rls_bites_through_served_platform_router: DATABASE_URL not set — \
             skipping"
        );
        return;
    };
    let admin = admin_pool(&url).await;
    let names = PgNames::with_suffix(&uniq());
    sqlx::raw_sql(&format!("CREATE SCHEMA IF NOT EXISTS {}", names.schema))
        .execute(&admin)
        .await
        .unwrap();

    let (app, cell) = boot_unified_app(&url, &names).await;

    // The serving role really is the non-superuser request role (so RLS binds).
    let serving_user: String = sqlx::query("SELECT current_user::text AS u")
        .fetch_one(&cell.state.pool)
        .await
        .unwrap()
        .get("u");
    assert_eq!(
        serving_user, names.request,
        "the served platform_router must run over the ah_request serving pool"
    );

    // Seed two orgs (A, B), each with a member + a tenant row, on the OWNER pool.
    let seed = schema_pool(&url, &names).await;
    let user_a = create_user(&seed, &format!("a-{}@hb.test", uniq())).await;
    let user_b = create_user(&seed, &format!("b-{}@hb.test", uniq())).await;
    let org_a = create_org(&seed, &format!("hb-a-{}", uniq()), &user_a).await;
    let org_b = create_org(&seed, &format!("hb-b-{}", uniq()), &user_b).await;
    let exec_a = add_executor(&seed, &org_a).await;
    let exec_b = add_executor(&seed, &org_b).await;

    let bearer_a = bearer_for(&user_a, "a@hb.test");

    // Mount the filter-BYPASSED RLS-alone probe onto the served app (the same
    // surface `access_point_rls_runtime_pg` uses) so we can prove RLS — not the
    // app filter — scopes the read.
    let app_with_probe = test_support::with_rls_probe_route(app.clone(), cell.state.clone());

    // Member of A lists only A's executor through the served platform_router.
    let list = app_with_probe
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/orgs/{org_a}/executors"))
                .header("Authorization", &bearer_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        list.status(),
        StatusCode::OK,
        "member of A may list A's executors"
    );
    let arr = body_json(list.into_body()).await;
    let ids: Vec<String> = arr
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        vec![exec_a.clone()],
        "the app-filtered list returns ONLY org A's executor"
    );

    // RLS-ALONE headline: the filter-bypassed probe STILL returns only A's row.
    let probe = app_with_probe
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/test/orgs/{org_a}/executors-unfiltered"))
                .header("Authorization", &bearer_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        probe.status(),
        StatusCode::OK,
        "filter-bypassed probe must serve for a member"
    );
    let probe_ids = body_json(probe.into_body()).await;
    let probe_ids: Vec<String> = probe_ids
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        probe_ids,
        vec![exec_a.clone()],
        "RLS ALONE (app filter removed) must still scope the read to org A — no cross-tenant leak",
    );
    assert!(
        !probe_ids.contains(&exec_b),
        "org B's executor must NOT be visible through the filter-bypassed read",
    );

    drop(seed);
    teardown(&admin, &names).await;
}

// ============================================================================
// (b) the front-door layer enforces the normative Worker-Contract behaviors.
// ============================================================================

#[tokio::test]
async fn rest_server_front_door_enforces_worker_contract() {
    let Some(url) = postgres_url() else {
        eprintln!(
            "rest_server_front_door_enforces_worker_contract: DATABASE_URL not set — skipping"
        );
        return;
    };
    let admin = admin_pool(&url).await;
    let names = PgNames::with_suffix(&uniq());
    sqlx::raw_sql(&format!("CREATE SCHEMA IF NOT EXISTS {}", names.schema))
        .execute(&admin)
        .await
        .unwrap();

    let (app, _cell) = boot_unified_app(&url, &names).await;

    // (b1) Alias host → 308 redirect to the canonical origin.
    let alias = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/portal")
                .header("host", "agent-harbor.dev")
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        alias.status(),
        StatusCode::PERMANENT_REDIRECT,
        "an alias host must 308-redirect to the canonical origin"
    );
    let loc = alias.headers().get("location").unwrap().to_str().unwrap();
    assert!(
        loc.starts_with(DEFAULT_CANONICAL_ORIGIN),
        "alias 308 must point at the canonical origin, got {loc}"
    );

    // (b2) Uncredentialed browser navigation to an app route → marketing redirect
    //      carrying a signed return-target.
    let nav = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/portal")
                .header("host", "agent-harbor.com")
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        nav.status().is_redirection(),
        "a logged-out browser navigation must be redirected (to marketing), got {}",
        nav.status()
    );
    let nav_loc = nav.headers().get("location").unwrap().to_str().unwrap();
    assert!(
        nav_loc.contains("returnTo=") || nav_loc.contains("return_to="),
        "the marketing redirect must carry a signed return-target, got {nav_loc}"
    );

    // (b3) Unauthenticated PROTECTED /api/v1/... → JSON 401 (the router's, reached
    //      through the pass-through layer — never an HTML redirect).
    let unauth_api = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/orgs/{}/members", uuid::Uuid::new_v4()))
                .header("host", "agent-harbor.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        unauth_api.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated protected /api/v1 route must return 401 (router's JSON, not a redirect)"
    );
    assert!(
        unauth_api.headers().get("location").is_none(),
        "the /api/* 401 must NOT be an HTML redirect"
    );

    // (b4) A Bearer-credentialed /api/* request passes through the front-door to
    //      the router (which then makes its own authorization decision).
    let bearer = bearer_for(&uuid::Uuid::new_v4().to_string(), "passthrough@hb.test");
    let credentialed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/orgs/{}/members", uuid::Uuid::new_v4()))
                .header("host", "agent-harbor.com")
                .header("Authorization", &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // The front-door passed it through; the router answered for real (403 for a
    // non-member). Crucially it is NOT a front-door redirect / unrecognized-host.
    assert!(
        credentialed.headers().get("location").is_none(),
        "a Bearer /api/* request must reach the router, not be redirected by the front-door"
    );
    assert!(
        credentialed.status() == StatusCode::FORBIDDEN
            || credentialed.status() == StatusCode::NOT_FOUND
            || credentialed.status() == StatusCode::OK,
        "a Bearer /api/* request must reach the router and get its decision, got {}",
        credentialed.status()
    );

    teardown(&admin, &names).await;
}

// ============================================================================
// (c) agent-execution routes stay reachable through the unified app.
// ============================================================================

#[tokio::test]
async fn rest_server_agent_execution_routes_stay_reachable() {
    let Some(admin_url) = postgres_url() else {
        eprintln!(
            "rest_server_agent_execution_routes_stay_reachable: DATABASE_URL not set — skipping"
        );
        return;
    };
    // The full `Server` boot runs ah-local-db migrations on `public`, so give this
    // test its own database. The platform plane still uses a per-run-unique PgNames
    // schema + (cluster-global) role set via the test seam.
    let dbname = format!("hostedboot_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = PgNames::with_suffix(&uniq());
    sqlx::raw_sql(&format!("CREATE SCHEMA IF NOT EXISTS {}", names.schema))
        .execute(&admin)
        .await
        .unwrap();
    // Pre-create the schema + roles by booting the migration step once (superuser
    // URL for both roles), then provision the request-role login for serving.
    let migration_params = HostedServingParams {
        migration_url: url.clone(),
        serving_url: None,
        jwt_config: trusted_jwt(),
        sso_kek: test_sso_kek(),
        names: Some(names.clone()),
        accrual_interval: Duration::from_secs(60),
        drain_interval: Duration::from_secs(60),
        billing_client_override: None,
    };
    boot_hosted_serving_cell(migration_params)
        .await
        .expect("pre-boot to create the per-run schema + roles");
    let serving_url = test_support::prepare_request_login(&admin, &url, &names).await;

    let seed = schema_pool(&url, &names).await;
    let web_email = format!("webui-{}@example.test", uniq());
    let web_user = create_user(&seed, &web_email).await;
    let web_org = create_org(&seed, &format!("webui-org-{}", uniq()), &web_user).await;
    let raw_session = format!("hosted-cookie-{}", uniq());
    let csrf_token = format!("csrf-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&raw_session))
    .bind(&web_user)
    .bind(&csrf_token)
    .bind(&web_org)
    .execute(&seed)
    .await
    .expect("seed real hosted WebUI cookie session");
    seed.close().await;

    // Boot the FULL real ah-rest-server through the production `Server::new` path
    // with the real-hosted surface enabled (multi-tenant + platform + PG, NOT the
    // readiness fixtures), with the per-run-unique PgNames seam.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(serving_url),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: None,
            executor_svid_ca_key_path: None,
            executor_trust_domain: None,
            executor_gateway_url: None,
            byo_executor_enabled: false,
            managed_executor_enabled: false,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };

    let server = match Server::new(config).await {
        Ok(s) => s,
        Err(e) => {
            teardown(&admin, &names).await;
            admin.close().await;
            drop_test_database(&admin_url, &dbname).await;
            panic!("the unified real-hosted ah-rest-server must boot: {e}");
        }
    };
    let bound = server.bind().await.expect("bind unified hosted server");
    let addr = bound.local_addr();
    let base = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // `/api/v1/version` is a public agent-execution route: the front-door passes
    // `/api/*` through; the handler answers 200. It is NOT bounced.
    let mut version_ok = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = client.get(format!("{base}/api/v1/version")).send().await {
            // The front-door must not redirect an /api/* route.
            assert!(
                !resp.status().is_redirection(),
                "/api/v1/version must not be redirected by the front-door"
            );
            if resp.status().is_success() {
                version_ok = true;
                break;
            }
        }
        if tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        version_ok,
        "the agent-execution `/api/v1/version` route must stay reachable on the unified hosted server",
    );

    // The hosted WebUI bootstraps its identity through this platform route. Drive
    // it through the canonical production host and the full Server socket so a
    // missing mount is observed as 404 rather than hidden by an in-memory test
    // router. The unauthenticated response is an API-shaped 401, never the
    // browser-navigation redirect used by the front door.
    let unauthenticated_user = client
        .get(format!("{base}/api/v1/user/me"))
        .header("host", "agent-harbor.com")
        .send()
        .await
        .expect("unauthenticated current-user request reaches unified platform API");
    assert_eq!(
        unauthenticated_user.status(),
        StatusCode::UNAUTHORIZED,
        "the mounted current-user route must reject a missing session with 401 (not 404)",
    );
    assert!(
        unauthenticated_user.headers().get("location").is_none(),
        "an unauthenticated current-user API request must not redirect",
    );
    assert_eq!(
        unauthenticated_user
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json"),
        "the unauthenticated current-user failure must be JSON",
    );
    let unauthenticated_body: serde_json::Value = unauthenticated_user
        .json()
        .await
        .expect("the unauthenticated current-user response is valid JSON");
    assert!(
        unauthenticated_body.is_object(),
        "the unauthenticated current-user response must be a JSON error object",
    );

    // The cookie is backed by the production PostgreSQL auth_sessions table.
    // Identity and org authority must be authored by the platform router from
    // users + active membership under the forced-RLS request pool; neither is
    // accepted from a browser claim or an in-memory readiness fixture.
    let authenticated_user = client
        .get(format!("{base}/api/v1/user/me"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("authenticated current-user request reaches unified platform API");
    assert_eq!(
        authenticated_user.status(),
        StatusCode::OK,
        "a real production cookie session must resolve the DB-backed current-user route (not 404)",
    );
    let authenticated_body: serde_json::Value = authenticated_user
        .json()
        .await
        .expect("the authenticated current-user response is valid JSON");
    assert_eq!(authenticated_body["id"], web_user);
    assert_eq!(authenticated_body["email"], web_email);
    assert_eq!(authenticated_body["orgId"], web_org);
    assert_eq!(authenticated_body["orgRole"], "owner");
    assert_eq!(authenticated_body["isPlatformAdmin"], false);
    assert_eq!(authenticated_body["platformRole"], "member");
    assert_eq!(authenticated_body["role"], "member");
    assert_eq!(authenticated_body["roles"], serde_json::json!(["member"]));

    // Keep the existing task assertion after the current-user bootstrap. This
    // proves adding the platform route did not shadow the agent-execution API
    // the WebUI uses immediately after authentication.
    let tasks = client
        .get(format!("{base}/api/v1/tasks"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("real hosted cookie request reaches unified task API");
    assert_eq!(
        tasks.status(),
        StatusCode::OK,
        "a real platform cookie must resolve its authoritative org through the request-role pool"
    );

    // The bare `/vm-sessions/launch` agent-execution route is reachable: the
    // front-door passes it through to the handler (it is not bounced as an
    // unrecognized host or redirected to marketing). An unauthenticated POST with
    // an empty body reaches the handler, which rejects it (4xx) — NOT a front-door
    // 308/3xx redirect and NOT a 404 (which would mean the route vanished).
    let vm = client
        .post(format!("{base}/api/v1/vm-sessions/launch"))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("vm-sessions/launch request");
    assert!(
        !vm.status().is_redirection(),
        "the agent-execution /vm-sessions/launch route must not be redirected by the front-door",
    );
    assert_ne!(
        vm.status(),
        StatusCode::NOT_FOUND,
        "the agent-execution /vm-sessions/launch route must still be mounted (reachable)",
    );

    handle.abort();
    teardown(&admin, &names).await;
    admin.close().await;
    drop_test_database(&admin_url, &dbname).await;
}
