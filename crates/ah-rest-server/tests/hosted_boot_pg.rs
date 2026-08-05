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
//!     proves a real platform cookie resolves through the forced-RLS request pool,
//!     reaches `/api/v1/user/me` with its live org/team memberships, and can reach
//!     `/api/v1/tasks`; the in-memory readiness store is not involved.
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
use ah_local_db::{
    DEFAULT_CELL_ID, ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore, ServerNodeStore,
};
use ah_platform_api::front_door::{
    DEFAULT_CANONICAL_ORIGIN, FrontDoorConfig, derive_signing_key, front_door_layer,
};
use ah_platform_api::hosted_boot::{HostedServingParams, boot_hosted_serving_cell};
use ah_platform_api::hosted_cell::HostedCell;
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support;
use ah_rest_api_contract::SessionEvent as ApiSessionEvent;
use ah_rest_server::config::PlatformConfig;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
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

fn test_executor_ca() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("create executor CA fixture directory");
    let cert_path = directory.path().join("executor-ca.pem");
    let key_path = directory.path().join("executor-ca-key.pem");
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("create executor CA parameters");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "Hosted Browser Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("generate executor CA key");
    let cert = params.self_signed(&key).expect("self-sign executor CA");
    std::fs::write(&cert_path, cert.pem()).expect("write executor CA certificate");
    std::fs::write(&key_path, key.serialize_pem()).expect("write executor CA key");
    (directory, cert_path, key_path)
}

async fn seed_live_byo_gateway(
    pool: &AnyPool,
    executor_id: &str,
    gateway_id: &str,
    org_id: &str,
    team_id: &str,
    serial: &str,
) {
    let now = chrono::Utc::now().timestamp();
    ServerNodeStore::new(pool)
        .register(
            gateway_id,
            "hosted-browser-test",
            &format!("internal-{gateway_id}"),
        )
        .await
        .expect("register BYO gateway node");
    IssuedSvidStore::new(pool)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: org_id.to_string(),
            team_id: Some(team_id.to_string()),
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
        })
        .await
        .expect("record live BYO executor SVID");
    let claim = ExecutorGatewayStore::new(pool)
        .claim_authorized(
            DEFAULT_CELL_ID,
            executor_id,
            gateway_id,
            300,
            org_id,
            serial,
        )
        .await
        .expect("claim live BYO executor gateway");
    assert!(claim.claimed, "fresh BYO gateway claim must win");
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
        tenant_id: None,
        org_id: None,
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
        "INSERT INTO orgs (id, name, slug, status, plan) \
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

/// Create an org with a caller-selected UUID so cross-org switcher ordering is
/// deterministic in the production browser fixture.
async fn create_org_with_id(pool: &AnyPool, org_id: &str, slug: &str, owner_id: &str) -> String {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(org_id)
    .bind(format!("Hosted Boot Org {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'owner')",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(owner_id)
    .execute(pool)
    .await
    .unwrap();
    org_id.to_string()
}

/// Create one team and make `member_id` a live member. The explicit canonical
/// UUID exercises the same strict X-AH-Team representation used in production.
async fn create_team(
    pool: &AnyPool,
    org_id: &str,
    member_id: &str,
    team_id: &str,
    name: &str,
    slug: &str,
    status: &str,
) -> String {
    sqlx::query(
        "INSERT INTO teams (id, org_id, name, slug, status) \
         VALUES ($1, $2::uuid, $3, $4, $5)",
    )
    .bind(team_id)
    .bind(org_id)
    .bind(name)
    .bind(slug)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
    )
    .bind(format!("membership-{}", uniq()))
    .bind(team_id)
    .bind(org_id)
    .bind(member_id)
    .execute(pool)
    .await
    .unwrap();
    team_id.to_string()
}

#[derive(Debug)]
struct TeamDashboardFixture {
    task_id: String,
    session_id: String,
    executor_ids: Vec<String>,
}

async fn hosted_browser_json(
    client: &reqwest::Client,
    base: &str,
    raw_session: &str,
    path: &str,
    selected_team: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request =
        client.get(format!("{base}{path}")).header("host", "agent-harbor.com").header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        );
    if let Some(team) = selected_team {
        request = request.header("X-AH-Team", team);
    }
    let response = request.send().await.expect("hosted browser API request");
    let status = response.status();
    let body = response.json().await.expect("hosted browser API JSON");
    (status, body)
}

