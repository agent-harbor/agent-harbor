// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The skip-path note + DDL helpers use `eprintln!` / direct SQL, which the
// workspace lint config flags as disallowed methods outside production code.
// They are fine in a test.
#![allow(clippy::disallowed_methods)]

//! M0d — the REAL hosted-server startup wires the M0b RLS foundation.
//!
//! These tests drive the PRODUCTION `ah-rest-server` hosted boot path
//! ([`ah_rest_server::Server::new`] → `Server::with_state` →
//! `ensure_hosted_db_foundation`) against a real PostgreSQL, proving that the
//! M0b foundation is no longer runtime-dead:
//!
//!   * [`hosted_server_boots_against_forced_rls_postgres`] — a hosted
//!     (multi-tenant) PostgreSQL deployment boots successfully: the real server
//!     start path applies the authoritative platform schema + forced-RLS /
//!     four-role layer (`ah_platform_api::schema::run_migrations`) and the boot
//!     assertion (`security::ensure_hosted_db_safe`) PASSES, so the server is
//!     constructed and SERVES traffic (`/api/v1/healthz` is 200).
//!
//!   * [`hosted_server_refuses_unsafe_postgres`] — a hosted PostgreSQL whose
//!     tenant isolation cannot be established (a tenant table is owned by the
//!     non-privileged `ah_request` request role, an ownership defect that the
//!     idempotent migration deliberately does NOT silently "heal" — `CREATE
//!     TABLE IF NOT EXISTS` never re-owns a pre-existing table) makes the boot
//!     assertion report `RoleOwnsTenantTable`, so the real server start path
//!     returns an error and REFUSES to construct / serve. The server fails
//!     closed.
//!
//! Both tests crucially go through the SAME non-test caller chain a deployed
//! hosted server uses: `Server::new(config)` (or `Server::with_state`) →
//! `ensure_hosted_db_foundation`. They do NOT call `boot_hosted_cell` /
//! `run_migrations` / `ensure_hosted_db_safe` directly.
//!
//! Isolation: each test provisions its own PostgreSQL *database* off the admin
//! `DATABASE_URL`, named with the M0b `PgNames::with_suffix`-style per-run-unique
//! token, so the production `public` schema each test migrates is fully isolated
//! and the tests are safe under the default parallel runner. (The cluster-global
//! four roles are shared, but every safety-relevant fact the assertion checks —
//! table ownership, per-table RLS/FORCE — is per-database, and the migration
//! re-asserts NOSUPERUSER/NOBYPASSRLS on the shared roles on every boot.)
//!
//! PostgreSQL gating follows the durable-HA convention used across the platform
//! tests: when no PostgreSQL `DATABASE_URL` is configured the test prints a note
//! and returns (the only legitimate skip is "no database configured"); when a
//! PostgreSQL URL IS provided, any failure is a genuine FAILURE, never a skip.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_rest_server::{DeploymentMode, Server, ServerConfig, config::PlatformConfig};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use std::sync::Once;

const TEST_JWT_SECRET: &str = "hosted-rls-boot-test-secret-long-enough-for-hmac";

static INSTALL: Once = Once::new();

fn ensure_drivers() {
    INSTALL.call_once(install_default_drivers);
}

/// Process-and-test-unique suffix, mirroring the `m0b_schema_security.rs` /
/// `m0d_hosted_cell.rs` `uniq()` convention used for per-run isolation.
fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

/// The admin PostgreSQL URL, or `None` if not configured / not PostgreSQL.
fn admin_postgres_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if url.starts_with("postgres:") || url.starts_with("postgresql:") {
        Some(url)
    } else {
        None
    }
}

/// Open an admin (superuser) `AnyPool` from the configured `DATABASE_URL`.
async fn admin_pool(url: &str) -> AnyPool {
    ensure_drivers();
    AnyPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("DATABASE_URL is set ({url}) but connecting failed: {e}"))
}

/// Rewrite the database name (the URL path segment) so the returned URL points
/// at `dbname` on the same host/credentials as `admin_url`.
fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has scheme");
    // rest = [userinfo@]host[:port]/dbname[?params]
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

