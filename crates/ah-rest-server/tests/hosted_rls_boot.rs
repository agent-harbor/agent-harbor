// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The DDL helpers use direct SQL, which the workspace lint config flags as a
// disallowed method outside production code. It is appropriate in this test.
#![allow(clippy::disallowed_methods)]

//! M0d/OT8 — prepared REAL hosted-server startup consumes the RLS foundation.
//!
//! These tests drive the PRODUCTION `ah-rest-server` hosted boot path
//! after a distinct one-shot migration, against real PostgreSQL. They prove the
//! serving process receives only prepared request and maintenance identities:
//!
//!   * [`hosted_server_boots_against_forced_rls_postgres`] — a hosted
//!     (multi-tenant) deployment is prepared through `ah_migrate::run_migration`;
//!     the real server start path performs read-only product connectivity and
//!     platform catalog/principal assertions before it SERVES traffic.
//!
//!   * [`hosted_server_refuses_unsafe_postgres`] — a hosted PostgreSQL whose
//!     tenant isolation is damaged after migration makes the read-only prepared
//!     boot assertion fail. Serving does not attempt to heal the catalog and
//!     REFUSES to construct.
//!
//! Both tests go through the same non-test `Server::new(config)` caller chain as
//! the deployed serving unit. Migration is a separate library call made before
//! restricted login preparation; no owner URL appears in `ServerConfig`.
//!
//! Isolation: each test provisions its own PostgreSQL *database* off the admin
//! `DATABASE_URL`, named with the M0b `PgNames::with_suffix`-style per-run-unique
//! token, so the production `public` schema each test migrates is fully isolated.
//! The four fixture roles are unique too, but the narrow
//! `ah_crypto_executor` role is deliberately cluster-global and its exact
//! posture permits only the current fixture owner as a member. Nextest therefore
//! serializes this binary, and every teardown revokes that membership and drops
//! the four unique roles after dropping the test database.
//!
//! PostgreSQL is mandatory. Absence of `DATABASE_URL` panics; the canonical
//! `just test-hosted-serving-split-pg` target always provisions an ephemeral
//! PostgreSQL 16 server, so a green result cannot be a passing skip.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::{schema::PgNames, test_support};
use ah_rest_server::{DeploymentMode, Server, ServerConfig, config::PlatformConfig};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use std::sync::Once;

const TEST_JWT_SECRET: &str = "hosted-rls-boot-test-secret-long-enough-for-hmac";
const TEST_WORKER_PASSWORD: &str = "hosted_rls_worker_test_pw";
const WORKER_RLS_TABLES: &[&str] = &[
    "channels",
    "channel_secrets",
    "tenant_data_keys",
    "channel_messages",
    "chat_user_bindings",
    "chat_room_bindings",
    "chat_rbac_mappings",
    "scheduled_tasks",
    "scheduled_task_runs",
    "scheduled_task_run_extras",
    "scheduled_tasks_wakeup_signals",
    "sessions",
    "tasks",
    "task_launch_params",
    "starting_points",
    "config_fragments",
    "config_files",
    "hosted_executor_assignments",
    "commands",
];
const WORKER_NON_RLS_TABLES: &[&str] = &["session_events", "recordings_index", "start_token_uses"];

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

fn url_with_login(url: &str, role: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let host_and_db = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    format!("{scheme}://{role}:{password}@{host_and_db}")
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

/// Drop a test database and its cluster-global isolated-role fixture.
async fn drop_test_database(admin_url: &str, dbname: &str, names: &PgNames) {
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
    sqlx::raw_sql(format!("DROP DATABASE IF EXISTS {dbname} WITH (FORCE)").as_str())
        .execute(&admin)
        .await
        .unwrap_or_else(|error| panic!("DROP DATABASE {dbname} failed: {error}"));
    test_support::cleanup_isolated_pg_names(&admin, names)
        .await
        .unwrap_or_else(|error| panic!("clean isolated PostgreSQL fixture failed: {error}"));
    admin.close().await;
}

/// Prepare the product + platform catalogs in the one-shot migrator, then
/// provision distinct restricted request, worker, and maintenance logins.
async fn prepare_hosted_database(db_url: &str, names: &PgNames) -> (String, String, String) {
    run_migration(MigrationConfig {
        migration_database_url: db_url.to_string(),
        org_context_signer: test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("one-shot product + platform migration");
    let admin = admin_pool(db_url).await;
    let serving = test_support::prepare_request_login(&admin, db_url, names).await;
    // Product tables live in public while the unique platform catalog lives in
    // the test schema. Production uses public for both; this two-entry test
    // search path models that combined visibility without sharing cluster roles.
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} SET search_path = {}, public",
        names.request, names.schema
    ))
    .execute(&admin)
    .await
    .expect("make product public catalog visible to request login");
    sqlx::raw_sql(&format!(
        "ALTER ROLE {worker} LOGIN PASSWORD '{password}'; \
         ALTER ROLE {worker} SET search_path = {schema}, public;",
        worker = names.worker,
        password = TEST_WORKER_PASSWORD,
        schema = names.schema,
    ))
    .execute(&admin)
    .await
    .expect("make exact worker role a direct restricted login");
    for table in WORKER_RLS_TABLES {
        sqlx::raw_sql(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.{table} TO {worker}; \
             DROP POLICY IF EXISTS ah_product_worker_global ON public.{table}; \
             CREATE POLICY ah_product_worker_global ON public.{table} \
               AS PERMISSIVE FOR ALL TO {worker} USING (true) WITH CHECK (true);",
            worker = names.worker,
        ))
        .execute(&admin)
        .await
        .unwrap_or_else(|error| panic!("install worker fixture for {table}: {error}"));
    }
    for table in WORKER_NON_RLS_TABLES {
        sqlx::raw_sql(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.{table} TO {worker};",
            worker = names.worker,
        ))
        .execute(&admin)
        .await
        .unwrap_or_else(|error| panic!("install direct worker grant for {table}: {error}"));
    }
    sqlx::raw_sql(&format!(
        "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO {}",
        names.worker
    ))
    .execute(&admin)
    .await
    .expect("grant worker access to product sequences");
    let worker = url_with_login(db_url, &names.worker, TEST_WORKER_PASSWORD);
    let maintenance = test_support::prepare_maintenance_login(&admin, db_url, names).await;
    admin.close().await;
    (serving, worker, maintenance)
}