/// Seed distinct product-owned task/session rows for one team in the public
/// ah-local-db schema. Membership lives in the platform schema; the shared UUID
/// org/team ids are the join between the two production surfaces.
async fn seed_team_dashboard_fixture(
    pool: &AnyPool,
    org_id: &str,
    team_id: &str,
    marker: &str,
    executor_count: usize,
) -> TeamDashboardFixture {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) \
         VALUES ($1::uuid, $2, $3, 'active') ON CONFLICT(id) DO NOTHING",
    )
    .bind(org_id)
    .bind(format!("Dashboard {marker}"))
    .bind(format!("dashboard-{marker}"))
    .execute(pool)
    .await
    .expect("seed product org");

    let task_id = format!("task-{marker}-{}", uniq());
    let session_id = format!("session-{marker}-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, team_id, prompt, status, created_at, updated_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW(), NOW())",
    )
    .bind(&task_id)
    .bind(org_id)
    .bind(team_id)
    .bind(format!("{marker} selected-team task"))
    .execute(pool)
    .await
    .expect("seed team task");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, task_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW())",
    )
    .bind(&session_id)
    .bind(org_id)
    .bind(team_id)
    .bind(&task_id)
    .execute(pool)
    .await
    .expect("seed team session");
    sqlx::query(
        "INSERT INTO task_launch_params \
         (org_id, team_id, session_id, prompt, browser_automation) \
         VALUES ($1::uuid, $2, $3, $4, 1)",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(&session_id)
    .bind(format!("{marker} selected-team session"))
    .execute(pool)
    .await
    .expect("seed team session launch parameters");

    // The native EventSource and raw conversation proof read this exact event
    // through the production SessionStore. Keeping it in the durable event log
    // proves a cross-org selected session remains interactive beyond list APIs.
    let native_event_marker = format!("{marker} cross-org selected-team native event");
    let event = ApiSessionEvent::error(native_event_marker, 1_800_000_000_000);
    sqlx::query(
        "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
         VALUES ($1, 1, 'error', $2, $3)",
    )
    .bind(&session_id)
    .bind(serde_json::to_string(&event).expect("serialize seeded session event"))
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await
    .expect("seed durable selected-team native event");

    TeamDashboardFixture {
        task_id,
        session_id,
        executor_ids: (0..executor_count)
            .map(|index| format!("byo-{marker}-{index}-{}", uniq()))
            .collect(),
    }
}

/// Seed a team-owned session whose caller-chosen id exercises Axum's encoded
/// path-parameter semantics (for example, an id containing `/` addressed as
/// `%2F`). The public REST client percent-encodes every session-id segment, so
/// these ids are part of the supported transport contract even though the usual
/// generated ids contain only UUID-safe characters.
async fn seed_team_session_with_id(
    pool: &AnyPool,
    org_id: &str,
    team_id: &str,
    session_id: &str,
    marker: &str,
) -> String {
    let task_id = format!("task-{marker}-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, team_id, prompt, status, created_at, updated_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW(), NOW())",
    )
    .bind(&task_id)
    .bind(org_id)
    .bind(team_id)
    .bind(format!("{marker} encoded-id task"))
    .execute(pool)
    .await
    .expect("seed encoded-id task");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, task_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW())",
    )
    .bind(session_id)
    .bind(org_id)
    .bind(team_id)
    .bind(&task_id)
    .execute(pool)
    .await
    .expect("seed encoded-id session");
    sqlx::query(
        "INSERT INTO task_launch_params \
         (org_id, team_id, session_id, prompt, browser_automation) \
         VALUES ($1::uuid, $2, $3, $4, 1)",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(session_id)
    .bind(format!("{marker} encoded-id session"))
    .execute(pool)
    .await
    .expect("seed encoded-id session launch parameters");

    task_id
}