/// Create a fresh, empty database for one test and return its connection URL.
async fn create_test_database(admin_url: &str, dbname: &str) -> String {
    let admin = admin_pool(admin_url).await;
    // `CREATE DATABASE` cannot run inside a transaction block; `execute` on a
    // pooled connection runs it in autocommit, which is what we want. The name
    // is a `rlsboot_<nanos>_<counter>` token built from a timestamp + atomic
    // counter, so there is no injection surface.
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

/// Build the hosted (multi-tenant) `ServerConfig` pointed at `db_url`.
fn hosted_config(db_url: &str) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("dynamic loopback bind addr"),
        // The real hosted server connects to PostgreSQL via `database_path`
        // (the `DefaultServerDependencies` path opens it as the live pool).
        database_path: db_url.to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["agent-harbor-local-session".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-hosted-api".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            // Single-URL serving: the migration DSN is reused as the request-role
            // serving pool (with a per-connection `SET ROLE ah_request`), so no
            // separate serving DSN is configured. The boot assertion still verifies
            // the RLS posture, so isolation is never weakened.
            serving_database_url: None,
            // M15-G2 fail-closed: the real-hosted plane now requires a 32-byte KEK.
            // A fixed test KEK (NEVER production) satisfies the invariant.
            sso_secrets_kek: Some((vec![0x42u8; 32], "hosted-rls-boot-test-kek-v1".to_string())),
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
        ..Default::default()
    }
}

// ============================================================================
// (a) Safe forced-RLS PostgreSQL → the real hosted server boots + serves.
// ============================================================================

#[tokio::test]
async fn hosted_server_boots_against_forced_rls_postgres() {
    let Some(admin_url) = admin_postgres_url() else {
        eprintln!(
            "hosted_server_boots_against_forced_rls_postgres: DATABASE_URL not set to a \
             PostgreSQL URL — skipping"
        );
        return;
    };

    let dbname = format!("rlsboot_safe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;

    // Drive the REAL production hosted boot path. `Server::new` builds the
    // default dependencies (opening the PostgreSQL pool) and then calls
    // `Server::with_state`, which runs `ensure_hosted_db_foundation`: it applies
    // the authoritative platform schema + forced-RLS / four-role layer via
    // `ah_platform_api::schema::run_migrations` and then runs the boot assertion
    // `ah_platform_api::security::ensure_hosted_db_safe`. On a clean database
    // the migration establishes tenant isolation and the assertion PASSES.
    let server = Server::new(hosted_config(&db_url)).await;
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            drop_test_database(&admin_url, &dbname).await;
            panic!("hosted server must boot against a clean forced-RLS PostgreSQL, got: {e}");
        }
    };

    // The server actually serves: bind + serve + hit the liveness probe.
    let bound = server.bind().await.expect("bind hosted server");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        // The serve future runs until the process / task is dropped.
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut served = false;
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                served = true;
                break;
            }
        }
        if tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    handle.abort();
    drop_test_database(&admin_url, &dbname).await;

    assert!(
        served,
        "the hosted server booted against forced-RLS PostgreSQL must serve /api/v1/healthz",
    );
}

// ============================================================================
// (a2) Co-application: the ah-local-db task `sessions` table and the platform
//      cookie `auth_sessions` table must COEXIST on one hosted database.
//
// Regression for the hosted-correctness bug where the platform browser-cookie
// session table was also named `sessions`: at boot `Database::open` applies the
// ah-local-db migrations (creating the TASK `sessions` table with `task_id`),
// then `ensure_hosted_db_foundation` applies the platform schema. When the
// platform table shared the name, its `CREATE TABLE IF NOT EXISTS sessions`
// NO-OPed against the task table and the follow-on
// `CREATE INDEX ... ON sessions(user_id)` ERRORED (no `user_id` column) —
// breaking M1 cookie-session auth on hosted. Renaming the platform table to
// `auth_sessions` removes the collision; this test proves BOTH tables exist on
// the SAME booted database with their DISTINCT identifying columns.
// ============================================================================

#[tokio::test]
async fn task_sessions_and_auth_sessions_coexist_on_hosted_boot() {
    let Some(admin_url) = admin_postgres_url() else {
        eprintln!(
            "task_sessions_and_auth_sessions_coexist_on_hosted_boot: DATABASE_URL not set to a \
             PostgreSQL URL — skipping"
        );
        return;
    };

    let dbname = format!("rlsboot_coexist_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;

    // Drive the REAL production hosted boot path: `Server::new` opens the
    // ah-local-db `Database` (running its migrations, which create the TASK
    // `sessions` table) and then runs `ensure_hosted_db_foundation`, which
    // applies the platform schema (`auth_sessions`) on the SAME pool. Before the
    // rename this boot failed on the duplicate `sessions` table.
    let server = Server::new(hosted_config(&db_url)).await;
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            drop_test_database(&admin_url, &dbname).await;
            panic!(
                "hosted server must boot with both ah-local-db task sessions and platform \
                 auth_sessions co-applied to one database, got: {e}"
            );
        }
    };

    // The boot succeeded, which already proves the collision is gone (before the
    // rename, the platform `CREATE INDEX ... ON sessions(user_id)` errored on the
    // task `sessions` table and `Server::new` returned `Err`). Now inspect the
    // live catalog on the SAME database the server migrated to prove the two
    // tables are distinct, non-colliding entities with their identifying columns.
    let probe = admin_pool(&db_url).await;
    let column_count = |pool: AnyPool, table: &'static str, column: &'static str| async move {
        let sql = format!(
            "SELECT count(*) AS c FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = '{table}' AND column_name = '{column}'"
        );
        sqlx::query(&sql)
            .fetch_one(&pool)
            .await
            .unwrap_or_else(|e| panic!("catalog probe for {table}.{column} failed: {e}"))
            .get::<i64, _>("c")
    };

    let task_sessions_task_id = column_count(probe.clone(), "sessions", "task_id").await;
    let task_sessions_user_id = column_count(probe.clone(), "sessions", "user_id").await;
    let auth_sessions_user_id = column_count(probe.clone(), "auth_sessions", "user_id").await;
    let auth_sessions_task_id = column_count(probe.clone(), "auth_sessions", "task_id").await;
    probe.close().await;
    drop(server);

    drop_test_database(&admin_url, &dbname).await;

    assert_eq!(
        task_sessions_task_id, 1,
        "the ah-local-db task `sessions` table must exist with its `task_id` column",
    );
    assert_eq!(
        task_sessions_user_id, 0,
        "the task `sessions` table must NOT carry the cookie-session `user_id` column \
         (that would mean the platform table collided onto it)",
    );
    assert_eq!(
        auth_sessions_user_id, 1,
        "the platform `auth_sessions` table must exist with its `user_id` column",
    );
    assert_eq!(
        auth_sessions_task_id, 0,
        "the platform `auth_sessions` table must NOT carry the task `task_id` column",
    );
}