/// Build the hosted config using only restricted serving identities.
fn hosted_config(
    serving_url: &str,
    worker_url: &str,
    maintenance_url: &str,
    names: &PgNames,
) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("dynamic loopback bind addr"),
        // The real hosted server connects to PostgreSQL via `database_path`
        // (the `DefaultServerDependencies` path opens it as the live pool).
        database_path: serving_url.to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["agent-harbor-local-session".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-hosted-api".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(serving_url.to_string()),
            worker_database_url: Some(worker_url.to_string()),
            maintenance_database_url: Some(maintenance_url.to_string()),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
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
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    }
}

// ============================================================================
// (a) Safe forced-RLS PostgreSQL → the real hosted server boots + serves.
// ============================================================================

#[tokio::test]
async fn hosted_server_boots_against_forced_rls_postgres() {
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_safe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Drive the REAL production hosted boot path. `Server::new` connects product
    // state through the request identity, then prepared platform boot validates
    // the catalog and both restricted principals without DDL.
    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            drop_test_database(&admin_url, &dbname, &names).await;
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
    drop_test_database(&admin_url, &dbname, &names).await;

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
// session table was also named `sessions`: the one-shot applies product
// migrations (creating the TASK `sessions` table with `task_id`) and then the
// platform schema. When the platform table shared the name, its
// `CREATE TABLE IF NOT EXISTS sessions`
// NO-OPed against the task table and the follow-on
// `CREATE INDEX ... ON sessions(user_id)` ERRORED (no `user_id` column) —
// breaking M1 cookie-session auth on hosted. Renaming the platform table to
// `auth_sessions` removes the collision; this test proves BOTH tables exist on
// the SAME booted database with their DISTINCT identifying columns.
// ============================================================================

#[tokio::test]
async fn task_sessions_and_auth_sessions_coexist_on_hosted_boot() {
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_coexist_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Drive the REAL production hosted boot path after the one-shot prepared the
    // product `sessions` and platform `auth_sessions` tables in the same
    // database. Serving must connect without rewriting either.
    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            drop_test_database(&admin_url, &dbname, &names).await;
            panic!(
                "hosted server must boot with both ah-local-db task sessions and platform \
                 auth_sessions co-applied to one database, got: {e}"
            );
        }
    };

    // The boot succeeded, which already proves the collision is gone (before the
    // rename, the platform `CREATE INDEX ... ON sessions(user_id)` errored on the
    // task `sessions` table and `Server::new` returned `Err`). Now inspect the
    // live catalog on the SAME prepared database to prove the two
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
    let platform_column_count = |pool: AnyPool,
                                 schema: String,
                                 table: &'static str,
                                 column: &'static str| async move {
        let sql = format!(
            "SELECT count(*) AS c FROM information_schema.columns \
                 WHERE table_schema = '{schema}' AND table_name = '{table}' \
                   AND column_name = '{column}'"
        );
        sqlx::query(&sql)
            .fetch_one(&pool)
            .await
            .unwrap_or_else(|e| panic!("catalog probe for {schema}.{table}.{column} failed: {e}"))
            .get::<i64, _>("c")
    };
    let auth_sessions_user_id = platform_column_count(
        probe.clone(),
        names.schema.clone(),
        "auth_sessions",
        "user_id",
    )
    .await;
    let auth_sessions_task_id = platform_column_count(
        probe.clone(),
        names.schema.clone(),
        "auth_sessions",
        "task_id",
    )
    .await;
    probe.close().await;
    drop(server);

    drop_test_database(&admin_url, &dbname, &names).await;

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
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_unsafe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;

    let names = PgNames::with_suffix(&uniq());
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Seed an UNSAFE state after migration: a tenant table (`org_members`) owned
    // by the non-privileged request role. Prepared serving must report
    // `RoleOwnsTenantTable` rather than attempting a repair.
    {
        let admin = admin_pool(&db_url).await;
        // Corrupt the already-prepared catalog after migration. Prepared serving
        // must reject it read-only; it is not allowed to repair/re-own the table.
        sqlx::raw_sql(&format!(
            "ALTER TABLE {}.org_members OWNER TO {}",
            names.schema, names.request
        ))
        .execute(&admin)
        .await
        .expect("make request role own the platform tenant table");
        admin.close().await;
    }

    // Drive the REAL production hosted boot path. Its read-only boot assertion
    // must report the violation, return an error, and refuse to construct.
    let result = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;

    let refused = result.is_err();
    let err_text = match &result {
        Ok(_) => "<server booted>".to_string(),
        Err(e) => e.to_string(),
    };
    // If the server unexpectedly booted, drop it before cleanup so the database
    // can be removed.
    drop(result);

    drop_test_database(&admin_url, &dbname, &names).await;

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