async fn remove_team_session_with_id_fixture(pool: &AnyPool, session_id: &str, task_id: &str) {
    sqlx::query("DELETE FROM task_launch_params WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await
        .expect("remove encoded-id session launch parameters");
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(session_id)
        .execute(pool)
        .await
        .expect("remove encoded-id session");
    sqlx::query("DELETE FROM tasks WHERE id = $1")
        .bind(task_id)
        .execute(pool)
        .await
        .expect("remove encoded-id task");
}

async fn seed_live_byo_gateways(
    pool: &AnyPool,
    fixture: &TeamDashboardFixture,
    org_id: &str,
    team_id: &str,
    serial_prefix: char,
) {
    for (index, executor_id) in fixture.executor_ids.iter().enumerate() {
        seed_live_byo_gateway(
            pool,
            executor_id,
            &format!("gateway-{}", uniq()),
            org_id,
            team_id,
            &format!("{serial_prefix}{index:03x}"),
        )
        .await;
    }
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
    let _ = tracing_subscriber::fmt::try_init();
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
    let browser_e2e = std::env::var_os("AHPR_BROWSER_E2E").is_some();
    if browser_e2e {
        let webui_dir = std::env::var("AH_WEBUI_DIR")
            .expect("AHPR_BROWSER_E2E requires AH_WEBUI_DIR from webui-build-csr");
        assert!(
            std::path::Path::new(&webui_dir).join("index.html").is_file(),
            "AH_WEBUI_DIR must contain the production CSR index.html"
        );
    }
    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();

    let seed = schema_pool(&url, &names).await;
    const TEAM_DEFAULT: &str = "11111111-1111-4111-8111-111111111111";
    const TEAM_SECOND: &str = "22222222-2222-4222-8222-222222222222";
    const TEAM_CROSS_ORG: &str = "33333333-3333-4333-8333-333333333333";
    const TEAM_NONMEMBER: &str = "44444444-4444-4444-8444-444444444444";
    const TEAM_INACTIVE: &str = "55555555-5555-4555-8555-555555555555";
    const TEAM_SAME_ORG_NONMEMBER: &str = "66666666-6666-4666-8666-666666666666";
    const TEAM_UNKNOWN: &str = "99999999-9999-4999-8999-999999999999";
    const CROSS_ORG: &str = "ffffffff-ffff-4fff-bfff-fffffffffff1";
    const NONMEMBER_ORG: &str = "ffffffff-ffff-4fff-bfff-fffffffffff2";
    let web_email = format!("webui-{}@example.test", uniq());
    let web_user = create_user(&seed, &web_email).await;
    let web_org = create_org(&seed, &format!("webui-org-{}", uniq()), &web_user).await;
    let web_team = create_team(
        &seed,
        &web_org,
        &web_user,
        TEAM_DEFAULT,
        "Alpha",
        &format!("webui-team-{}", uniq()),
        "active",
    )
    .await;
    let second_team = create_team(
        &seed,
        &web_org,
        &web_user,
        TEAM_SECOND,
        "Beta",
        &format!("webui-team-second-{}", uniq()),
        "active",
    )
    .await;
    let cross_org = create_org_with_id(
        &seed,
        CROSS_ORG,
        &format!("cross-org-{}", uniq()),
        &web_user,
    )
    .await;
    let cross_team = create_team(
        &seed,
        &cross_org,
        &web_user,
        TEAM_CROSS_ORG,
        "Gamma",
        &format!("cross-team-{}", uniq()),
        "active",
    )
    .await;
    let inactive_team = create_team(
        &seed,
        &web_org,
        &web_user,
        TEAM_INACTIVE,
        "Inactive",
        &format!("inactive-team-{}", uniq()),
        "inactive",
    )
    .await;

    // A second user owns both a same-org team and a separate-org team. The
    // authenticated browser belongs to neither: the former is the decisive
    // intra-org ownership control, while the latter retains the hard RLS/org
    // isolation control.
    let other_user = create_user(&seed, &format!("other-{}@example.test", uniq())).await;
    let same_org_nonmember_team = create_team(
        &seed,
        &web_org,
        &other_user,
        TEAM_SAME_ORG_NONMEMBER,
        "Same Org Forbidden",
        &format!("same-org-forbidden-team-{}", uniq()),
        "active",
    )
    .await;
    let other_org = create_org_with_id(
        &seed,
        NONMEMBER_ORG,
        &format!("other-org-{}", uniq()),
        &other_user,
    )
    .await;
    let other_team = create_team(
        &seed,
        &other_org,
        &other_user,
        TEAM_NONMEMBER,
        "Forbidden",
        &format!("other-team-{}", uniq()),
        "active",
    )
    .await;
    let raw_session = format!("hosted-cookie-{}", uniq());
    let csrf_token = format!("csrf-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&raw_session))
    .bind(&web_user)
    .bind(&csrf_token)
    .bind(&web_org)
    .bind(&web_team)
    .execute(&seed)
    .await
    .expect("seed real hosted WebUI cookie session");

    // Viewer control for the explicit `team_id IS NULL` policy: the user is a
    // live member of both the org and default team, but is not an org operator.
    let viewer_user = create_user(&seed, &format!("viewer-{}@example.test", uniq())).await;
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'viewer')",
    )
    .bind(format!("viewer-org-membership-{}", uniq()))
    .bind(&web_org)
    .bind(&viewer_user)
    .execute(&seed)
    .await
    .expect("seed viewer org membership");
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ($1, $2, $3::uuid, $4, 'viewer', 'active')",
    )
    .bind(format!("viewer-team-membership-{}", uniq()))
    .bind(&web_team)
    .bind(&web_org)
    .bind(&viewer_user)
    .execute(&seed)
    .await
    .expect("seed viewer team membership");
    let viewer_raw_session = format!("hosted-viewer-cookie-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&viewer_raw_session))
    .bind(&viewer_user)
    .bind(format!("viewer-csrf-{}", uniq()))
    .bind(&web_org)
    .bind(&web_team)
    .execute(&seed)
    .await
    .expect("seed viewer hosted cookie session");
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
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
        },
        hosted_pg_names: Some(names.clone()),
        enable_webui: browser_e2e,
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
    let default_data = seed_team_dashboard_fixture(&admin, &web_org, &web_team, "alpha", 1).await;
    let second_data = seed_team_dashboard_fixture(&admin, &web_org, &second_team, "beta", 2).await;
    let cross_data = seed_team_dashboard_fixture(&admin, &cross_org, &cross_team, "gamma", 3).await;
    let other_data =
        seed_team_dashboard_fixture(&admin, &other_org, &other_team, "forbidden", 4).await;
    let same_org_nonmember_data = seed_team_dashboard_fixture(
        &admin,
        &web_org,
        &same_org_nonmember_team,
        "same-org-forbidden",
        1,
    )
    .await;
    let slash_session_id = format!("session/beta-{}", uniq());
    let dot_session_id = format!("session.beta-{}", uniq());
    let org_level_session_id = format!("session-org-level-{}", uniq());
    seed_live_byo_gateways(&admin, &default_data, &web_org, &web_team, 'a').await;
    seed_live_byo_gateways(&admin, &second_data, &web_org, &second_team, 'b').await;
    seed_live_byo_gateways(&admin, &cross_data, &cross_org, &cross_team, 'c').await;
    seed_live_byo_gateways(&admin, &other_data, &other_org, &other_team, 'd').await;
    seed_live_byo_gateways(
        &admin,
        &same_org_nonmember_data,
        &web_org,
        &same_org_nonmember_team,
        'e',
    )
    .await;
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

    let unauthenticated_me = client
        .get(format!("{base}/api/v1/user/me"))
        .header("host", "agent-harbor.com")
        .send()
        .await
        .expect("unauthenticated current-user request reaches front door");
    assert_eq!(
        unauthenticated_me.status(),
        StatusCode::UNAUTHORIZED,
        "the current-user route must stay authentication-gated"
    );
    assert!(
        unauthenticated_me.headers().get("location").is_none(),
        "an unauthenticated API request must return JSON 401, not redirect"
    );

    if browser_e2e {
        let unauthenticated_webui = client
            .get(&base)
            .header("host", "agent-harbor.com")
            .header(reqwest::header::ACCEPT, "text/html")
            .send()
            .await
            .expect("unauthenticated production WebUI navigation reaches front door");
        assert_eq!(
            unauthenticated_webui.status(),
            StatusCode::FOUND,
            "the outer production front door must deny an unauthenticated WebUI navigation"
        );
        assert!(
            unauthenticated_webui
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|location| location.starts_with("https://get.agent-harbor.com/")),
            "the denied WebUI navigation must point at the configured marketing boundary"
        );
    }

    let current_user = client
        .get(format!("{base}/api/v1/user/me"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("authenticated current-user request reaches the real platform router");
    assert_eq!(
        current_user.status(),
        StatusCode::OK,
        "a live hosted cookie must resolve GET /api/v1/user/me on the unified production surface"
    );
    let current_user: serde_json::Value = current_user.json().await.expect("current-user JSON");
    assert_eq!(current_user["id"], web_user);
    assert_eq!(current_user["userId"], web_user);
    assert_eq!(current_user["email"], web_email);
    assert_eq!(current_user["tenantId"], web_org);
    assert_eq!(current_user["orgId"], web_org);
    assert_eq!(current_user["org_id"], web_org);
    assert_eq!(current_user["isPlatformAdmin"], false);
    let teams = current_user["teams"].as_array().expect("current-user teams");
    assert_eq!(teams.len(), 3, "every live team membership is returned");
    for expected in [&web_team, &second_team, &cross_team] {
        assert!(teams.iter().any(|team| team["team_id"] == *expected));
    }
    assert!(
        teams
            .iter()
            .any(|team| team["team_id"] == cross_team && team["org_id"] == cross_org),
        "an authorized cross-org team must be offered by the live profile"
    );
    assert!(
        teams.iter().all(|team| team["team_id"] != other_team),
        "another user's team must never leak through /api/v1/user/me"
    );
    assert!(
        teams.iter().all(|team| team["team_id"] != same_org_nonmember_team),
        "a same-org team without live membership must never leak through /api/v1/user/me"
    );
    assert!(
        teams.iter().all(|team| team["org_id"] != other_org),
        "another user's org must never leak through /api/v1/user/me"
    );
    assert!(
        teams.iter().all(|team| team["team_id"] != inactive_team),
        "an inactive team must disappear from the live switcher"
    );

    // Absence is explicitly deterministic: the live session's acting org plus
    // its re-verified acting team (TEAM_DEFAULT), not an org aggregate. Every
    // explicit case below must change all three user-visible data surfaces.
    for (label, selected_team, expected) in [
        ("absent deterministic default", None, &default_data),
        ("explicit default", Some(web_team.as_str()), &default_data),
        (
            "same-org non-default",
            Some(second_team.as_str()),
            &second_data,
        ),
        (
            "authorized cross-org",
            Some(cross_team.as_str()),
            &cross_data,
        ),
    ] {
        let (task_status, task_body) =
            hosted_browser_json(&client, &base, &raw_session, "/api/v1/tasks", selected_team).await;
        assert_eq!(task_status, StatusCode::OK, "{label}: task status");
        let task_ids: Vec<_> = task_body["tasks"]
            .as_array()
            .expect("task items")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            task_ids,
            vec![expected.task_id.as_str()],
            "{label}: task scope"
        );

        let (session_status, session_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/sessions",
            selected_team,
        )
        .await;
        assert_eq!(session_status, StatusCode::OK, "{label}: session status");
        let session_ids: Vec<_> = session_body["items"]
            .as_array()
            .expect("session items")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            session_ids,
            vec![expected.session_id.as_str()],
            "{label}: session scope"
        );

        let (executor_status, executor_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/executors",
            selected_team,
        )
        .await;
        assert_eq!(executor_status, StatusCode::OK, "{label}: executor status");
        let executor_ids: std::collections::HashSet<_> = executor_body["items"]
            .as_array()
            .expect("executor items")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            executor_ids,
            expected.executor_ids.iter().map(String::as_str).collect(),
            "{label}: durable BYO inventory scope"
        );

        let (summary_status, summary_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/executors/summary",
            selected_team,
        )
        .await;
        assert_eq!(
            summary_status,
            StatusCode::OK,
            "{label}: executor summary status"
        );
        assert_eq!(
            summary_body["total"],
            expected.executor_ids.len(),
            "{label}: executor summary total"
        );
        assert_eq!(
            summary_body["available"],
            expected.executor_ids.len(),
            "{label}: executor summary available"
        );
        assert_eq!(
            summary_body["byOs"]["unknown"]["total"],
            expected.executor_ids.len(),
            "{label}: executor summary durable unknown-OS bucket"
        );
    }

    // Keep special encoded-id fixtures out of the dashboard cardinality proof
    // above. They are inserted only for the following by-id route probes.
    let slash_task_id = seed_team_session_with_id(
        &admin,
        &web_org,
        &second_team,
        &slash_session_id,
        "beta-slash",
    )
    .await;
    let dot_task_id =
        seed_team_session_with_id(&admin, &web_org, &second_team, &dot_session_id, "beta-dot")
            .await;

    let websocket_request = |session_id: &str, selected_team: Option<&str>| {
        let selected = selected_team
            .map(|team| format!("&__ah_selected_team={team}"))
            .unwrap_or_default();
        client
            .get(format!(
                "{base}/api/v1/sessions/{session_id}/terminal?mode=observer{selected}"
            ))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header(reqwest::header::CONNECTION, "upgrade")
            .header(reqwest::header::UPGRADE, "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
    };

    // Middleware-order regression: this ordinary owning-team request can only
    // succeed when tenant middleware has populated TenantContext/TeamContext
    // before the session-scope middleware runs. Pair it with the same-org
    // foreign-team 404 below so bypassing the scope layer cannot make the test
    // pass accidentally.
    //
    // A selected team is resource ownership, not merely a way to choose the
    // surrounding org. Prove the same-org boundary on every transport class:
    // ordinary JSON detail, raw HTML, native EventSource and terminal WebSocket.
    let own_detail = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            default_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("owning-team detail request");
    let own_detail_status = own_detail.status();
    if own_detail_status != StatusCode::OK {
        let body = own_detail.text().await.expect("owning-team detail error body");
        panic!("owning-team detail status={own_detail_status} body={body}");
    }

    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, status, started_at) \
         VALUES ($1, $2::uuid, NULL, 'running', NOW())",
    )
    .bind(&org_level_session_id)
    .bind(&web_org)
    .execute(&admin)
    .await
    .expect("seed explicit org-level session");
    let owner_org_level = client
        .get(format!("{base}/api/v1/sessions/{org_level_session_id}"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("owner org-level session request");
    assert_eq!(
        owner_org_level.status(),
        StatusCode::OK,
        "org owner may address an explicitly unassigned session"
    );
    let viewer_org_level = client
        .get(format!("{base}/api/v1/sessions/{org_level_session_id}"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={viewer_raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("viewer org-level session request");
    assert_eq!(
        viewer_org_level.status(),
        StatusCode::NOT_FOUND,
        "org-level resources are reserved for owner/operator, not ordinary viewers"
    );
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(&org_level_session_id)
        .execute(&admin)
        .await
        .expect("remove org-level role-policy fixture before dashboard assertions");

    let own_raw = client
        .get(format!(
            "{base}/api/v1/sessions/{}/conversation?format=html",
            default_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("owning-team raw request");
    assert_eq!(own_raw.status(), StatusCode::OK);
    assert!(
        own_raw
            .text()
            .await
            .expect("owning-team raw body")
            .contains("alpha cross-org selected-team native event"),
        "owning Alpha raw resource must contain its durable event"
    );

    let mut own_sse = client
        .get(format!(
            "{base}/api/v1/sessions/{}/events?from=0&__ah_selected_team={}",
            default_data.session_id, web_team
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("owning-team native SSE request");
    assert_eq!(own_sse.status(), StatusCode::OK);
    let mut own_sse_body = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), own_sse.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                own_sse_body.push_str(&String::from_utf8_lossy(&chunk));
                if own_sse_body.contains("alpha cross-org selected-team native event") {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read owning-team SSE body: {error}"),
            Err(_) => continue,
        }
    }
    assert!(
        own_sse_body.contains("alpha cross-org selected-team native event"),
        "owning Alpha SSE must deliver its durable event; body={own_sse_body:?}"
    );
    let own_ws = websocket_request(&default_data.session_id, Some(web_team.as_str()))
        .send()
        .await
        .expect("owning-team terminal request");
    assert_eq!(own_ws.status(), StatusCode::SWITCHING_PROTOCOLS);

    let other_selected_from_alpha = client
        .get(format!("{base}/api/v1/sessions/{}", second_data.session_id))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("same-org other-team detail control");
    assert_eq!(
        other_selected_from_alpha.status(),
        StatusCode::NOT_FOUND,
        "selected Alpha must not address a Beta-owned session despite membership in both"
    );
    let other_selected_from_beta = client
        .get(format!("{base}/api/v1/sessions/{}", second_data.session_id))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("same-org owning-team detail control");
    assert_eq!(other_selected_from_beta.status(), StatusCode::OK);

    // The router matches the encoded URI segment but every handler receives the
    // once-decoded Axum Path capture. The pre-handler ownership gate must use
    // that exact same capture. A raw-path gate would look up the literal `%2D`
    // alias, see no scope, and let the handler resolve this real Beta row under
    // Alpha's org-only context.
    let encoded_beta_id = second_data.session_id.replacen('-', "%2D", 1);
    assert_ne!(encoded_beta_id, second_data.session_id);
    let encoded_beta_detail_for_alpha = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}?view=full"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("encoded Beta detail from selected Alpha");
    assert_eq!(
        encoded_beta_detail_for_alpha.status(),
        StatusCode::NOT_FOUND,
        "encoded alias must not bypass selected-team detail ownership"
    );

    let encoded_beta_raw_for_alpha = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/conversation?format=html"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("encoded Beta raw resource from selected Alpha");
    assert_eq!(encoded_beta_raw_for_alpha.status(), StatusCode::NOT_FOUND);

    let encoded_beta_sse_for_alpha = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/events?from=0&__ah_selected_team={web_team}"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("encoded Beta SSE from selected Alpha");
    assert_eq!(encoded_beta_sse_for_alpha.status(), StatusCode::NOT_FOUND);

    let encoded_beta_ws_for_alpha = websocket_request(&encoded_beta_id, Some(web_team.as_str()))
        .send()
        .await
        .expect("encoded Beta terminal from selected Alpha");
    assert_eq!(encoded_beta_ws_for_alpha.status(), StatusCode::NOT_FOUND);

    // Detail has GET/PUT/DELETE handlers, while HEAD is routed through GET.
    // State-changing cookie requests include the real CSRF token so each method
    // reaches the same ownership boundary instead of failing earlier on CSRF.
    for method in [
        reqwest::Method::GET,
        reqwest::Method::HEAD,
        reqwest::Method::PUT,
        reqwest::Method::DELETE,
    ] {
        let response = client
            .request(
                method.clone(),
                format!("{base}/api/v1/sessions/{encoded_beta_id}?method-probe=1"),
            )
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", &web_team)
            .header("X-CSRF-Token", &csrf_token)
            .send()
            .await
            .unwrap_or_else(|error| panic!("encoded Beta {method} request: {error}"));
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "encoded alias must be denied for routed method {method}"
        );
    }

    // Selecting the owning Beta team makes the same encoded resource fully
    // interactive across JSON, raw, EventSource, and WebSocket transports.
    let encoded_beta_detail_for_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}?view=full"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("encoded Beta detail from selected Beta");
    assert_eq!(encoded_beta_detail_for_beta.status(), StatusCode::OK);
    let encoded_beta_detail_body: serde_json::Value =
        encoded_beta_detail_for_beta.json().await.expect("encoded Beta detail JSON");
    assert_eq!(
        encoded_beta_detail_body["id"], second_data.session_id,
        "handler and gate must resolve the same decoded session id"
    );

    let encoded_beta_raw_for_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/conversation?format=html"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("encoded Beta raw resource from selected Beta");
    assert_eq!(encoded_beta_raw_for_beta.status(), StatusCode::OK);
    assert!(
        encoded_beta_raw_for_beta
            .text()
            .await
            .expect("encoded Beta raw body")
            .contains("beta cross-org selected-team native event")
    );

    let mut encoded_beta_sse_for_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/events?from=0&__ah_selected_team={second_team}"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("encoded Beta SSE from selected Beta");
    assert_eq!(encoded_beta_sse_for_beta.status(), StatusCode::OK);
    let mut encoded_beta_sse_body = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), encoded_beta_sse_for_beta.chunk()).await
        {
            Ok(Ok(Some(chunk))) => {
                encoded_beta_sse_body.push_str(&String::from_utf8_lossy(&chunk));
                if encoded_beta_sse_body.contains("beta cross-org selected-team native event") {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read encoded Beta SSE body: {error}"),
            Err(_) => continue,
        }
    }
    assert!(
        encoded_beta_sse_body.contains("beta cross-org selected-team native event"),
        "encoded Beta SSE must deliver the owning session event; body={encoded_beta_sse_body:?}"
    );

    let encoded_beta_ws_for_beta = websocket_request(&encoded_beta_id, Some(second_team.as_str()))
        .send()
        .await
        .expect("encoded Beta terminal from selected Beta");
    assert_eq!(
        encoded_beta_ws_for_beta.status(),
        StatusCode::SWITCHING_PROTOCOLS
    );

    // Dot and unreserved characters are valid encoded aliases and must retain
    // ownership; double encoding is decoded exactly once and cannot alias the
    // original id. Invalid UTF-8 is rejected by Axum before either gate/handler.
    let encoded_unreserved_beta_id = encoded_beta_id.replacen('s', "%73", 1);
    let encoded_unreserved = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_unreserved_beta_id}"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("encoded unreserved session request");
    assert_eq!(encoded_unreserved.status(), StatusCode::OK);

    let encoded_dot_id = dot_session_id.replace('.', "%2E");
    for (selected_team, expected_status) in [
        (web_team.as_str(), StatusCode::NOT_FOUND),
        (second_team.as_str(), StatusCode::OK),
    ] {
        let response = client
            .get(format!("{base}/api/v1/sessions/{encoded_dot_id}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", selected_team)
            .send()
            .await
            .expect("encoded-dot session request");
        assert_eq!(
            response.status(),
            expected_status,
            "encoded dot selected_team={selected_team}"
        );
        if expected_status == StatusCode::OK {
            let body: serde_json::Value = response.json().await.expect("encoded-dot detail JSON");
            assert_eq!(body["id"], dot_session_id);
        }
    }

    for encoded_id in [
        encoded_beta_id.replacen("%2D", "%252D", 1),
        encoded_beta_id.replacen("%2D", "%ZZ", 1),
    ] {
        let response = client
            .get(format!("{base}/api/v1/sessions/{encoded_id}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", &second_team)
            .send()
            .await
            .expect("non-alias encoded session request");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "encoded_id={encoded_id}"
        );
    }
    let invalid_utf8_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            encoded_beta_id.replacen("%2D", "%FF", 1)
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("invalid UTF-8 session request");
    assert_eq!(invalid_utf8_beta.status(), StatusCode::BAD_REQUEST);

    // Encoded slash remains a single route capture and is decoded before both
    // authorization and the handler. The raw slash form does not match this
    // route, and a double encoding is not decoded twice.
    let encoded_slash_id = slash_session_id.replace('/', "%2F");
    for (selected_team, expected_status) in [
        (web_team.as_str(), StatusCode::NOT_FOUND),
        (second_team.as_str(), StatusCode::OK),
    ] {
        let response = client
            .get(format!(
                "{base}/api/v1/sessions/{encoded_slash_id}?source=client"
            ))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", selected_team)
            .send()
            .await
            .expect("encoded-slash session request");
        assert_eq!(
            response.status(),
            expected_status,
            "selected_team={selected_team}"
        );
        if expected_status == StatusCode::OK {
            let body: serde_json::Value = response.json().await.expect("encoded-slash detail JSON");
            assert_eq!(body["id"], slash_session_id);
        }
    }
    for non_alias in [
        slash_session_id.clone(),
        encoded_slash_id.replace("%2F", "%252F"),
        format!("{encoded_slash_id}/"),
    ] {
        let response = client
            .get(format!("{base}/api/v1/sessions/{non_alias}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", &second_team)
            .send()
            .await
            .expect("slash non-alias session request");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "non_alias={non_alias}"
        );
    }

    // These deliberately unusual identifiers are route-contract fixtures, not
    // dashboard inventory. Remove them before the browser validates exact task
    // and session cardinality for the Alpha/Beta switcher.
    remove_team_session_with_id_fixture(&admin, &slash_session_id, &slash_task_id).await;
    remove_team_session_with_id_fixture(&admin, &dot_session_id, &dot_task_id).await;

    let same_org_forbidden_detail = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            same_org_nonmember_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("same-org nonmember detail request");
    assert_eq!(same_org_forbidden_detail.status(), StatusCode::NOT_FOUND);

    let same_org_forbidden_raw = client
        .get(format!(
            "{base}/api/v1/sessions/{}/conversation?format=html",
            same_org_nonmember_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("same-org nonmember raw request");
    assert_eq!(same_org_forbidden_raw.status(), StatusCode::NOT_FOUND);

    let same_org_forbidden_sse = client
        .get(format!(
            "{base}/api/v1/sessions/{}/events?from=0&__ah_selected_team={}",
            same_org_nonmember_data.session_id, web_team
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("same-org nonmember native SSE request");
    assert_eq!(same_org_forbidden_sse.status(), StatusCode::NOT_FOUND);

    let same_org_forbidden_ws =
        websocket_request(&same_org_nonmember_data.session_id, Some(web_team.as_str()))
            .send()
            .await
            .expect("same-org nonmember terminal request");
    assert_eq!(same_org_forbidden_ws.status(), StatusCode::NOT_FOUND);

    let select_same_org_nonmember = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            same_org_nonmember_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &same_org_nonmember_team)
        .send()
        .await
        .expect("select same-org nonmember team");
    assert_eq!(
        select_same_org_nonmember.status(),
        StatusCode::FORBIDDEN,
        "a same-org team still requires live team membership at selection"
    );

    // Native EventSource cannot attach X-AH-Team. Drive the reserved query hint
    // through the real socket, production front door, cookie resolver, live
    // membership functions, tenant middleware, session ownership gate, and SSE
    // handler. The ordinary `from` cursor remains intact and the seeded durable
    // cross-org event must actually arrive, not merely produce a 200 header.
    let native_event_marker = "gamma cross-org selected-team native event";
    let mut sse = client
        .get(format!(
            "{base}/api/v1/sessions/{}/events?from=0&__ah_selected_team={}",
            cross_data.session_id, cross_team
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("selected cross-org native SSE request");
    assert_eq!(
        sse.status(),
        StatusCode::OK,
        "selected cross-org SSE status"
    );
    assert!(
        sse.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream")),
        "selected cross-org SSE must reach the real event-stream handler"
    );
    let mut sse_body = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), sse.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                sse_body.push_str(&String::from_utf8_lossy(&chunk));
                if sse_body.contains(native_event_marker) {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read selected cross-org SSE body: {error}"),
            Err(_) => continue,
        }
    }
    assert!(
        sse_body.contains("event: session") && sse_body.contains(native_event_marker),
        "selected cross-org SSE must deliver the seeded durable event; body={sse_body:?}"
    );

    // A raw session resource uses the normal selected-team header. Its HTML is
    // rendered from the same durable event, proving non-JSON/direct client
    // operations remain bound to the chosen cross-org session.
    let raw_conversation = client
        .get(format!(
            "{base}/api/v1/sessions/{}/conversation?format=html",
            cross_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &cross_team)
        .send()
        .await
        .expect("selected cross-org raw conversation request");
    assert_eq!(
        raw_conversation.status(),
        StatusCode::OK,
        "selected cross-org raw session resource status"
    );
    assert!(
        raw_conversation
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/html")),
        "selected raw conversation must preserve its document content type"
    );
    let raw_conversation = raw_conversation.text().await.expect("raw conversation body");
    assert!(
        raw_conversation.contains(native_event_marker),
        "selected raw conversation must contain the cross-org durable event"
    );

    // Reach the actual WebSocket upgrade extractor. Without the reserved hint,
    // the cross-org session is invisible from the cookie's default team (404).
    // With it, authorization succeeds and the handler completes the real
    // WebSocket handshake (101). This proves more than URL construction or a
    // middleware-only probe: selected-team tenant resolution happens before
    // the real upgrade.
    let default_team_terminal = websocket_request(&cross_data.session_id, None)
        .send()
        .await
        .expect("default-team cross-org terminal control");
    assert_eq!(
        default_team_terminal.status(),
        StatusCode::NOT_FOUND,
        "without the native selected-team hint the cross-org session must stay invisible"
    );
    let selected_team_terminal = websocket_request(&cross_data.session_id, Some(&cross_team))
        .send()
        .await
        .expect("selected cross-org terminal upgrade request");
    assert_eq!(
        selected_team_terminal.status(),
        StatusCode::SWITCHING_PROTOCOLS,
        "selected cross-org terminal must pass tenant authorization and complete the WebSocket upgrade"
    );

    // Every selected-team rejection is a 403, never a fallback to TEAM_DEFAULT.
    for (label, rejected_team) in [
        ("malformed", "11111111111141118111111111111111"),
        ("unknown", TEAM_UNKNOWN),
        ("nonmember", other_team.as_str()),
        ("same-org nonmember", same_org_nonmember_team.as_str()),
        ("inactive", inactive_team.as_str()),
    ] {
        let (status, body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/tasks",
            Some(rejected_team),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label} team hint");
        assert_eq!(body["error"], "forbidden", "{label} team error body");

        let (summary_status, summary_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/executors/summary",
            Some(rejected_team),
        )
        .await;
        assert_eq!(
            summary_status,
            StatusCode::FORBIDDEN,
            "{label} executor-summary team hint"
        );
        assert_eq!(summary_body["error"], "forbidden");
    }

    if browser_e2e {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("resolve repository root");
        let output = tokio::process::Command::new("node")
            .arg("scripts/production-hosted-webui-browser-e2e.mjs")
            .current_dir(&repo_root)
            .env("BASE_URL", format!("http://localhost:{}", addr.port()))
            .env("SESSION_COOKIE_NAME", ah_auth::SESSION_COOKIE_NAME)
            .env("SESSION_COOKIE_VALUE", &raw_session)
            .env("EXPECTED_USER_ID", &web_user)
            .env("EXPECTED_EMAIL", &web_email)
            .env("EXPECTED_ORG_ID", &web_org)
            .env("DEFAULT_TEAM_ID", &web_team)
            .env("DEFAULT_TEAM_LABEL", "Hosted Boot Org / Alpha")
            .env("DEFAULT_TASK_ID", &default_data.task_id)
            .env("DEFAULT_SESSION_ID", &default_data.session_id)
            .env("DEFAULT_EXECUTOR_ID", &default_data.executor_ids[0])
            .env(
                "DEFAULT_EXECUTOR_COUNT",
                default_data.executor_ids.len().to_string(),
            )
            .env("SECOND_TEAM_ID", &second_team)
            .env("SECOND_TEAM_LABEL", "Hosted Boot Org / Beta")
            .env("SECOND_TASK_ID", &second_data.task_id)
            .env("SECOND_SESSION_ID", &second_data.session_id)
            .env("SECOND_EXECUTOR_ID", &second_data.executor_ids[0])
            .env(
                "SECOND_EXECUTOR_COUNT",
                second_data.executor_ids.len().to_string(),
            )
            .env("CROSS_ORG_ID", &cross_org)
            .env("CROSS_TEAM_ID", &cross_team)
            .env("CROSS_TASK_ID", &cross_data.task_id)
            .env("CROSS_SESSION_ID", &cross_data.session_id)
            .env("CROSS_EXECUTOR_ID", &cross_data.executor_ids[0])
            .env(
                "CROSS_EXECUTOR_COUNT",
                cross_data.executor_ids.len().to_string(),
            )
            .env(
                "CROSS_NATIVE_EVENT_MARKER",
                "gamma cross-org selected-team native event",
            )
            .env("FORBIDDEN_ORG_ID", &other_org)
            .env("FORBIDDEN_TEAM_ID", &other_team)
            .env("FORBIDDEN_EXECUTOR_ID", &other_data.executor_ids[0])
            .env("SAME_ORG_FORBIDDEN_TEAM_ID", &same_org_nonmember_team)
            .env(
                "SAME_ORG_FORBIDDEN_SESSION_ID",
                &same_org_nonmember_data.session_id,
            )
            .env("INACTIVE_TEAM_ID", &inactive_team)
            .env("UNKNOWN_TEAM_ID", TEAM_UNKNOWN)
            .output()
            .await
            .expect("launch production hosted WebUI browser assertion");
        assert!(
            output.status.success(),
            "production hosted WebUI browser assertion failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        eprintln!("{}", String::from_utf8_lossy(&output.stdout).trim_end());
    }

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