// ============================================================================
// (b) UNSAFE PostgreSQL → the real hosted server refuses to boot / serve.
// ============================================================================

#[tokio::test]
async fn hosted_server_refuses_unsafe_postgres() {
    let Some(admin_url) = admin_postgres_url() else {
        eprintln!(
            "hosted_server_refuses_unsafe_postgres: DATABASE_URL not set to a PostgreSQL URL — \
             skipping"
        );
        return;
    };

    let dbname = format!("rlsboot_unsafe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;

    // Seed an UNSAFE state the production migration cannot silently heal: a
    // tenant table (`org_members`) OWNED by the non-privileged `ah_request`
    // request role. The migration's `CREATE TABLE IF NOT EXISTS` will not
    // re-create / re-own a table that already exists, so after the real server
    // runs `run_migrations` the table is still owned by `ah_request` and the
    // boot assertion reports `RoleOwnsTenantTable` — exactly the silent-door the
    // M0b foundation refuses to serve through.
    {
        let admin = admin_pool(&db_url).await;
        // The four roles are cluster-global; create the request role idempotently
        // so the seeded table can be owned by it. (The migration re-asserts the
        // role's NOSUPERUSER/NOBYPASSRLS bits on boot, so this does not weaken
        // the role beyond the ownership defect we are testing.)
        sqlx::raw_sql(
            "DO $$ BEGIN \
             IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_request') THEN \
             CREATE ROLE ah_request LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE; \
             END IF; END $$;",
        )
        .execute(&admin)
        .await
        .expect("ensure ah_request role exists");
        // Create the tenant table with the column shape the authoritative schema
        // expects, owned by ah_request.
        sqlx::raw_sql(
            "CREATE TABLE org_members ( \
             org_id TEXT NOT NULL, \
             user_id TEXT NOT NULL, \
             role TEXT NOT NULL, \
             invited_by TEXT, \
             created_at TEXT NOT NULL, \
             PRIMARY KEY (org_id, user_id))",
        )
        .execute(&admin)
        .await
        .expect("seed org_members table");
        sqlx::raw_sql("ALTER TABLE org_members OWNER TO ah_request")
            .execute(&admin)
            .await
            .expect("make ah_request own the tenant table");
        admin.close().await;
    }

    // Drive the REAL production hosted boot path. It runs the migration (which
    // applies RLS/FORCE/policy to the pre-existing table but does NOT change its
    // owner) and then the boot assertion, which must report the ownership
    // violation. The server start path therefore returns an error and refuses
    // to construct — fail closed.
    let result = Server::new(hosted_config(&db_url)).await;

    let refused = result.is_err();
    let err_text = match &result {
        Ok(_) => "<server booted>".to_string(),
        Err(e) => e.to_string(),
    };
    // If the server unexpectedly booted, drop it before cleanup so the database
    // can be removed.
    drop(result);

    drop_test_database(&admin_url, &dbname).await;

    assert!(
        refused,
        "the hosted server MUST refuse to boot against an unsafe PostgreSQL (a tenant table \
         owned by the request role); instead it booted",
    );
    assert!(
        err_text.to_lowercase().contains("unsafe")
            || err_text.to_lowercase().contains("isolation")
            || err_text.to_lowercase().contains("refusing"),
        "the refusal must be the hosted-boot safety failure (fail closed); got: {err_text}",
    );
}
